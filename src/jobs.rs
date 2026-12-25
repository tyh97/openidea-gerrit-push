//! Host call-budget helpers and helpers for long-running child processes
//! (API 1.26 `call-budget`, `process.start`/`child.wait`, `tasks.begin-detached`).

use openidea_plugin::host::{self, Command};
use openidea_plugin::{ProcessOutput, Project};

/// Milliseconds kept aside at the end of a host call so its result can still
/// be returned before the host interrupts it.
pub const BUDGET_RESERVE_MS: u32 = 200;
/// Smallest remaining call budget worth starting another blocking step for.
pub const MIN_STEP_BUDGET_MS: u32 = 120;
/// Blocking slice used when polling a kept-running child inside one call.
pub const POLL_SLICE_MS: u32 = 25;
/// Interval between two polls of a detached long job.
/// The host's one-shot timers accept 250 ms to 24 h; 300 ms keeps a push's
/// completion visible without busy polling.
pub const JOB_POLL_MS: u32 = 300;

/// Whole milliseconds left in the current host call before it is interrupted
/// (the smaller of the answer deadline and the interrupt deadline).
pub fn call_budget_ms() -> u32 {
    let budget = host::call_budget();
    match budget.answer_ms {
        Some(answer) => answer.min(budget.interrupt_ms),
        None => budget.interrupt_ms,
    }
}

/// Budget usable for work while keeping room to return a result.
pub fn work_budget_ms() -> u32 {
    call_budget_ms().saturating_sub(BUDGET_RESERVE_MS)
}

/// True when the current call can still afford a step that may take `need_ms`.
pub fn has_budget_for(need_ms: u32) -> bool {
    work_budget_ms() >= need_ms
}

/// A child process kept running behind a host handle.
pub struct ChildProc {
    child: host::Child,
    started_ms: u64,
    stdout: String,
    stderr: String,
}

/// Outcome of polling a kept-running child.
pub enum Poll {
    Running,
    Done(ProcessOutput),
}

/// How starting a long command went. Tests and the detached-task fallback
/// finish synchronously (`Done`); production keeps the child running (`Running`).
#[cfg_attr(any(test, not(test)), allow(dead_code))]
pub enum Started {
    Done(Result<ProcessOutput, String>),
    Running(ChildProc),
}

impl ChildProc {
    /// Starts `cmd` without waiting for it to end (at most 8 per plugin).
    pub fn spawn(cmd: &Command, cwd: Option<&Project>) -> Result<Self, String> {
        let child = host::start(cmd, cwd).map_err(|e| e.to_string())?;
        Ok(Self {
            child,
            started_ms: crate::git::process_now_ms(),
            stdout: String::new(),
            stderr: String::new(),
        })
    }

    /// Reads output printed since the last call. Blocks for at most one poll
    /// slice, and skips polling entirely when the call budget is nearly spent
    /// so the timer handler can return and reschedule instead of trapping.
    pub fn poll(&mut self) -> Result<Poll, String> {
        if call_budget_ms() < POLL_SLICE_MS + 80 {
            return Ok(Poll::Running);
        }
        match self.wait_chunk(POLL_SLICE_MS)? {
            Some(status) => Ok(Poll::Done(self.take_output(Some(status)))),
            None => Ok(Poll::Running),
        }
    }

    fn wait_chunk(&mut self, timeout_ms: u32) -> Result<Option<i32>, String> {
        let chunk = self.child.wait(timeout_ms).map_err(|e| e.to_string())?;
        self.stdout.push_str(&chunk.stdout);
        self.stderr.push_str(&chunk.stderr);
        Ok(chunk.status)
    }

    fn take_output(&mut self, status: Option<i32>) -> ProcessOutput {
        ProcessOutput {
            status,
            stdout: std::mem::take(&mut self.stdout),
            stderr: std::mem::take(&mut self.stderr),
        }
    }

    /// Kills the child if it still runs.
    pub fn kill(&self) {
        let _ = self.child.kill();
    }

