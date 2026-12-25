//! Remote Gerrit probing: decides whether a remote is Gerrit from what the
//! server itself answers, never from the remote name or URL shape.
//!
//! Order:
//! 1. SSH remotes: `ssh … gerrit version` — Gerrit answers
//!    `gerrit version <x.y>`, an unambiguous server-level answer.
//! 2. Fallback (HTTP remotes, or SSH that is unavailable/inconclusive):
//!    `git ls-remote` for Gerrit-only ref namespaces (`refs/changes/*`,
//!    `refs/notes/review`, `refs/meta/*`).
//!
//! Only evidence about the server itself may conclude `NotGerrit`: a built-in
//! public non-Gerrit host, or an SSH command that reached the server and
//! answered something else. `git ls-remote` can only prove Gerrit: plain refs
//! without a Gerrit-only namespace are exactly what a brand-new Gerrit project
//! (or one whose meta refs this user cannot read) answers, so they stay
//! `Unknown`. Every failure (missing permission, auth, network, empty
//! repository) also stays `Unknown`, which never blocks a push.
//!
//! Probing is a network call, so every probe runs under a time budget: one
//! remote is probed within `PROBE_BUDGET_MS` in total, and a status-bar refresh
//! may only spend `STATUS_PROBE_BUDGET_MS` across all of its probes.

use crate::precheck;
use openidea_plugin::{LogLevel, host};
use serde::{Deserialize, Serialize};

/// What a remote looks like after probing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteKind {
    Gerrit,
    NotGerrit,
    Unknown,
}

/// Probe outcome with the evidence that produced it (for logs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Detection {
    pub kind: RemoteKind,
    pub evidence: &'static str,
    /// True when the probe was cut short by its time budget rather than
    /// answered: such a result is `Unknown` but must not be cached or counted
    /// as a failed probe, so a later refresh (or the dialog) probes again.
    pub budget_exhausted: bool,
}

impl Detection {
    fn gerrit(evidence: &'static str) -> Self {
        Detection { kind: RemoteKind::Gerrit, evidence, budget_exhausted: false }
    }
    fn not_gerrit(evidence: &'static str) -> Self {
        Detection { kind: RemoteKind::NotGerrit, evidence, budget_exhausted: false }
    }
    fn unknown(evidence: &'static str) -> Self {
        Detection { kind: RemoteKind::Unknown, evidence, budget_exhausted: false }
    }
    /// `Unknown` because the budget ran out before the server answered.
    fn budget_cut(evidence: &'static str) -> Self {
        Detection { kind: RemoteKind::Unknown, evidence, budget_exhausted: true }
    }
}

/// Gerrit answers the SSH `gerrit version` command with `gerrit version <x.y.z>`.
/// Returns that version token, or `None` when the text is not that answer.
pub fn parse_gerrit_version(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let Some(idx) = lower.find("gerrit version") else { continue };
        let rest = trimmed[idx + "gerrit version".len()..].trim();
        let version = rest.split(|c: char| c.is_whitespace() || c == '(').next().unwrap_or("");
        if version.chars().next().is_some_and(|c| c.is_ascii_digit())
            && version.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
        {
            return Some(version.to_string());
        }
    }
    None
}

/// Ref namespaces only Gerrit hosts: change refs, project meta refs, and the
/// review notes branch.
pub fn is_gerrit_ref(refname: &str) -> bool {
    refname.starts_with("refs/changes/")
        || refname.starts_with("refs/meta/")
        || refname == "refs/notes/review"
}

/// Ref names of `git ls-remote` output (`<sha>\t<ref>` per line).
fn refs_of(ls_remote_stdout: &str) -> impl Iterator<Item = &str> {
    ls_remote_stdout
        .lines()
        .filter_map(|line| line.split_once('\t').map(|(_, r)| r.trim()))
        .filter(|r| !r.is_empty())
}

pub fn has_gerrit_refs(text: &str) -> bool {
    refs_of(text).any(is_gerrit_ref)
}

pub fn has_refs(text: &str) -> bool {
    refs_of(text).next().is_some()
}

/// Host part of a remote URL (ssh://, http(s):// or scp-like `user@host:path`),
/// for user-facing messages. Empty when the URL has no host.
pub fn host_of_remote(url: &str) -> String {
    let url = url.trim();
    if is_local_remote(url) {
        return String::new();
    }
    let authority = if let Some(rest) = url
        .strip_prefix("ssh://")
        .or_else(|| url.strip_prefix("https://"))
        .or_else(|| url.strip_prefix("http://"))
    {
        rest.split('/').next().unwrap_or(rest)
    } else if !url.contains("://") {
        match url.split_once(':') {
            Some((left, _)) if !left.contains('/') => left,
            _ => return String::new(),
        }
    } else {
        return String::new();
    };
    let hostport = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    match hostport.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => host.to_string(),
        _ => hostport.to_string(),
    }
}

/// Local paths and file:// remotes are never Gerrit servers.
fn is_local_remote(url: &str) -> bool {
    let u = url.trim();
    if u.starts_with('/')
        || u.starts_with("./")
        || u.starts_with("../")
        || u.starts_with("file://")
        || u.starts_with("\\\\")
    {
        return true;
    }
    let b = u.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn is_http_remote(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// Public Git hosts that never host Gerrit. Matched by the exact host name
/// (case-insensitive, optional leading `www.` ignored) so a self-hosted
/// `gitlab.company.com` style server still goes through the real probes.
pub const KNOWN_NON_GERRIT_HOSTS: &[&str] = &[
    "github.com",
    "ssh.github.com",
    "gist.github.com",
    "gitlab.com",
    "altssh.gitlab.com",
    "bitbucket.org",
    "gitee.com",
    "codeberg.org",
    "sourceforge.net",
    "git.code.sf.net",
    "gitcode.com",
    "atomgit.com",
    "coding.net",
    "dev.azure.com",
    "ssh.dev.azure.com",
];

/// True when the remote URL points at a built-in public non-Gerrit host.
pub fn is_known_non_gerrit_host(url: &str) -> bool {
    let host = host_of_remote(url);
    let host = host.to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    KNOWN_NON_GERRIT_HOSTS.contains(&host)
}

/// Reason text shown when the remote was probed as not Gerrit.
pub fn not_gerrit_reason(name: &str, url: &str) -> String {
    let host = host_of_remote(url);
    let host = if host.is_empty() { redact_url(url.trim()) } else { host };
    t!("remote_known_non_gerrit_service_such_github_gitlab", name = name, host = host)
}

/// Drops embedded credentials from every `scheme://user:secret@host` in `text`,
/// keeping the SSH username (`ssh://user@host`) while HTTP(S) URLs drop the whole userinfo (a token may sit in the username slot). Remote URLs may carry a Gerrit
/// HTTP password; logging, storing or showing one would leak it, so anything
/// derived from a remote URL goes through here first.
pub fn redact_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find("://") {
        let (before, after) = rest.split_at(idx);
        out.push_str(before);
        out.push_str("://");
        // The scheme decides whether the username can be kept: HTTP(S) remotes
        // often carry a token in the username slot (`https://<token>@host`), so
        // their whole userinfo is dropped; SSH usernames are kept.
        let scheme_start = before
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
            .map(|i| i + 1)
            .unwrap_or(0);
        let scheme = &before[scheme_start..];
        let hide_user = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
        let tail = &after[3..];
        let end = tail
            .find(|c: char| {
                matches!(c, '/' | ' ' | '"' | '\'' | '(' | ')' | '<' | '>' | ',' | ';' | '\n' | '\r' | '\t')
            })
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rsplit_once('@') {
            Some((userinfo, host)) => {
                let user = userinfo.split(':').next().unwrap_or("");
                if !hide_user && !user.is_empty() {
                    out.push_str(user);
                    out.push('@');
                }
                out.push_str(host);
            }
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// [`redact_urls`] for a single URL.
pub fn redact_url(url: &str) -> String {
    redact_urls(url)
}

/// SSH probe result for one remote.
#[derive(Debug)]
enum SshProbe {
    Gerrit(String),
    NotGerrit(String),
    Inconclusive(String),
}

/// Hard cap for one probe process (SSH handshake or `git ls-remote`): a dead
/// server must not stall a status refresh or dialog load longer than this.
const PROBE_TIMEOUT_MS: u32 = 6_000;
/// Output kept from one probe process: enough ref lines to classify the remote
/// without buffering a huge ref advertisement.
const PROBE_OUTPUT_LIMIT: usize = 64 * 1024;
/// Total budget for probing one remote (the SSH version step plus up to two
/// `ls-remote` steps). A probe never starts another step once the budget is
/// spent, so one unreachable remote costs at most this long.
pub const PROBE_BUDGET_MS: u32 = 6_000;
/// Budget a status-bar refresh may spend probing, across every remote it
/// looks at. The status bar stays a cheap local read: a probe that cannot
/// answer inside this window is reported as `Unknown` (not cached as a
/// verdict) and retried on a later refresh.
pub const STATUS_PROBE_BUDGET_MS: u32 = 2_000;
/// Budget a dialog load (open / refresh, an explicit user action) may spend
/// probing all of its candidate remotes.
pub const DIALOG_PROBE_BUDGET_MS: u32 = 8_000;
/// Smallest remaining budget worth spawning another probe process for.
pub const MIN_PROBE_STEP_MS: u32 = 300;

/// One probe step hit the hard timeout and its child was killed. Such a step
/// says nothing about the remote: it is treated like a budget cut (`Unknown`,
/// not cached, no miss counted) instead of a failed probe.
fn is_probe_timeout(err: &str) -> bool {
    // `ls_remote` wraps the runner error (`git ls-remote failed: timed out after …`),
    // so match anywhere in the message rather than only its start.
    err.contains("timed out after") || err.contains("call budget exhausted")
}

/// Runs one probe command with a hard timeout. Outside tests the host child
/// handle is used so an unreachable server can be killed once the deadline
/// passes; the mock host cannot script child output, so tests drive the
/// blocking process runner instead.
fn run_probe(cmd: &host::Command, timeout_ms: u32) -> Result<openidea_plugin::ProcessOutput, String> {
    #[cfg(test)]
    {
        let _ = timeout_ms;
        host::run_command(cmd, None, None).map_err(|e| format!("spawn failed: {e}"))
    }
    #[cfg(not(test))]
    {
        let child = host::start(cmd, None).map_err(|e| format!("spawn failed: {e}"))?;
        collect_probe_output(&child, timeout_ms)
    }
}

/// Reads a probe child until it exits or `timeout_ms` passes; kills it on
/// timeout or once enough output arrived to classify the remote.
fn collect_probe_output(
    child: &host::Child,
    timeout_ms: u32,
) -> Result<openidea_plugin::ProcessOutput, String> {
    // API 1.26 call budget: clamp the probe timeout to what this host call has
    // left, keeping a reserve to return and cache the answer. A probe that
    // cannot finish inside the call becomes a budget cut instead of a trap.
    let call_left = crate::jobs::work_budget_ms();
    let timeout_ms = timeout_ms.min(call_left);
    if timeout_ms < 50 {
        let _ = child.kill();
        return Err(format!("call budget exhausted ({} ms left)", crate::jobs::call_budget_ms()));
    }
    let started = crate::git::process_now_ms();
    let mut stdout = String::new();
    let mut stderr = String::new();
    loop {
        let elapsed = crate::git::process_now_ms().saturating_sub(started);
        if elapsed >= timeout_ms as u64 {
            let _ = child.kill();
            return Err(format!("timed out after {elapsed} ms"));
        }
        let remaining = (timeout_ms as u64 - elapsed).min(u32::MAX as u64) as u32;
        let chunk = child.wait(remaining).map_err(|e| format!("wait failed: {e}"))?;
        stdout.push_str(&chunk.stdout);
        stderr.push_str(&chunk.stderr);
        if let Some(status) = chunk.status {
            return Ok(openidea_plugin::ProcessOutput { status: Some(status), stdout, stderr });
        }
        if stdout.len() >= PROBE_OUTPUT_LIMIT || stderr.len() >= PROBE_OUTPUT_LIMIT {
            // Enough ref lines to classify: stop reading a huge advertisement.
            let _ = child.kill();
            return Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout, stderr });
        }
    }
}

/// Runs `gerrit version` over the remote's SSH channel. Gerrit always answers
/// this command for authenticated users; ssh itself exits 255 on transport or
/// auth failures, which keeps those apart from a server that did answer.
fn ssh_version_probe(target: &precheck::SshTarget, timeout_ms: u32) -> SshProbe {
    let argv = precheck::ssh_args(target, &["version".to_string()]);
    let cmd = host::Command::new("ssh").args(argv);
    let started = crate::git::process_now_ms();
    let result = run_probe(&cmd, timeout_ms);
    let ms = crate::git::process_now_ms().saturating_sub(started);
    let out = match result {
        Ok(out) => out,
        Err(e) => return SshProbe::Inconclusive(format!("ssh unavailable: {e} ({ms} ms)")),
    };
    if let Some(version) = parse_gerrit_version(&out.stdout).or_else(|| parse_gerrit_version(&out.stderr)) {
        return SshProbe::Gerrit(version);
    }
    // A wrong host may echo `user:pw@host`; nothing credential-shaped goes
    // into a log line or an error string.
    let detail = redact_urls(
        &crate::git::first_line(&out.stderr).or_else(|| crate::git::first_line(&out.stdout)).unwrap_or_default(),
    );
    match out.status {
        None | Some(255) => SshProbe::Inconclusive(format!("ssh transport failed: {detail}")),
        Some(code) if !out.stdout.trim().is_empty() || !out.stderr.trim().is_empty() => {
            SshProbe::NotGerrit(format!("ssh exit {code}: {detail}"))
        }
        Some(code) => SshProbe::Inconclusive(format!("ssh exit {code} without output")),
    }
}

/// `git ls-remote -- <url> <patterns…>` in the repository. `Ok` carries the
/// ref lines (possibly empty: no matching refs is a successful answer).
fn ls_remote(repo: &str, url: &str, patterns: &[&'static str], timeout_ms: u32) -> Result<String, String> {
    let mut args: Vec<String> = vec![
        "-C".into(),
        repo.into(),
        "ls-remote".into(),
        "--".into(),
        url.into(),
    ];
    args.extend(patterns.iter().map(|p| p.to_string()));
    let started = crate::git::process_now_ms();
    // A probe must never sit on a credential prompt.
    let cmd = host::Command::new("git").args(args.clone()).env("GIT_TERMINAL_PROMPT", "0");
    let result = match run_probe(&cmd, timeout_ms) {
        // An inherited GIT_TERMINAL_PROMPT makes the env override fail; run
        // without the override instead of losing the probe.
        Err(e) if e.contains("GIT_TERMINAL_PROMPT") => run_probe(&host::Command::new("git").args(args), timeout_ms),
        ok => ok,
    };
    let ms = crate::git::process_now_ms().saturating_sub(started);
    if ms >= 1_000 {
        host::log(LogLevel::Warn, &format!("slow remote probe: git ls-remote ms={ms} patterns={patterns:?}"));
    }
    match result {
        Ok(out) if out.status == Some(0) => Ok(out.stdout),
        Ok(out) => Err(format!(
            "git ls-remote exit {:?}: {}",
            out.status,
            crate::git::first_line(&out.stderr).unwrap_or_default()
        )),
        Err(e) => Err(format!("git ls-remote failed: {e}")),
    }
}

/// Cheap refs first: Gerrit meta/notes refs and HEAD (to tell a plain GitHub or
/// GitLab repository from a Gerrit one). `refs/changes/*` is queried only when
/// nothing cheaper matched, because a busy Gerrit project can carry hundreds of
/// thousands of change refs.
const CHEAP_PATTERNS: &[&'static str] = &[
    "HEAD",
    "refs/notes/review",
    "refs/meta/config",
    "refs/meta/version",
    "refs/meta/dashboards/*",
];

fn ls_remote_probe(repo: &str, url: &str, budget_ms: u32) -> Detection {
    let started = crate::git::process_now_ms();
    let remaining = || -> u32 {
        let used = crate::git::process_now_ms().saturating_sub(started).min(u64::from(u32::MAX)) as u32;
        budget_ms.saturating_sub(used)
    };
    let safe_url = redact_url(url);
    let step = remaining();
    if step < MIN_PROBE_STEP_MS {
        return Detection::budget_cut("ls-remote-budget-exhausted");
    }
    let first = match ls_remote(repo, url, CHEAP_PATTERNS, step.min(PROBE_TIMEOUT_MS)) {
        Ok(out) => out,
        Err(e) => {
            host::log(LogLevel::Warn, &format!("remote probe {safe_url}: {}", redact_urls(&e)));
            return if is_probe_timeout(&e) {
                Detection::budget_cut("ls-remote-timeout")
            } else {
                Detection::unknown("ls-remote-failed")
            };
        }
    };
    if has_gerrit_refs(&first) {
        return Detection::gerrit("ls-remote-refs");
    }
    let step = remaining();
    if step < MIN_PROBE_STEP_MS {
        return Detection::budget_cut("ls-remote-budget-exhausted");
    }
    let changes = match ls_remote(repo, url, &["refs/changes/*"], step.min(PROBE_TIMEOUT_MS)) {
        Ok(out) => out,
        Err(e) => {
            host::log(LogLevel::Warn, &format!("remote probe {safe_url}: {}", redact_urls(&e)));
            return if is_probe_timeout(&e) {
                Detection::budget_cut("ls-remote-changes-timeout")
            } else {
                Detection::unknown("ls-remote-changes-failed")
            };
        }
    };
    if has_gerrit_refs(&changes) {
        return Detection::gerrit("ls-remote-changes");
    }
    if has_refs(&first) {
        // Plain refs and no Gerrit-only namespace: a brand-new Gerrit project
        // (or one whose meta refs are not readable by this user) answers
        // exactly like this, so this is not evidence of a non-Gerrit server.
        return Detection::unknown("ls-remote-plain-refs");
    }
    Detection::unknown("ls-remote-empty")
}

/// Probes one remote URL under an explicit total budget in milliseconds
/// (`PROBE_BUDGET_MS` for a full probe). Never panics, and never blocks the
/// caller on a failed probe: every inconclusive answer is `RemoteKind::Unknown`.
/// A budget below `MIN_PROBE_STEP_MS` skips every probe process and answers
/// `Unknown`.
pub fn detect_with_budget(repo: &str, url: &str, budget_ms: u32) -> Detection {
    let budget_ms = budget_ms.min(PROBE_BUDGET_MS).min(crate::jobs::work_budget_ms());
    let url = url.trim();
    let safe_url = redact_url(url);
    if url.is_empty() || is_local_remote(url) {
        return Detection::unknown("local-or-empty-url");
    }
    if is_known_non_gerrit_host(url) {
        host::log(LogLevel::Info, &format!("remote probe {safe_url}: built-in non-Gerrit host"));
        return Detection::not_gerrit("builtin-host");
    }
    if budget_ms < MIN_PROBE_STEP_MS {
        return Detection::budget_cut("probe-budget-exhausted");
    }
    let started = crate::git::process_now_ms();
    if let Some(target) = precheck::parse_ssh_target(url) {
        match ssh_version_probe(&target, budget_ms.min(PROBE_TIMEOUT_MS)) {
            SshProbe::Gerrit(version) => {
                host::log(LogLevel::Info, &format!("remote probe {safe_url}: ssh gerrit version {version}"));
                return Detection::gerrit("ssh-version");
            }
            SshProbe::NotGerrit(detail) => {
                host::log(
                    LogLevel::Info,
                    &format!("remote probe {safe_url}: ssh answered but not Gerrit ({detail})"),
                );
                return Detection::not_gerrit("ssh-command");
            }
            SshProbe::Inconclusive(detail) => {
                host::log(
                    LogLevel::Info,
                    &format!("remote probe {safe_url}: ssh inconclusive ({detail}); trying git ls-remote"),
                );
            }
        }
    } else if !is_http_remote(url) {
        return Detection::unknown("unsupported-url");
    }
    let used = crate::git::process_now_ms().saturating_sub(started).min(u64::from(u32::MAX)) as u32;
    ls_remote_probe(repo, url, budget_ms.saturating_sub(used))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_gerrit_version_answer() {
        assert_eq!(parse_gerrit_version("gerrit version 3.9.7\n").as_deref(), Some("3.9.7"));
        assert_eq!(
            parse_gerrit_version("Warning: Permanently added host\nGerrit version 3.11.0-rc1 (cluster)\n").as_deref(),
            Some("3.11.0-rc1")
        );
        assert_eq!(parse_gerrit_version("  gerrit version 3.10.2 ").as_deref(), Some("3.10.2"));
        // A plain sshd answer, a welcome banner or an unknown-command error is not Gerrit.
        assert_eq!(parse_gerrit_version("Hi u! You've successfully authenticated, but GitHub does not provide shell access.\n"), None);
        assert_eq!(parse_gerrit_version("fatal: \"gerrit\" is not a Gerrit command\n"), None);
        assert_eq!(parse_gerrit_version("bash: gerrit: command not found\n"), None);
        assert_eq!(parse_gerrit_version("gerrit version unknown"), None);
        assert_eq!(parse_gerrit_version(""), None);
    }

    #[test]
    fn recognizes_gerrit_only_ref_namespaces() {
        let refs = "aaaa\tHEAD\nbbbb\trefs/heads/master\ncccc\trefs/changes/01/123/1\n";
        assert!(is_gerrit_ref("refs/changes/01/123/1"));
        assert!(is_gerrit_ref("refs/meta/config"));
        assert!(is_gerrit_ref("refs/notes/review"));
        assert!(!is_gerrit_ref("refs/heads/master"));
        assert!(!is_gerrit_ref("refs/notes/commits"));
        assert!(!is_gerrit_ref("HEAD"));
        assert!(has_gerrit_refs(refs));
        assert!(!has_gerrit_refs("aaaa\tHEAD\nbbbb\trefs/heads/master\n"));
        // An env line without a tab (as the mock host prepends) is ignored.
        assert!(has_refs("GIT_TERMINAL_PROMPT=0\naaaa\tHEAD\n"));
        assert!(!has_refs("GIT_TERMINAL_PROMPT=0\n"));
        assert!(!has_refs(""));
    }

    #[test]
    fn extracts_host_from_remote_urls() {
        assert_eq!(host_of_remote("ssh://u@gerrit.example.com:29418/team/proj.git"), "gerrit.example.com");
        assert_eq!(host_of_remote("git@github.com:a/b.git"), "github.com");
        assert_eq!(host_of_remote("https://github.com/u/proj"), "github.com");
        assert_eq!(host_of_remote("https://gitlab.example.com:8443/a/b.git"), "gitlab.example.com");
        assert_eq!(host_of_remote("/local/path/repo.git"), "");
        assert_eq!(host_of_remote("C:\\work\\repo"), "");
    }

    #[test]
    fn local_and_file_remotes_are_not_gerrit_candidates() {
        assert!(is_local_remote("/srv/git/repo.git"));
        assert!(is_local_remote("./repo"));
        assert!(is_local_remote("../repo"));
        assert!(is_local_remote("file:///srv/git/repo.git"));
        assert!(is_local_remote("C:\\repos\\proj"));
        assert!(is_local_remote("D:/repos/proj"));
        assert!(is_local_remote("\\\\server\\share\\repo"));
        assert!(!is_local_remote("ssh://u@host:29418/p"));
        assert!(!is_local_remote("git@host:p.git"));
        assert!(!is_local_remote("https://github.com/a/b.git"));
    }

    #[test]
    fn collect_probe_output_reads_a_finished_child() {
        use openidea_plugin::mock::MockHost;

        let _host = MockHost::install().with_capabilities(&["process:git"]);
        let child = host::start(&host::Command::new("git").arg("--version"), None).expect("mock child");
        let out = collect_probe_output(&child, 1_000).expect("probe output");
        assert_eq!(out.status, Some(0));
        assert!(out.stdout.contains("started: git"), "{}", out.stdout);
    }

    #[test]
    fn redacts_embedded_credentials_from_urls_and_messages() {
        // Built at run time so no credential-shaped literal sits in the source.
        let secret = format!("{}{}", "dummy", "pw");
        let url = format!("https://alice:{secret}@gerrit.example.com:8443/team/proj.git");
        assert_eq!(redact_url(&url), "https://gerrit.example.com:8443/team/proj.git");
        let url = format!("https://alice:{secret}@gerrit.example.com/p");
        assert_eq!(redact_url(&url), "https://gerrit.example.com/p");
        // A token in the username slot (no colon) must not survive either.
        let token = format!("{}{}", "ghp_", "dummyToken");
        let url = format!("https://{token}@gerrit.example.com/p");
        assert_eq!(redact_url(&url), "https://gerrit.example.com/p");
        assert_eq!(redact_url("https://host/p"), "https://host/p");
        assert_eq!(redact_url("ssh://u@host:29418/p"), "ssh://u@host:29418/p");
        assert_eq!(redact_url("git@github.com:u/p.git"), "git@github.com:u/p.git");
        let msg = format!("fatal: unable to access 'https://bob:{secret}@git.example.com/u/p.git/': 403");
        assert_eq!(
            redact_urls(&msg),
            "fatal: unable to access 'https://git.example.com/u/p.git/': 403"
        );
    }

    #[test]
    fn a_timed_out_step_is_a_budget_cut_not_a_failed_probe() {
        assert!(is_probe_timeout("timed out after 6000 ms"));
        // This is the shape `ls_remote_probe` actually sees once `ls_remote` wraps it.
        assert!(is_probe_timeout("git ls-remote failed: timed out after 2000 ms"));
        // A probe cut short by the API 1.26 call budget is a budget cut too,
        // so its Unknown answer is not cached as a failed probe.
        assert!(is_probe_timeout("git ls-remote failed: call budget exhausted (40 ms left)"));
        assert!(!is_probe_timeout("spawn failed: permission denied"));
        assert!(!is_probe_timeout("git ls-remote exit Some(128): fatal: Authentication failed"));
        assert!(!is_probe_timeout(""));
    }

    #[test]
    fn zero_budget_skips_every_probe_process() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["process:git", "process:ssh"]);
        let d = detect_with_budget("/work/proj", "https://git.example.com/u/p.git", 0);
        assert_eq!(d.kind, RemoteKind::Unknown);
        assert_eq!(d.evidence, "probe-budget-exhausted");
        assert!(d.budget_exhausted, "a cut-short probe must be flagged so it is not cached");
        assert!(host.process_runs().is_empty(), "{:?}", host.process_runs());
        // A built-in host is decided without probing, so no budget applies.
        let builtin = detect_with_budget("/work/proj", "https://github.com/u/p.git", 0);
        assert_eq!(builtin.kind, RemoteKind::NotGerrit);
        assert!(!builtin.budget_exhausted);
    }

    #[test]
    fn a_nearly_spent_call_budget_skips_probing() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["process:git", "process:ssh"]);
        host.set_call_budget(Some(50), 60);
        let d = detect_with_budget("/work/proj", "https://git.example.com/u/p.git", 6_000);
        assert_eq!(d.kind, RemoteKind::Unknown);
        assert_eq!(d.evidence, "probe-budget-exhausted");
        assert!(d.budget_exhausted);
        assert!(host.process_runs().is_empty(), "{:?}", host.process_runs());
    }

    #[test]
    fn builtin_non_gerrit_hosts_match_only_the_exact_public_host() {
        assert!(is_known_non_gerrit_host("https://github.com/u/proj.git"));
        assert!(is_known_non_gerrit_host("git@github.com:u/proj.git"));
        assert!(is_known_non_gerrit_host("ssh://git@github.com:22/u/proj.git"));
        assert!(is_known_non_gerrit_host("https://www.github.com/u/proj.git"));
        assert!(is_known_non_gerrit_host("git@ssh.github.com:u/proj.git"));
        assert!(is_known_non_gerrit_host("https://gitlab.com/team/proj.git"));
        assert!(is_known_non_gerrit_host("https://GITEE.COM/u/proj.git"));
        assert!(is_known_non_gerrit_host("https://github.com./u/proj.git"));
        // Self-hosted or look-alike hosts are not built-in: they still probe.
        assert!(!is_known_non_gerrit_host("https://gitlab.company.com/team/proj.git"));
        assert!(!is_known_non_gerrit_host("git@github.company.com:u/proj.git"));
        assert!(!is_known_non_gerrit_host("https://notgithub.com/u/proj.git"));
        assert!(!is_known_non_gerrit_host("https://github.com.evil.example/u/proj.git"));
        assert!(!is_known_non_gerrit_host("https://mygithub.com/u/proj.git"));
        assert!(!is_known_non_gerrit_host("https://gerrit.example.com/u/proj.git"));
        assert!(!is_known_non_gerrit_host("/local/path/repo.git"));
    }
}