    /// Kills the child and returns everything printed so far (status none).
    pub fn killed_output(&mut self) -> ProcessOutput {
        self.kill();
        self.take_output(None)
    }

    /// Milliseconds since the child was spawned.
    #[cfg_attr(test, allow(dead_code))]
    pub fn elapsed_ms(&self) -> u64 {
        crate::git::process_now_ms().saturating_sub(self.started_ms)
    }
}

/// Runs a command to completion inside the current call with a hard timeout,
/// clamped to the remaining call budget so a slow child cannot push the call
/// past its deadline. Test builds use the mock host's blocking runner because
/// the mock child cannot carry scripted output.
#[cfg_attr(test, allow(unused_variables))]
pub fn run_bounded(cmd: &Command, cwd: Option<&Project>, timeout_ms: u32) -> Result<ProcessOutput, String> {
    #[cfg(test)]
    {
        host::run_command(cmd, cwd, None).map_err(|e| e.to_string())
    }
    #[cfg(not(test))]
    {
        if work_budget_ms() < MIN_STEP_BUDGET_MS {
            return Err(format!("call budget exhausted ({} ms left)", call_budget_ms()));
        }
        let limit = timeout_ms.min(work_budget_ms());
        let mut child = ChildProc::spawn(cmd, cwd)?;
        loop {
            let elapsed = child.elapsed_ms();
            if elapsed >= u64::from(limit) {
                child.kill();
                return Err(format!("timed out after {elapsed} ms"));
            }
            let slice = (u64::from(limit) - elapsed).clamp(1, 250) as u32;
            if let Some(status) = child.wait_chunk(slice)? {
                return Ok(child.take_output(Some(status)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    #[test]
    fn call_budget_reads_the_host_snapshot() {
        let host = MockHost::install();
        assert_eq!(call_budget_ms(), 5000);
        host.set_call_budget(Some(0), 450);
        assert_eq!(call_budget_ms(), 0);
        host.set_call_budget(None, 450);
        assert_eq!(call_budget_ms(), 450);
        host.set_call_budget(Some(9000), 1200);
        assert_eq!(call_budget_ms(), 1200);
        assert!(!has_budget_for(1500));
        host.set_call_budget(Some(9000), 4000);
        assert!(has_budget_for(500));
        assert_eq!(work_budget_ms(), 3800);
    }

    #[test]
    fn child_proc_polls_a_kept_running_process_to_completion() {
        let host = MockHost::install().with_capabilities(&["process:git"]);
        let cmd = Command::new("git").arg("--version");
        let mut child = ChildProc::spawn(&cmd, None).expect("child started");
        match child.poll().expect("poll") {
            Poll::Done(out) => {
                assert_eq!(out.status, Some(0));
                assert!(out.stdout.contains("started: git"), "{}", out.stdout);
            }
            Poll::Running => panic!("mock child completes on wait"),
        }
        assert!(host.process_runs().is_empty(), "start must not go through run_process");
    }

    #[test]
    fn child_proc_kill_surfaces_as_a_finished_child_without_status() {
        let _host = MockHost::install().with_capabilities(&["process:git"]);
        let cmd = Command::new("git").arg("push");
        let mut child = ChildProc::spawn(&cmd, None).expect("child started");
        let out = child.killed_output();
        assert_eq!(out.status, None);
        match child.poll().expect("poll after kill") {
            Poll::Done(out) => assert_eq!(out.status, Some(-1)),
            Poll::Running => panic!("killed mock child must report a status"),
        }
    }

    #[test]
    fn run_bounded_runs_the_mock_process_in_tests() {
        let host = MockHost::install().with_capabilities(&["process:git"]);
        host.on_process("git", |_args, _stdin| {
            Ok(ProcessOutput { status: Some(0), stdout: "ok\n".into(), stderr: String::new() })
        });
        let cmd = Command::new("git").arg("--version");
        let out = run_bounded(&cmd, None, 1_000).expect("ran");
        assert_eq!(out.status, Some(0));
        assert_eq!(out.stdout.trim(), "ok");
    }
}
