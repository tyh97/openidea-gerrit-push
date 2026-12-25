//! Gerrit Push — an OpenIDEA plugin that pushes commits to Gerrit review
//! (`refs/for/<branch>%r=…,cc=…,topic=…`) from a dialog similar to IntelliJ's
//! Gerrit push window.

#[macro_use]
mod i18n;
mod gerrit;
mod git;
mod jobs;
mod precheck;
mod probe;

use gerrit::PushForm;
use git::{CommitInfo, RemoteInfo};
use probe::RemoteKind;
use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    CommitDraft, Context, Error, Event, EventKind, Invocation, LogLevel, NotificationAction, NotificationLevel, Plugin,
    ProgramState, StatusItem, Task, host, register_plugin,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

const VIEW: &str = "push";
const PREFS_KEY: &str = "prefs";
/// Cached remote probe results, keyed by remote push URL.
const REMOTE_KINDS_KEY: &str = "remoteKinds";
/// Version of the persisted probe cache. Entries written by an older build may
/// hold a `NotGerrit` decided from plain `ls-remote` refs, which the current
/// rules no longer accept, so a cache with another version is dropped and the
/// next refresh probes again.
const REMOTE_KINDS_VERSION: u32 = 2;
/// How long a decisive probe answer (Gerrit / NotGerrit) is trusted.
const REMOTE_KIND_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// How long an inconclusive probe (Unknown) suppresses re-probing.
const REMOTE_UNKNOWN_TTL_MS: u64 = 5 * 60 * 1000;
/// Upper bound for the inconclusive-probe backoff (`unknown_ttl_ms`).
const REMOTE_UNKNOWN_MAX_TTL_MS: u64 = 2 * 60 * 60 * 1000;
/// At most this many remotes are probed when picking a pushable default:
/// probing is a network call, so a repository with many remotes must not
/// chain them one after another.
const MAX_CANDIDATE_REMOTES: usize = 4;
/// Cap on remembered remote probe entries.
const REMOTE_KINDS_LIMIT: usize = 32;
const STATUS_ITEM: &str = "gerrit-push";
const STATUS_TIMER: &str = "gerrit-status";
/// vcs-changed bursts (rebase, fetch) coalesce into one status refresh.
const STATUS_DEBOUNCE_MS: u32 = 600;
/// One-shot retry when activation happened before any project was open.
/// Per-window safety net: keeps the count fresh even if no event arrives.
const STATUS_POLL_TIMER: &str = "gerrit-status-poll";
const STATUS_POLL_MS: u32 = 120_000;
/// Notification buttons open at most this many Change tabs at once.
const OPEN_LINKS_LIMIT: usize = 10;
/// Same-target auto-fetch is skipped within this window so the automatic
/// precheck right after a state load does not fetch the remote twice.
const FETCH_DEDUPE_MS: u64 = 5_000;
/// After a failed auto-fetch, the same target is not fetched again for this
/// long: an unreachable remote must not turn every precheck/refresh into
/// another full connect timeout.
const FETCH_FAILURE_COOLDOWN_MS: u64 = 60_000;
/// Timer id prefix for detached long jobs (push child polling).
const JOB_TIMER_PREFIX: &str = "gerrit-job-";
/// Smallest call budget left before a blocking local step is refused instead
/// of letting the host interrupt the call mid-way.
const CALL_BUDGET_MIN_STEP_MS: u32 = jobs::MIN_STEP_BUDGET_MS;

/// One project's computed status bar item plus the facts behind it.
struct ComputedStatus {
    item: StatusItem,
    ahead: Option<u32>,
    blocked: bool,
}

/// Plain fallback item without a count.
fn plain_item(tooltip: &str) -> StatusItem {
    StatusItem { text: "Gerrit".into(), tooltip: Some(tooltip.into()), command: Some("open-push".into()) }
}

/// The selected remote is a known non-Gerrit host: no count, a warning instead.
fn blocked_item(reason: &str) -> StatusItem {
    StatusItem {
        text: "Gerrit ⚠".into(),
        tooltip: Some(t!("click_open_gerrit_push_window_3", reason = reason)),
        command: Some("open-push".into()),
    }
}

/// The remote kind could not be established (probe failed or timed out):
/// pushing stays allowed, but the status bar stops claiming a confirmed Gerrit.
fn unknown_item(tooltip: &str) -> StatusItem {
    StatusItem { text: "Gerrit ?".into(), tooltip: Some(tooltip.into()), command: Some("open-push".into()) }
}

/// Item for a known ahead count. `None`: the remote branch is not present
/// locally (new branch or not fetched), count unknown.
fn status_item_for(repo: &str, multi_repo: bool, branch: &str, remote: &str, target: &str, ahead: Option<u32>) -> StatusItem {
    let (text, detail) = match ahead {
        Some(0) => (
            "Gerrit ✓".to_string(),
            t!("branch_has_no_commits_ahead", branch = branch, remote = remote, target = target),
        ),
        Some(n) => {
            let detail = if n == 1 {
                t!("status_branch_ahead_one", branch = branch, remote = remote, target = target, p0 = n)
            } else {
                t!("status_branch_ahead_many", branch = branch, remote = remote, target = target, p0 = n)
            };
            (format!("Gerrit ⇡ {n}"), detail)
        }
        None => (
            "Gerrit ⇡ ?".to_string(),
            t!("remote_branch_does_not_exist_locally_new_branch", remote = remote, target = target),
        ),
    };
    let mut tooltip = detail;
    if multi_repo {
        tooltip.push_str(&t!("repository_only_default_repository_counted_switch_it_push", repo = repo));
    }
    tooltip.push_str(&t!("click_open_gerrit_push_window_2"));
    StatusItem { text, tooltip: Some(tooltip), command: Some("open-push".into()) }
}

/// What the plugin remembers between sessions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Prefs {
    last_repo: String,
    last_remote: String,
    reviewers: String,
    cc: String,
    topic: String,
    hashtags: String,
    wip: String,
}

/// One cached remote probe result.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteKindEntry {
    url: String,
    kind: RemoteKind,
    at: u64,
    /// Consecutive inconclusive (`Unknown`) probes of this URL, driving the
    /// retry backoff.
    #[serde(default)]
    misses: u32,
}

/// Persisted shape of the probe cache (versioned so a rule change can drop
/// answers that were decided under the old rules).
#[derive(Debug, Default, Serialize, Deserialize)]
struct RemoteKindCache {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: Vec<RemoteKindEntry>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct FormDefaults {
    reviewers: String,
    cc: String,
    topic: String,
    hashtags: String,
    wip: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct State {
    /// UI language of the dialog page (`zh` or `en`).
    lang: String,
    fatal: Option<String>,
    project_root: String,
    repos: Vec<String>,
    repo: String,
    remotes: Vec<RemoteInfo>,
    remote: String,
    branch: String,
    head: String,
    target: String,
    branches: Vec<String>,
    base_found: bool,
    commits: Vec<CommitInfo>,
    /// Commits ahead of `<remote>/<target>`; `commits` may hold only the newest ones.
    ahead_count: u32,
    commits_truncated: bool,
    dirty_files: usize,
    /// Tracked worktree changes the amend-and-push flow can fold into HEAD
    /// (push mode only; `None` when the tree is clean or in commit mode).
    worktree: Option<WorktreeView>,
    /// Executable approval state of git / ssh for this project (API 1.26).
    programs: ProgramStates,
    missing_change_ids: Vec<String>,
    hook_hint: String,
    /// Known non-Gerrit remote (GitHub/GitLab…): push is refused with this reason.
    push_blocked: Option<String>,
    /// Remote-kind probe failed or timed out: pushing is allowed, but the
    /// status bar shows an unconfirmed state instead of a Gerrit count.
    remote_unknown: bool,
    /// Result of the automatic `git fetch <remote>/<target>` before the commit
    /// list was read (None when disabled, skipped, or the branch is new).
    fetch_note: Option<FetchNote>,
    /// Settings › Plugins › Gerrit Push 「推送前预检」 switch (default on).
    precheck_enabled: bool,
    /// Settings › Plugins › Gerrit Push required review fields (default off).
    required: gerrit::RequiredFields,
    form: FormDefaults,
    pending: Option<PendingView>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct WorktreeView {
    /// At most the first 1000 changes; `total` carries the real count. The
    /// confirmation panel checks files individually, so changes beyond the
    /// cap are unlisted and never folded in.
    files: Vec<git::TrackedChange>,
    total: usize,
    truncated: bool,
    /// Untracked new files, which the amend flow never folds in.
    untracked: usize,
}

/// Auto-fetch result shown as a notice in the push window; the text is
/// localized by the backend when the state or precheck result is built.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct FetchNote {
    ok: bool,
    text: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingChangeView {
    path: String,
    old_path: Option<String>,
    status: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingView {
    message: String,
    subject: String,
    amend: bool,
    repo: String,
    file_count: usize,
    changes: Vec<PendingChangeView>,
    warning: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RefreshReq {
    id: u64,
    repo: String,
    remote: String,
    target: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PreviewReq {
    id: u64,
    form: PushForm,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PushReq {
    id: u64,
    form: PushForm,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviewResponse {
    op: &'static str,
    id: u64,
    destination: Option<String>,
    command: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PushResult {
    op: &'static str,
    id: u64,
    ok: bool,
    error: Option<String>,
    summary: String,
    output: String,
    links: Vec<String>,
    command: String,
    exit_code: Option<i32>,
    duration_ms: u64,
    destination: Option<String>,
    refspec: Option<String>,
    committed: bool,
    commit_hash: Option<String>,
    /// True for results of the amend-and-push flow, successful or not.
    amended: bool,
}

/// Executable approval state of the programs the plugin invokes (API 1.26
/// `process.program-state`): `ready`, `not-granted`, `not-approved` or `changed`.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProgramStates {
    git: String,
    ssh: String,
}

/// Flow-specific data kept until a detached push job finishes.
enum PushFlowKind {
    Push {
        new_id: bool,
        new_id_hash: Option<String>,
    },
    CommitPush {
        short: String,
        commit_output: String,
        warning: Option<String>,
        hash: String,
    },
    AmendPush {
        new_id_flow: bool,
        short: String,
        amend_output: String,
        warning: Option<String>,
        file_count: usize,
        hash: String,
    },
}

/// Everything needed to build the final PushResult after the async push ends.
struct PushFlowMeta {
    req_id: u64,
    form: PushForm,
    repo: String,
    remote: String,
    branch: String,
    /// Commit-ish pushed as the source side of the refspec (`HEAD` or a tip).
    source: String,
    destination: String,
    spec: String,
    command: String,
    started: u64,
    flow: PushFlowKind,
}

/// One push whose `git push` child runs behind a detached task (API 1.26) and
/// is polled by timer events, so a slow network push can exceed the host's
/// 60 s single-call budget.
struct PushJob {
    job_id: String,
    timer_id: String,
    task: Task,
    process: jobs::ChildProc,
    meta: PushFlowMeta,
    window_key: Option<String>,
    cancel_requested: bool,
}

#[derive(Default)]
struct GerritPush {
    prefs: Option<Prefs>,
    /// Probe results per remote URL (Gerrit / NotGerrit / Unknown) with the
    /// time they were learned: probing is a network call, so the status bar and
    /// dialog read this cache instead of re-probing on every refresh.
    remote_kinds: Option<Vec<RemoteKindEntry>>,
    /// The Commit window draft captured when `commit-and-push` was invoked.
    pending: Option<CommitDraft>,
    /// HEAD of the draft's repository when that draft was captured: the host only
    /// exposes the draft inside the commit window, so this is what the later
    /// `commit-push` message from the dialog can still compare against.
    pending_head: Option<String>,
    /// Whether the current status refresh runs in a window command/event. A
    /// windowless refresh (activation) must not paint project-specific values
    /// into the global item shared by every window.
    status_window_context: bool,
    /// Project roots whose window status item has been painted once. The
    /// caret is only an initialization signal: after a window has its count,
    /// ordinary cursor movement must not keep re-running git reads. Keyed by
    /// project root because the invocation carries no window id; two windows
    /// of one project share the same count anyway.
    initialized_roots: HashSet<String>,
    /// Target key (`repo|remote|branch`), finish time and note of the last
    /// auto-fetch attempt. A duplicate fetch within the cooldown is skipped and
    /// its note replayed: opening the dialog runs ready, then open-push posts a
    /// reload that runs ready again, and both states must show the same fetch
    /// result. The cooldown runs from the finish time so a slow or failed fetch
    /// is not immediately retried by the next precheck; a failed fetch backs off
    /// much longer than a successful one.
    last_fetch: Option<(String, u64, Option<FetchNote>)>,
    /// Detached push jobs currently running behind poll timers.
    push_jobs: Vec<PushJob>,
    /// Monotonic id source for detached job ids and their poll timers.
    next_job_seq: u64,
    /// Set by the push flow when the git push now runs as a detached job, so
    /// the message handler skips posting and notifying a placeholder result.
    launch_deferred: bool,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn normalize_root(path: &str) -> String {
    path.trim().trim_end_matches(['/', '\\']).replace('\\', "/")
}

fn root_key(path: &str) -> String {
    let key = normalize_root(path);
    // Case-insensitive only for Windows-shaped paths. Decided from the path, not
    // the compile target: the plugin runs as WASM on every host OS.
    if git::windows_style_path(path) {
        key.to_lowercase()
    } else {
        key
    }
}

fn same_root(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && !b.trim().is_empty() && root_key(a) == root_key(b)
}

/// True when a draft the host reported belongs to `repo` (`true` for an
/// amend-only draft, whose `changes` are empty and so name no repository).
fn draft_in_repo(draft: &CommitDraft, repo: &str) -> bool {
    draft.changes.is_empty()
        || draft.changes.iter().any(|change| {
            let root = normalize_root(&change.repository);
            !root.is_empty() && same_root(&root, repo)
        })
}

fn post(payload: serde_json::Value) {
    if let Ok(text) = serde_json::to_string(&payload) {
        let _ = host::post_view_message(VIEW, &text);
    }
}

/// Visible title of the detached task for one push flow; the same titles the
/// blocking implementation used before the push became a detached job.
fn push_job_title(flow: &PushFlowKind) -> &'static str {
    match flow {
        PushFlowKind::Push { .. } => "Gerrit Push",
        PushFlowKind::CommitPush { .. } => "Commit & Push to Gerrit",
        PushFlowKind::AmendPush { .. } => "Amend & Push to Gerrit",
    }
}

/// Starts the `git push` child. Test builds drive the mock host's blocking
/// runner (its kept-running child cannot carry scripted output); production
/// starts a real child that the poll timer watches across calls.
#[cfg(test)]
fn start_push_process(meta: &PushFlowMeta) -> Result<jobs::Started, String> {
    let out = git::push(&meta.repo, &meta.remote, &meta.spec).map_err(|e| e.to_string());
    Ok(jobs::Started::Done(out))
}

#[cfg(not(test))]
fn start_push_process(meta: &PushFlowMeta) -> Result<jobs::Started, String> {
    let cmd = git::push_command(&meta.repo, &meta.remote, &meta.spec);
    Ok(jobs::Started::Running(jobs::ChildProc::spawn(&cmd, None)?))
}

/// Posts one final push result to the dialog and raises its notification.
fn deliver_push_result(result: &PushResult) {
    if let Ok(v) = serde_json::to_value(result) {
        post(v);
    }
    notify_push_result(result);
}

/// Joins a command's trimmed output with an optional warning note.
fn join_output_warning(output: &str, warning: &Option<String>) -> String {
    let mut combined = output.trim().to_string();
    if let Some(warning) = warning {
        if !combined.is_empty() {
            combined.push_str("\n\n");
        }
        combined.push_str(warning);
    }
    combined
}

/// The calling window's project root key (`None` for windowless calls).
fn invocation_window_key(ctx: &Invocation) -> Option<String> {
    project_window_key(ctx.project().as_ref())
}

/// A project's root key, empty roots filtered out.
fn project_window_key(project: Option<&openidea_plugin::Project>) -> Option<String> {
    let root = project?.root().ok()?;
    let key = root_key(&root);
    (!key.is_empty()).then_some(key)
}

/// Stable JSON value of one executable approval state.
fn program_state_name(state: ProgramState) -> &'static str {
    match state {
        ProgramState::Ready => "ready",
        ProgramState::NotGranted => "not-granted",
        ProgramState::NotApproved => "not-approved",
        ProgramState::Changed => "changed",
    }
}

/// User-facing explanation when git cannot be run in its current grant state.
fn git_blocked_message(state: ProgramState) -> String {
    match state {
        ProgramState::Ready => String::new(),
        ProgramState::NotGranted => t!("program_git_not_granted"),
        ProgramState::NotApproved => t!("program_git_not_approved"),
        ProgramState::Changed => t!("program_git_changed"),
    }
}

/// User-facing explanation when the SSH channel cannot be used in its current
/// grant state.
fn ssh_blocked_message(state: ProgramState) -> String {
    match state {
        ProgramState::Ready => String::new(),
        ProgramState::NotGranted => t!("program_ssh_not_granted"),
        ProgramState::NotApproved => t!("program_ssh_not_approved"),
        ProgramState::Changed => t!("program_ssh_changed"),
    }
}

impl GerritPush {
    /// Approval state of the git and ssh executables for the calling project.
    fn programs(&self, ctx: &Invocation) -> ProgramStates {
        let project = ctx.project();
        let git = host::program_state("git", project.as_ref()).unwrap_or(ProgramState::NotGranted);
        let ssh = host::program_state("ssh", project.as_ref()).unwrap_or(ProgramState::NotGranted);
        ProgramStates { git: program_state_name(git).into(), ssh: program_state_name(ssh).into() }
    }

    fn git_program_state(&self, ctx: &Invocation) -> ProgramState {
        host::program_state("git", ctx.project().as_ref()).unwrap_or(ProgramState::NotGranted)
    }

    fn ssh_program_state(&self, ctx: &Invocation) -> ProgramState {
        host::program_state("ssh", ctx.project().as_ref()).unwrap_or(ProgramState::NotGranted)
    }

    /// Refuses a git operation before spawning anything when the git grant is
    /// missing, unapproved or stale after an executable change (API 1.26).
    fn ensure_git_ready(&self, ctx: &Invocation) -> Result<(), String> {
        let state = self.git_program_state(ctx);
        if state == ProgramState::Ready { Ok(()) } else { Err(git_blocked_message(state)) }
    }

    /// Localized reason why the SSH channel cannot be used, when its program
    /// grant is not ready (None when ssh is ready).
    fn ssh_blocked_reason(&self, ctx: &Invocation) -> Option<String> {
        let state = self.ssh_program_state(ctx);
        if state == ProgramState::Ready { None } else { Some(ssh_blocked_message(state)) }
    }

    /// Refuses a blocking operation when the current host call has too little
    /// budget left, instead of letting the host interrupt the instance.
    fn ensure_call_budget(&self) -> Result<(), String> {
        let left = jobs::call_budget_ms();
        if left < CALL_BUDGET_MIN_STEP_MS {
            Err(t!("call_budget_too_low", ms = left))
        } else {
            Ok(())
        }
    }

    /// Borrows the host's 60 s background budget for this call by starting a
    /// task and dropping it at once, so no progress bar stays behind.
    fn borrow_background_budget(title: &str) {
        let task = host::begin_task(title, false);
        drop(task);
    }

    fn prefs(&mut self) -> Prefs {
        if self.prefs.is_none() {
            let loaded = host::storage::get(PREFS_KEY)
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str::<Prefs>(&s).ok())
                .unwrap_or_default();
            self.prefs = Some(loaded);
        }
        self.prefs.clone().unwrap_or_default()
    }

    fn save_prefs(&mut self, prefs: Prefs) {
        if let Ok(json) = serde_json::to_string(&prefs) {
            let _ = host::storage::set(PREFS_KEY, &json);
        }
        self.prefs = Some(prefs);
    }

    /// Freshness of one cached probe result: a definitive answer is kept for a
    /// day, an inconclusive one only briefly so a network blip is retried soon.
    fn remote_kind_fresh(entry: &RemoteKindEntry, now: u64) -> bool {
        let ttl = if entry.kind == RemoteKind::Unknown { Self::unknown_ttl_ms(entry.misses) } else { REMOTE_KIND_TTL_MS };
        now.saturating_sub(entry.at) < ttl
    }

    /// Backoff for inconclusive probes: the first retry waits
    /// `REMOTE_UNKNOWN_TTL_MS`, every further failure doubles it up to
    /// `REMOTE_UNKNOWN_MAX_TTL_MS`, so a remote that keeps failing is not
    /// probed again on every status refresh.
    fn unknown_ttl_ms(misses: u32) -> u64 {
        let steps = misses.saturating_sub(1).min(8);
        (REMOTE_UNKNOWN_TTL_MS << steps).min(REMOTE_UNKNOWN_MAX_TTL_MS)
    }

    fn remote_kind_cache(&mut self) -> Vec<RemoteKindEntry> {
        if self.remote_kinds.is_none() {
            let loaded = host::storage::get(REMOTE_KINDS_KEY)
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str::<RemoteKindCache>(&s).ok())
                .filter(|cache| cache.version == REMOTE_KINDS_VERSION)
                .map(|cache| cache.entries)
                .unwrap_or_default()
                // The cache is keyed by the redacted URL: an entry that still
                // carries credentials is never reused.
                .into_iter()
                .filter(|e| probe::redact_url(&e.url) == e.url)
                .collect();
            self.remote_kinds = Some(loaded);
        }
        self.remote_kinds.clone().unwrap_or_default()
    }

    /// Cached probe result for a remote URL, when still fresh.
    fn cached_remote_kind(&mut self, url: &str) -> Option<RemoteKind> {
        let url = probe::redact_url(url.trim());
        if url.is_empty() {
            return None;
        }
        let now = now_ms();
        self.remote_kind_cache()
            .into_iter()
            .find(|e| e.url == url && Self::remote_kind_fresh(e, now))
            .map(|e| e.kind)
    }

    fn remember_remote_kind(&mut self, url: &str, kind: RemoteKind) {
        // Keyed by the redacted URL: credentials never reach plugin storage.
        let url = probe::redact_url(url.trim());
        if url.is_empty() {
            return;
        }
        let mut entries = self.remote_kind_cache();
        let previous = entries.iter().find(|e| e.url == url).cloned();
        let misses = match (&previous, kind) {
            (Some(p), RemoteKind::Unknown) if p.kind == RemoteKind::Unknown => p.misses.saturating_add(1),
            (_, RemoteKind::Unknown) => 1,
            _ => 0,
        };
        entries.retain(|e| e.url != url);
        entries.push(RemoteKindEntry { url: url.to_string(), kind, at: now_ms(), misses });
        if entries.len() > REMOTE_KINDS_LIMIT {
            let drop_count = entries.len() - REMOTE_KINDS_LIMIT;
            entries.drain(0..drop_count);
        }
        let cache = RemoteKindCache { version: REMOTE_KINDS_VERSION, entries: entries.clone() };
        if let Ok(json) = serde_json::to_string(&cache) {
            let _ = host::storage::set(REMOTE_KINDS_KEY, &json);
        }
        self.remote_kinds = Some(entries);
    }

    /// What the remote at `url` is: a fresh cached probe answer, otherwise a
    /// live probe when `allow_probe`, otherwise `Unknown`. A failed or
    /// inconclusive probe is cached as `Unknown` with exponential backoff and
    /// never blocks.
    fn remote_kind(&mut self, repo: &str, url: &str, allow_probe: bool) -> RemoteKind {
        self.remote_kind_with_budget(repo, url, allow_probe, probe::PROBE_BUDGET_MS)
    }

    /// [`Self::remote_kind`] under an explicit probe budget in milliseconds.
    /// A budget too small for any probe process answers `Unknown` without
    /// caching it, so the next refresh can probe properly.
    fn remote_kind_with_budget(&mut self, repo: &str, url: &str, allow_probe: bool, budget_ms: u32) -> RemoteKind {
        let url = url.trim();
        if url.is_empty() {
            return RemoteKind::Unknown;
        }
        if let Some(kind) = self.cached_remote_kind(url) {
            return kind;
        }
        if !allow_probe {
            return RemoteKind::Unknown;
        }
        // API 1.26 call budget: never probe past what the current host call has
        // left (with a reserve for returning), even when the caller allowed more.
        let budget_ms = budget_ms.min(jobs::work_budget_ms());
        if budget_ms < probe::MIN_PROBE_STEP_MS {
            host::log(
                LogLevel::Info,
                &format!("remote kind url={}: probe skipped (budget exhausted)", probe::redact_url(url)),
            );
            return RemoteKind::Unknown;
        }
        let started = now_ms();
        let detection = probe::detect_with_budget(repo, url, budget_ms);
        host::log(
            LogLevel::Info,
            &format!(
                "remote kind url={} kind={:?} evidence={} ms={}",
                probe::redact_url(url),
                detection.kind,
                detection.evidence,
                now_ms().saturating_sub(started)
            ),
        );
        self.record_detection(url, &detection)
    }

    /// Stores a probe answer unless the probe was cut short by the budget: an
    /// unanswered probe is neither cached nor counted as a miss, so a later
    /// refresh or the dialog probes again instead of inheriting a backoff.
    fn record_detection(&mut self, url: &str, detection: &probe::Detection) -> RemoteKind {
        if detection.budget_exhausted {
            host::log(
                LogLevel::Info,
                &format!(
                    "remote kind url={}: probe cut short by budget ({}); not cached",
                    probe::redact_url(url),
                    detection.evidence
                ),
            );
            return RemoteKind::Unknown;
        }
        self.remember_remote_kind(url, detection.kind);
        detection.kind
    }

    /// Blocked-state reason for a remote judged not Gerrit, probing when the
    /// cache has no fresh answer yet.
    fn push_blocked_reason(&mut self, repo: &str, remote: &str, url: &str) -> Option<String> {
        if self.remote_kind(repo, url, true) == RemoteKind::NotGerrit {
            Some(probe::not_gerrit_reason(remote, url))
        } else {
            None
        }
    }

    /// Dry-run precheck switch from Settings › Plugins (default on). Off skips
    /// every server-side precheck operation, including the amend-push gate.
    fn precheck_enabled(&self) -> bool {
        host::setting_bool("precheck").unwrap_or(true)
    }

    /// Settings › Plugins › Gerrit Push 「自动 fetch」 switch (default on).
    fn auto_fetch_enabled(&self) -> bool {
        host::setting_bool("autoFetch").unwrap_or(true)
    }

    /// Refreshes `<remote>/<branch>` before the commit list / precheck is read
    /// when auto-fetch is on. Returns the notice for the dialog: None when the
    /// setting is off, the names are unsafe to pass to git, the remote has no
    /// such branch yet (a new branch, nothing to fetch), or the same target was
    /// fetched within its cooldown (FETCH_DEDUPE_MS after a success, the longer
    /// FETCH_FAILURE_COOLDOWN_MS after a failure). A failed fetch is only a
    /// warning notice — the caller keeps using the locally known remote state.
    fn auto_fetch(&mut self, repo: &str, remote: &str, branch: &str) -> Option<FetchNote> {
        if !self.auto_fetch_enabled() {
            return None;
        }
        let safe = |s: &str| !s.is_empty() && !s.starts_with('-') && !s.chars().any(|c| c.is_whitespace() || c.is_control());
        // A typed target that is not a valid branch name (e.g. "a:refs/heads/master")
        // must never reach `git fetch` as a refspec: skip the fetch instead.
        if !safe(remote) || !safe(branch) || gerrit::normalize_target(branch).is_err() {
            return None;
        }
        if !jobs::has_budget_for(500) {
            host::log(LogLevel::Warn, &format!("auto-fetch skipped: call budget {} ms too low", jobs::call_budget_ms()));
            return None;
        }
        let key = format!("{}|{}|{}", root_key(repo), remote, branch);
        let started = now_ms();
        if let Some((last_key, at, last_note)) = &self.last_fetch {
            let cooldown = match last_note {
                Some(note) if !note.ok => FETCH_FAILURE_COOLDOWN_MS,
                _ => FETCH_DEDUPE_MS,
            };
            if *last_key == key && started.saturating_sub(*at) < cooldown {
                host::log(LogLevel::Info, "auto-fetch: skipped (same target fetched just now), note replayed");
                return last_note.clone();
            }
        }
        let (note, outcome) = match git::fetch(repo, remote, branch) {
            Ok(git::FetchOutcome::Fetched) => (
                Some(FetchNote { ok: true, text: t!("auto_fetched_remote_branch", remote = remote, branch = branch) }),
                "fetched",
            ),
            Ok(git::FetchOutcome::MissingBranch) => (None, "missing-branch"),
            Err(reason) => (
                Some(FetchNote {
                    ok: false,
                    text: t!(
                        "auto_fetch_failed_remote_branch",
                        remote = remote,
                        branch = branch,
                        reason = probe::redact_urls(&reason)
                    ),
                }),
                "failed",
            ),
        };
        let finished = now_ms();
        self.last_fetch = Some((key, finished, note.clone()));
        host::log(
            LogLevel::Info,
            &format!(
                "auto-fetch repo={repo} remote={remote} branch={branch} outcome={outcome} ms={}",
                finished.saturating_sub(started)
            ),
        );
        note
    }

    /// Required review fields from the Settings › Plugins 「评审必填项」
    /// checkbox-list (default: nothing required). Falls back to the four
    /// legacy booleans so an install that already opted in keeps its choice.
    fn required_fields(&self) -> gerrit::RequiredFields {
        if let Some(json) = host::setting("requiredReviewFields") {
            if let Ok(list) = serde_json::from_str::<Vec<String>>(&json) {
                return gerrit::RequiredFields {
                    reviewers: list.iter().any(|k| k == "reviewers"),
                    cc: list.iter().any(|k| k == "cc"),
                    topic: list.iter().any(|k| k == "topic"),
                    hashtags: list.iter().any(|k| k == "hashtags"),
                };
            }
        }
        gerrit::RequiredFields {
            reviewers: host::setting_bool("requireReviewers").unwrap_or(false),
            cc: host::setting_bool("requireCc").unwrap_or(false),
            topic: host::setting_bool("requireTopic").unwrap_or(false),
            hashtags: host::setting_bool("requireHashtags").unwrap_or(false),
        }
    }

    fn save_prefs_from_form(&mut self, form: &PushForm) {
        let mut prefs = self.prefs();
        let repo = normalize_root(&form.repo);
        if !repo.is_empty() {
            prefs.last_repo = repo.clone();
        }
        if !form.remote.trim().is_empty() {
            prefs.last_remote = form.remote.trim().to_string();
        }
        prefs.reviewers = form.reviewers.clone();
        prefs.cc = form.cc.clone();
        prefs.topic = form.topic.clone();
        prefs.hashtags = form.hashtags.clone();
        prefs.wip = if form.wip.trim().is_empty() { "default".into() } else { form.wip.clone() };
        self.save_prefs(prefs);
    }

    /// Default repository for the status bar: the same choice the push dialog
    /// makes without a pending draft (last used repo, else the first found).
    fn status_repo(&mut self, repos: &[String]) -> Option<String> {
        let prefs = self.prefs();
        if !prefs.last_repo.is_empty() {
            if let Some(found) = repos.iter().find(|r| same_root(r, &prefs.last_repo)) {
                return Some(normalize_root(found));
            }
        }
        repos.first().map(|r| normalize_root(r))
    }

    /// Compute one project's status bar item: how many commits the current
    /// branch is ahead of `<remote>/<branch>` — what a push would send to
    /// review. Best-effort: any git failure degrades to a plain "Gerrit" item.
    fn compute_status(&mut self, project: Option<openidea_plugin::Project>) -> ComputedStatus {
        host::log(
            LogLevel::Info,
            &format!(
                "compute_status project={:?}",
                project.as_ref().and_then(|p| p.root().ok())
            ),
        );
        let Some(project) = project else {
            let item = plain_item(&t!("shows_unpushed_commit_count_after_project_opens_click"));
            return ComputedStatus { item, ahead: None, blocked: false };
        };
        // API 1.26 call budget: when the current call is nearly spent, skip the
        // git reads and probing entirely and publish a neutral item instead of
        // risking the host interrupting the call (and killing the instance).
        let left = jobs::call_budget_ms();
        if left < 500 {
            host::log(LogLevel::Warn, &format!("compute_status skipped: call budget {left} ms"));
            let item = plain_item(&t!("click_open_gerrit_push_window"));
            return ComputedStatus { item, ahead: None, blocked: false };
        }
        // update_status_item borrows the 60 s call budget with a task it drops
        // at once, so here we only do local reads on host-cached data.
        // The host's mapped roots are already cached: no git rev-parse
        // --show-toplevel spawn per refresh (it was 110-260 ms even when
        // idle and seconds while language servers start).
        let root = project.root().unwrap_or_default();
        let repos = status_repos(&project, &root);
        let Some(repo) = self.status_repo(&repos) else {
            let item = plain_item(&t!("no_git_repository_was_found_current_project_click"));
            return ComputedStatus { item, ahead: None, blocked: false };
        };
        // vcs_repository_at answers branch/upstream/ahead with one in-process
        // gix call. Its remotes are fetch URLs only (no pushurl), so keep
        // git::remotes for the exact old URL/push-url behavior.
        let info = project.vcs_repository_at(&repo).ok().flatten();
        let remotes = git::remotes(&repo).unwrap_or_default();
        if remotes.is_empty() {
            let item = plain_item(&t!("repository_has_no_git_remote_click_open_gerrit"));
            return ComputedStatus { item, ahead: None, blocked: false };
        }
        let prefs = self.prefs();
        // Probing is a network call: this refresh may spend at most
        // STATUS_PROBE_BUDGET_MS across every remote it looks at, so an
        // unreachable remote cannot hold the status bar open.
        let deadline = now_ms() + u64::from(probe::STATUS_PROBE_BUDGET_MS);
        let left = |deadline: u64| -> u32 {
            deadline.saturating_sub(now_ms()).min(u64::from(probe::PROBE_BUDGET_MS)) as u32
        };
        let remote = choose_pushable_remote(&remotes, "", &prefs.last_remote, &mut |url| {
            self.remote_kind_with_budget(&repo, url, true, left(deadline))
        });
        let remote_url = remote_url_of(&remotes, &remote);
        let kind = self.remote_kind_with_budget(&repo, &remote_url, true, left(deadline));
        host::log(
            LogLevel::Info,
            &format!("refresh repo={repo} remote={remote} url={} kind={kind:?}", probe::redact_url(&remote_url)),
        );
        if kind == RemoteKind::NotGerrit {
            return ComputedStatus {
                item: blocked_item(&probe::not_gerrit_reason(&remote, &remote_url)),
                ahead: None,
                blocked: true,
            };
        }
        if kind == RemoteKind::Unknown {
            return ComputedStatus {
                item: unknown_item(&t!("remote_probe_failed_unconfirmed_not_blocked")),
                ahead: None,
                blocked: false,
            };
        }
        let branch = match &info {
            Some(info) => info.branch.clone().unwrap_or_else(|| "HEAD".into()),
            None => git::current_branch(&repo).unwrap_or_else(|_| "HEAD".into()),
        };
        let target = choose_target("", &branch);
        let upstream = format!("{remote}/{target}");
        let ahead = match &info {
            Some(info) if info.upstream.as_deref() == Some(upstream.as_str()) => Some(info.ahead),
            _ => {
                let base = git::base_commit(&repo, &remote, &target);
                base.as_deref().and_then(|b| git::ahead_count(&repo, Some(b)))
            }
        };
        ComputedStatus {
            item: status_item_for(&repo, repos.len() > 1, &branch, &remote, &target, ahead),
            ahead,
            blocked: false,
        }
    }

    /// Refresh and publish this window's own item, then arm its safety-net
    /// chain: the window keeps refreshing itself even when the host delivers
    /// no focus/vcs events; the chain dies with the window.
    fn refresh_status(&mut self, project: Option<openidea_plugin::Project>, window_context: bool) {
        self.status_window_context = window_context;
        let window_key = project_window_key(project.as_ref());
        let computed = self.compute_status(project);
        if window_context {
            // This window now has its own item: the caret's one-shot
            // initialization job is done for it.
            if let Some(key) = window_key {
                self.initialized_roots.insert(key);
            }
            self.publish_status(computed.item);
            let _ = host::schedule(STATUS_POLL_TIMER, STATUS_POLL_MS);
        }
    }

    /// Publish as a per-window override so several project windows never share
    /// one count; fall back to the global item when the call has no invoking
    /// window (activation), where a window override would be invalid.
    fn publish_status(&self, item: StatusItem) {
        if !self.status_window_context {
            // Windowless (activation / init timer): a count or warning here would
            // show in every project window. Keep the global item neutral.
            host::set_status_item(
                STATUS_ITEM,
                &StatusItem {
                    text: "Gerrit".into(),
                    tooltip: Some(t!("click_open_gerrit_push_window")),
                    command: Some("open-push".into()),
                },
            );
            host::log(LogLevel::Info, "status global neutral (windowless refresh)");
            return;
        }
        if host::set_window_status_item(STATUS_ITEM, &item).is_ok() {
            host::log(LogLevel::Info, &format!("status window override: {}", item.text));
        } else {
            host::set_status_item(STATUS_ITEM, &item);
            host::log(LogLevel::Info, &format!("status global fallback: {}", item.text));
        }
    }

    fn update_status_item(&mut self, ctx: &Invocation) {
        // A status refresh runs inside an event call's 5 s wall-clock budget.
        // While a Python project's language servers start (measured 6.9 s for
        // basedpyright), a git spawn that normally takes ~0.1 s can take 1.5 s
        // or more — and a single one over 5 s makes the host kill the plugin
        // instance ("events: timed out after 5s"). begin_task grants this call
        // the 60 s background budget; drop it at once so no task/progress bar
        // stays in the status bar.
        let task = host::begin_task(&t!("gerrit_status_refresh"), false);
        drop(task);
        let started = now_ms();
        self.refresh_status(ctx.project(), true);
        let ms = now_ms().saturating_sub(started);
        if ms >= 1_000 {
            host::log(LogLevel::Warn, &format!("slow status refresh ms={ms}"));
        }
    }

    fn apply_status_from_state(&mut self, state: &State, ctx: &Invocation) {
        self.status_window_context = true;
        // Opening/refreshing the dialog in a window initializes it too.
        if let Some(key) = invocation_window_key(ctx) {
            self.initialized_roots.insert(key);
        }
        let item = match &state.push_blocked {
            Some(reason) => blocked_item(reason),
            None if state.remote_unknown => unknown_item(&t!("remote_probe_failed_unconfirmed_not_blocked")),
            None => {
                let ahead = if state.base_found { Some(state.ahead_count) } else { None };
                status_item_for(&state.repo, state.repos.len() > 1, &state.branch, &state.remote, &state.target, ahead)
            }
        };
        self.publish_status(item);
    }

    fn pending_view(&self, repo_hint: &str) -> Option<PendingView> {
        let draft = self.pending.as_ref()?;
        let mut roots: Vec<String> = Vec::new();
        for change in &draft.changes {
            let root = normalize_root(&change.repository);
            if !root.is_empty() && !roots.iter().any(|r| same_root(r, &root)) {
                roots.push(root);
            }
        }
        let repo = roots.first().cloned().unwrap_or_else(|| repo_hint.to_string());
        let mut warnings: Vec<String> = Vec::new();
        if roots.len() > 1 {
            warnings.push(t!("commit_window_s_changes_come_repositories_plugin_can", p0 = roots.len()));
        }
        if draft.changes.iter().any(|c| c.truncated) {
            warnings.push(t!("file_s_change_summary_exceeds_1_mib_limit"));
        }
        if draft.message.trim().is_empty() && !draft.amend {
            warnings.push(t!("commit_message_empty_fill_it_commit_window_first"));
        }
        let changes = draft
            .changes
            .iter()
            .map(|c| {
                let path = git::relative_to_repo(&repo, &c.path).unwrap_or_else(|| c.path.clone());
                let old_path = c.old_path.as_deref().and_then(|p| git::relative_to_repo(&repo, p));
                PendingChangeView { path, old_path, status: c.status.clone() }
            })
            .collect();
        Some(PendingView {
            message: draft.message.clone(),
            subject: git::first_line(&draft.message).unwrap_or_default(),
            amend: draft.amend,
            repo,
            file_count: draft.changes.len(),
            changes,
            warning: if warnings.is_empty() { None } else { Some(warnings.join(" ")) },
        })
    }

    /// The dialog's state for this invocation. Remote URLs embedded in it are
    /// redacted on every path (including the early fatal returns): the page
    /// only displays them, while the raw URL stays in this process for probing
    /// and git.
    fn build_state(
        &mut self,
        ctx: &Invocation,
        prefs: &Prefs,
        repo_override: &str,
        remote_override: &str,
        target_override: &str,
    ) -> State {
        let mut state = self.build_state_inner(ctx, prefs, repo_override, remote_override, target_override);
        for remote in &mut state.remotes {
            remote.fetch_url = probe::redact_url(&remote.fetch_url);
            remote.push_url = probe::redact_url(&remote.push_url);
        }
        state
    }

    fn build_state_inner(
        &mut self,
        ctx: &Invocation,
        prefs: &Prefs,
        repo_override: &str,
        remote_override: &str,
        target_override: &str,
    ) -> State {
        let form = FormDefaults {
            reviewers: prefs.reviewers.clone(),
            cc: prefs.cc.clone(),
            topic: prefs.topic.clone(),
            hashtags: prefs.hashtags.clone(),
            wip: if prefs.wip.trim().is_empty() { "default".into() } else { prefs.wip.clone() },
        };
        let mut state = State { form, ..Default::default() };
        state.lang = i18n::web_lang().into();
        state.precheck_enabled = host::setting_bool("precheck").unwrap_or(true);
        state.required = self.required_fields();
        state.programs = self.programs(ctx);
        let Some(project) = ctx.project() else {
            state.fatal = Some(t!("no_project_open_so_git_repositories_cannot_be"));
            return state;
        };
        // API 1.26 call budget: refuse before spawning git when this call has
        // almost no time left; the page shows the localized reason with Retry.
        if !jobs::has_budget_for(CALL_BUDGET_MIN_STEP_MS) {
            state.fatal = Some(t!("call_budget_too_low", ms = jobs::call_budget_ms()));
            return state;
        }
        state.project_root = project.root().unwrap_or_default();
        state.repos = discover_repos(&project, &state.project_root);
        if state.repos.is_empty() {
            state.fatal = Some(t!("no_git_repository_was_found_current_project_make"));
            return state;
        }
        let pending_match = self
            .pending
            .as_ref()
            .and_then(|d| {
                let mut roots: Vec<String> = Vec::new();
                for change in &d.changes {
                    let root = normalize_root(&change.repository);
                    if !root.is_empty() && !roots.iter().any(|r| same_root(r, &root)) {
                        roots.push(root);
                    }
                }
                if roots.len() == 1 { roots.pop() } else { None }
            })
            .and_then(|root| state.repos.iter().find(|r| same_root(r, &root)).cloned())
            .map(|r| normalize_root(&r));
        let repo = if let Some(found) = pending_match {
            found
        } else if !repo_override.trim().is_empty() && state.repos.iter().any(|r| same_root(r, repo_override)) {
            normalize_root(repo_override)
        } else if !prefs.last_repo.is_empty() && state.repos.iter().any(|r| same_root(r, &prefs.last_repo)) {
            normalize_root(&prefs.last_repo)
        } else {
            state.repos[0].clone()
        };
        state.repo = repo.clone();
        match git::remotes(&repo) {
            Ok(remotes) => state.remotes = remotes,
            Err(e) => {
                state.fatal = Some(t!("failed_read_git_remotes", e = e));
                return state;
            }
        }
        if state.remotes.is_empty() {
            state.fatal = Some(t!("repository_has_no_git_remote_configured_so_it"));
            return state;
        }
        // Opening or refreshing the dialog may probe, but only within a bounded
        // budget shared by every candidate remote.
        let probe_allowance = probe::DIALOG_PROBE_BUDGET_MS.min(jobs::work_budget_ms());
        let deadline = now_ms() + u64::from(probe_allowance);
        let left = |deadline: u64| -> u32 {
            deadline.saturating_sub(now_ms()).min(u64::from(probe::PROBE_BUDGET_MS)) as u32
        };
        state.remote = choose_pushable_remote(&state.remotes, remote_override, &prefs.last_remote, &mut |url| {
            self.remote_kind_with_budget(&repo, url, true, left(deadline))
        });
        state.branch = git::current_branch(&repo).unwrap_or_else(|_| "HEAD".into());
        match git::head_commit(&repo) {
            Ok(head) => state.head = head,
            Err(_) => {
                if self.pending.is_none() {
                    state.fatal = Some(t!("current_branch_has_no_commits_yet_there_nothing"));
                    return state;
                }
            }
        }
        state.branches = git::branches(&repo, &state.remote);
        state.target = choose_target(target_override, &state.branch);
        let remote_url = remote_url_of(&state.remotes, &state.remote);
        let kind = self.remote_kind_with_budget(&repo, &remote_url, true, left(deadline));
        state.push_blocked = if kind == RemoteKind::NotGerrit {
            Some(probe::not_gerrit_reason(&state.remote, &remote_url))
        } else {
            None
        };
        state.remote_unknown = kind == RemoteKind::Unknown;
        // Gerrit-only work: a known non-Gerrit remote gets no commit-msg hook
        // hint, no fetch and no commit list / ahead computation (pushing there
        // is blocked; the window only shows the blocked reason). An unconfirmed
        // remote (probe failed or timed out) also skips the implicit fetch:
        // a server that just failed the probe would only stall the fetch on
        // the same unreachable connect.
        if state.push_blocked.is_none() {
            state.hook_hint = hook_hint(&probe::redact_url(&remote_url));
            state.fetch_note = if kind == RemoteKind::Gerrit {
                self.auto_fetch(&repo, &state.remote, &state.target)
            } else {
                None
            };
            let base = git::base_commit(&repo, &state.remote, &state.target);
            state.base_found = base.is_some();
            let limit = if state.base_found { 100 } else { 30 };
            state.commits = git::log_commits(&repo, base.as_deref(), limit).unwrap_or_default();
            if state.base_found {
                state.ahead_count =
                    git::ahead_count(&repo, base.as_deref()).unwrap_or(state.commits.len() as u32);
                state.commits_truncated = state.ahead_count as usize > state.commits.len();
            } else {
                state.ahead_count = state.commits.len() as u32;
            }
            state.missing_change_ids =
                state.commits.iter().filter(|c| !c.has_change_id).map(|c| c.hash.clone()).collect();
        }
        state.dirty_files = git::changed_files(&repo);
        state.pending = self.pending_view(&repo);
        if let Some(pending) = &mut state.pending {
            if !state.repos.iter().any(|r| same_root(r, &pending.repo)) {
                let warning = t!("commit_window_s_repository_not_one_repositories_found", p0 = pending.repo);
                pending.warning = Some(match pending.warning.take() {
                    Some(rest) => format!("{rest} {warning}"),
                    None => warning,
                });
            }
        }
        // The amend-and-push offer: tracked worktree changes that could be
        // folded into HEAD. Push mode only; commit mode has its own draft.
        if state.pending.is_none() && state.dirty_files > 0 {
            let changes = git::tracked_changes(&repo);
            if !changes.is_empty() {
                let total = changes.len();
                state.worktree = Some(WorktreeView {
                    files: changes.iter().take(1000).cloned().collect(),
                    total,
                    truncated: total > 1000,
                    untracked: git::untracked_count(&repo),
                });
            }
        }
        state
    }

    fn handle_message(&mut self, text: &str, ctx: &Invocation) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        let op = value.get("op").and_then(|v| v.as_str()).unwrap_or("");
        match op {
            "ready" => {
                host::log(LogLevel::Info, "dialog ready: loading state");
                let prefs = self.prefs();
                // Loading/refreshing the dialog is not a push: label the task as a
                // status refresh so the bottom-right progress does not read "Gerrit Push".
                let _task = host::begin_task(&t!("gerrit_status_refresh"), false);
                let started = now_ms();
                let state = self.build_state(ctx, &prefs, "", "", "");
                host::log(LogLevel::Info, &format!("dialog ready: state built ms={}", now_ms().saturating_sub(started)));
                if state.fatal.is_none() {
                    self.apply_status_from_state(&state, ctx);
                }
                post(serde_json::json!({ "op": "state", "reason": "init", "state": state }));
            }
            "refresh" => {
                let req: RefreshReq = serde_json::from_value(value).unwrap_or_default();
                let prefs = self.prefs();
                let _task = host::begin_task(&t!("gerrit_status_refresh"), false);
                let started = now_ms();
                let state = self.build_state(ctx, &prefs, &req.repo, &req.remote, &req.target);
                host::log(LogLevel::Info, &format!("dialog refresh: state built ms={}", now_ms().saturating_sub(started)));
                if state.fatal.is_none() {
                    let mut prefs = self.prefs();
                    prefs.last_repo = normalize_root(&state.repo);
                    // A known non-Gerrit remote can be browsed (it shows the
                    // blocked state) but never becomes the remembered push remote.
                    if state.push_blocked.is_none() {
                        prefs.last_remote = state.remote.clone();
                    }
                    self.save_prefs(prefs);
                    // Follow the dialog only while its target is the default
                    // (current branch); a typed target is a one-off push.
                    let default_target = choose_target("", &state.branch);
                    if req.target.trim().is_empty() || state.target == default_target {
                        self.apply_status_from_state(&state, ctx);
                    }
                }
                post(serde_json::json!({ "op": "state", "reason": "refresh", "id": req.id, "state": state }));
            }
            "preview" => {
                let req: PreviewReq = serde_json::from_value(value).unwrap_or_default();
                let resp = preview_response(&req);
                if let Ok(v) = serde_json::to_value(&resp) {
                    post(v);
                }
            }
            "precheck" => {
                let req: PushReq = serde_json::from_value(value).unwrap_or_default();
                host::log(LogLevel::Info, &format!("precheck: start id={}", req.id));
                let started = now_ms();
                let resp = self.precheck_response(&req, ctx);
                host::log(LogLevel::Info, &format!("precheck: done id={} ms={}", req.id, now_ms().saturating_sub(started)));
                post(resp);
            }
            "push" => {
                let req: PushReq = serde_json::from_value(value).unwrap_or_default();
                self.launch_deferred = false;
                let resp = self.push_response(&req, ctx);
                if self.launch_deferred {
                    return;
                }
                if let Ok(v) = serde_json::to_value(&resp) {
                    post(v);
                }
                notify_push_result(&resp);
            }
            "commit-push" => {
                let req: PushReq = serde_json::from_value(value).unwrap_or_default();
                self.launch_deferred = false;
                let resp = self.commit_push_response(&req, ctx);
                if self.launch_deferred {
                    return;
                }
                if let Ok(v) = serde_json::to_value(&resp) {
                    post(v);
                }
                notify_push_result(&resp);
            }
            "amend-head" => {
                let id = value.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                let repo = normalize_root(value.get("repo").and_then(|v| v.as_str()).unwrap_or(""));
                let resp = self.amend_head_response(id, &repo, ctx);
                post(resp);
            }
            "amend-push" => {
                let req: PushReq = serde_json::from_value(value).unwrap_or_default();
                self.launch_deferred = false;
                let resp = self.amend_push_response(&req, ctx);
                if self.launch_deferred {
                    return;
                }
                if let Ok(v) = serde_json::to_value(&resp) {
                    post(v);
                }
                notify_push_result(&resp);
            }
            "approve-program" => {
                // API 1.26: re-confirm the executable now on PATH for a grant
                // that was approved before the program was installed. Called
                // from the dialog's user action (window context).
                let program = value.get("program").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                let (ok, message) = if !matches!(program.as_str(), "git" | "ssh") {
                    (false, t!("program_approve_failed", e = program.clone()))
                } else {
                    match host::approve_program(&program) {
                        Ok(ProgramState::Ready) => (true, t!("program_approve_succeeded", program = program)),
                        Ok(other) => (false, t!("program_approve_failed", e = program_state_name(other))),
                        Err(Error::Cancelled) => (false, t!("program_approve_cancelled")),
                        Err(Error::NotFound(_)) => (false, t!("program_approve_missing", program = program)),
                        Err(e) => (false, t!("program_approve_failed", e = e)),
                    }
                };
                let programs = self.programs(ctx);
                post(serde_json::json!({
                    "op": "program-result",
                    "program": program,
                    "ok": ok,
                    "message": message,
                    "programs": programs,
                }));
            }
            "copy" => {
                // The page cannot reach the system clipboard from its sandboxed
                // frame, so it asks the plugin, which holds the `clipboard` grant.
                let id = value.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
                let text = value.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let resp = match host::copy_to_clipboard(text) {
                    Ok(()) => serde_json::json!({ "op": "copied", "id": id, "ok": true }),
                    Err(e) => serde_json::json!({ "op": "copied", "id": id, "ok": false, "error": e.to_string() }),
                };
                post(resp);
            }
            _ => {}
        }
    }

    fn push_response(&mut self, req: &PushReq, ctx: &Invocation) -> PushResult {
        let started = now_ms();
        let form = &req.form;
        // Required review fields gate every push before any git call.
        let missing = gerrit::missing_required(form, &self.required_fields());
        if !missing.is_empty() {
            return failed_result(req.id, required_gate_message(&missing), String::new(), None, None, started);
        }
        Self::borrow_background_budget("Gerrit Push");
        let built = match gerrit::build_ref(form) {
            Ok(b) => b,
            Err(e) => return failed_result(req.id, e, String::new(), None, None, started),
        };
        let tip = match gerrit::parse_tip(form.tip.as_deref()) {
            Ok(t) => t,
            Err(e) => return failed_result(req.id, e, String::new(), None, None, started),
        };
        let repo = normalize_root(&form.repo);
        let remote = form.remote.trim().to_string();
        if repo.is_empty() {
            return failed_result(req.id, t!("select_repository"), String::new(), None, None, started);
        }
        if remote.is_empty() {
            return failed_result(req.id, t!("select_remote"), String::new(), None, None, started);
        }
        if remote.starts_with('-') || remote.chars().any(|c| c.is_whitespace()) {
            return failed_result(req.id, t!("invalid_remote_name"), String::new(), None, None, started);
        }
        if let Err(message) = self.ensure_git_ready(ctx) {
            return failed_result(req.id, message, String::new(), None, None, started);
        }
        if let Err(message) = self.ensure_call_budget() {
            return failed_result(req.id, message, String::new(), None, None, started);
        }
        let Some(project) = ctx.project() else {
            return failed_result(req.id, t!("no_project_open"), String::new(), None, None, started);
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, &repo)) {
            return failed_result(
                req.id,
                t!("selected_repository_not_current_project_operation_was_refused"),
                String::new(),
                None,
                None,
                started,
            );
        }
        let remotes = git::remotes(&repo).unwrap_or_default();
        if !remotes.iter().any(|r| r.name == remote) {
            return failed_result(req.id, t!("remote_does_not_exist", remote = remote), String::new(), None, None, started);
        }
        if let Some(reason) = self.push_blocked_reason(&repo, &remote, &remote_url_of(&remotes, &remote)) {
            return failed_result(req.id, reason, String::new(), None, None, started);
        }
        if let Some(tip_hash) = tip.as_deref() {
            // Defence in depth: only a commit on HEAD's history may be pushed.
            if git::is_ancestor(&repo, tip_hash, "HEAD") == Some(false) {
                return failed_result(
                    req.id,
                    t!("selected_commit_not_current_branch_s_history_push"),
                    String::new(),
                    None,
                    None,
                    started,
                );
            }
        }
        let recover = form.recover.as_deref().unwrap_or("").trim().to_string();
        if !matches!(recover.as_str(), "" | "restore" | "new-id") {
            return failed_result(req.id, t!("unknown_recovery_mode", recover = recover), String::new(), None, None, started);
        }
        // new-id recovery: rewrite HEAD's Change-Id first (message only), then
        // push it as a brand-new change. Only HEAD can be rewritten this way.
        let mut new_id_hash: Option<String> = None;
        if recover == "new-id" {
            let head = match git::head_commit(&repo) {
                Ok(h) => h,
                Err(_) => {
                    return failed_result(
                        req.id,
                        t!("repository_has_no_commits_yet_cannot_amend"),
                        String::new(),
                        None,
                        None,
                        started,
                    );
                }
            };
            if let Some(t) = &tip {
                if !t.eq_ignore_ascii_case(&head) {
                    return failed_result(
                        req.id,
                        t!("new_change_id_can_only_rewrite_head_latest"),
                        String::new(),
                        None,
                        None,
                        started,
                    );
                }
            }
            let task = host::begin_task(&t!("new_change_id"), true);
            task.report(0, Some(2), Some(&t!("rewriting_head_s_change_id")));
            let mut progress = |m: &str| {
                task.report(1, Some(2), Some(m));
                !task.is_cancelled()
            };
            let rewritten = git::amend_new_change_id(&repo, None, &mut progress);
            task.report(2, Some(2), Some(&t!("done")));
            drop(task);
            match rewritten {
                Ok(o) => {
                    let fresh = o.new_change_id.as_deref().filter(|id| *id != o.old_change_id);
                    if fresh.is_none() {
                        self.update_status_item(ctx);
                        let old_short: String = o.old_hash.chars().take(7).collect();
                        return failed_result(
                            req.id,
                            t!("amended_but_hook_did_not_generate_new_change_2", old_short = old_short, p0 = o.short_hash),
                            String::new(),
                            None,
                            None,
                            started,
                        );
                    }
                    if let Some(draft) = &self.pending {
                        if draft_in_repo(draft, &repo) {
                            self.pending_head = Some(o.hash.clone());
                        }
                    }
                    new_id_hash = Some(o.hash);
                }
                Err(f) => return failed_result(req.id, f.error, String::new(), None, None, started),
            }
        }
        if recover == "restore" {
            // Restore the abandoned change the pushed tip belongs to, confirm
            // it reopened, then fall through to the normal push.
            let source_hash = match &tip {
                Some(t) => t.clone(),
                None => git::head_commit(&repo).unwrap_or_default(),
            };
            let cid = git::message_of(&repo, &source_hash).and_then(|m| git::change_id_of(&m));
            let Some(cid) = cid else {
                return failed_result(
                    req.id,
                    t!("selected_commit_has_no_change_id_change_restore"),
                    String::new(),
                    None,
                    None,
                    started,
                );
            };
            let url = remote_url_of(&remotes, &remote);
            if let Some(reason) = self.ssh_blocked_reason(ctx) {
                return failed_result(req.id, reason, String::new(), None, None, started);
            }
            let task = host::begin_task(&t!("restore_gerrit_change"), true);
            task.report(0, Some(2), Some(&t!("querying_restoring_change")));
            let result = match precheck::query_changes(&url, std::slice::from_ref(&cid), &mut |_| true) {
                Ok(list) => match precheck::find_for_target(&list, &cid, &built.branch) {
                    Some(c) if c.status == "ABANDONED" => precheck::restore_change(&url, c.number, c.patch_set)
                        .and_then(|_| precheck::query_changes(&url, std::slice::from_ref(&cid), &mut |_| true))
                        .and_then(|list| match precheck::find_for_target(&list, &cid, &built.branch) {
                            Some(c) if c.status == "NEW" => Ok(Some(c.clone())),
                            other => Err(t!("restore_command_ran_but_change_status_still_check", p0 = other.map(|x| x.status.clone()).unwrap_or_else(|| t!("unknown")))),
                        }),
                    Some(c) if c.status == "MERGED" => Err(t!("change_merged_cannot_be_restored_submit_it_again", p0 = c.number)),
                    _ => Ok(None),
                },
                Err(e) => Err(t!("cannot_connect_gerrit_server", e = e)),
            };
            task.report(2, Some(2), Some(&t!("done")));
            drop(task);
            let restored_change = match result {
                Err(e) => return failed_result(req.id, e, String::new(), None, None, started),
                Ok(c) => c,
            };
            // A restored change whose current patch set already is the commit we
            // would push: Gerrit answers "no new changes". The change is back in
            // review, so report that instead of pushing into a certain rejection.
            if let Some(c) = &restored_change {
                if !c.current_revision.is_empty() && c.current_revision.eq_ignore_ascii_case(&source_hash) {
                    self.update_status_item(ctx);
                    return PushResult {
                        op: "push-result",
                        id: req.id,
                        ok: true,
                        error: None,
                        summary: t!("change_was_restored_back_review_local_commit_already", p0 = c.number),
                        output: String::new(),
                        links: if c.url.is_empty() { Vec::new() } else { vec![c.url.clone()] },
                        command: gerrit::command_preview(&remote, &source_hash, &built.destination),
                        exit_code: None,
                        duration_ms: now_ms().saturating_sub(started),
                        destination: Some(built.destination.clone()),
                        refspec: Some(gerrit::refspec(&source_hash, &built.destination)),
                        committed: false,
                        commit_hash: None,
                        amended: false,
                    };
                }
            }
        }
        let source = if new_id_hash.is_some() { "HEAD".to_string() } else { tip.clone().unwrap_or_else(|| "HEAD".to_string()) };
        let spec = gerrit::refspec(&source, &built.destination);
        let command = gerrit::command_preview(&remote, &source, &built.destination);
        let meta = PushFlowMeta {
            req_id: req.id,
            form: form.clone(),
            repo: repo.clone(),
            remote: remote.clone(),
            branch: built.branch.clone(),
            source,
            destination: built.destination.clone(),
            spec,
            command,
            started,
            flow: PushFlowKind::Push { new_id: new_id_hash.is_some(), new_id_hash: new_id_hash.clone() },
        };
        self.launch_push(meta, ctx)
    }

    fn commit_push_response(&mut self, req: &PushReq, ctx: &Invocation) -> PushResult {
        let started = now_ms();
        let form = &req.form;
        let fail = |message: String| -> PushResult {
            PushResult {
                op: "push-result",
                id: req.id,
                ok: false,
                error: Some(message.clone()),
                summary: message,
                output: String::new(),
                links: Vec::new(),
                command: String::new(),
                exit_code: None,
                duration_ms: now_ms().saturating_sub(started),
                destination: None,
                refspec: None,
                committed: false,
                commit_hash: None,
                amended: false,
            }
        };
        let missing = gerrit::missing_required(form, &self.required_fields());
        if !missing.is_empty() {
            return fail(required_gate_message(&missing));
        }
        Self::borrow_background_budget("Gerrit Push");
        let built = match gerrit::build_ref(form) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        let repo = normalize_root(&form.repo);
        let remote = form.remote.trim().to_string();
        if repo.is_empty() {
            return fail(t!("select_repository"));
        }
        if remote.is_empty() {
            return fail(t!("select_remote"));
        }
        if remote.starts_with('-') || remote.chars().any(|c| c.is_whitespace()) {
            return fail(t!("invalid_remote_name"));
        }
        if let Err(message) = self.ensure_git_ready(ctx) {
            return fail(message);
        }
        if let Err(message) = self.ensure_call_budget() {
            return fail(message);
        }
        let Some(project) = ctx.project() else {
            return fail(t!("no_project_open"));
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, &repo)) {
            return fail(t!("selected_repository_not_current_project_operation_was_refused"));
        }
        let remotes = git::remotes(&repo).unwrap_or_default();
        if !remotes.iter().any(|r| r.name == remote) {
            return fail(t!("remote_does_not_exist", remote = remote));
        }
        if let Some(reason) = self.push_blocked_reason(&repo, &remote, &remote_url_of(&remotes, &remote)) {
            return fail(reason);
        }
        let Some(draft) = self.pending.clone() else {
            return fail(t!("there_are_no_pending_changes_commit_close_window"));
        };
        // The host answers `pending-commit` only for a message of the window that
        // holds the commit (commit.wit): a message from this dialog may get
        // `none`/`invalid`. Compare the draft it does return, and otherwise make
        // sure the repository HEAD has not moved since the draft was captured.
        match host::pending_commit() {
            Ok(Some(current)) if draft_in_repo(&current, &repo) => {
                if current.revision != draft.revision
                    || current.message != draft.message
                    || current.amend != draft.amend
                {
                    return fail(
                        t!("changes_commit_message_commit_window_have_changed_close"),
                    );
                }
            }
            _ => {
                if let Some(expected) = self.pending_head.clone() {
                    if let Ok(head) = git::head_commit(&repo) {
                        if !head.eq_ignore_ascii_case(&expected) {
                            return fail(
                                t!("repository_received_new_commits_after_window_opened_so"),
                            );
                        }
                    }
                }
            }
        }
        let mut change_repos: Vec<String> = Vec::new();
        for change in &draft.changes {
            let root = normalize_root(&change.repository);
            if !root.is_empty() && !change_repos.iter().any(|r| same_root(r, &root)) {
                change_repos.push(root);
            }
        }
        if change_repos.len() > 1 {
            return fail(t!("commit_window_s_changes_come_several_repositories_plugin"));
        }
        if let Some(root) = change_repos.first() {
            if !same_root(root, &repo) {
                return fail(t!("commit_window_s_repository_does_not_match_selected", root = root));
            }
        }
        if draft.changes.is_empty() && !draft.amend {
            return fail(t!("no_changes_are_checked_commit_window"));
        }
        if draft.message.trim().is_empty() && !draft.amend {
            return fail(t!("commit_message_empty_fill_it_commit_window_first"));
        }

        let destination = Some(built.destination.clone());
        let source = "HEAD";
        let spec = gerrit::refspec(source, &built.destination);
        let command = gerrit::command_preview(&remote, source, &built.destination);
        let task = host::begin_task("Commit & Push to Gerrit", true);
        // One unit per staged file, plus the commit and the push, so the progress
        // bar never reads e.g. "5/3" on a many-file commit.
        let units = draft.changes.len() as u32 + 2;
        task.report(0, Some(units), Some(&t!("committing")));
        // `report` renews the host's 60 s budget (events.wit); the hook keeps a
        // commit of many files, or a slow Git hook, from being cut off midway.
        let mut progress = |done: u32, message: &str| -> bool {
            task.report(done, Some(units), Some(message));
            !task.is_cancelled()
        };
        let outcome = match git::commit_draft(&repo, &draft, &mut progress) {
            Ok(outcome) => outcome,
            Err(failure) => {
                task.report(0, Some(units), Some(&t!("commit_failed")));
                drop(task);
                return PushResult {
                    op: "push-result",
                    id: req.id,
                    ok: false,
                    error: Some(failure.error.clone()),
                    summary: failure.error,
                    output: clip_output(&failure.output),
                    links: Vec::new(),
                    command,
                    exit_code: None,
                    duration_ms: now_ms().saturating_sub(started),
                    destination,
                    refspec: Some(spec),
                    committed: false,
                    commit_hash: None,
                    amended: false,
                };
            }
        };
        // The commit exists now: this dialog is no longer a commit-and-push one.
        self.pending = None;
        self.pending_head = None;
        task.report(
            draft.changes.len() as u32 + 1,
            Some(units),
            Some(&t!("committed_pushing_gerrit")),
        );
        drop(task);
        let meta = PushFlowMeta {
            req_id: req.id,
            form: form.clone(),
            repo: repo.clone(),
            remote: remote.clone(),
            branch: built.branch.clone(),
            source: "HEAD".into(),
            destination: built.destination.clone(),
            spec: spec.clone(),
            command: command.clone(),
            started,
            flow: PushFlowKind::CommitPush {
                short: outcome.short_hash.clone(),
                commit_output: outcome.output.clone(),
                warning: outcome.warning.clone(),
                hash: outcome.hash.clone(),
            },
        };
        self.launch_push(meta, ctx)
    }

    /// One-click amend of HEAD so the installed commit-msg hook adds the
    /// missing Change-Id; the page refreshes its commit list afterwards.
    fn amend_head_response(&mut self, id: u64, repo: &str, ctx: &Invocation) -> serde_json::Value {
        let fail = |message: String| serde_json::json!({ "op": "amend-result", "id": id, "ok": false, "message": message });
        if repo.is_empty() {
            return fail(t!("select_repository"));
        }
        Self::borrow_background_budget("Gerrit Push");
        if let Err(message) = self.ensure_git_ready(ctx) {
            return fail(message);
        }
        if let Err(message) = self.ensure_call_budget() {
            return fail(message);
        }
        let Some(project) = ctx.project() else {
            return fail(t!("no_project_open"));
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, repo)) {
            return fail(t!("selected_repository_not_current_project_operation_was_refused"));
        }
        let task = host::begin_task("Amend HEAD (Change-Id)", true);
        let mut progress = |message: &str| -> bool {
            task.report(0, Some(2), Some(message));
            !task.is_cancelled()
        };
        let result = git::amend_head_change_id(repo, &mut progress);
        task.report(2, Some(2), Some(&t!("done")));
        drop(task);
        if result.ok {
            // The plugin moved HEAD itself: keep the commit-window guard in
            // sync so a pending commit-and-push draft is not rejected as stale.
            if let Some(draft) = &self.pending {
                if draft_in_repo(draft, repo) {
                    self.pending_head = result.new_hash.clone();
                }
            }
            self.update_status_item(ctx);
        }
        serde_json::json!({
            "op": "amend-result",
            "id": id,
            "ok": result.ok,
            "message": result.message,
            "output": clip_output(&result.output),
            "oldHash": result.old_hash,
            "newHash": result.new_hash,
        })
    }

    /// Amend HEAD with the tracked worktree changes and push the result as a
    /// new patch set of the same Gerrit Change: the commit message (and its
    /// Change-Id) rides along, so reviewers see an update, not a new Change.
    fn amend_push_response(&mut self, req: &PushReq, ctx: &Invocation) -> PushResult {
        let started = now_ms();
        let form = &req.form;
        let fail = |message: String| -> PushResult {
            PushResult {
                op: "push-result",
                id: req.id,
                ok: false,
                error: Some(message.clone()),
                summary: message,
                output: String::new(),
                links: Vec::new(),
                command: String::new(),
                exit_code: None,
                duration_ms: now_ms().saturating_sub(started),
                destination: None,
                refspec: None,
                committed: false,
                commit_hash: None,
                amended: true,
            }
        };
        let missing = gerrit::missing_required(form, &self.required_fields());
        if !missing.is_empty() {
            return fail(required_gate_message(&missing));
        }
        Self::borrow_background_budget("Gerrit Push");
        let built = match gerrit::build_ref(form) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        let repo = normalize_root(&form.repo);
        let remote = form.remote.trim().to_string();
        if repo.is_empty() {
            return fail(t!("select_repository"));
        }
        if remote.is_empty() {
            return fail(t!("select_remote"));
        }
        if remote.starts_with('-') || remote.chars().any(|c| c.is_whitespace()) {
            return fail(t!("invalid_remote_name"));
        }
        if let Err(message) = self.ensure_git_ready(ctx) {
            return fail(message);
        }
        if let Err(message) = self.ensure_call_budget() {
            return fail(message);
        }
        let Some(project) = ctx.project() else {
            return fail(t!("no_project_open"));
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, &repo)) {
            return fail(t!("selected_repository_not_current_project_operation_was_refused"));
        }
        let remotes = git::remotes(&repo).unwrap_or_default();
        if !remotes.iter().any(|r| r.name == remote) {
            return fail(t!("remote_does_not_exist", remote = remote));
        }
        if let Some(reason) = self.push_blocked_reason(&repo, &remote, &remote_url_of(&remotes, &remote)) {
            return fail(reason);
        }
        let head = match git::head_commit(&repo) {
            Ok(h) => h,
            Err(_) => return fail(t!("repository_has_no_commits_yet_cannot_amend")),
        };
        // Amending rewrites HEAD, so pushing an older selected tip would carry
        // commits the user did not agree to send; only HEAD itself is allowed.
        match gerrit::parse_tip(form.tip.as_deref()) {
            Ok(Some(tip)) if !tip.eq_ignore_ascii_case(&head) => {
                return fail(t!("amend_update_patch_set_pushes_only_head_latest"));
            }
            Ok(_) => {}
            Err(e) => return fail(e),
        }
        let recover = form.recover.as_deref().unwrap_or("").trim().to_string();
        if !matches!(recover.as_str(), "" | "restore" | "new-id") {
            return fail(t!("unknown_recovery_mode", recover = recover));
        }
        let new_id_flow = recover == "new-id";
        let remote_url = remote_url_of(&remotes, &remote);
        let head_change_id = git::change_id_of(&git::head_message(&repo).unwrap_or_default());
        // Closed-change gate: Gerrit refuses new patch sets of a closed change,
        // so detect it before rewriting HEAD. Degrades silently when the SSH
        // channel is unavailable (the push then fails with the server's reason).
        // The precheck switch skips the gate; an explicit restore still runs.
        if !new_id_flow && (recover == "restore" || self.precheck_enabled()) {
            let gate_fail = |message: String, change: Option<&precheck::ChangeInfo>| -> PushResult {
                if let Some(c) = change {
                    post(serde_json::json!({ "op": "closed-change", "id": req.id, "change": c }));
                }
                PushResult {
                    op: "push-result",
                    id: req.id,
                    ok: false,
                    error: Some(message.clone()),
                    summary: message,
                    output: String::new(),
                    links: Vec::new(),
                    // The push never ran: carry the command it would have run
                    // so the result page shows a plan labelled 未执行 instead
                    // of an empty shell.
                    command: gerrit::command_preview(&remote, "HEAD", &built.destination),
                    exit_code: None,
                    duration_ms: now_ms().saturating_sub(started),
                    destination: Some(built.destination.clone()),
                    refspec: Some(gerrit::refspec("HEAD", &built.destination)),
                    committed: false,
                    commit_hash: None,
                    amended: false,
                }
            };
            match &head_change_id {
                None => {
                    if recover == "restore" {
                        return gate_fail(
                            t!("head_has_no_change_id_change_restore_cannot"),
                            None,
                        );
                    }
                }
                Some(cid) => {
                    let ssh_blocked = self.ssh_blocked_reason(ctx);
                    if recover == "restore" {
                        if let Some(reason) = ssh_blocked {
                            return gate_fail(reason, None);
                        }
                    }
                    let queried = if let Some(reason) = ssh_blocked {
                        // The gate degrades silently when ssh is unavailable; an
                        // explicit restore reports the program-state reason instead.
                        Err(reason)
                    } else {
                        let gate_task = host::begin_task(&t!("gerrit_precheck"), true);
                        let mut gp = |m: &str| {
                            gate_task.report(0, Some(1), Some(m));
                            !gate_task.is_cancelled()
                        };
                        let queried = precheck::query_changes(&remote_url, std::slice::from_ref(cid), &mut gp);
                        drop(gate_task);
                        queried
                    };
                    match queried {
                        Ok(list) => {
                            if let Some(c) = precheck::find_for_target(&list, cid, &built.branch) {
                                if c.status == "MERGED" {
                                    return gate_fail(
                                        t!("original_change_merged_fix_already_remote_branch_so", p0 = c.number),
                                        Some(c),
                                    );
                                }
                                if c.status == "ABANDONED" {
                                    if recover == "restore" {
                                        let task = host::begin_task(&t!("restore_gerrit_change"), true);
                                        task.report(0, Some(2), Some(&t!("restoring_abandoned_change")));
                                        let confirm = precheck::restore_change(&remote_url, c.number, c.patch_set).and_then(|_| {
                                            precheck::query_changes(&remote_url, std::slice::from_ref(cid), &mut |_| true)
                                        });
                                        task.report(2, Some(2), Some(&t!("done")));
                                        drop(task);
                                        match confirm {
                                            Ok(list)
                                                if precheck::find_for_target(&list, cid, &built.branch).map(|x| x.status.as_str()) == Some("NEW") => {}
                                            Ok(list) => {
                                                let st = precheck::find_for_target(&list, cid, &built.branch).map(|x| x.status.clone()).unwrap_or_default();
                                                return gate_fail(
                                                    t!("restore_command_ran_but_status_change_still_check", p0 = c.number, st = st),
                                                    None,
                                                );
                                            }
                                            Err(e) => {
                                                return gate_fail(
                                                    t!("failed_restore_change", p0 = c.number, e = e),
                                                    None,
                                                );
                                            }
                                        }
                                    } else {
                                        return gate_fail(
                                            t!("original_change_abandoned_gerrit_rejects_new_patch_sets", p0 = c.number),
                                            Some(c),
                                        );
                                    }
                                }
                            }
                        }
                        Err(reason) => {
                            if recover == "restore" {
                                return gate_fail(
                                    t!("cannot_connect_gerrit_server_restore_failed", reason = reason),
                                    None,
                                );
                            }
                        }
                    }
                }
            }
        }
        let destination = Some(built.destination.clone());
        let spec = gerrit::refspec("HEAD", &built.destination);
        let command = gerrit::command_preview(&remote, "HEAD", &built.destination);
        let task = host::begin_task("Amend & Push to Gerrit", true);
        task.report(0, Some(4), Some(&t!("checking_working_tree")));
        // `report` renews the host's 60 s budget; a cancel stops before the
        // amend exists, so nothing half-committed is left behind.
        let mut progress = |message: &str| -> bool {
            task.report(1, Some(4), Some(message));
            !task.is_cancelled()
        };
        let amend_result = if new_id_flow {
            git::amend_new_change_id(&repo, form.amend_paths.as_deref(), &mut progress).map(|o| {
                let preserved = o.new_change_id.as_deref().map(|id| id != o.old_change_id).unwrap_or(false);
                git::WorktreeAmendOutcome {
                    hash: o.hash,
                    short_hash: o.short_hash,
                    old_hash: o.old_hash,
                    output: o.output,
                    warning: o.warning,
                    file_count: o.file_count,
                    change_id_preserved: preserved,
                }
            })
        } else {
            git::amend_with_worktree(&repo, form.amend_paths.as_deref(), &mut progress)
        };
        let outcome = match amend_result {
            Ok(outcome) => outcome,
            Err(failure) => {
                task.report(0, Some(4), Some(&t!("amend_failed")));
                drop(task);
                return PushResult {
                    op: "push-result",
                    id: req.id,
                    ok: false,
                    error: Some(failure.error.clone()),
                    summary: failure.error,
                    output: clip_output(&failure.output),
                    links: Vec::new(),
                    command,
                    exit_code: None,
                    duration_ms: now_ms().saturating_sub(started),
                    destination,
                    refspec: Some(spec),
                    committed: false,
                    commit_hash: None,
                    amended: true,
                };
            }
        };
        // The plugin moved HEAD itself: keep the commit-window guard in sync
        // so a pending commit-and-push draft is not rejected as stale.
        if let Some(draft) = &self.pending {
            if draft_in_repo(draft, &repo) {
                self.pending_head = Some(outcome.hash.clone());
            }
        }
        let short = outcome.short_hash.clone();
        let old_short: String = outcome.old_hash.chars().take(7).collect();
        let mut combined = outcome.output.trim().to_string();
        if let Some(warning) = outcome.warning.clone() {
            if !combined.is_empty() {
                combined.push_str("\n\n");
            }
            combined.push_str(&warning);
        }
        if !outcome.change_id_preserved {
            // The amend exists but pushing it would open a different Change:
            // stop here and tell the user exactly what happened.
            task.report(4, Some(4), Some(&t!("change_id_lost_not_pushed")));
            drop(task);
            self.update_status_item(ctx);
            let message = if new_id_flow {
                t!("amended_but_hook_did_not_generate_new_change", old_short = old_short, short = short)
            } else {
                t!("amended_but_change_id_commit_message_was_lost", old_short = old_short, short = short)
            };
            return PushResult {
                op: "push-result",
                id: req.id,
                ok: false,
                error: Some(message.clone()),
                summary: message,
                output: clip_output(&combined),
                links: Vec::new(),
                command,
                exit_code: None,
                duration_ms: now_ms().saturating_sub(started),
                destination,
                refspec: Some(spec),
                committed: true,
                commit_hash: Some(outcome.hash),
                amended: true,
            };
        }
        task.report(2, Some(4), Some(&t!("amend_done_pushing_gerrit")));
        drop(task);
        let meta = PushFlowMeta {
            req_id: req.id,
            form: form.clone(),
            repo: repo.clone(),
            remote: remote.clone(),
            branch: built.branch.clone(),
            source: "HEAD".into(),
            destination: built.destination.clone(),
            spec: spec.clone(),
            command: command.clone(),
            started,
            flow: PushFlowKind::AmendPush {
                new_id_flow,
                short: outcome.short_hash.clone(),
                amend_output: outcome.output.clone(),
                warning: outcome.warning.clone(),
                file_count: outcome.file_count,
                hash: outcome.hash.clone(),
            },
        };
        self.launch_push(meta, ctx)
    }

    // ---- detached push jobs (API 1.26 tasks.begin-detached + process.start) ----

    /// Starts a detached push job (or finishes synchronously in tests / when a
    /// detached task cannot be created). When pending it sets `launch_deferred`
    /// and returns a placeholder that the caller must not deliver.
    fn launch_push(&mut self, meta: PushFlowMeta, ctx: &Invocation) -> PushResult {
        let seq = self.next_job_seq;
        self.next_job_seq = seq.wrapping_add(1);
        let job_id = format!("gerrit-push-{seq}");
        let timer_id = format!("{JOB_TIMER_PREFIX}{seq}");
        let title = push_job_title(&meta.flow);
        let task = match host::begin_detached_task(&job_id, title) {
            Ok(task) => task,
            Err(e) => {
                host::log(LogLevel::Warn, &format!("detached push task unavailable ({e}); pushing in this call"));
                let out = git::push(&meta.repo, &meta.remote, &meta.spec).map_err(|e| e.to_string());
                return self.finish_push_flow(meta, out, ctx);
            }
        };
        task.report(0, Some(1), Some(&t!("pushing_gerrit")));
        match start_push_process(&meta) {
            Ok(jobs::Started::Done(out)) => {
                task.report(1, Some(1), Some(&t!("push_finished")));
                drop(task);
                self.finish_push_flow(meta, out, ctx)
            }
            Err(e) => {
                drop(task);
                self.finish_push_flow(meta, Err(e), ctx)
            }
            Ok(jobs::Started::Running(process)) => {
                if let Err(e) = host::schedule(&timer_id, jobs::JOB_POLL_MS) {
                    let mut process = process;
                    let _ = process.killed_output();
                    drop(task);
                    return self.finish_push_flow(meta, Err(format!("cannot schedule push poll timer: {e}")), ctx);
                }
                let started = meta.started;
                let id = meta.req_id;
                let window_key = invocation_window_key(ctx);
                self.push_jobs.push(PushJob { job_id, timer_id, task, process, meta, window_key, cancel_requested: false });
                self.launch_deferred = true;
                deferred_push_result(id, started)
            }
        }
    }

    /// Builds the final push result once the git push child finished (or failed
    /// to run), saves prefs and refreshes the status bar.
    fn finish_push_flow(
        &mut self,
        meta: PushFlowMeta,
        pushed: Result<openidea_plugin::ProcessOutput, String>,
        ctx: &Invocation,
    ) -> PushResult {
        let PushFlowMeta { req_id, form, repo, remote, branch, source, destination, spec, command, started, flow } = meta;
        self.save_prefs_from_form(&form);
        self.update_status_item(ctx);
        let duration_ms = now_ms().saturating_sub(started);
        let destination = Some(destination);
        let refspec = Some(spec);
        match flow {
            PushFlowKind::Push { new_id, new_id_hash } => match pushed {
                Ok(out) => {
                    let ok = out.status == Some(0);
                    let output = compose_output(&out.stdout, &out.stderr);
                    let links = extract_links(&output);
                    let error = if ok { None } else { Some(friendly_error(&output)) };
                    if !ok {
                        maybe_post_closed_change(req_id, &repo, &remote, &source, &output, &branch);
                    }
                    let summary = if ok {
                        if new_id {
                            t!("rewrote_change_id_pushed_new_change")
                        } else if links.is_empty() {
                            t!("push_finished")
                        } else {
                            t!("pushed_successfully_created_updated_change_s", p0 = links.len())
                        }
                    } else {
                        error.clone().unwrap_or_else(|| t!("push_failed"))
                    };
                    PushResult {
                        op: "push-result",
                        id: req_id,
                        ok,
                        error,
                        summary,
                        output,
                        links,
                        command,
                        exit_code: out.status,
                        duration_ms,
                        destination,
                        refspec,
                        committed: new_id,
                        commit_hash: new_id_hash,
                        amended: new_id,
                    }
                }
                Err(e) => failed_result(req_id, t!("failed_run_git_push", e = e), command, destination, refspec, started),
            },
            PushFlowKind::CommitPush { short, commit_output, warning, hash } => {
                let combined = join_output_warning(&commit_output, &warning);
                match pushed {
                    Ok(out) => {
                        let ok = out.status == Some(0);
                        let push_output = compose_output(&out.stdout, &out.stderr);
                        let mut combined_all = combined;
                        if !push_output.is_empty() {
                            if !combined_all.is_empty() {
                                combined_all.push_str("\n\n");
                            }
                            combined_all.push_str(&push_output);
                        }
                        let output = clip_output(&combined_all);
                        let links = extract_links(&output);
                        let error = if ok { None } else { Some(friendly_error(&output)) };
                        if !ok {
                            maybe_post_closed_change(req_id, &repo, &remote, "HEAD", &output, &branch);
                        }
                        let summary = if ok {
                            if links.is_empty() {
                                t!("committed_pushed_gerrit", short = short)
                            } else {
                                t!("committed_pushed_successfully_created_updated_change_s", short = short, p0 = links.len())
                            }
                        } else {
                            t!("committed_but_push_failed", short = short, p0 = error.clone().unwrap_or_default())
                        };
                        PushResult {
                            op: "push-result",
                            id: req_id,
                            ok,
                            error,
                            summary,
                            output,
                            links,
                            command,
                            exit_code: out.status,
                            duration_ms,
                            destination,
                            refspec,
                            committed: true,
                            commit_hash: Some(hash),
                            amended: false,
                        }
                    }
                    Err(e) => {
                        let message = t!("committed_but_running_git_push_failed", short = short, e = e);
                        PushResult {
                            op: "push-result",
                            id: req_id,
                            ok: false,
                            error: Some(message.clone()),
                            summary: message,
                            output: clip_output(&combined),
                            links: Vec::new(),
                            command,
                            exit_code: None,
                            duration_ms,
                            destination,
                            refspec,
                            committed: true,
                            commit_hash: Some(hash),
                            amended: false,
                        }
                    }
                }
            }
            PushFlowKind::AmendPush { new_id_flow, short, amend_output, warning, file_count, hash } => {
                let combined = join_output_warning(&amend_output, &warning);
                match pushed {
                    Ok(out) => {
                        let ok = out.status == Some(0);
                        let push_output = compose_output(&out.stdout, &out.stderr);
                        let mut combined_all = combined;
                        if !push_output.is_empty() {
                            if !combined_all.is_empty() {
                                combined_all.push_str("\n\n");
                            }
                            combined_all.push_str(&push_output);
                        }
                        let output = clip_output(&combined_all);
                        let links = extract_links(&output);
                        let error = if ok { None } else { Some(friendly_error(&output)) };
                        if !ok {
                            maybe_post_closed_change(req_id, &repo, &remote, "HEAD", &output, &branch);
                        }
                        let summary = if ok {
                            if new_id_flow {
                                t!("rewrote_change_id_amended_file_s_folded_pushed", short = short, p0 = file_count)
                            } else if links.is_empty() {
                                t!("amended_file_s_folded_pushed_gerrit", short = short, p0 = file_count)
                            } else {
                                t!("amended_file_s_folded_pushed_successfully_updated_change", short = short, p0 = file_count, p1 = links.len())
                            }
                        } else {
                            t!("amended_but_push_failed", short = short, p0 = error.clone().unwrap_or_default())
                        };
                        PushResult {
                            op: "push-result",
                            id: req_id,
                            ok,
                            error,
                            summary,
                            output,
                            links,
                            command,
                            exit_code: out.status,
                            duration_ms,
                            destination,
                            refspec,
                            committed: true,
                            commit_hash: Some(hash),
                            amended: true,
                        }
                    }
                    Err(e) => {
                        let message = t!("amended_but_running_git_push_failed", short = short, e = e);
                        PushResult {
                            op: "push-result",
                            id: req_id,
                            ok: false,
                            error: Some(message.clone()),
                            summary: message,
                            output: clip_output(&combined),
                            links: Vec::new(),
                            command,
                            exit_code: None,
                            duration_ms,
                            destination,
                            refspec,
                            committed: true,
                            commit_hash: Some(hash),
                            amended: true,
                        }
                    }
                }
            }
        }
    }

    /// Cancels a detached push: kills its child and reports the cancel result.
    fn finish_cancelled_push(&mut self, meta: &PushFlowMeta, partial: openidea_plugin::ProcessOutput, ctx: &Invocation) -> PushResult {
        self.save_prefs_from_form(&meta.form);
        self.update_status_item(ctx);
        let partial_output = compose_output(&partial.stdout, &partial.stderr);
        let (message, committed, amended, commit_hash, base) = match &meta.flow {
            PushFlowKind::Push { new_id, new_id_hash } => (
                t!("push_cancelled"),
                *new_id,
                *new_id,
                new_id_hash.clone(),
                String::new(),
            ),
            PushFlowKind::CommitPush { short, commit_output, warning, hash } => (
                t!("committed_but_push_cancelled", short = short),
                true,
                false,
                Some(hash.clone()),
                join_output_warning(commit_output, warning),
            ),
            PushFlowKind::AmendPush { short, amend_output, warning, hash, .. } => (
                t!("amended_but_push_cancelled", short = short),
                true,
                true,
                Some(hash.clone()),
                join_output_warning(amend_output, warning),
            ),
        };
        let mut output = base;
        if !partial_output.is_empty() {
            if !output.is_empty() {
                output.push_str("\n\n");
            }
            output.push_str(&partial_output);
        }
        PushResult {
            op: "push-result",
            id: meta.req_id,
            ok: false,
            error: Some(message.clone()),
            summary: message,
            output: clip_output(&output),
            links: Vec::new(),
            command: meta.command.clone(),
            exit_code: None,
            duration_ms: now_ms().saturating_sub(meta.started),
            destination: Some(meta.destination.clone()),
            refspec: Some(meta.spec.clone()),
            committed,
            commit_hash,
            amended,
        }
    }

    /// Polls one detached push job from its timer event; reschedules while the
    /// child still runs, finishes (or cancels) when it ends.
    fn poll_push_job(&mut self, timer_id: &str, ctx: &Invocation) {
        let Some(pos) = self.push_jobs.iter().position(|job| job.timer_id == timer_id) else { return; };
        // Do not poll when the call is nearly over: return and retry on a later
        // timer event instead of letting the host interrupt the plugin.
        if jobs::call_budget_ms() < jobs::POLL_SLICE_MS + 120 {
            let _ = host::schedule(timer_id, jobs::JOB_POLL_MS);
            return;
        }
        if self.push_jobs[pos].cancel_requested || self.push_jobs[pos].task.is_cancelled() {
            let PushJob { timer_id, task, mut process, meta, .. } = self.push_jobs.remove(pos);
            let _ = host::cancel_schedule(&timer_id);
            let partial = process.killed_output();
            let result = self.finish_cancelled_push(&meta, partial, ctx);
            drop(task);
            drop(process);
            deliver_push_result(&result);
            return;
        }
        let polled = self.push_jobs[pos].process.poll();
        match polled {
            Ok(jobs::Poll::Running) => {
                let _ = host::schedule(timer_id, jobs::JOB_POLL_MS);
            }
            Ok(jobs::Poll::Done(out)) => {
                let PushJob { timer_id, task, meta, .. } = self.push_jobs.remove(pos);
                let _ = host::cancel_schedule(&timer_id);
                let result = self.finish_push_flow(meta, Ok(out), ctx);
                drop(task);
                deliver_push_result(&result);
            }
            Err(e) => {
                let PushJob { timer_id, task, meta, .. } = self.push_jobs.remove(pos);
                let _ = host::cancel_schedule(&timer_id);
                let result = self.finish_push_flow(meta, Err(e), ctx);
                drop(task);
                deliver_push_result(&result);
            }
        }
    }

    /// Handles the host's `task-cancelled` event for a detached push task.
    fn cancel_push_job(&mut self, job_id: &str, ctx: &Invocation) {
        let Some(pos) = self.push_jobs.iter().position(|job| job.job_id == job_id) else { return; };
        let PushJob { timer_id, task, mut process, meta, .. } = self.push_jobs.remove(pos);
        let _ = host::cancel_schedule(&timer_id);
        let partial = process.killed_output();
        let result = self.finish_cancelled_push(&meta, partial, ctx);
        drop(task);
        drop(process);
        deliver_push_result(&result);
    }

    /// Drops every job whose window/project closed (the host ends its child and
    /// task too; this just keeps the job registry in sync).
    fn drop_jobs_for_root(&mut self, root: &str) {
        let key = root_key(root);
        let mut kept = Vec::new();
        for job in self.push_jobs.drain(..) {
            if job.window_key.as_deref() == Some(key.as_str()) {
                let _ = host::cancel_schedule(&job.timer_id);
                drop(job);
            } else {
                kept.push(job);
            }
        }
        self.push_jobs = kept;
    }

    /// Dry-run precheck: local commit facts plus the server state of every
    /// pushed Change-Id over the remote's SSH channel. Degrades to local-only
    /// (`server.available = false`) when SSH is unavailable; the page decides
    /// what to gate, the precheck itself never rewrites anything.
    fn precheck_response(&mut self, req: &PushReq, ctx: &Invocation) -> serde_json::Value {
        let fail = |message: String| serde_json::json!({ "op": "precheck-result", "id": req.id, "ok": false, "error": message });
        let form = &req.form;
        if !self.precheck_enabled() {
            return serde_json::json!({
                "op": "precheck-result", "id": req.id, "ok": true,
                "server": { "available": false, "reason": t!("precheck_turned_off_review_settings") },
                "commits": [],
            });
        }
        // The git reads below spawn children before the SSH query; give the whole
        // call the background budget so a slow host spawn cannot trap at 5 s.
        let task = host::begin_task(&t!("gerrit_precheck"), true);
        if let Err(message) = self.ensure_git_ready(ctx) {
            return fail(message);
        }
        if let Err(message) = self.ensure_call_budget() {
            return fail(message);
        }
        let built = match gerrit::build_ref(form) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        let repo = normalize_root(&form.repo);
        let remote = form.remote.trim().to_string();
        if repo.is_empty() {
            return fail(t!("select_repository"));
        }
        if remote.is_empty() {
            return fail(t!("select_remote"));
        }
        let Some(project) = ctx.project() else {
            return fail(t!("no_project_open"));
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, &repo)) {
            return fail(t!("selected_repository_not_current_project_precheck_was_refused"));
        }
        let remotes = git::remotes(&repo).unwrap_or_default();
        if !remotes.iter().any(|r| r.name == remote) {
            return fail(t!("remote_does_not_exist", remote = remote));
        }
        let url = remote_url_of(&remotes, &remote);
        let kind = self.remote_kind(&repo, &url, true);
        if kind == RemoteKind::NotGerrit {
            return fail(probe::not_gerrit_reason(&remote, &url));
        }
        let tip = match gerrit::parse_tip(form.tip.as_deref()) {
            Ok(t) => t,
            Err(e) => return fail(e),
        };
        let ssh_remote = precheck::parse_ssh_target(&url).is_some();
        // Only a confirmed Gerrit over SSH can be prechecked: an HTTP remote
        // has no SSH query channel, and an unconfirmed remote (probe failed or
        // timed out) skips both the implicit fetch and the query instead of
        // stalling on an unreachable server. Auto-fetch runs before the base
        // is read; a fetch that moves <remote>/<target> is reported as
        // baseChanged so the page reloads the commit list.
        let queryable = ssh_remote && kind == RemoteKind::Gerrit;
        let ssh_blocked = if queryable { self.ssh_blocked_reason(ctx) } else { None };
        let base_before = git::base_commit(&repo, &remote, &built.branch);
        let fetch_note = if queryable { self.auto_fetch(&repo, &remote, &built.branch) } else { None };
        let base = match &fetch_note {
            Some(n) if n.ok => git::base_commit(&repo, &remote, &built.branch),
            _ => base_before.clone(),
        };
        let base_changed = base != base_before;
        let commits = match git::log_commits(&repo, base.as_deref(), 100) {
            Ok(c) => c,
            Err(e) => return fail(e.to_string()),
        };
        // Precheck every listed commit; the page gates by its included range,
        // so a tip change does not need another server round trip.
        let _ = &tip;
        let ids: Vec<String> = commits.iter().filter_map(|c| c.change_id.clone()).collect();
        let mut progress = |m: &str| {
            task.report(0, Some(1), Some(m));
            !task.is_cancelled()
        };
        let (queried, reason): (Option<Vec<precheck::ChangeInfo>>, Option<String>) = if !ssh_remote {
            (None, Some(t!("remote_not_ssh_address_gerrit_server_status_cannot")))
        } else if !queryable {
            (None, Some(t!("remote_unconfirmed_skip_gerrit_query")))
        } else if let Some(reason) = ssh_blocked {
            (None, Some(reason))
        } else if ids.is_empty() {
            (Some(Vec::new()), None)
        } else {
            match precheck::query_changes(&url, &ids, &mut progress) {
                Ok(list) => (Some(list), None),
                Err(e) => (None, Some(e)),
            }
        };
        task.report(1, Some(1), Some(&t!("precheck_finished")));
        drop(task);
        let mut out = Vec::new();
        for c in &commits {
            let (verdict, info) = match &c.change_id {
                None => ("no-change-id", None),
                Some(id) => match &queried {
                    None => ("unchecked", None),
                    Some(list) => {
                        let ch = precheck::find_for_target(list, id, &built.branch);
                        (precheck::verdict(ch, &c.hash, &built.branch), ch)
                    }
                },
            };
            out.push(PrecheckCommit {
                hash: c.hash.clone(),
                short_hash: c.short_hash.clone(),
                subject: c.subject.clone(),
                change_id: c.change_id.clone(),
                verdict: verdict.to_string(),
                status: info.map(|i| i.status.clone()),
                number: info.map(|i| i.number),
                url: info.map(|i| i.url.clone()).filter(|u| !u.is_empty()),
                branch: info.map(|i| i.branch.clone()).filter(|b| !b.is_empty()),
                patch_set: info.map(|i| i.patch_set).filter(|p| *p > 0),
            });
        }
        serde_json::json!({
            "op": "precheck-result",
            "id": req.id,
            "ok": true,
            "server": { "available": queried.is_some(), "reason": reason },
            "target": built.branch,
            "fetch": fetch_note,
            "baseChanged": base_changed,
            "commits": out,
        })
    }
}

/// One commit's precheck verdict for the dialog.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PrecheckCommit {
    hash: String,
    short_hash: String,
    subject: String,
    change_id: Option<String>,
    /// new | update | noop | merged | abandoned | branch-mismatch | no-change-id | unchecked
    verdict: String,
    /// Server status of the queried change (NEW / MERGED / ABANDONED …); None
    /// when no change matched or the server was unavailable. Same field name
    /// as the closed-change payload so one label path serves both messages.
    status: Option<String>,
    number: Option<u64>,
    url: Option<String>,
    branch: Option<String>,
    patch_set: Option<u32>,
}

/// When a push failed because the change is closed, look up which change it
/// was and tell the page so it can offer the one-click recovery. Best effort:
/// any failure here simply leaves the plain error message.
fn maybe_post_closed_change(id: u64, repo: &str, remote: &str, source: &str, output: &str, branch: &str) {
    if !output.to_lowercase().contains("closed") {
        return;
    }
    let Some(cid) = git::message_of(repo, source).and_then(|m| git::change_id_of(&m)) else { return };
    let url = remote_url_of(&git::remotes(repo).unwrap_or_default(), remote);
    let Ok(list) = precheck::query_changes(&url, &[cid.clone()], &mut |_| true) else { return };
    if let Some(c) = precheck::find_for_target(&list, &cid, branch) {
        if matches!(c.status.as_str(), "ABANDONED" | "MERGED") {
            post(serde_json::json!({ "op": "closed-change", "id": id, "change": c }));
        }
    }
}

/// Gate message for required review fields left empty: name every missing
/// field so the user knows exactly what to fill before pushing again.
fn required_gate_message(missing: &[String]) -> String {
    let sep = t!("list_separator");
    t!("required_review_fields_are_empty_fill_them_before", p0 = missing.join(&sep))
}

fn failed_result(
    id: u64,
    message: String,
    command: String,
    destination: Option<String>,
    refspec: Option<String>,
    started: u64,
) -> PushResult {
    PushResult {
        op: "push-result",
        id,
        ok: false,
        error: Some(message.clone()),
        summary: message,
        output: String::new(),
        links: Vec::new(),
        command,
        exit_code: None,
        duration_ms: now_ms().saturating_sub(started),
        destination,
        refspec,
        committed: false,
        commit_hash: None,
        amended: false,
    }
}

/// Placeholder returned by a push handler whose git push now runs as a
/// detached job: the caller must not post or notify it; the poll timer posts
/// the real result later.
fn deferred_push_result(id: u64, started: u64) -> PushResult {
    PushResult {
        op: "push-result",
        id,
        ok: false,
        error: None,
        summary: String::new(),
        output: String::new(),
        links: Vec::new(),
        command: String::new(),
        exit_code: None,
        duration_ms: now_ms().saturating_sub(started),
        destination: None,
        refspec: None,
        committed: false,
        commit_hash: None,
        amended: false,
    }
}

/// Tell the user the push landed even after the dialog closes: a success
/// notification carries the Change links as buttons. Failures stay in the
/// dialog, which is still open showing the error and the raw output.
fn notify_push_result(result: &PushResult) {
    if !result.ok {
        return;
    }
    if result.links.is_empty() {
        host::notify(NotificationLevel::Info, &t!("gerrit_push_finished"), &result.summary);
        return;
    }
    let open_label = match result.links.len() {
        1 => t!("open_change"),
        n if n <= OPEN_LINKS_LIMIT => t!("open_all_changes", n = n),
        n => t!("open_first_changes", OPEN_LINKS_LIMIT = OPEN_LINKS_LIMIT, n = n),
    };
    let copy_label = if result.links.len() == 1 {
        t!("copy_link")
    } else {
        t!("copy_all_links")
    };
    let open_arg = result.links.iter().take(OPEN_LINKS_LIMIT).map(String::as_str).collect::<Vec<_>>().join("\n");
    let actions = [
        NotificationAction::new(open_label, "open-change").argument(open_arg),
        NotificationAction::new(copy_label, "copy-change-link").argument(result.links.join("\n")),
    ];
    let title = if result.amended {
        t!("gerrit_patch_set_updated")
    } else {
        t!("pushed_gerrit")
    };
    if let Err(e) = host::notify_with_actions(NotificationLevel::Info, &title, &result.summary, &actions) {
        host::log(LogLevel::Warn, &format!("推送成功通知发送失败：{e}"));
    }
}

/// The http(s) links a notification button passed, one per line.
fn change_links_from_arg(arg: Option<&str>) -> Vec<String> {
    arg.unwrap_or("")
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("https://") || l.starts_with("http://"))
        .map(str::to_string)
        .collect()
}

fn preview_response(req: &PreviewReq) -> PreviewResponse {
    let form = &req.form;
    let fail = |message: String| PreviewResponse {
        op: "preview",
        id: req.id,
        destination: None,
        command: None,
        error: Some(message),
    };
    let built = match gerrit::build_ref(form) {
        Ok(b) => b,
        Err(e) => return fail(e),
    };
    let tip = match gerrit::parse_tip(form.tip.as_deref()) {
        Ok(t) => t,
        Err(e) => return fail(e),
    };
    let remote = form.remote.trim();
    if remote.is_empty() {
        return fail(t!("select_remote"));
    }
    if remote.starts_with('-') || remote.chars().any(|c| c.is_whitespace()) {
        return fail(t!("invalid_remote_name"));
    }
    let source = tip.unwrap_or_else(|| "HEAD".into());
    let command = gerrit::command_preview(remote, &source, &built.destination);
    PreviewResponse {
        op: "preview",
        id: req.id,
        destination: Some(built.destination),
        command: Some(command),
        error: None,
    }
}

fn discover_repos(project: &openidea_plugin::Project, project_root: &str) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    let mut add = |path: String| {
        let path = normalize_root(&path);
        if path.is_empty() {
            return;
        }
        if !roots.iter().any(|r| same_root(r, &path)) {
            roots.push(path);
        }
    };
    if let Ok(vcs_roots) = project.vcs_roots() {
        for root in vcs_roots {
            add(root);
        }
    }
    if !project_root.trim().is_empty() {
        if let Some(top) = git::toplevel(project_root) {
            add(top);
        }
    }
    roots.sort();
    roots
}

/// Repository roots for the status bar. Uses only the host's mapped roots
/// (vcs_roots, cached with the project) -- unlike discover_repos, no
/// git rev-parse --show-toplevel subprocess per refresh.
fn status_repos(project: &openidea_plugin::Project, project_root: &str) -> Vec<String> {
    let mut roots: Vec<String> = Vec::new();
    if let Ok(vcs_roots) = project.vcs_roots() {
        for root in vcs_roots {
            let path = normalize_root(&root);
            if !path.is_empty() && !roots.iter().any(|r| same_root(r, &path)) {
                roots.push(path);
            }
        }
    }
    roots.sort();
    // Empty means the host has no mapped roots yet (or no vcs.read result):
    // fall back to the old discovery so behavior is unchanged in that case.
    if roots.is_empty() {
        return discover_repos(project, project_root);
    }
    roots
}

/// Push URL of a remote, falling back to its fetch URL.
fn remote_url_of(remotes: &[RemoteInfo], name: &str) -> String {
    remotes
        .iter()
        .find(|r| r.name == name)
        .map(|r| if !r.push_url.trim().is_empty() { r.push_url.clone() } else { r.fetch_url.clone() })
        .unwrap_or_default()
}

fn choose_remote(remotes: &[RemoteInfo], override_name: &str, last: &str) -> String {
    let has = |name: &str| remotes.iter().any(|r| r.name == name);
    let trimmed = override_name.trim();
    if !trimmed.is_empty() && has(trimmed) {
        return trimmed.to_string();
    }
    let trimmed = last.trim();
    if !trimmed.is_empty() && has(trimmed) {
        return trimmed.to_string();
    }
    for name in ["origin", "gerrit"] {
        if has(name) {
            return name.to_string();
        }
    }
    remotes.first().map(|r| r.name.clone()).unwrap_or_default()
}

/// `choose_remote` for the push window and status bar: when no explicit remote
/// is requested, a remembered remote that was probed as non-Gerrit
/// (for example a `gitlab` remote saved before it was recognized) never
/// becomes the default — the first pushable remote in the usual preference
/// order wins. An explicit choice is honored so the window can show its
/// blocked state. Repositories whose remotes are all non-Gerrit keep the
/// original choice (and stay blocked).
fn choose_pushable_remote(
    remotes: &[RemoteInfo],
    override_name: &str,
    last: &str,
    kind_of: &mut dyn FnMut(&str) -> RemoteKind,
) -> String {
    let chosen = choose_remote(remotes, override_name, last);
    if !override_name.trim().is_empty() {
        return chosen;
    }
    if kind_of(&remote_url_of(remotes, &chosen)) != RemoteKind::NotGerrit {
        return chosen;
    }
    let pushable: Vec<RemoteInfo> = remotes
        .iter()
        .take(MAX_CANDIDATE_REMOTES)
        .filter(|r| kind_of(&remote_url_of(remotes, &r.name)) != RemoteKind::NotGerrit)
        .cloned()
        .collect();
    if pushable.is_empty() {
        chosen
    } else {
        choose_remote(&pushable, "", last)
    }
}

/// The target branch defaults to the branch the repository is currently on
/// (so `feature-6.7` pushes to `refs/for/feature-6.7`). A detached HEAD falls
/// back to `master`; user input always wins.
fn choose_target(override_target: &str, current_branch: &str) -> String {
    let typed = override_target.trim();
    if !typed.is_empty() {
        return gerrit::normalize_target(typed).unwrap_or_else(|_| typed.to_string());
    }
    let branch = current_branch.trim();
    if !branch.is_empty() && branch != "HEAD" {
        return gerrit::normalize_target(branch).unwrap_or_else(|_| branch.to_string());
    }
    "master".to_string()
}

/// Suggests how to install the Gerrit `commit-msg` hook that adds Change-Id.
///
/// The URL comes from the repository's own `git config`, and the hint is only a
/// copyable command for the user's shell: anything that would need quoting makes
/// it empty rather than offer a command that breaks or misleads.
fn shell_safe(token: &str) -> bool {
    !token.is_empty()
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | '%' | '+' | '~'))
}

pub fn hook_hint(url: &str) -> String {
    let url = url.trim();
    if url.is_empty() {
        return String::new();
    }
    if let Some(rest) = url.strip_prefix("ssh://") {
        let authority = rest.split('/').next().unwrap_or(rest);
        let (userinfo, hostport) = match authority.rsplit_once('@') {
            Some((u, h)) => (Some(u), h),
            None => (None, authority),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p),
            _ => (hostport, "29418"),
        };
        let destination = match userinfo {
            Some(u) if !u.is_empty() => format!("{u}@{host}"),
            _ => host.to_string(),
        };
        if !shell_safe(&destination) || !shell_safe(port) {
            return String::new();
        }
        return format!("scp -p -P {port} {destination}:hooks/commit-msg .git/hooks/");
    }
    for (scheme, rest) in [("https", "https://"), ("http", "http://")] {
        if let Some(after) = url.strip_prefix(rest) {
            let host = after.split('/').next().unwrap_or(after);
            if !shell_safe(host) {
                return String::new();
            }
            return format!("curl -Lo .git/hooks/commit-msg {scheme}://{host}/tools/hooks/commit-msg");
        }
    }
    // scp-like syntax: user@host:path
    if let Some((left, _path)) = url.split_once(':') {
        if left.contains('@') && !left.contains('/') {
            if let Some((user, host)) = left.rsplit_once('@') {
                if !shell_safe(user) || !shell_safe(host) {
                    return String::new();
                }
                return format!("scp -p -P 29418 {user}@{host}:hooks/commit-msg .git/hooks/");
            }
        }
    }
    String::new()
}

fn compose_output(stdout: &str, stderr: &str) -> String {
    let mut out = String::new();
    let o = stdout.trim();
    let e = stderr.trim();
    if !o.is_empty() {
        out.push_str(o);
    }
    if !e.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(e);
    }
    // A remote URL with embedded credentials must not come back through git's
    // own error text ("unable to access 'https://user:secret@host/…'"): mask it.
    let out = probe::redact_urls(&out);
    const MAX: usize = 20_000;
    if out.chars().count() > MAX {
        let mut cut: String = out.chars().take(MAX).collect();
        cut.push_str(&t!("output_too_long_truncated"));
        return cut;
    }
    out
}

fn clip_output(text: &str) -> String {
    const MAX: usize = 20_000;
    // Credentials embedded in a remote URL must not reach the page through
    // any git output path (commit/amend/push), whichever one produced it.
    let trimmed = probe::redact_urls(text.trim());
    if trimmed.chars().count() > MAX {
        let mut cut: String = trimmed.chars().take(MAX).collect();
        cut.push_str(&t!("output_too_long_truncated"));
        cut
    } else {
        trimmed.to_string()
    }
}

fn extract_links(text: &str) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    for raw in text.split_whitespace() {
        let token = raw.trim_matches(|c: char| matches!(c, '<' | '>' | '(' | ')' | '[' | ']' | ',' | ';' | '"' | '\'' | '.'));
        if (token.starts_with("https://") || token.starts_with("http://")) && token.len() > 8 {
            if !links.iter().any(|l| l == token) {
                links.push(token.to_string());
            }
            if links.len() >= 50 {
                break;
            }
        }
    }
    links
}

fn friendly_error(text: &str) -> String {
    let lower = text.to_lowercase();
    if lower.contains("missing change-id") || (lower.contains("change-id") && lower.contains("missing")) {
        return t!("commit_has_no_change_id_so_gerrit_rejected");
    }
    if lower.contains("no new changes") {
        return t!("no_new_change_was_created_commit_identical_existing");
    }
    if lower.contains("permission denied")
        || lower.contains("not authorized")
        || lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
    {
        return t!("authentication_failed_you_lack_push_permission_check_your");
    }
    if lower.contains("is closed") || lower.contains("[change closed]") || lower.contains("change is closed") {
        return t!("target_change_closed_merged_abandoned_its_patch_set");
    }
    if lower.contains("non-fast-forward") || lower.contains("fetch first") {
        return t!("push_was_rejected_because_remote_has_new_commits");
    }
    if lower.contains("does not appear to be a git repository")
        || lower.contains("could not read from remote repository")
    {
        return t!("cannot_access_remote_repository_check_remote_url_network");
    }
    t!("push_failed_see_output_below")
}

impl Plugin for GerritPush {
    fn activate(&mut self, ctx: &Context) -> Result<(), Error> {
        if ctx.has("events") {
            let _ = host::subscribe(EventKind::VcsChanged);
            // Focus switches and restored/opened editors: refresh this window's
            // own count so parallel project windows never show each other's.
            let _ = host::subscribe(EventKind::EditorFocused);
            let _ = host::subscribe(EventKind::FileOpened);
            // The caret is a one-shot initialization signal per window: it
            // starts a window's chain once, then stays quiet (handle_events).
            let _ = host::subscribe(EventKind::CaretMoved);
            let _ = host::subscribe(EventKind::FileSaved);
            let _ = host::subscribe(EventKind::FilesChanged);
            // Forget closed windows so reopening initializes them again.
            let _ = host::subscribe(EventKind::ProjectClosed);
        }
        // If activation happens inside a window context, start this window's
        // poll chain immediately: the timer carries this window, so the count
        // appears without waiting for any event or dialog.
        if host::set_window_status_item(STATUS_ITEM, &plain_item(&t!("click_open_gerrit_push_window"))).is_ok() {
            host::log(LogLevel::Info, "activate window-bound; poll chain armed");
            let _ = host::schedule(STATUS_POLL_TIMER, 1000);
            return Ok(());
        }
        // Windowless activation cannot know the focused window: leave the
        // global item neutral ("normal state") for untouched windows. The
        // current window initializes on its first focus/caret signal, other
        // windows when the user switches to them.
        host::set_status_item(STATUS_ITEM, &plain_item(&t!("click_open_gerrit_push_window")));
        host::log(LogLevel::Info, "activate windowless; global item neutral");
        Ok(())
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        for event in events {
            host::log(LogLevel::Info, &format!("event {event:?}"));
            match event {
                // Commit / checkout / fetch: coalesce bursts into one refresh.
                // Window focus / opened files refresh the same way, so switching
                // between project windows corrects the count without a dialog.
                Event::VcsChanged(_) | Event::EditorFocused(_) | Event::FileOpened(_) => {
                    let _ = host::schedule(STATUS_TIMER, STATUS_DEBOUNCE_MS);
                }
                // The caret only initializes a window that has no count yet;
                // afterwards ordinary cursor movement must not re-run git
                // reads. It arrives as an Other kind, like save/disk activity.
                Event::Other { kind, .. } if kind.as_str() == "caret-moved" => {
                    if let Some(key) = invocation_window_key(ctx) {
                        if !self.initialized_roots.contains(&key) {
                            let _ = host::schedule(STATUS_TIMER, STATUS_DEBOUNCE_MS);
                        }
                    }
                }
                // Saving and on-disk changes stay real refresh signals.
                Event::Other { kind, .. } if matches!(kind.as_str(), "file-saved" | "files-changed") => {
                    let _ = host::schedule(STATUS_TIMER, STATUS_DEBOUNCE_MS);
                }
                // The precheck switch lives in Settings › Plugins: tell an open
                // dialog right away so its row and panels follow without reopen.
                Event::Other { kind, .. } if kind.as_str() == "settings-changed" => {
                    let required = self.required_fields();
                    host::log(LogLevel::Info, &format!("settings-changed: precheck={} required={:?}", self.precheck_enabled(), required));
                    post(serde_json::json!({
                        "op": "settings-changed",
                        "precheck": self.precheck_enabled(),
                        "autoFetch": self.auto_fetch_enabled(),
                        "required": required,
                        "lang": i18n::web_lang()
                    }));
                    // A changed language also alters the status bar tooltip: refresh it
                    // now instead of waiting for the next VCS event or poll timer.
                    let _ = host::schedule(STATUS_TIMER, STATUS_DEBOUNCE_MS);
                }
                // A closed window forgets its initialization: the next open
                // initializes it again on the first focus/caret signal.
                Event::ProjectClosed(root) => {
                    self.initialized_roots.remove(&root_key(root));
                    self.drop_jobs_for_root(root);
                }
                Event::Timer(id) if id == STATUS_TIMER => self.update_status_item(ctx),
                Event::Timer(id) if id == STATUS_POLL_TIMER => self.update_status_item(ctx),
                Event::Timer(id) if id.starts_with(JOB_TIMER_PREFIX) => self.poll_push_job(id, ctx),
                // A detached task's status-bar Cancel: kill the child and report.
                Event::Other { kind, data } if kind.as_str() == "task-cancelled" => {
                    let id = serde_json::from_str::<String>(data)
                        .unwrap_or_else(|_| data.trim().trim_matches('"').to_string());
                    self.cancel_push_job(&id, ctx);
                }
                _ => {}
            }
        }
    }

    fn run_command(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            "open-push" => {
                // reveal_view recreates the dialog webview when it was closed; while the
                // host is busy after a settings change that can exceed the 5 s command
                // budget, so borrow the background budget like the ready handler does.
                let _task = host::begin_task(&t!("gerrit_status_refresh"), false);
                if ctx.project().is_none() {
                    return Err(Error::Failed(t!("open_project_first")));
                }
                self.pending = None;
                self.pending_head = None;
                host::log(LogLevel::Info, "open-push: revealing dialog");
                host::reveal_view(VIEW)?;
                // When the dialog was already open, reveal does nothing; ask it to
                // reload the repository state so the window reflects the current branch.
                let _ = host::post_view_message(VIEW, "{\"op\":\"reload\"}");
                host::log(LogLevel::Info, "open-push: dialog revealed");
                Ok(None)
            }
            "commit-and-push" => {
                if ctx.project().is_none() {
                    return Err(Error::Failed(t!("open_project_first")));
                }
                self.pending = None;
                let draft = match host::pending_commit() {
                    Ok(Some(draft)) => draft,
                    Ok(None) => {
                        return Err(Error::Failed(
                            t!("there_are_no_pending_changes_commit_check_files"),
                        ))
                    }
                    Err(e) => {
                        return Err(Error::Failed(t!("cannot_read_pending_changes_commit_window_run_commit", e = e)))
                    }
                };
                if draft.changes.is_empty() && !draft.amend {
                    return Err(Error::Failed(t!("no_changes_are_checked_commit_window_check_files")));
                }
                if draft.message.trim().is_empty() && !draft.amend {
                    return Err(Error::Failed(t!("fill_commit_message_commit_window_first_then_click")));
                }
                let mut roots: Vec<String> = Vec::new();
                for change in &draft.changes {
                    let root = normalize_root(&change.repository);
                    if !root.is_empty() && !roots.iter().any(|r| same_root(r, &root)) {
                        roots.push(root);
                    }
                }
                if roots.len() > 1 {
                    let sep = t!("list_separator");
                    return Err(Error::Failed(t!("pending_commit_contains_changes_several_repositories_commit_natively", p0 = roots.join(&sep))));
                }
                // An amend-only draft names no repository; fall back to the single
                // repository the project maps (a sub-directory repo counts), then to
                // the project's own top level, so the HEAD guard still has a baseline.
                let draft_repo = if let Some(first) = roots.first() {
                    first.clone()
                } else {
                    let project_root = ctx.project().and_then(|p| p.root().ok()).unwrap_or_default();
                    let repos = ctx
                        .project()
                        .map(|p| discover_repos(&p, &project_root))
                        .unwrap_or_default();
                    if repos.len() == 1 {
                        repos[0].clone()
                    } else {
                        git::toplevel(&project_root).unwrap_or(project_root)
                    }
                };
                self.pending_head = if draft_repo.is_empty() {
                    None
                } else {
                    git::head_commit(&draft_repo).ok()
                };
                self.pending = Some(draft);
                host::reveal_view(VIEW)?;
                let _ = host::post_view_message(VIEW, "{\"op\":\"reload\"}");
                Ok(None)
            }
            "open-change" => {
                let links = change_links_from_arg(arg);
                if links.is_empty() {
                    return Err(Error::Failed(t!("there_are_no_change_links_open_push_gerrit")));
                }
                let mut opened = 0usize;
                for link in links.iter().take(OPEN_LINKS_LIMIT) {
                    match host::open_url(link) {
                        Ok(()) => opened += 1,
                        Err(e) => host::log(LogLevel::Warn, &format!("打开 {link} 失败：{e}")),
                    }
                }
                if opened == 0 {
                    return Err(Error::Failed(t!("failed_open_change_link_see_ide_log")));
                }
                if links.len() > OPEN_LINKS_LIMIT {
                    host::notify(
                        NotificationLevel::Warning,
                        "Gerrit Change",
                        &t!("opened_first_changes_copy_remaining_push_window", OPEN_LINKS_LIMIT = OPEN_LINKS_LIMIT, p0 = links.len() - OPEN_LINKS_LIMIT),
                    );
                }
                Ok(None)
            }
            "copy-change-link" => {
                let Some(text) = arg.map(str::trim).filter(|t| !t.is_empty()) else {
                    return Err(Error::Failed(t!("there_are_no_change_links_copy_push_gerrit")));
                };
                host::copy_to_clipboard(text)
                    .map_err(|e| Error::Failed(t!("copy_failed_allow_clipboard_permission_settings_plugins", e = e)))?;
                Ok(None)
            }
            other => Err(Error::NotFound(format!("unknown command {other}"))),
        }
    }
}

impl Views for GerritPush {
    fn render(&mut self, view: &str, _viewport: Option<Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        // The window is a dialog rendered by web/index.html; this is only a fallback.
        if view == VIEW {
            let message = t!("gerrit_push_rendered_web_index_html");
            Ok(View::message(&message))
        } else {
            Err(Error::NotFound(view.into()))
        }
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view != VIEW {
            return Ok(());
        }
        if let ViewEvent::Message(text) = event {
            self.handle_message(&text, ctx);
        }
        Ok(())
    }
}

register_plugin!(GerritPush, views);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_matching_follows_path_shape_not_build_target() {
        // Windows-shaped roots match case-insensitively on any host running the test.
        assert!(same_root("D:/Work/Proj", "d:/work/proj"));
        assert!(same_root("D:\\Work\\Proj\\", "d:/work/proj"));
        // POSIX-shaped roots are case-sensitive.
        assert!(!same_root("/work/Proj", "/work/proj"));
        assert!(same_root("/work/proj", "/work/proj/"));
        assert!(!same_root("", "/work/proj"));
    }

    #[test]
    fn extracts_change_links_from_push_output() {
        let text = "remote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/12345 Fix foo [NEW]\nremote:   https://gerrit.example.com/c/team/proj/+/12346 (fix)\n";
        assert_eq!(
            extract_links(text),
            vec![
                "https://gerrit.example.com/c/team/proj/+/12345".to_string(),
                "https://gerrit.example.com/c/team/proj/+/12346".to_string()
            ]
        );
        assert!(extract_links("To ssh://host/repo\n * [new branch] HEAD -> refs/for/master").is_empty());
    }

    #[test]
    fn friendly_errors_cover_common_gerrit_rejections() {
        assert!(friendly_error("! [remote rejected] HEAD -> refs/for/master (missing Change-Id in message footer)").contains("Change-Id"));
        assert!(friendly_error("! [remote rejected] (no new changes)").contains("没有产生新的 Change"));
        assert!(friendly_error("fatal: Authentication failed for 'https://host/'").contains("认证"));
        assert!(friendly_error("something odd").contains("推送失败"));
    }

    #[test]
    fn hook_hints_follow_the_remote_url() {
        assert_eq!(
            hook_hint("ssh://user@gerrit.example.com:29418/team/proj.git"),
            "scp -p -P 29418 user@gerrit.example.com:hooks/commit-msg .git/hooks/"
        );
        assert_eq!(
            hook_hint("https://gerrit.example.com/team/proj"),
            "curl -Lo .git/hooks/commit-msg https://gerrit.example.com/tools/hooks/commit-msg"
        );
        assert_eq!(
            hook_hint("user@gerrit.example.com:team/proj"),
            "scp -p -P 29418 user@gerrit.example.com:hooks/commit-msg .git/hooks/"
        );
        assert_eq!(hook_hint("/local/path/repo.git"), "");
        // A URL with shell metacharacters must not produce a command that breaks.
        assert_eq!(hook_hint("ssh://user name@gerrit.example.com:29418/team/proj.git"), "");
        assert_eq!(hook_hint("https://gerrit example.com/team/proj"), "");
    }

    #[test]
    fn chooses_remote_and_target_defaults() {
        let remotes = vec![
            RemoteInfo { name: "upstream".into(), fetch_url: "u".into(), push_url: "u".into() },
            RemoteInfo { name: "origin".into(), fetch_url: "o".into(), push_url: "o".into() },
        ];
        assert_eq!(choose_remote(&remotes, "upstream", "origin"), "upstream");
        assert_eq!(choose_remote(&remotes, "missing", "origin"), "origin");
        assert_eq!(choose_remote(&remotes, "", ""), "origin");
        let only = vec![RemoteInfo { name: "gerrit".into(), fetch_url: "g".into(), push_url: "g".into() }];
        assert_eq!(choose_remote(&only, "", ""), "gerrit");
        assert_eq!(choose_target("", "feature-6.7"), "feature-6.7");
        assert_eq!(choose_target("", "HEAD"), "master");
        assert_eq!(choose_target("", ""), "master");
        assert_eq!(choose_target("master", "feature-6.7"), "master");
        assert_eq!(choose_target("refs/heads/develop", "feature-6.7"), "develop");
    }

    #[test]
    fn blocked_remote_never_becomes_the_default_but_explicit_choice_is_honored() {
        let remotes = vec![
            RemoteInfo {
                name: "gitlab".into(),
                fetch_url: "ssh://git@gitlab.example.com:9022/team/proj.git".into(),
                push_url: "ssh://git@gitlab.example.com:9022/team/proj.git".into(),
            },
            RemoteInfo {
                name: "origin".into(),
                fetch_url: "ssh://u@gerrit.example.com:29418/team/proj".into(),
                push_url: "ssh://u@gerrit.example.com:29418/team/proj".into(),
            },
        ];
        let blocked = [
            "ssh://git@gitlab.example.com:9022/team/proj.git",
            "https://github.com/a/b.git",
        ];
        let mut kind_of = |url: &str| {
            if blocked.contains(&url) { RemoteKind::NotGerrit } else { RemoteKind::Gerrit }
        };
        // A remembered blocked remote is skipped for the default choice.
        assert_eq!(choose_pushable_remote(&remotes, "", "gitlab", &mut kind_of), "origin");
        assert_eq!(choose_pushable_remote(&remotes, "", "", &mut kind_of), "origin");
        // An explicit pick is honored so the window can show its blocked state.
        assert_eq!(choose_pushable_remote(&remotes, "gitlab", "origin", &mut kind_of), "gitlab");
        // All-non-Gerrit repositories keep their choice and stay blocked.
        assert_eq!(choose_pushable_remote(&remotes[..1], "", "gitlab", &mut kind_of), "gitlab");
        let github_only = vec![RemoteInfo {
            name: "origin".into(),
            fetch_url: "https://github.com/a/b.git".into(),
            push_url: "https://github.com/a/b.git".into(),
        }];
        assert_eq!(choose_pushable_remote(&github_only, "", "", &mut kind_of), "origin");
    }

    #[test]
    fn preview_reports_ref_and_validation_errors() {
        let form = PushForm {
            target: "master".into(),
            remote: "origin".into(),
            reviewers: "alice@example.com".into(),
            ..Default::default()
        };
        let ok = preview_response(&PreviewReq { id: 7, form: form.clone() });
        assert!(ok.error.is_none());
        assert_eq!(ok.destination.as_deref(), Some("refs/for/master%r=alice@example.com"));
        assert_eq!(
            ok.command.as_deref(),
            Some("git push origin HEAD:refs/for/master%r=alice@example.com")
        );
        let bad = preview_response(&PreviewReq {
            id: 8,
            form: PushForm { reviewers: "bad!token".into(), ..form },
        });
        assert!(bad.error.is_some());
        assert!(bad.destination.is_none());
    }

    #[test]
    fn output_is_combined_and_truncated() {
        assert_eq!(compose_output("out\n", "err\n"), "out\nerr");
        let long = "x".repeat(20_100);
        let combined = compose_output(&long, "");
        assert!(combined.ends_with("（输出过长，已截断）"));
        assert!(combined.chars().count() < 20_100);
    }

    #[test]
    fn push_flow_runs_git_and_saves_prefs() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage"]);
        host.set_project_root(Some("/work/proj"));
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(
                    0,
                    "origin\tssh://u@gerrit.example.com:29418/team/proj.git (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj.git (push)\n",
                    "",
                )
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains(" push ") {
                out(
                    0,
                    "",
                    "To ssh://u@gerrit.example.com:29418/team/proj.git\n * [new branch] HEAD -> refs/for/master\nremote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/12345 Fix foo [NEW]\n",
                )
            } else {
                out(1, "", "unexpected git call")
            }
        });

        let mut plugin = GerritPush::default();
        let form = PushForm {
            repo: "/work/proj".into(),
            remote: "origin".into(),
            target: "master".into(),
            reviewers: "alice@example.com".into(),
            ..Default::default()
        };
        let result = plugin.push_response(&PushReq { id: 9, form: form.clone() }, &host.invocation());
        assert!(result.ok, "{}", result.summary);
        assert_eq!(result.links, vec!["https://gerrit.example.com/c/team/proj/+/12345".to_string()]);
        assert!(result.command.contains("HEAD:refs/for/master%r=alice@example.com"));

        let runs = host.process_runs();
        let push = runs.iter().find(|run| run.args.iter().any(|a| a == "push")).expect("git push ran");
        assert_eq!(push.args.first().map(String::as_str), Some("-C"));
        assert_eq!(push.args.get(1).map(String::as_str), Some("/work/proj"));
        assert!(push.args.iter().any(|a| a == "HEAD:refs/for/master%r=alice@example.com"));

        let stored = host.storage();
        let saved = stored.get("prefs").expect("prefs saved");
        assert!(saved.contains("alice@example.com"));
        assert!(saved.contains("/work/proj"));

        // A repository outside the project is refused before running git.
        let outside = PushForm { repo: "/elsewhere/other".into(), ..form };
        let refused = plugin.push_response(&PushReq { id: 10, form: outside }, &host.invocation());
        assert!(!refused.ok);
        assert!(refused.error.unwrap_or_default().contains("不在当前项目中"));
    }

    #[test]
    fn default_target_is_the_current_branch() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage"]);
        host.set_project_root(Some("/work/proj"));
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains("remote -v") {
                out(
                    0,
                    "origin\tssh://u@gerrit.example.com:29418/team/proj.git (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj.git (push)\n",
                    "",
                )
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, "feature-6.7\n", "")
            } else if joined.contains("rev-parse --verify HEAD") {
                out(0, "0123456789abcdef0123456789abcdef01234567\n", "")
            } else if joined.contains("for-each-ref") {
                out(0, "origin/feature-6.7\norigin/master\n", "")
            } else if joined.contains("rev-parse --verify --quiet refs/remotes/origin/feature-6.7") {
                out(0, "1111111111111111111111111111111111111111\n", "")
            } else if joined.contains(" log ") {
                out(0, "", "")
            } else if joined.contains("status --porcelain") {
                out(0, "", "")
            } else {
                out(1, "", "unexpected git call")
            }
        });

        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(state.fatal.is_none(), "{:?}", state.fatal);
        assert_eq!(state.branch, "feature-6.7");
        assert_eq!(state.target, "feature-6.7");
        assert!(state.base_found);
        assert!(state.branches.contains(&"feature-6.7".to_string()));
        let runs = host.process_runs();
        assert!(runs.iter().any(|run| {
            run.args.iter().any(|a| a == "refs/remotes/origin/feature-6.7^{commit}")
        }));
        assert!(!runs.iter().any(|run| {
            run.args.iter().any(|a| a == "refs/remotes/origin/master^{commit}")
        }));
    }

    fn sample_change() -> openidea_plugin::CommitChange {
        openidea_plugin::CommitChange {
            repository: "/work/proj".into(),
            path: "/work/proj/src/a.rs".into(),
            old_path: None,
            status: "modified".into(),
            diff: Some("@@ -1,1 +1,1 @@\n-old\n+new".into()),
            truncated: false,
        }
    }

    const PUSH_MSG: &str = r#"{"op":"push","id":31,"form":{"repo":"/work/proj","remote":"origin","target":"master"}}"#;

    /// Mock git for the push dialog: `status`/`push_stderr` are the push answer.
    fn install_push_mock(status: i32, push_stderr: &str) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage", "clipboard"]);
        host.set_project_root(Some("/work/proj"));
        let push_stderr = push_stderr.to_string();
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |st: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(st), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(0, "origin\tssh://u@gerrit.example.com:29418/team/proj.git (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj.git (push)\n", "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains(" push ") {
                out(status, "", &push_stderr)
            } else {
                out(1, "", "unexpected git call")
            }
        });
        host
    }

    /// Mock git for one-step commit-and-push; `commit_stdin` captures the
    /// message handed to `git commit -F -` when present.
    fn install_commit_push_mock(
        commit_stdin: Option<std::rc::Rc<std::cell::RefCell<String>>>,
    ) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install()
            .with_capabilities(&["project.read", "process:git", "storage", "vcs.read", "clipboard"]);
        host.set_project_root(Some("/work/proj"));
        host.on_process("git", move |args, stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains("remote -v") {
                out(0, "origin\tssh://u@gerrit.example.com:29418/team/proj.git (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj.git (push)\n", "")
            } else if joined.contains("rev-parse --absolute-git-dir") {
                out(0, "/work/proj/.git\n", "")
            } else if joined.contains("rev-parse --verify --quiet HEAD") {
                out(0, "1111111111111111111111111111111111111111\n", "")
            } else if joined.contains("read-tree HEAD") {
                out(0, "", "")
            } else if joined.contains("apply --cached") {
                out(0, "", "")
            } else if joined.contains(" commit ") {
                if let (Some(text), Some(capture)) = (stdin, commit_stdin.as_ref()) {
                    *capture.borrow_mut() = text.to_string();
                }
                out(0, "[master 2222222] feat: test\n 1 file changed, 1 insertion(+), 1 deletion(-)\n", "")
            } else if joined.contains("reset -q HEAD") {
                out(0, "", "")
            } else if joined.contains("rev-parse --verify HEAD") {
                out(0, "2222222222222222222222222222222222222222\n", "")
            } else if joined.contains(" push ") {
                out(0, "", "To ssh://u@gerrit.example.com:29418/team/proj.git\n * [new branch] HEAD -> refs/for/master\nremote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/12345 Fix foo [NEW]\n")
            } else {
                out(1, "", "unexpected git call: ")
            }
        });
        host
    }

    #[test]
    fn pending_view_summarizes_the_commit_window_draft() {
        let draft = CommitDraft {
            revision: 3,
            message: "feat: one-step push\n\nbody".into(),
            amend: false,
            changes: vec![sample_change()],
        };
        let plugin = GerritPush { prefs: None, pending: Some(draft), pending_head: None, ..Default::default() };
        let view = plugin.pending_view("/work/proj").expect("pending view");
        assert_eq!(view.subject, "feat: one-step push");
        assert_eq!(view.file_count, 1);
        assert_eq!(view.repo, "/work/proj");
        assert_eq!(view.changes[0].path, "src/a.rs");
        assert_eq!(view.changes[0].status, "modified");
        assert!(view.warning.is_none());
    }

    #[test]
    fn commit_push_commits_the_draft_then_pushes_to_gerrit() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let commit_stdin = Rc::new(RefCell::new(String::new()));
        let host = install_commit_push_mock(Some(commit_stdin.clone()));

        let draft = CommitDraft {
            revision: 9,
            message: "feat: test".into(),
            amend: false,
            changes: vec![sample_change()],
        };
        host.set_commit_draft(Some(draft.clone()));
        let mut plugin = GerritPush { prefs: None, pending: Some(draft), pending_head: None, ..Default::default() };
        let form = PushForm { repo: "/work/proj".into(), remote: "origin".into(), target: "master".into(), ..Default::default() };
        let result = plugin.commit_push_response(&PushReq { id: 11, form }, &host.invocation());

        assert!(result.ok, "{}", result.summary);
        assert!(result.committed);
        assert_eq!(result.commit_hash.as_deref(), Some("2222222222222222222222222222222222222222"));
        assert_eq!(result.links, vec!["https://gerrit.example.com/c/team/proj/+/12345".to_string()]);
        assert!(result.summary.contains("已提交 2222222"));
        assert_eq!(commit_stdin.borrow().as_str(), "feat: test");
        assert!(plugin.pending.is_none());

        let runs = host.process_runs();
        let apply = runs.iter().find(|r| r.args.iter().any(|a| a == "apply")).expect("git apply ran");
        assert!(apply
            .env
            .iter()
            .any(|(k, v)| k == "GIT_INDEX_FILE" && v.contains("openidea-gerrit-push-")));
        let commit = runs.iter().find(|r| r.args.iter().any(|a| a == "commit")).expect("git commit ran");
        assert!(commit.env.iter().any(|(k, _)| k == "GIT_INDEX_FILE"));
        assert!(commit.args.contains(&"--cleanup=whitespace".to_string()));
        assert!(commit.args.contains(&"-F".to_string()));
        let push = runs.iter().find(|r| r.args.iter().any(|a| a == "push")).expect("git push ran");
        assert!(push.args.iter().any(|a| a == "HEAD:refs/for/master"));
        // The hook reports per-file progress, which is what renews the host budget.
        let task = host.tasks().into_iter().find(|t| t.title == "Commit & Push to Gerrit").expect("task");
        assert!(task
            .reports
            .iter()
            .any(|(_, _, message)| message.as_deref().is_some_and(|m| m.contains("构造提交内容"))));
    }

    #[test]
    fn commit_push_rejects_a_changed_commit_draft() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage", "vcs.read"]);
        host.set_project_root(Some("/work/proj"));
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(0, "origin\thttps://gerrit.example.com/team/proj.git (fetch)\norigin\thttps://gerrit.example.com/team/proj.git (push)\n", "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        let draft = CommitDraft {
            revision: 1,
            message: "feat: test".into(),
            amend: false,
            changes: vec![sample_change()],
        };
        let edited = CommitDraft { revision: 2, ..draft.clone() };
        host.set_commit_draft(Some(edited));
        let mut plugin = GerritPush { prefs: None, pending: Some(draft), pending_head: None, ..Default::default() };
        let form = PushForm { repo: "/work/proj".into(), remote: "origin".into(), target: "master".into(), ..Default::default() };
        let result = plugin.commit_push_response(&PushReq { id: 12, form }, &host.invocation());
        assert!(!result.ok);
        assert!(!result.committed);
        assert!(result.error.unwrap_or_default().contains("已发生变化"));
        assert!(plugin.pending.is_some());
    }

    #[test]
    fn commit_push_checks_the_repository_when_the_host_hides_the_draft() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage", "vcs.read"]);
        host.set_project_root(Some("/work/proj"));
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(0, "origin\thttps://gerrit.example.com/team/proj.git (fetch)\norigin\thttps://gerrit.example.com/team/proj.git (push)\n", "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains("rev-parse --verify HEAD") {
                out(0, "3333333333333333333333333333333333333333\n", "")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        let draft = CommitDraft {
            revision: 4,
            message: "feat: test".into(),
            amend: false,
            changes: vec![sample_change()],
        };
        // The host answers pending-commit only inside the commit window.
        host.set_commit_draft(None);
        let mut plugin = GerritPush {
            prefs: None,
            pending: Some(draft),
            pending_head: Some("1111111111111111111111111111111111111111".into()),
            ..Default::default()
        };
        let form = PushForm { repo: "/work/proj".into(), remote: "origin".into(), target: "master".into(), ..Default::default() };
        let result = plugin.commit_push_response(&PushReq { id: 13, form }, &host.invocation());
        assert!(!result.ok);
        assert!(!result.committed);
        assert!(result.error.unwrap_or_default().contains("新的提交"));
        assert!(plugin.pending.is_some());
    }

    #[test]
    fn copy_requests_use_the_host_clipboard() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["clipboard", "project.read", "storage"]);
        let mut plugin = GerritPush::default();
        plugin.handle_message(r#"{"op":"copy","id":7,"text":"refs/for/master"}"#, &host.invocation());
        assert_eq!(host.clipboard().as_deref(), Some("refs/for/master"));
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        assert!(messages
            .iter()
            .any(|m| m.contains("\"op\":\"copied\"") && m.contains("\"id\":7") && m.contains("\"ok\":true")));
    }

    /// Mock git for the status bar: branch feature-6.7, remote origin,
    /// `base_found` controls whether origin/feature-6.7 exists locally and
    /// `ahead` is the rev-list --count answer (None: the count call fails).
    fn install_status_mock(ahead: Option<&str>, base_found: bool) -> openidea_plugin::mock::MockHost {
        install_status_mock_remote("ssh://u@gerrit.example.com:29418/team/proj.git", ahead, base_found)
    }

    fn install_status_mock_remote(url: &str, ahead: Option<&str>, base_found: bool) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install()
            .with_capabilities(&["project.read", "process:git", "storage", "vcs.read", "events"]);
        host.set_project_root(Some("/work/proj"));
        let ahead = ahead.map(str::to_string);
        let url = url.to_string();
        host.set_vcs_repositories(vec![openidea_plugin::RepositoryInfo {
            root: "/work/proj".into(),
            branch: Some("feature-6.7".into()),
            upstream: base_found.then(|| "origin/feature-6.7".into()),
            ahead: ahead.as_deref().and_then(|s| s.parse().ok()).unwrap_or(0),
            remotes: vec![("origin".into(), url.clone())],
            ..Default::default()
        }]);
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains("remote -v") {
                out(0, &format!("origin\t{url} (fetch)\norigin\t{url} (push)\n"), "")
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, "feature-6.7\n", "")
            } else if joined.contains("for-each-ref") {
                out(0, "origin/feature-6.7\norigin/master\n", "")
            } else if joined.contains("refs/remotes/origin/feature-6.7") {
                if base_found { out(0, "1111111111111111111111111111111111111111\n", "") } else { out(1, "", "") }
            } else if joined.contains("rev-parse --verify HEAD") {
                out(0, "0123456789abcdef0123456789abcdef01234567\n", "")
            } else if joined.contains("rev-list --count") {
                match &ahead {
                    Some(n) => out(0, &format!("{n}\n"), ""),
                    None => out(1, "", ""),
                }
            } else if joined.contains(" log ") {
                out(0, "", "")
            } else if joined.contains("status --porcelain") {
                out(0, "", "")
            } else if joined.contains("ls-remote") {
                if url.contains("github") {
                    out(0, "0123456789abcdef0123456789abcdef01234567\tHEAD\n", "")
                } else {
                    out(0, "0123456789abcdef0123456789abcdef01234567\tHEAD\nd08dfd28efa88b644d2cfd2fde4f55d379134a84\trefs/notes/review\n", "")
                }
            } else {
                out(1, "", "unexpected git call")
            }
        });
        host
    }

    #[test]
    fn status_item_counts_ahead_commits_and_opens_the_push_dialog() {
        let host = install_status_mock(Some("3"), true);
        let mut plugin = GerritPush::default();
        plugin.update_status_item(&host.invocation());
        let items = host.status_items();
        let item = items.get("gerrit-push").expect("status item");
        assert_eq!(item.text, "Gerrit ⇡ 3");
        assert_eq!(item.command.as_deref(), Some("open-push"));
        let tooltip = item.tooltip.clone().unwrap_or_default();
        assert!(tooltip.contains("feature-6.7"), "{tooltip}");
        assert!(tooltip.contains("origin/feature-6.7"), "{tooltip}");
        let runs = host.process_runs();
        assert_eq!(runs.len(), 2, "status refresh only runs git remote -v plus the one-time probe: {runs:?}");
        assert!(runs[0].args.iter().any(|a| a == "remote"), "{runs:?}");
        assert!(runs[1].args.iter().any(|a| a == "ls-remote"), "{runs:?}");
        // Once the probe result is cached, later refreshes no longer touch the remote.
        plugin.update_status_item(&host.invocation());
        let after = host.process_runs();
        assert_eq!(after.len(), 3, "a cached probe result must not be probed again: {after:?}");
        assert!(after[2].args.iter().any(|a| a == "remote"), "{after:?}");
    }

    #[test]
    fn status_item_shows_clean_when_nothing_is_ahead() {
        let host = install_status_mock(Some("0"), true);
        let mut plugin = GerritPush::default();
        plugin.update_status_item(&host.invocation());
        assert_eq!(host.status_items()["gerrit-push"].text, "Gerrit ✓");
    }

    #[test]
    fn status_ahead_uses_host_info_only_when_upstream_matches_the_target() {
        let host = install_status_mock(Some("3"), true);
        host.set_vcs_repositories(vec![openidea_plugin::RepositoryInfo {
            root: "/work/proj".into(),
            branch: Some("feature-6.7".into()),
            upstream: Some("origin/feature-6.7".into()),
            ahead: 7,
            ..Default::default()
        }]);
        let mut plugin = GerritPush::default();
        plugin.update_status_item(&host.invocation());
        assert_eq!(host.status_items()["gerrit-push"].text, "Gerrit ⇡ 7");

        let host = install_status_mock(Some("3"), true);
        host.set_vcs_repositories(vec![openidea_plugin::RepositoryInfo {
            root: "/work/proj".into(),
            branch: Some("feature-6.7".into()),
            upstream: Some("other/feature-6.7".into()),
            ahead: 999,
            ..Default::default()
        }]);
        let mut plugin = GerritPush::default();
        plugin.update_status_item(&host.invocation());
        assert_eq!(host.status_items()["gerrit-push"].text, "Gerrit ⇡ 3");
    }

    #[test]
    fn status_refresh_falls_back_to_discover_repos_when_no_vcs_roots() {
        let host = install_status_mock(Some("3"), true);
        host.set_vcs_repositories(vec![]);
        let mut plugin = GerritPush::default();
        plugin.update_status_item(&host.invocation());
        assert_eq!(host.status_items()["gerrit-push"].text, "Gerrit ⇡ 3");
    }

    #[test]
    fn status_item_marks_unknown_when_the_remote_branch_is_missing() {
        let host = install_status_mock(None, false);
        let mut plugin = GerritPush::default();
        plugin.update_status_item(&host.invocation());
        let item = &host.status_items()["gerrit-push"];
        assert_eq!(item.text, "Gerrit ⇡ ?");
        assert!(item.tooltip.clone().unwrap_or_default().contains("未 fetch"));
    }

    #[test]
    fn vcs_events_debounce_into_one_status_refresh() {
        let host = install_status_mock(Some("2"), true);
        let mut plugin = GerritPush::default();
        plugin.handle_events(
            &[Event::VcsChanged("/work/proj".into()), Event::VcsChanged("/work/proj".into())],
            &host.invocation(),
        );
        // Bursts only arm the timer; no git work before it fires.
        assert_eq!(host.timers().get("gerrit-status"), Some(&600));
        assert!(host.status_items().is_empty());
        plugin.handle_events(&[Event::Timer("gerrit-status".into())], &host.invocation());
        assert_eq!(host.status_items()["gerrit-push"].text, "Gerrit ⇡ 2");
    }

    #[test]
    fn dialog_ready_updates_the_status_item() {
        let host = install_status_mock(Some("3"), true);
        let mut plugin = GerritPush::default();
        plugin.handle_message(r#"{"op":"ready"}"#, &host.invocation());
        assert_eq!(host.status_items()["gerrit-push"].text, "Gerrit ⇡ 3");
    }

    #[test]
    fn focus_and_file_events_refresh_the_windows_own_count() {
        let host = install_status_mock(Some("1"), true);
        let mut plugin = GerritPush::default();
        plugin.handle_events(
            &[Event::EditorFocused(Some("/work/proj/src/a.rs".into()))],
            &host.invocation(),
        );
        assert_eq!(host.timers().get("gerrit-status"), Some(&600));
        plugin.handle_events(&[Event::FileOpened("/work/proj/src/a.rs".into())], &host.invocation());
        let fired = host.fire_timer("gerrit-status").expect("timer pending");
        plugin.handle_events(&[fired], &host.invocation());
        assert_eq!(host.status_items()["gerrit-push"].text, "Gerrit ⇡ 1");
        // The window-context refresh arms the per-window safety-net poll.
        assert_eq!(host.timers().get("gerrit-status-poll"), Some(&120_000));
        // A status refresh borrows the 60 s budget via a task (dropped at once:
        // ended, no progress reported), so a busy machine cannot kill it at 5 s.
        let tasks = host.tasks();
        assert_eq!(tasks.len(), 1, "{tasks:?}");
        assert_eq!(tasks[0].title, "Gerrit 状态刷新");
        assert!(tasks[0].ended, "{tasks:?}");
        assert!(tasks[0].reports.is_empty(), "{tasks:?}");
   }

    #[test]
    fn caret_moved_initializes_once_then_stops_refreshing() {
        let host = install_status_mock(Some("1"), true);
        let mut plugin = GerritPush::default();
        let caret = || Event::Other { kind: "caret-moved".into(), data: "{}".into() };
        // The first caret in an untouched window arms the debounce.
        plugin.handle_events(&[caret()], &host.invocation());
        assert_eq!(host.timers().get("gerrit-status"), Some(&600));
        assert!(host.status_items().is_empty());
        // It fires: the window gets its count and counts as initialized.
        let fired = host.fire_timer("gerrit-status").expect("timer pending");
        plugin.handle_events(&[fired], &host.invocation());
        assert_eq!(host.status_items()["gerrit-push"].text, "Gerrit ⇡ 1");
        // Ordinary cursor movement afterwards schedules no refresh.
        plugin.handle_events(&[caret(), caret()], &host.invocation());
        assert_eq!(host.timers().get("gerrit-status"), None);
    }

    #[test]
    fn caret_in_another_uninitialized_window_still_arms() {
        let host = install_status_mock(Some("1"), true);
        let mut plugin = GerritPush::default();
        let caret = || Event::Other { kind: "caret-moved".into(), data: "{}".into() };
        plugin.handle_events(&[caret()], &host.invocation());
        let fired = host.fire_timer("gerrit-status").expect("timer pending");
        plugin.handle_events(&[fired], &host.invocation());
        // A different project window has never shown a count.
        host.set_project_root(Some("/work/other"));
        plugin.handle_events(&[caret()], &host.invocation());
        assert_eq!(host.timers().get("gerrit-status"), Some(&600));
    }

    #[test]
    fn file_saved_still_refreshes_after_initialization() {
        let host = install_status_mock(Some("1"), true);
        let mut plugin = GerritPush::default();
        plugin.handle_events(
            &[Event::Other { kind: "caret-moved".into(), data: "{}".into() }],
            &host.invocation(),
        );
        let fired = host.fire_timer("gerrit-status").expect("timer pending");
        plugin.handle_events(&[fired], &host.invocation());
        plugin.handle_events(
            &[Event::Other { kind: "file-saved".into(), data: "{}".into() }],
            &host.invocation(),
        );
        assert_eq!(host.timers().get("gerrit-status"), Some(&600));
    }

    #[test]
    fn project_closed_lets_the_caret_initialize_again() {
        let host = install_status_mock(Some("1"), true);
        let mut plugin = GerritPush::default();
        let caret = || Event::Other { kind: "caret-moved".into(), data: "{}".into() };
        plugin.handle_events(&[caret()], &host.invocation());
        let fired = host.fire_timer("gerrit-status").expect("timer pending");
        plugin.handle_events(&[fired], &host.invocation());
        plugin.handle_events(&[Event::ProjectClosed("/work/proj".into())], &host.invocation());
        plugin.handle_events(&[caret()], &host.invocation());
        assert_eq!(host.timers().get("gerrit-status"), Some(&600));
    }

    #[test]
    fn dialog_ready_counts_as_initialization() {
        let host = install_status_mock(Some("3"), true);
        let mut plugin = GerritPush::default();
        plugin.handle_message(r#"{"op":"ready"}"#, &host.invocation());
        plugin.handle_events(
            &[Event::Other { kind: "caret-moved".into(), data: "{}".into() }],
            &host.invocation(),
        );
        assert_eq!(host.timers().get("gerrit-status"), None);
    }

    #[test]
    fn non_gerrit_remote_blocks_push_and_marks_the_status_item() {
        let host = install_status_mock_remote("https://github.com/tyh97/openidea-gerrit-push.git", Some("1"), true);
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(state.fatal.is_none(), "{:?}", state.fatal);
        assert!(state.push_blocked.is_some(), "github remote must be blocked");
        plugin.update_status_item(&host.invocation());
        assert_eq!(host.status_items()["gerrit-push"].text, "Gerrit ⚠");
        let form = PushForm {
            repo: "/work/proj".into(),
            remote: "origin".into(),
            target: "master".into(),
            ..Default::default()
        };
        let result = plugin.push_response(&PushReq { id: 21, form }, &host.invocation());
        assert!(!result.ok);
        assert!(result.error.unwrap_or_default().contains("非 Gerrit"));
        // Refused before any git push ran.
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "push")));
    }

    #[test]
    fn push_success_notification_opens_and_copies_links() {
        let host = install_push_mock(
            0,
            "To ssh://u@gerrit.example.com:29418/team/proj.git\n * [new branch] HEAD -> refs/for/master\nremote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/12345 Fix foo [NEW]\n",
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(PUSH_MSG, &host.invocation());
        let sent = host.notifications_with_actions();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].notification.title, "Gerrit 推送成功");
        assert!(sent[0].notification.body.contains("1 个 Change"));
        assert_eq!(sent[0].actions.len(), 2);
        assert_eq!(sent[0].actions[0].label, "打开 Change");
        assert_eq!(sent[0].actions[0].command, "open-change");
        let link = "https://gerrit.example.com/c/team/proj/+/12345";
        assert_eq!(sent[0].actions[0].argument.as_deref(), Some(link));
        assert_eq!(sent[0].actions[1].command, "copy-change-link");
        assert_eq!(sent[0].actions[1].argument.as_deref(), Some(link));
        // Clicking the buttons runs the declared commands with the link argument.
        plugin.run_command("open-change", &host.invocation(), Some(link)).unwrap();
        assert_eq!(host.opened_urls(), vec![link.to_string()]);
        plugin.run_command("copy-change-link", &host.invocation(), Some(link)).unwrap();
        assert_eq!(host.clipboard().as_deref(), Some(link));
    }

    #[test]
    fn push_notification_lists_all_changes() {
        let host = install_push_mock(
            0,
            "remote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/12345 Fix foo [NEW]\nremote:   https://gerrit.example.com/c/team/proj/+/12346 Fix bar [NEW]\n",
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(PUSH_MSG, &host.invocation());
        let sent = host.notifications_with_actions();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].actions[0].label, "打开全部 2 个 Change");
        assert_eq!(sent[0].actions[1].label, "复制全部链接");
        let both = "https://gerrit.example.com/c/team/proj/+/12345\nhttps://gerrit.example.com/c/team/proj/+/12346";
        assert_eq!(sent[0].actions[0].argument.as_deref(), Some(both));
        plugin.run_command("open-change", &host.invocation(), Some(both)).unwrap();
        assert_eq!(host.opened_urls().len(), 2);
    }

    #[test]
    fn failed_push_does_not_notify() {
        let host = install_push_mock(1, "! [remote rejected] HEAD -> refs/for/master (missing Change-Id in message footer)");
        let mut plugin = GerritPush::default();
        plugin.handle_message(PUSH_MSG, &host.invocation());
        assert!(host.notifications().is_empty());
        assert!(host.notifications_with_actions().is_empty());
    }

    #[test]
    fn push_without_links_notifies_plainly() {
        let host = install_push_mock(0, "To ssh://u@gerrit.example.com:29418/team/proj.git\n * [new branch] HEAD -> refs/for/master");
        let mut plugin = GerritPush::default();
        plugin.handle_message(PUSH_MSG, &host.invocation());
        let plain = host.notifications();
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].title, "Gerrit 推送完成");
        assert!(host.notifications_with_actions().is_empty());
    }

    #[test]
    fn open_change_command_caps_and_validates_links() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "clipboard"]);
        let mut plugin = GerritPush::default();
        let links: Vec<String> = (1..=12).map(|i| format!("https://gerrit.example.com/c/team/proj/+/{i}")).collect();
        plugin.run_command("open-change", &host.invocation(), Some(&links.join("\n"))).unwrap();
        assert_eq!(host.opened_urls(), links[..10].to_vec());
        // More than the tab limit: the rest are reported, not silently dropped.
        assert!(host.notifications().iter().any(|n| n.body.contains("已打开前 10 个")));
        assert!(plugin.run_command("open-change", &host.invocation(), None).is_err());
        assert!(plugin.run_command("open-change", &host.invocation(), Some("javascript:alert(1)")).is_err());
        assert!(plugin.run_command("copy-change-link", &host.invocation(), None).is_err());
        plugin.run_command("copy-change-link", &host.invocation(), Some("https://gerrit.example.com/c/team/proj/+/1")).unwrap();
        assert_eq!(host.clipboard().as_deref(), Some("https://gerrit.example.com/c/team/proj/+/1"));
    }

    #[test]
    fn commit_push_success_notifies_with_change_link() {
        let host = install_commit_push_mock(None);
        let draft = CommitDraft {
            revision: 9,
            message: "feat: test".into(),
            amend: false,
            changes: vec![sample_change()],
        };
        host.set_commit_draft(Some(draft.clone()));
        let mut plugin = GerritPush { prefs: None, pending: Some(draft), pending_head: None, ..Default::default() };
        plugin.handle_message(
            r#"{"op":"commit-push","id":32,"form":{"repo":"/work/proj","remote":"origin","target":"master"}}"#,
            &host.invocation(),
        );
        let sent = host.notifications_with_actions();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].notification.body.contains("已提交 2222222"));
        assert_eq!(sent[0].actions[0].command, "open-change");
        assert_eq!(
            sent[0].actions[0].argument.as_deref(),
            Some("https://gerrit.example.com/c/team/proj/+/12345")
        );
    }

    #[test]
    fn amend_head_message_updates_the_pending_head_guard() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage", "vcs.read"]);
        host.set_project_root(Some("/work/proj"));
        let amended = Rc::new(RefCell::new(false));
        let state = amended.clone();
        // Hook / git output may echo a credentialed URL: the page must get it redacted.
        let secret = format!("{}{}", "dummy", "pw");
        let commit_output = format!(
            "[master 3333333] feat: test\nfatal: unable to access 'https://alice:{secret}@git.example.com/u/proj.git/': 500\n"
        );
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            let done = *state.borrow();
            if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains("commit --amend") {
                *state.borrow_mut() = true;
                out(0, &commit_output, "")
            } else if joined.contains("rev-parse --verify HEAD") {
                if done { out(0, "3333333333333333333333333333333333333333\n", "") } else { out(0, "1111111111111111111111111111111111111111\n", "") }
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, "master\n", "")
            } else if joined.contains("diff --cached --quiet") {
                out(0, "", "")
            } else if joined.contains("rev-parse --verify --quiet") {
                out(1, "", "")
            } else if joined.contains("rev-parse --absolute-git-dir") {
                out(0, "/work/proj/.git\n", "")
            } else if joined.contains("read-tree HEAD") {
                out(0, "", "")
            } else if joined.ends_with(" status") {
                out(0, "On branch master\nnothing to commit, working tree clean\n", "")
            } else if joined.contains("rev-parse --git-path hooks/commit-msg") {
                out(0, ".git/hooks/commit-msg\n", "")
            } else if joined.contains("hash-object --no-filters") {
                out(0, "abcabcabcabcabcabcabcabcabcabcabcabcabca\n", "")
            } else if joined.contains("log -1 --format=%B HEAD") {
                if done { out(0, "feat: test\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n", "") } else { out(0, "feat: test\n", "") }
            } else {
                out(1, "", "unexpected git call")
            }
        });
        let draft = CommitDraft { revision: 9, message: "feat: test".into(), amend: false, changes: vec![sample_change()] };
        let mut plugin = GerritPush {
            prefs: None,
            pending: Some(draft),
            pending_head: Some("1111111111111111111111111111111111111111".into()),
            ..Default::default()
        };
        plugin.handle_message(r#"{"op":"amend-head","id":41,"repo":"/work/proj"}"#, &host.invocation());
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        assert!(messages.iter().any(|m| m.contains("\"op\":\"amend-result\"") && m.contains("\"ok\":true")), "{messages:?}");
        let amend = messages.iter().find(|m| m.contains("\"op\":\"amend-result\"")).expect("amend-result sent");
        assert!(!amend.contains(&secret), "{amend}");
        assert!(amend.contains("https://git.example.com/u/proj.git/"), "{amend}");
        // The plugin moved HEAD itself, so the commit-window guard must follow.
        assert_eq!(plugin.pending_head.as_deref(), Some("3333333333333333333333333333333333333333"));
        // A repository outside the project is refused before any git call.
        plugin.handle_message(r#"{"op":"amend-head","id":42,"repo":"/elsewhere/other"}"#, &host.invocation());
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        assert!(messages.iter().any(|m| m.contains("\"id\":42") && m.contains("不在当前项目中")));
    }

    /// Mock git for the full amend-and-push flow: HEAD/message flip after the
    /// amend; the push answer and Change-Id survival are configurable.
    fn install_amend_push_mock(push_status: i32, push_stderr: &str, id_lost: bool) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage", "vcs.read", "events"]);
        host.set_project_root(Some("/work/proj"));
        let amended = Rc::new(RefCell::new(false));
        let state = amended.clone();
        let push_stderr = push_stderr.to_string();
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            let done = *state.borrow();
            if joined.contains("remote -v") {
                out(0, "origin\tssh://u@gerrit.example.com:29418/team/proj.git (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj.git (push)\n", "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains(" push ") {
                out(push_status, "", &push_stderr)
            } else if joined.contains("diff HEAD --name-status") {
                out(0, "M\0src/a.rs\0", "")
            } else if joined.contains("status --porcelain") {
                out(0, " M src/a.rs\n?? new.txt\n", "")
            } else if joined.contains("commit --amend") {
                *state.borrow_mut() = true;
                out(0, "[master 3333333] feat: x\n 1 file changed\n", "")
            } else if joined.contains("rev-parse --verify HEAD") {
                if done { out(0, "3333333333333333333333333333333333333333\n", "") } else { out(0, "1111111111111111111111111111111111111111\n", "") }
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, "master\n", "")
            } else if joined.ends_with(" status") {
                out(0, "On branch master\nChanges not staged for commit:\n  modified: src/a.rs\n", "")
            } else if joined.contains("rev-parse --verify --quiet MERGE_HEAD") {
                out(1, "", "")
            } else if joined.contains("rev-parse --absolute-git-dir") {
                out(0, "/work/proj/.git\n", "")
            } else if joined.contains("read-tree HEAD") {
                out(0, "", "")
            } else if joined.contains(" add ") {
                out(0, "", "")
            } else if joined.contains("reset -q HEAD") {
                out(0, "", "")
            } else if joined.contains("log -1 --format=%B HEAD") {
                if done && id_lost { out(0, "feat: x\n", "") } else { out(0, "feat: x\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n", "") }
            } else if joined.contains("for-each-ref") {
                out(0, "origin/master\n", "")
            } else if joined.contains("rev-parse --verify --quiet refs/remotes/") {
                out(0, "9999999999999999999999999999999999999999\n", "")
            } else if joined.contains("rev-list --count") {
                out(0, "1\n", "")
            } else if joined.contains(" log ") {
                out(0, "", "")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        host
    }

    const AMEND_PUSH_MSG: &str = r#"{"op":"amend-push","id":51,"form":{"repo":"/work/proj","remote":"origin","target":"master"}}"#;

    #[test]
    fn amend_push_success_updates_change_and_notifies() {
        let host = install_amend_push_mock(
            0,
            "To ssh://u@gerrit.example.com:29418/team/proj.git\n * [new branch] HEAD -> refs/for/master\nremote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/12345 Fix foo\n",
            false,
        );
        let draft = CommitDraft { revision: 9, message: "feat: test".into(), amend: false, changes: vec![sample_change()] };
        let mut plugin = GerritPush {
            prefs: None,
            pending: Some(draft),
            pending_head: Some("1111111111111111111111111111111111111111".into()),
            ..Default::default()
        };
        plugin.handle_message(AMEND_PUSH_MSG, &host.invocation());
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(result.contains("\"committed\":true"), "{result}");
        assert!(result.contains("\"amended\":true"), "{result}");
        assert!(result.contains("已 Amend 3333333"), "{result}");
        // The push carried HEAD to refs/for/master after the amend.
        let push = host.process_runs().into_iter().find(|r| r.args.iter().any(|a| a == "push")).expect("git push ran");
        assert!(push.args.iter().any(|a| a == "HEAD:refs/for/master"));
        // The plugin moved HEAD itself: the commit-window guard must follow.
        assert_eq!(plugin.pending_head.as_deref(), Some("3333333333333333333333333333333333333333"));
        let sent = host.notifications_with_actions();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].notification.title, "Gerrit 补丁集已更新");
        assert_eq!(sent[0].actions[0].command, "open-change");
    }

    #[test]
    fn amend_push_failure_after_amend_keeps_commit() {
        let host = install_amend_push_mock(1, "! [remote rejected] HEAD -> refs/for/master (no new changes)", false);
        let mut plugin = GerritPush::default();
        plugin.handle_message(AMEND_PUSH_MSG, &host.invocation());
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":false"), "{result}");
        assert!(result.contains("\"committed\":true"), "{result}");
        assert!(result.contains("已 Amend"), "{result}");
        assert!(host.notifications_with_actions().is_empty());
    }

    #[test]
    fn amend_push_stops_when_change_id_lost() {
        let host = install_amend_push_mock(0, "should not push", true);
        let mut plugin = GerritPush::default();
        plugin.handle_message(AMEND_PUSH_MSG, &host.invocation());
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":false"), "{result}");
        assert!(result.contains("\"committed\":true"), "{result}");
        assert!(result.contains("Change-Id 丢失或变化"), "{result}");
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "push")));
    }

    #[test]
    fn amend_push_refuses_older_tip_and_outside_repo() {
        let host = install_amend_push_mock(0, "", false);
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"amend-push","id":52,"form":{"repo":"/work/proj","remote":"origin","target":"master","tip":"9999999999999999999999999999999999999999"}}"#,
            &host.invocation(),
        );
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        assert!(messages.iter().any(|m| m.contains("\"id\":52") && m.contains("只推送 HEAD")), "{messages:?}");
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
        plugin.handle_message(
            r#"{"op":"amend-push","id":53,"form":{"repo":"/elsewhere/other","remote":"origin","target":"master"}}"#,
            &host.invocation(),
        );
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        assert!(messages.iter().any(|m| m.contains("\"id\":53") && m.contains("不在当前项目中")), "{messages:?}");
    }

    #[test]
    fn state_lists_tracked_worktree_changes_for_amend() {
        let host = install_amend_push_mock(0, "", false);
        let mut plugin = GerritPush::default();
        let prefs = plugin.prefs();
        let state = plugin.build_state(&host.invocation(), &prefs, "", "", "");
        let wt = state.worktree.expect("worktree view present");
        assert_eq!(wt.total, 1);
        assert_eq!(wt.files[0].path, "src/a.rs");
        assert_eq!(wt.untracked, 1);
        assert!(!wt.truncated);
    }

    #[test]
    fn amend_push_folds_only_checked_paths() {
        let host = install_amend_push_mock(0, "", false);
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"amend-push","id":54,"form":{"repo":"/work/proj","remote":"origin","target":"master","amendPaths":["src/a.rs"]}}"#,
            &host.invocation(),
        );
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        let add = host.process_runs().into_iter().find(|r| r.args.iter().any(|a| a == "add")).expect("git add ran");
        assert!(add.args.iter().any(|a| a == "src/a.rs"));
    }

    #[test]
    fn amend_push_refuses_stale_checked_path() {
        let host = install_amend_push_mock(0, "", false);
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"amend-push","id":55,"form":{"repo":"/work/proj","remote":"origin","target":"master","amendPaths":["src/gone.rs"]}}"#,
            &host.invocation(),
        );
        let messages: Vec<String> = host.view_messages().into_iter().map(|(_, text)| text).collect();
        assert!(messages.iter().any(|m| m.contains("\"id\":55") && m.contains("已不在工作区改动中")), "{messages:?}");
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    /// Abandoned change answering the HEAD Change-Id of the amend-push mock.
    const SSH_ABANDONED: &str = r#"{"project":"team/proj","branch":"master","id":"I0123456789abcdef0123456789abcdef01234567","number":67589,"status":"ABANDONED","url":"http://gerrit.example.com/c/team/proj/+/67589","currentPatchSet":{"number":1,"revision":"1111111111111111111111111111111111111111"}}
{"type":"stats","rowCount":1}"#;

    /// Same Change-Id on two branches: merged on master, open on feature-6.7.
    const TWO_BRANCH: &str = r#"{"project":"team/proj","branch":"master","id":"I0123456789abcdef0123456789abcdef01234567","number":67655,"status":"MERGED","url":"http://gerrit.example.com/c/team/proj/+/67655","currentPatchSet":{"number":1,"revision":"9999999999999999999999999999999999999999"}}
{"project":"team/proj","branch":"feature-6.7","id":"I0123456789abcdef0123456789abcdef01234567","number":67656,"status":"NEW","url":"http://gerrit.example.com/c/team/proj/+/67656","currentPatchSet":{"number":1,"revision":"8888888888888888888888888888888888888888"}}
{"type":"stats","rowCount":2}"#;

    /// amend-push mock plus a stateful Gerrit SSH channel: `query` answers
    /// `ssh_json` until `review --restore` runs, then reports the change NEW.
    /// `new_id` is the Change-Id the hook "generates" after an amend (None:
    /// the original id survives, as in the preserve-message flow).
    fn install_amend_push_ssh_mock(
        push_status: i32,
        push_stderr: &str,
        ssh_json: &str,
        new_id: Option<&str>,
        capture: Option<std::rc::Rc<std::cell::RefCell<String>>>,
    ) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "process:ssh", "storage", "vcs.read", "events"]);
        host.set_project_root(Some("/work/proj"));
        let amended = Rc::new(RefCell::new(false));
        let state = amended.clone();
        let push_stderr = push_stderr.to_string();
        let new_id = new_id.map(str::to_string);
        host.on_process("git", move |args, stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            let done = *state.borrow();
            if joined.contains("remote -v") {
                out(0, "origin\tssh://u@gerrit.example.com:29418/team/proj.git (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj.git (push)\n", "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains(" push ") {
                out(push_status, "", &push_stderr)
            } else if joined.contains("diff HEAD --name-status") {
                out(0, "M\0src/a.rs\0", "")
            } else if joined.contains("status --porcelain") {
                out(0, " M src/a.rs\n?? new.txt\n", "")
            } else if joined.contains("commit --amend") {
                if let (Some(text), Some(cap)) = (stdin, capture.as_ref()) {
                    *cap.borrow_mut() = text.to_string();
                }
                *state.borrow_mut() = true;
                out(0, "[master 3333333] feat: x\n 1 file changed\n", "")
            } else if joined.contains("rev-parse --verify HEAD") {
                if done { out(0, "3333333333333333333333333333333333333333\n", "") } else { out(0, "1111111111111111111111111111111111111111\n", "") }
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, "master\n", "")
            } else if joined.ends_with(" status") {
                out(0, "On branch master\nChanges not staged for commit:\n  modified: src/a.rs\n", "")
            } else if joined.contains("rev-parse --verify --quiet MERGE_HEAD") {
                out(1, "", "")
            } else if joined.contains("rev-parse --absolute-git-dir") {
                out(0, "/work/proj/.git\n", "")
            } else if joined.contains("rev-parse --git-path hooks/commit-msg") {
                out(0, ".git/hooks/commit-msg\n", "")
            } else if joined.contains("hash-object --no-filters") {
                out(0, "abcabcabcabcabcabcabcabcabcabcabcabcabca\n", "")
            } else if joined.contains("read-tree HEAD") {
                out(0, "", "")
            } else if joined.contains(" add ") {
                out(0, "", "")
            } else if joined.contains("reset -q HEAD") {
                out(0, "", "")
            } else if joined.contains("log -1 --format=%B") {
                if done {
                    match &new_id {
                        Some(id) => out(0, &format!("feat: x\n\nChange-Id: {id}\n"), ""),
                        None => out(0, "feat: x\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n", ""),
                    }
                } else {
                    out(0, "feat: x\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n", "")
                }
            } else if joined.contains("for-each-ref") {
                out(0, "origin/master\n", "")
            } else if joined.contains("rev-parse --verify --quiet refs/remotes/") {
                out(0, "9999999999999999999999999999999999999999\n", "")
            } else if joined.contains("rev-list --count") {
                out(0, "1\n", "")
            } else if joined.contains(" log ") {
                out(0, "", "")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        let restored = Rc::new(RefCell::new(false));
        let rstate = restored.clone();
        let ssh_json = ssh_json.to_string();
        host.on_process("ssh", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("gerrit version") {
                out(0, "gerrit version 3.9.7\n", "")
            } else if joined.contains("--restore") {
                *rstate.borrow_mut() = true;
                out(0, "", "")
            } else if joined.contains("query") {
                if *rstate.borrow() { out(0, &ssh_json.replace("ABANDONED", "NEW"), "") } else { out(0, &ssh_json, "") }
            } else {
                out(1, "", "unexpected ssh call")
            }
        });
        host
    }

    fn view_texts(host: &openidea_plugin::mock::MockHost) -> Vec<String> {
        host.view_messages().into_iter().map(|(_, text)| text).collect()
    }

    #[test]
    fn amend_push_gate_blocks_abandoned_change_before_amend() {
        let host = install_amend_push_ssh_mock(0, "", SSH_ABANDONED, None, None);
        let mut plugin = GerritPush::default();
        plugin.handle_message(AMEND_PUSH_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":false"), "{result}");
        assert!(result.contains("已废弃"), "{result}");
        assert!(messages.iter().any(|m| m.contains("\"op\":\"closed-change\"") && m.contains("67589")), "{messages:?}");
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
        // The gate intercepted before git ran: the result still carries the
        // planned command (labelled 未执行 by the page) and no exit code.
        assert!(result.contains("\"command\":\"git push"), "{result}");
        assert!(result.contains("refs/for/"), "{result}");
        assert!(result.contains("\"exitCode\":null"), "{result}");
    }

    #[test]
    fn amend_push_gate_merged_change_offers_new_id_only() {
        let merged = SSH_ABANDONED.replace("ABANDONED", "MERGED");
        let host = install_amend_push_ssh_mock(0, "", &merged, None, None);
        let mut plugin = GerritPush::default();
        plugin.handle_message(AMEND_PUSH_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":false"), "{result}");
        assert!(result.contains("已合并"), "{result}");
        assert!(messages.iter().any(|m| m.contains("\"op\":\"closed-change\"") && m.contains("MERGED")), "{messages:?}");
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
        assert!(!host.process_runs().iter().any(|r| r.program == "ssh" && r.args.iter().any(|a| a == "--restore")));
    }

#[test]
    fn precheck_prefers_the_change_on_the_target_branch() {
        // Cherry-pick workflow: same Change-Id merged on master (newer update)
        // while the feature-6.7 change is still open. Pushing to feature-6.7
        // updates the open one, so the verdict must not read branch-mismatch.
        let host = install_precheck_mock(true, TWO_BRANCH);
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"precheck","id":72,"form":{"repo":"/work/proj","remote":"origin","target":"feature-6.7"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"verdict\":\"update\""), "{result}");
        assert!(result.contains("67656"), "{result}");
        assert!(!result.contains("branch-mismatch"), "{result}");
    }

    #[test]
    fn precheck_reports_mismatch_only_without_a_target_branch_change() {
        let host = install_precheck_mock(true, TWO_BRANCH);
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"precheck","id":73,"form":{"repo":"/work/proj","remote":"origin","target":"release"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"verdict\":\"branch-mismatch\""), "{result}");
        assert!(result.contains("67655"), "{result}");
    }

    #[test]
    fn amend_gate_ignores_merged_change_on_another_branch() {
        let host = install_amend_push_ssh_mock(
            0,
            "remote: SUCCESS\nremote:   http://gerrit.example.com/c/team/proj/+/67656 Fix foo\n",
            TWO_BRANCH,
            None,
            None,
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"amend-push","id":62,"form":{"repo":"/work/proj","remote":"origin","target":"feature-6.7"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
        assert!(!messages.iter().any(|m| m.contains("\"op\":\"closed-change\"")), "{messages:?}");
    }

    #[test]
    fn precheck_switch_off_skips_server_query() {
        let host = install_precheck_mock(true, SSH_ABANDONED);
        host.set_setting("precheck", "false");
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"available\":false"), "{result}");
        assert!(result.contains("关闭"), "{result}");
        assert!(!host.process_runs().iter().any(|r| r.program == "ssh"), "{:?}", host.process_runs());
    }

    #[test]
    fn precheck_result_carries_server_status_for_closed_labels() {
        let host = install_precheck_mock(true, SSH_ABANDONED);
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"verdict\":\"abandoned\""), "{result}");
        assert!(result.contains("\"status\":\"ABANDONED\""), "{result}");
    }

    #[test]
    fn amend_push_precheck_off_skips_closed_gate() {
        let host = install_amend_push_ssh_mock(
            0,
            "remote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/67589 Fix foo\n",
            SSH_ABANDONED,
            None,
            None,
        );
        host.set_setting("precheck", "false");
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"amend-push","id":60,"form":{"repo":"/work/proj","remote":"origin","target":"master"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
        assert!(
            !host
                .process_runs()
                .iter()
                .any(|r| r.program == "ssh" && r.args.iter().any(|a| matches!(a.as_str(), "query" | "--restore"))),
            "precheck off: only the remote-kind probe may use ssh: {:?}",
            host.process_runs()
        );
    }

    #[test]
    fn amend_push_precheck_off_still_honors_explicit_restore() {
        let host = install_amend_push_ssh_mock(
            0,
            "remote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/67589 Fix foo\n",
            SSH_ABANDONED,
            None,
            None,
        );
        host.set_setting("precheck", "false");
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"amend-push","id":61,"form":{"repo":"/work/proj","remote":"origin","target":"master","recover":"restore"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(host.process_runs().iter().any(|r| r.program == "ssh" && r.args.iter().any(|a| a == "--restore")));
    }

    #[test]
    fn precheck_setting_defaults_on_and_reads_switch() {
        let host = openidea_plugin::mock::MockHost::install().with_capabilities(&["storage"]);
        let plugin = GerritPush::default();
        assert!(plugin.precheck_enabled());
        host.set_setting("precheck", "false");
        assert!(!plugin.precheck_enabled());
        host.set_setting("precheck", "true");
        assert!(plugin.precheck_enabled());
    }

    #[test]
    fn settings_change_keeps_status_refresh_and_precheck_running() {
        let host = install_precheck_mock(true, SSH_ABANDONED);
        let mut plugin = GerritPush::default();
        let changed = Event::Other { kind: "settings-changed".into(), data: "{}".into() };
        plugin.handle_events(&[changed], &host.invocation());
        let runs_before = host.process_runs().len();
        plugin.handle_events(&[Event::Timer("gerrit-status".into())], &host.invocation());
        assert!(host.process_runs().len() > runs_before, "status refresh must still spawn after settings change");
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        assert!(host.process_runs().iter().any(|r| r.program == "ssh"), "precheck must still query after settings change");
    }


    #[test]
    fn settings_changed_notifies_open_dialog() {
        let host = install_precheck_mock(true, SSH_ABANDONED);
        let mut plugin = GerritPush::default();
        let changed = || Event::Other { kind: "settings-changed".into(), data: "{}".into() };
        plugin.handle_events(&[changed()], &host.invocation());
        let messages = view_texts(&host);
        assert!(messages.iter().any(|m| m.contains("\"op\":\"settings-changed\"") && m.contains("\"precheck\":true") && m.contains("\"lang\":\"zh\"")), "{messages:?}");
        host.set_setting("precheck", "false");
        plugin.handle_events(&[changed()], &host.invocation());
        let messages = view_texts(&host);
        assert!(messages.iter().any(|m| m.contains("\"op\":\"settings-changed\"") && m.contains("\"precheck\":false")), "{messages:?}");
    }

    #[test]
    fn required_reviewers_gate_blocks_push_until_filled() {
        let host = install_push_mock(0, "remote: SUCCESS\n");
        host.set_setting("requiredReviewFields", "[\"reviewers\"]");
        let mut plugin = GerritPush::default();
        plugin.handle_message(PUSH_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":false"), "{result}");
        assert!(result.contains("审核人"), "{result}");
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "push")), "{:?}", host.process_runs());
        // Filling the field lifts the gate without touching the setting.
        plugin.handle_message(
            r#"{"op":"push","id":32,"form":{"repo":"/work/proj","remote":"origin","target":"master","reviewers":"alice@example.com"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().rev().find(|m| m.contains("\"op\":\"push-result\"")).expect("second push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "push")));
    }

    #[test]
    fn required_fields_gate_commit_and_amend_push() {
        let host = install_push_mock(0, "remote: SUCCESS\n");
        host.set_setting("requiredReviewFields", "[\"reviewers\",\"cc\",\"topic\",\"hashtags\"]");
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"commit-push","id":33,"form":{"repo":"/work/proj","remote":"origin","target":"master"}}"#,
            &host.invocation(),
        );
        plugin.handle_message(
            r#"{"op":"amend-push","id":34,"form":{"repo":"/work/proj","remote":"origin","target":"master"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let results: Vec<&String> = messages.iter().filter(|m| m.contains("\"op\":\"push-result\"")).collect();
        assert_eq!(results.len(), 2, "{messages:?}");
        for result in &results {
            assert!(result.contains("\"ok\":false"), "{result}");
            for label in ["审核人", "抄送人", "Topic", "Hashtags"] {
                assert!(result.contains(label), "{result}");
            }
        }
        assert!(
            !host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "push" || a == "--amend" || a == "commit")),
            "{:?}",
            host.process_runs()
        );
    }

    #[test]
    fn required_fields_fall_back_to_legacy_booleans_until_new_key_set() {
        let host = install_push_mock(0, "remote: SUCCESS\n");
        let plugin = GerritPush::default();
        assert_eq!(plugin.required_fields(), gerrit::RequiredFields::default());
        host.set_setting("requireReviewers", "true");
        host.set_setting("requireTopic", "true");
        let legacy = plugin.required_fields();
        assert!(legacy.reviewers && legacy.topic && !legacy.cc && !legacy.hashtags);
        // The checkbox-list value wins once present, even when empty.
        host.set_setting("requiredReviewFields", "[]");
        assert_eq!(plugin.required_fields(), gerrit::RequiredFields::default());
        host.set_setting("requiredReviewFields", "[\"cc\"]");
        let picked = plugin.required_fields();
        assert!(picked.cc && !picked.reviewers && !picked.topic);
    }

    #[test]
    fn required_fields_default_off_and_sync_to_open_dialog() {
        let host = install_push_mock(0, "remote: SUCCESS\n");
        let mut plugin = GerritPush::default();
        plugin.handle_message(r#"{"op":"ready"}"#, &host.invocation());
        let messages = view_texts(&host);
        let state = messages.iter().find(|m| m.contains("\"op\":\"state\"")).expect("state sent");
        // serde_json sorts object keys, so check the flags individually.
        assert!(state.contains("\"required\":{"), "{state}");
        assert!(state.contains("\"lang\":\"zh\""), "{state}");
        for flag in ["\"reviewers\":false", "\"cc\":false", "\"topic\":false", "\"hashtags\":false"] {
            assert!(state.contains(flag), "{state}");
        }
        host.set_setting("requiredReviewFields", "[\"topic\"]");
        plugin.handle_events(&[Event::Other { kind: "settings-changed".into(), data: "{}".into() }], &host.invocation());
        let messages = view_texts(&host);
        assert!(
            messages.iter().any(|m| m.contains("\"op\":\"settings-changed\"") && m.contains("\"topic\":true")),
            "{messages:?}"
        );
        plugin.handle_message(r#"{"op":"ready"}"#, &host.invocation());
        let messages = view_texts(&host);
        let state = messages.iter().rev().find(|m| m.contains("\"op\":\"state\"")).expect("state sent");
        assert!(state.contains("\"topic\":true"), "{state}");
    }

    #[test]
    fn amend_push_restore_recovers_then_amends_and_pushes() {
        let host = install_amend_push_ssh_mock(
            0,
            "remote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/67589 Fix foo\n",
            SSH_ABANDONED,
            None,
            None,
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"amend-push","id":56,"form":{"repo":"/work/proj","remote":"origin","target":"master","recover":"restore"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        let runs = host.process_runs();
        assert!(runs.iter().any(|r| r.program == "ssh" && r.args.iter().any(|a| a == "--restore")));
        assert!(runs.iter().any(|r| r.args.iter().any(|a| a == "--amend")));
        assert!(runs.iter().any(|r| r.args.iter().any(|a| a == "push")));
    }

    #[test]
    fn amend_push_new_id_rewrites_change_id_and_pushes_new_change() {
        let new_id = format!("I{}", "f".repeat(40));
        let capture = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let host = install_amend_push_ssh_mock(
            0,
            "remote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/67635 Fix foo [NEW]\n",
            SSH_ABANDONED,
            Some(&new_id),
            Some(capture.clone()),
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"amend-push","id":57,"form":{"repo":"/work/proj","remote":"origin","target":"master","recover":"new-id","amendPaths":["src/a.rs"]}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(result.contains("新 Change-Id"), "{result}");
        let sent = capture.borrow().clone();
        assert!(sent.contains("feat: x"), "{sent}");
        assert!(!sent.contains("Change-Id:"), "{sent}");
        assert!(host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "push")));
    }

    #[test]
    fn push_new_id_recovery_rewrites_message_only() {
        let new_id = format!("I{}", "f".repeat(40));
        let host = install_amend_push_ssh_mock(
            0,
            "remote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/67635 Fix foo [NEW]\n",
            SSH_ABANDONED,
            Some(&new_id),
            None,
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"push","id":58,"form":{"repo":"/work/proj","remote":"origin","target":"master","recover":"new-id"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(result.contains("\"committed\":true"), "{result}");
        assert!(result.contains("\"amended\":true"), "{result}");
        // Message-only rewrite: nothing is staged into the commit.
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "add")));
    }

    #[test]
    fn push_restore_recovery_restores_then_pushes() {
        let host = install_amend_push_ssh_mock(
            0,
            "remote: SUCCESS\nremote:   https://gerrit.example.com/c/team/proj/+/67589 Fix foo\n",
            &SSH_ABANDONED.replace("1111111111111111111111111111111111111111", "2222222222222222222222222222222222222222"),
            None,
            None,
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"push","id":59,"form":{"repo":"/work/proj","remote":"origin","target":"master","recover":"restore"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        let runs = host.process_runs();
        assert!(runs.iter().any(|r| r.program == "ssh" && r.args.iter().any(|a| a == "--restore")));
        assert!(!runs.iter().any(|r| r.args.iter().any(|a| a == "--amend")));
        assert!(runs.iter().any(|r| r.program == "git" && r.args.iter().any(|a| a == "push")), "{result} {:?}", runs);
    }

    #[test]
    fn restore_with_identical_patch_set_reports_no_push_needed() {
        let host = install_amend_push_ssh_mock(
            1,
            "! [remote rejected] HEAD -> refs/for/master (no new changes)",
            SSH_ABANDONED,
            None,
            None,
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"push","id":62,"form":{"repo":"/work/proj","remote":"origin","target":"master","recover":"restore"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(result.contains("无需推送"), "{result}");
        assert!(result.contains("\"exitCode\":null"), "{result}");
        assert!(!host.process_runs().iter().any(|r| r.program == "git" && r.args.iter().any(|a| a == "push")), "{:?}", host.process_runs());
    }

    #[test]
    fn closed_push_failure_posts_closed_change() {
        let host = install_amend_push_ssh_mock(
            1,
            "! [remote rejected] HEAD -> refs/for/master (change http://gerrit.example.com/c/team/proj/+/67589 closed)",
            SSH_ABANDONED,
            None,
            None,
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(PUSH_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":false"), "{result}");
        assert!(messages.iter().any(|m| m.contains("\"op\":\"closed-change\"") && m.contains("67589")), "{messages:?}");
    }

    /// Mock for the precheck op: two listed commits, the first carrying the
    /// Change-Id answered by the SSH channel, the second without one.
    fn install_precheck_mock(with_ssh: bool, ssh_json: &str) -> openidea_plugin::mock::MockHost {
        install_precheck_mock_fetch(with_ssh, ssh_json, 0, "")
    }

    fn install_precheck_mock_fetch(
        with_ssh: bool,
        ssh_json: &str,
        fetch_status: i32,
        fetch_stderr: &str,
    ) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let caps: Vec<&str> = if with_ssh {
            vec!["project.read", "process:git", "process:ssh", "storage", "vcs.read"]
        } else {
            vec!["project.read", "process:git", "storage", "vcs.read"]
        };
        let host = MockHost::install().with_capabilities(&caps);
        host.set_project_root(Some("/work/proj"));
        let fetch_stderr = fetch_stderr.to_string();
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(0, "origin\tssh://u@gerrit.example.com:29418/team/proj.git (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj.git (push)\n", "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains(" fetch ") {
                out(fetch_status, "", &fetch_stderr)
            } else if joined.contains("rev-parse --verify --quiet refs/remotes/") {
                out(1, "", "")
            } else if joined.contains(" log ") {
                out(0, "1111111111111111111111111111111111111111\x1f1111111\x1fA\x1fa@x.com\x1f2026-12-22T10:17:01+08:00\x1ffeat: x\x1ffeat: x\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\x1e2222222222222222222222222222222222222222\x1f2222222\x1fB\x1fb@x.com\x1f2026-12-22T09:00:00+08:00\x1ffeat: y\x1ffeat: y\x1e", "")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        if with_ssh {
            let ssh_json = ssh_json.to_string();
            host.on_process("ssh", move |args, _stdin| {
                let joined = args.join(" ");
                if joined.contains("gerrit version") {
                    Ok(ProcessOutput { status: Some(0), stdout: "gerrit version 3.9.7\n".into(), stderr: String::new() })
                } else if joined.contains("query") {
                    Ok(ProcessOutput { status: Some(0), stdout: ssh_json.clone(), stderr: String::new() })
                } else {
                    Ok(ProcessOutput { status: Some(1), stdout: String::new(), stderr: "unexpected ssh call".into() })
                }
            });
        }
        host
    }

    const PRECHECK_MSG: &str = r#"{"op":"precheck","id":70,"form":{"repo":"/work/proj","remote":"origin","target":"master"}}"#;

    #[test]
    fn precheck_reports_abandoned_and_missing_id() {
        let host = install_precheck_mock(true, SSH_ABANDONED);
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(result.contains("\"available\":true"), "{result}");
        assert!(result.contains("\"verdict\":\"abandoned\""), "{result}");
        assert!(result.contains("\"verdict\":\"no-change-id\""), "{result}");
        assert!(result.contains("67589"), "{result}");
        assert!(host.process_runs().iter().any(|r| r.program == "ssh" && r.args.iter().any(|a| a == "query")));
    }

    #[test]
    fn precheck_degrades_without_ssh_grant() {
        let host = install_precheck_mock(false, SSH_ABANDONED);
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(result.contains("\"available\":false"), "{result}");
        assert!(result.contains("\"verdict\":\"unchecked\""), "{result}");
        assert!(result.contains("\"verdict\":\"no-change-id\""), "{result}");
    }

    #[test]
    fn precheck_marks_noop_when_revision_matches() {
        let json = SSH_ABANDONED.replace("ABANDONED", "NEW");
        let host = install_precheck_mock(true, &json);
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"verdict\":\"noop\""), "{result}");
    }

    #[test]
    fn precheck_marks_update_when_revision_differs() {
        let json = SSH_ABANDONED.replace("ABANDONED", "NEW").replace("1111111111111111111111111111111111111111", "9999999999999999999999999999999999999999");
        let host = install_precheck_mock(true, &json);
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"verdict\":\"update\""), "{result}");
    }

    /// Mock for build_state: Gerrit remote, a fetch answered with
    /// (status, stderr) and a base commit that always exists.
    fn install_state_mock(
        remote_line: &str,
        fetch_status: i32,
        fetch_stderr: &str,
    ) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage", "vcs.read"]);
        host.set_project_root(Some("/work/proj"));
        let remote_line = remote_line.to_string();
        let fetch_stderr = fetch_stderr.to_string();
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(0, &remote_line, "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains(" fetch ") {
                out(fetch_status, "", &fetch_stderr)
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, "feature-6.7\n", "")
            } else if joined.contains("rev-parse --verify HEAD") {
                out(0, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n", "")
            } else if joined.contains("for-each-ref") {
                out(0, "origin/feature-6.7\norigin/master\n", "")
            } else if joined.contains("rev-parse --verify --quiet refs/remotes/origin/feature-6.7") {
                out(0, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n", "")
            } else if joined.contains(" log ") {
                out(0, "", "")
            } else if joined.contains("status --porcelain") {
                out(0, "", "")
            } else if joined.contains("ls-remote") {
                if remote_line.contains("192.0.2.1") {
                    out(128, "", "fatal: unable to connect\n")
                } else if remote_line.contains("github") {
                    out(0, "0123456789abcdef0123456789abcdef01234567\tHEAD\n", "")
                } else {
                    out(0, "0123456789abcdef0123456789abcdef01234567\tHEAD\nd08dfd28efa88b644d2cfd2fde4f55d379134a84\trefs/notes/review\n", "")
                }
            } else {
                out(1, "", "unexpected git call")
            }
        });
        host
    }

   const GERRIT_REMOTE_LINES: &str =
        "origin\tssh://u@gerrit.example.com:29418/team/proj.git (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj.git (push)\n";

    #[test]
    fn auto_fetch_setting_defaults_on_and_reads_switch() {
        let host = openidea_plugin::mock::MockHost::install().with_capabilities(&["storage"]);
        let plugin = GerritPush::default();
        assert!(plugin.auto_fetch_enabled());
        host.set_setting("autoFetch", "false");
        assert!(!plugin.auto_fetch_enabled());
        host.set_setting("autoFetch", "true");
        assert!(plugin.auto_fetch_enabled());
    }

    #[test]
    fn build_state_auto_fetches_target_branch_before_reading_base() {
        let host = install_state_mock(GERRIT_REMOTE_LINES, 0, "");
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(state.fatal.is_none(), "{:?}", state.fatal);
        let note = state.fetch_note.expect("auto-fetch note");
        assert!(note.ok, "{}", note.text);
        assert!(note.text.contains("origin/feature-6.7"), "{}", note.text);
        let runs = host.process_runs();
        let fetch_pos = runs
            .iter()
            .position(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch"))
            .expect("git fetch ran");
        assert_eq!(
            runs[fetch_pos].args.iter().map(String::as_str).collect::<Vec<_>>(),
            vec!["-C", "/work/proj", "fetch", "origin", "feature-6.7"]
        );
        let base_pos = runs
            .iter()
            .position(|r| r.args.iter().any(|a| a == "refs/remotes/origin/feature-6.7^{commit}"))
            .expect("base read");
        assert!(fetch_pos < base_pos, "fetch must run before the base commit is read");
    }

    #[test]
    fn auto_fetch_switch_off_skips_fetch() {
        let host = install_state_mock(GERRIT_REMOTE_LINES, 0, "");
        host.set_setting("autoFetch", "false");
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(state.fatal.is_none(), "{:?}", state.fatal);
        assert!(state.fetch_note.is_none());
        assert!(!host.process_runs().iter().any(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch")));
    }

    #[test]
    fn auto_fetch_failure_is_a_warning_not_fatal() {
        let host = install_state_mock(
            GERRIT_REMOTE_LINES,
            128,
            "fatal: unable to access 'https://gerrit.example.com/': Could not resolve host\n",
        );
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(state.fatal.is_none(), "{:?}", state.fatal);
        let note = state.fetch_note.expect("warning note");
        assert!(!note.ok, "{}", note.text);
        assert!(note.text.contains("origin/feature-6.7"), "{}", note.text);
        assert!(note.text.contains("Could not resolve host"), "{}", note.text);
        // The state is still built from the locally known remote state.
        assert!(state.base_found);
        assert_eq!(state.target, "feature-6.7");
    }

    #[test]
    fn auto_fetch_missing_remote_branch_stays_quiet() {
        let host = install_state_mock(GERRIT_REMOTE_LINES, 128, "fatal: couldn't find remote ref feature-6.7\n");
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(state.fatal.is_none(), "{:?}", state.fatal);
        assert!(state.fetch_note.is_none(), "a new branch has nothing to fetch yet");
        assert!(host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "fetch")));
    }

    #[test]
    fn auto_fetch_skips_non_gerrit_remote() {
        let remote = "origin\thttps://github.com/u/proj.git (fetch)\norigin\thttps://github.com/u/proj.git (push)\n";
        let host = install_state_mock(remote, 0, "");
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(state.push_blocked.is_some());
        assert!(state.fetch_note.is_none());
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "fetch")));
    }

    /// Mock with a self-hosted GitLab remote (named gitlab, port 9022) and a
    /// Gerrit remote (origin, port 29418) on the same repository.
    fn install_two_remote_mock() -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install()
            .with_capabilities(&["project.read", "process:git", "process:ssh", "storage", "vcs.read", "events"]);
        host.set_project_root(Some("/work/proj"));
        // The self-hosted GitLab is only known to be non-Gerrit by what its SSH
        // server answers; the Gerrit remote answers `gerrit version`.
        host.on_process("ssh", |args, _stdin| {
            let joined = args.join(" ");
            if joined.contains("gitlab.example.com") {
                Ok(ProcessOutput {
                    status: Some(1),
                    stdout: String::new(),
                    stderr: "Welcome to GitLab, @git! This server does not provide shell access.\n".into(),
                })
            } else {
                Ok(ProcessOutput {
                    status: Some(0),
                    stdout: "gerrit version 3.9.7\n".into(),
                    stderr: String::new(),
                })
            }
        });
        host.set_vcs_repositories(vec![openidea_plugin::RepositoryInfo {
            root: "/work/proj".into(),
            branch: Some("feature-6.7".into()),
            upstream: Some("origin/feature-6.7".into()),
            ahead: 2,
            remotes: vec![
                ("gitlab".into(), "ssh://git@gitlab.example.com:9022/team/proj.git".into()),
                ("origin".into(), "ssh://u@gerrit.example.com:29418/team/proj".into()),
            ],
            ..Default::default()
        }]);
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(
                    0,
                    "gitlab\tssh://git@gitlab.example.com:9022/team/proj.git (fetch)\ngitlab\tssh://git@gitlab.example.com:9022/team/proj.git (push)\norigin\tssh://u@gerrit.example.com:29418/team/proj (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj (push)\n",
                    "",
                )
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains(" fetch ") {
                out(0, "", "")
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, "feature-6.7\n", "")
            } else if joined.contains("rev-parse --verify HEAD") {
                out(0, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n", "")
            } else if joined.contains("for-each-ref") {
                if joined.contains("refs/heads") {
                    out(0, "feature-6.7\nmaster\n", "")
                } else {
                    out(0, "", "")
                }
            } else if joined.contains("refs/remotes/origin/feature-6.7") {
                out(0, "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n", "")
            } else if joined.contains("rev-list --count") {
                out(0, "2\n", "")
            } else if joined.contains(" log ") {
                out(0, "", "")
            } else if joined.contains("status --porcelain") {
                out(0, "", "")
            } else if joined.contains("ls-remote") {
                if joined.contains("gitlab.example.com") {
                    out(0, "0123456789abcdef0123456789abcdef01234567\tHEAD\n", "")
                } else {
                    out(0, "0123456789abcdef0123456789abcdef01234567\tHEAD\nd08dfd28efa88b644d2cfd2fde4f55d379134a84\trefs/notes/review\n", "")
                }
            } else {
                out(1, "", "unexpected git call")
            }
        });
        host
    }

   #[test]
   fn switching_to_a_gitlab_remote_blocks_push_and_never_becomes_the_default() {
        let host = install_two_remote_mock();
        let mut plugin = GerritPush::default();
        // A remembered blocked remote (saved by an older build) is skipped for
        // the default choice: the Gerrit remote wins.
        let legacy = Prefs { last_remote: "gitlab".into(), ..Default::default() };
        let state = plugin.build_state(&host.invocation(), &legacy, "", "", "");
        assert_eq!(state.remote, "origin");
        assert!(state.push_blocked.is_none(), "{:?}", state.push_blocked);
        assert!(state.fetch_note.is_some());
        assert!(state.base_found);
        // An explicit switch to gitlab shows the blocked state: no fetch, no
        // hook hint and no commit list for a refs/for/ push that cannot happen.
        let fetches = |host: &openidea_plugin::mock::MockHost| {
            host.process_runs()
                .into_iter()
                .filter(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch"))
                .count()
        };
        let before = fetches(&host);
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "gitlab", "feature-6.7");
        assert_eq!(state.remote, "gitlab");
        let reason = state.push_blocked.expect("gitlab remote is blocked");
        assert!(reason.contains("gitlab.example.com"), "{reason}");
        assert!(state.fetch_note.is_none());
        assert!(state.hook_hint.is_empty());
        assert!(state.commits.is_empty());
        assert!(!state.base_found);
        assert_eq!(fetches(&host), before, "a blocked remote must not be fetched");
        // The backend refuses the push before any git push runs.
        let form = PushForm {
            repo: "/work/proj".into(),
            remote: "gitlab".into(),
            target: "feature-6.7".into(),
            ..Default::default()
        };
        let result = plugin.push_response(&PushReq { id: 7, form }, &host.invocation());
        assert!(!result.ok);
        assert!(result.error.unwrap_or_default().contains("gitlab.example.com"));
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "push")));
    }

    #[test]
    fn refresh_does_not_remember_a_blocked_remote_and_follows_default_target_status() {
        let host = install_two_remote_mock();
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"refresh","id":1,"repo":"/work/proj","remote":"gitlab","target":"feature-6.7"}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let state = messages
            .iter()
            .find(|m| m.contains("\"reason\":\"refresh\""))
            .expect("refresh state posted");
        assert!(state.contains("\"remote\":\"gitlab\""), "{state}");
        assert!(state.contains("\"pushBlocked\":\""), "{state}");
        let saved = host.storage().get("prefs").cloned().unwrap_or_default();
        assert!(!saved.contains("\"lastRemote\":\"gitlab\""), "{saved}");
        assert!(saved.contains("\"lastRepo\":\"/work/proj\""), "{saved}");
        // Switching back to the Gerrit remote (target == current branch) also
        // refreshes the window status item although a target string was sent.
        plugin.handle_message(
            r#"{"op":"refresh","id":2,"repo":"/work/proj","remote":"origin","target":"feature-6.7"}"#,
            &host.invocation(),
        );
        let saved = host.storage().get("prefs").cloned().unwrap_or_default();
        assert!(saved.contains("\"lastRemote\":\"origin\""), "{saved}");
        let item = host.status_items().get("gerrit-push").cloned().expect("status item");
        assert_eq!(item.text, "Gerrit ⇡ 2");
    }

    #[test]
    fn status_bar_skips_a_remembered_blocked_remote() {
        let host = install_two_remote_mock();
        let mut plugin = GerritPush::default();
        plugin.prefs = Some(Prefs { last_remote: "gitlab".into(), ..Default::default() });
        plugin.update_status_item(&host.invocation());
        let item = host.status_items().get("gerrit-push").cloned().expect("status item");
        assert_eq!(item.text, "Gerrit ⇡ 2", "{:?}", item);
    }

    #[test]
    fn auto_fetch_skips_option_like_target_branch() {
        let host = install_state_mock(GERRIT_REMOTE_LINES, 0, "");
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "--upload-pack=touch");
        assert!(state.fetch_note.is_none());
        assert!(
            !host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "fetch")),
            "unsafe branch names must never reach git fetch"
        );
    }

    #[test]
    fn auto_fetch_skips_refspec_like_target_branch() {
        let host = install_state_mock(GERRIT_REMOTE_LINES, 0, "");
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "a:refs/heads/master");
        assert!(state.fetch_note.is_none());
        assert!(
            !host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "fetch")),
            "a refspec-like target must never reach git fetch"
        );
    }

    #[test]
    fn precheck_auto_fetches_and_skips_immediate_repeat() {
        let host = install_precheck_mock(true, SSH_ABANDONED);
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let first = view_texts(&host);
        let result = first
            .iter()
            .find(|m| m.contains("\"op\":\"precheck-result\""))
            .expect("precheck-result sent")
            .clone();
        assert!(result.contains("\"fetch\":{\"ok\":true"), "{result}");
        assert!(result.contains("已自动 fetch origin/master"), "{result}");
        assert!(result.contains("\"baseChanged\":false"), "{result}");
        assert!(host.process_runs().iter().any(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch")));
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let all = view_texts(&host);
        let results: Vec<&String> = all.iter().filter(|m| m.contains("\"op\":\"precheck-result\"")).collect();
        assert_eq!(results.len(), 2);
        assert!(results[1].contains("\"fetch\":{\"ok\":true"), "{}", results[1]);
        assert!(results[1].contains("已自动 fetch origin/master"), "{}", results[1]);
        let fetch_runs = host
            .process_runs()
            .into_iter()
            .filter(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch"))
            .count();
        assert_eq!(fetch_runs, 1, "an immediate repeat precheck must reuse the fetch just made");
    }

    #[test]
    fn repeated_state_load_replays_the_fetch_note_without_refetching() {
        // Opening the dialog runs ready, then open-push posts a reload that runs
        // ready again; both states must carry the same fetch note (no flash).
        let host = install_state_mock(GERRIT_REMOTE_LINES, 0, "");
        let mut plugin = GerritPush::default();
        let first = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        let second = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        let first_note = first.fetch_note.expect("first state has the fetch note");
        let second_note = second.fetch_note.expect("second state replays the fetch note");
        assert_eq!(first_note.text, second_note.text);
        let fetch_runs = host
            .process_runs()
            .into_iter()
            .filter(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch"))
            .count();
        assert_eq!(fetch_runs, 1, "the reload right after opening must reuse the fetch result");
    }

    #[test]
    fn precheck_reports_base_changed_when_fetch_moves_base() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let host = MockHost::install()
            .with_capabilities(&["project.read", "process:git", "process:ssh", "storage", "vcs.read"]);
        host.set_project_root(Some("/work/proj"));
        let base_reads = std::sync::Arc::new(AtomicUsize::new(0));
        let reads = base_reads.clone();
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(0, GERRIT_REMOTE_LINES, "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains(" fetch ") {
                out(0, "", "")
            } else if joined.contains("rev-parse --verify --quiet refs/remotes/") {
                let n = reads.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    out(0, "1111111111111111111111111111111111111111\n", "")
                } else {
                    out(0, "3333333333333333333333333333333333333333\n", "")
                }
            } else if joined.contains(" log ") {
                out(0, "2222222222222222222222222222222222222222\x1f2222222\x1fB\x1fb@x.com\x1f2026-12-22T09:00:00+08:00\x1ffeat: y\x1ffeat: y\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\x1e", "")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        host.on_process("ssh", |args, _stdin| {
            let stdout = if args.join(" ").contains("gerrit version") {
                "gerrit version 3.9.7\n".to_string()
            } else {
                SSH_ABANDONED.replace("ABANDONED", "NEW")
            };
            Ok(ProcessOutput { status: Some(0), stdout, stderr: String::new() })
        });
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages
            .iter()
            .find(|m| m.contains("\"op\":\"precheck-result\""))
            .expect("precheck-result sent");
        assert!(result.contains("\"baseChanged\":true"), "{result}");
        assert_eq!(base_reads.load(Ordering::SeqCst), 2, "the base is read again after a successful fetch");
    }

    #[test]
    fn precheck_continues_when_auto_fetch_fails() {
        let host = install_precheck_mock_fetch(
            true,
            SSH_ABANDONED,
            128,
            "fatal: unable to access 'https://gerrit.example.com/': Failed to connect\n",
        );
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages
            .iter()
            .find(|m| m.contains("\"op\":\"precheck-result\""))
            .expect("precheck-result sent");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(result.contains("\"fetch\":{\"ok\":false"), "{result}");
        assert!(result.contains("Failed to connect"), "{result}");
        assert!(result.contains("\"verdict\":\"abandoned\""), "{result}");
    }

    #[test]
    fn english_messages_follow_the_ui_language() {
        let guard = i18n::with_test_lang(i18n::Lang::En);
        let item = status_item_for("repo", false, "feature", "origin", "master", Some(2));
        assert!(item.tooltip.unwrap_or_default().contains("2 commits ahead"));
        assert!(friendly_error("no new changes").contains("No new Change"));
        assert!(t!("auto_fetched_remote_branch", remote = "origin", branch = "main").contains("Auto-fetched origin/main"));
        let state = State { lang: i18n::web_lang().into(), ..Default::default() };
        assert_eq!(state.lang, "en");
        drop(guard);
        let zh_item = status_item_for("repo", false, "feature", "origin", "master", Some(2));
        assert!(zh_item.tooltip.unwrap_or_default().contains("领先"));
    }

    /// Host for the remote-kind probe tests: records every spawned program,
    /// answers through the handlers, and grants storage for the probe cache.
    fn probe_host(capabilities: &[&str]) -> openidea_plugin::mock::MockHost {
        openidea_plugin::mock::MockHost::install().with_capabilities(capabilities)
    }

    #[test]
    fn ssh_gerrit_version_identifies_gerrit_and_is_cached() {
        use openidea_plugin::ProcessOutput;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let host = probe_host(&["process:git", "process:ssh", "storage"]);
        let ssh_calls = std::sync::Arc::new(AtomicUsize::new(0));
        let calls = ssh_calls.clone();
        host.on_process("ssh", move |args, _stdin| {
            calls.fetch_add(1, Ordering::SeqCst);
            assert!(args.iter().any(|a| a == "version"), "{args:?}");
            Ok(ProcessOutput { status: Some(0), stdout: "gerrit version 3.9.7\n".into(), stderr: String::new() })
        });
        let mut plugin = GerritPush::default();
        let url = "ssh://u@gerrit.example.com:29418/team/proj.git";
        assert_eq!(plugin.remote_kind("/work/proj", url, true), RemoteKind::Gerrit);
        assert_eq!(plugin.remote_kind("/work/proj", url, true), RemoteKind::Gerrit);
        assert_eq!(ssh_calls.load(Ordering::SeqCst), 1, "the second lookup must use the cache");
        assert!(
            !host.process_runs().iter().any(|r| r.program == "git"),
            "an SSH-answered Gerrit needs no git probe"
        );
    }

    #[test]
    fn ssh_non_gerrit_answer_marks_the_remote_and_skips_ls_remote() {
        use openidea_plugin::ProcessOutput;

        let host = probe_host(&["process:git", "process:ssh", "storage"]);
        host.on_process("ssh", |_args, _stdin| {
            Ok(ProcessOutput {
                status: Some(1),
                stdout: String::new(),
                stderr: "Hi u! You've successfully authenticated, but GitHub does not provide shell access.\n".into(),
            })
        });
        let mut plugin = GerritPush::default();
        let reason = plugin
            .push_blocked_reason("/work/proj", "origin", "git@git.example.com:u/proj.git")
            .expect("blocked");
        assert!(reason.contains("git.example.com"), "{reason}");
        assert!(
            !host.process_runs().iter().any(|r| r.program == "git"),
            "no ls-remote fallback after an SSH answer"
        );
    }

    #[test]
    fn ssh_transport_failure_falls_back_to_ls_remote() {
        use openidea_plugin::ProcessOutput;

        let host = probe_host(&["process:git", "process:ssh", "storage"]);
        host.on_process("ssh", |_args, _stdin| {
            Ok(ProcessOutput {
                status: Some(255),
                stdout: String::new(),
                stderr: "ssh: connect to host gerrit.example.com port 29418: Connection refused\n".into(),
            })
        });
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            assert!(joined.contains("ls-remote"), "{joined}");
            Ok(ProcessOutput {
                status: Some(0),
                stdout: "1111111111111111111111111111111111111111\tHEAD\nd08dfd28efa88b644d2cfd2fde4f55d379134a84\trefs/notes/review\n".into(),
                stderr: String::new(),
            })
        });
        let mut plugin = GerritPush::default();
        let kind = plugin.remote_kind("/work/proj", "ssh://u@gerrit.example.com:29418/team/proj.git", true);
        assert_eq!(kind, RemoteKind::Gerrit);
        assert!(host.process_runs().iter().any(|r| r.program == "ssh"));
        assert!(host
            .process_runs()
            .iter()
            .any(|r| r.program == "git" && r.args.iter().any(|a| a == "ls-remote")));
    }

    #[test]
    fn ls_remote_plain_refs_never_conclude_not_gerrit() {
        use openidea_plugin::ProcessOutput;

        let host = probe_host(&["process:git", "storage"]);
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            assert!(joined.contains("ls-remote"), "{joined}");
            // The cheap query sees HEAD but no Gerrit refs; the change-ref query is empty.
            // A brand-new Gerrit project (or one whose meta refs this user cannot
            // read) answers exactly like this, so it must not be blocked.
            let stdout = if joined.contains("refs/changes/*") {
                String::new()
            } else {
                "0123456789abcdef0123456789abcdef01234567\tHEAD\n".to_string()
            };
            Ok(ProcessOutput { status: Some(0), stdout, stderr: String::new() })
        });
        let mut plugin = GerritPush::default();
        let url = "https://git.example.com/u/proj.git";
        assert!(plugin.push_blocked_reason("/work/proj", "origin", url).is_none(), "plain refs must not block");
        assert_eq!(plugin.remote_kind("/work/proj", url, true), RemoteKind::Unknown);
        let runs = host.process_runs();
        assert_eq!(runs.len(), 2, "cheap refs first, change refs second: {runs:?}");
        assert!(!runs[0].args.iter().any(|a| a == "refs/changes/*"), "{runs:?}");
        assert!(runs[1].args.iter().any(|a| a == "refs/changes/*"), "{runs:?}");
    }

    #[test]
    fn failed_probe_stays_unknown_and_does_not_block() {
        use openidea_plugin::ProcessOutput;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let host = probe_host(&["process:git", "storage"]);
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        host.on_process("git", move |_args, _stdin| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(ProcessOutput { status: Some(128), stdout: String::new(), stderr: "fatal: Authentication failed\n".into() })
        });
        let mut plugin = GerritPush::default();
        let url = "https://git.internal.example.com/team/proj.git";
        assert!(plugin.push_blocked_reason("/work/proj", "origin", url).is_none());
        assert_eq!(plugin.remote_kind("/work/proj", url, true), RemoteKind::Unknown);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the inconclusive answer is cached briefly");
    }

    #[test]
    fn local_path_remote_is_not_probed() {
        let host = probe_host(&["process:git", "process:ssh", "storage"]);
        let mut plugin = GerritPush::default();
        assert_eq!(plugin.remote_kind("/work/proj", "/srv/git/proj.git", true), RemoteKind::Unknown);
        assert_eq!(plugin.remote_kind("/work/proj", "C:\\repos\\proj", true), RemoteKind::Unknown);
        assert!(host.process_runs().is_empty(), "{:?}", host.process_runs());
    }

    #[test]
    fn unknown_remote_probe_failure_marks_status_without_blocking() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install()
            .with_capabilities(&["project.read", "process:git", "storage", "vcs.read", "events"]);
        host.set_project_root(Some("/work/proj"));
        host.set_vcs_repositories(vec![openidea_plugin::RepositoryInfo {
            root: "/work/proj".into(),
            branch: Some("master".into()),
            ahead: 3,
            remotes: vec![("origin".into(), "https://git.example.com/u/proj.git".into())],
            ..Default::default()
        }]);
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains("remote -v") {
                out(0, "origin\thttps://git.example.com/u/proj.git (fetch)\norigin\thttps://git.example.com/u/proj.git (push)\n", "")
            } else if joined.contains("ls-remote") {
                out(128, "", "fatal: unable to access 'https://git.example.com/u/proj.git/': Recv failure: Connection was reset\n")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        let mut plugin = GerritPush::default();
        plugin.update_status_item(&host.invocation());
        let item = host.status_items()["gerrit-push"].clone();
        assert_eq!(item.text, "Gerrit ?");
        let tooltip = item.tooltip.unwrap_or_default();
        assert!(tooltip.contains("无法确认"), "{tooltip}");
        // A failed probe never blocks pushing.
        let url = "https://git.example.com/u/proj.git";
        assert_eq!(plugin.remote_kind("/work/proj", url, true), RemoteKind::Unknown);
        assert!(plugin.push_blocked_reason("/work/proj", "origin", url).is_none());
    }

    #[test]
    fn builtin_non_gerrit_host_skips_all_probes() {
        let host = probe_host(&["process:git", "process:ssh", "storage"]);
        let mut plugin = GerritPush::default();
        for url in ["https://github.com/u/proj.git", "git@github.com:u/proj.git"] {
            let reason = plugin.push_blocked_reason("/work/proj", "origin", url).expect("blocked");
            assert!(reason.contains("github.com"), "{reason}");
        }
        assert!(host.process_runs().is_empty(), "built-in hosts need no probe: {:?}", host.process_runs());
    }

    #[test]
    fn failed_auto_fetch_is_not_retried_within_the_failure_cooldown() {
        let host = install_state_mock(GERRIT_REMOTE_LINES, 128, "fatal: unable to connect\n");
        let mut plugin = GerritPush::default();
        let first = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        let note = first.fetch_note.expect("failure note");
        assert!(note.text.contains("unable to connect"), "{}", note.text);
        let second = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(second.fetch_note.is_some());
        let fetches = host
            .process_runs()
            .into_iter()
            .filter(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch"))
            .count();
        assert_eq!(fetches, 1, "a just-failed fetch must not run again inside the cooldown");
    }

    #[test]
    fn unknown_remote_skips_auto_fetch_when_dialog_opens() {
        let remote = "origin\thttp://192.0.2.1/foo.git (fetch)\norigin\thttp://192.0.2.1/foo.git (push)\n";
        let host = install_state_mock(remote, 0, "");
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(state.fatal.is_none(), "{:?}", state.fatal);
        assert!(state.remote_unknown, "probe failure leaves the remote unconfirmed");
        assert!(state.push_blocked.is_none(), "{:?}", state.push_blocked);
        assert!(state.fetch_note.is_none(), "an unconfirmed remote must not run the implicit fetch");
        assert!(
            !host.process_runs().iter().any(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch")),
            "no git fetch for an unconfirmed remote"
        );
    }

    #[test]
    fn precheck_on_unconfirmed_ssh_remote_skips_query_and_fetch() {
        let host = install_precheck_mock(false, SSH_ABANDONED);
        let mut plugin = GerritPush::default();
        plugin.handle_message(PRECHECK_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"available\":false"), "{result}");
        assert!(result.contains("探测失败"), "{result}");
        assert!(result.contains("\"verdict\":\"unchecked\""), "{result}");
        assert!(
            !host.process_runs().iter().any(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch")),
            "an unconfirmed remote must not run the implicit precheck fetch"
        );
        assert!(!host.process_runs().iter().any(|r| r.program == "ssh"), "{:?}", host.process_runs());
    }

    #[test]
    fn precheck_on_http_remote_skips_fetch_and_reports_unavailable() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage", "vcs.read"]);
        host.set_project_root(Some("/work/proj"));
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(0, "origin\thttps://example.com/proj.git (fetch)\norigin\thttps://example.com/proj.git (push)\n", "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains("ls-remote") {
                out(0, "0123456789abcdef0123456789abcdef01234567\tHEAD\nd08dfd28efa88b644d2cfd2fde4f55d379134a84\trefs/notes/review\n", "")
            } else if joined.contains("rev-parse --verify --quiet refs/remotes/") {
                out(1, "", "")
            } else if joined.contains(" log ") {
                out(0, "1111111111111111111111111111111111111111\x1f1111111\x1fA\x1fa@x.com\x1f2026-12-24T10:00:00+08:00\x1ffeat: x\x1ffeat: x\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\x1e", "")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        let mut plugin = GerritPush::default();
        plugin.handle_message(
            r#"{"op":"precheck","id":9,"form":{"repo":"/work/proj","remote":"origin","target":"master"}}"#,
            &host.invocation(),
        );
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"precheck-result\"")).expect("precheck-result sent");
        assert!(result.contains("\"available\":false"), "{result}");
        assert!(result.contains("不是 SSH 地址"), "{result}");
        assert!(result.contains("\"verdict\":\"unchecked\""), "{result}");
        assert!(
            !host.process_runs().iter().any(|r| r.program == "git" && r.args.iter().any(|a| a == "fetch")),
            "an HTTP remote must not run the implicit precheck fetch"
        );
    }

    #[test]
    fn inconclusive_probe_backoff_grows_and_is_capped() {
        // First retry after the base window, then doubling, capped at the max.
        assert_eq!(GerritPush::unknown_ttl_ms(1), REMOTE_UNKNOWN_TTL_MS);
        assert_eq!(GerritPush::unknown_ttl_ms(2), REMOTE_UNKNOWN_TTL_MS * 2);
        assert_eq!(GerritPush::unknown_ttl_ms(3), REMOTE_UNKNOWN_TTL_MS * 4);
        assert_eq!(GerritPush::unknown_ttl_ms(100), REMOTE_UNKNOWN_MAX_TTL_MS);
        assert_eq!(GerritPush::unknown_ttl_ms(0), REMOTE_UNKNOWN_TTL_MS, "a missing count behaves like the first miss");
    }

    #[test]
    fn repeated_unknown_probes_record_their_miss_count() {
        use openidea_plugin::ProcessOutput;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let host = probe_host(&["process:git", "storage"]);
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        host.on_process("git", move |_args, _stdin| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(ProcessOutput { status: Some(128), stdout: String::new(), stderr: "fatal: Authentication failed\n".into() })
        });
        let mut plugin = GerritPush::default();
        let url = "https://git.internal.example.com/team/proj.git";
        assert_eq!(plugin.remote_kind("/work/proj", url, true), RemoteKind::Unknown);
        assert_eq!(plugin.remote_kind_cache()[0].misses, 1);
        // Make the cached answer stale so the next lookup probes again.
        plugin.remote_kinds.as_mut().expect("cache loaded")[0].at = 0;
        assert_eq!(plugin.remote_kind("/work/proj", url, true), RemoteKind::Unknown);
        assert_eq!(plugin.remote_kind_cache()[0].misses, 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one failing ls-remote per probe, one probe each time");
    }

    #[test]
    fn exhausted_probe_budget_skips_the_probe_and_caches_nothing() {
        let host = probe_host(&["process:git", "storage"]);
        let mut plugin = GerritPush::default();
        let url = "https://git.example.com/u/proj.git";
        assert_eq!(plugin.remote_kind_with_budget("/work/proj", url, true, 0), RemoteKind::Unknown);
        assert!(host.process_runs().is_empty(), "{:?}", host.process_runs());
        assert!(plugin.remote_kind_cache().is_empty(), "a skipped probe must not be cached");
    }

    #[test]
    fn credentials_in_remote_urls_never_reach_the_page_or_git_output() {
        // Built at run time so no credential-shaped literal sits in the source.
        let secret = format!("{}{}", "dummy", "pw");
        let url = format!("https://alice:{secret}@git.example.com/u/proj.git");
        let host = install_status_mock_remote(&url, Some("1"), true);
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        let json = serde_json::to_string(&state).unwrap();
        assert!(!json.contains(&secret), "{json}");
        assert!(json.contains("https://git.example.com/u/proj.git"), "{json}");
        assert!(!json.contains("alice@"), "{json}");
        // git's own error text carrying the credentialed URL is masked too.
        let out = compose_output(
            "",
            &format!("fatal: unable to access 'https://alice:{secret}@git.example.com/u/proj.git/': 403"),
        );
        assert!(!out.contains(&secret), "{out}");
        assert!(out.contains("https://git.example.com"), "{out}");
    }

    #[test]
    fn a_probe_cut_short_by_budget_is_not_cached() {
        let host = probe_host(&["process:git", "storage"]);
        let mut plugin = GerritPush::default();
        let url = "https://git.example.com/u/p.git";
        let cut = probe::Detection {
            kind: RemoteKind::Unknown,
            evidence: "probe-budget-exhausted",
            budget_exhausted: true,
        };
        assert_eq!(plugin.record_detection(url, &cut), RemoteKind::Unknown);
        assert!(plugin.remote_kind_cache().is_empty(), "a cut-short probe must not be cached");
        let answered = probe::Detection { kind: RemoteKind::Unknown, evidence: "ls-remote-failed", budget_exhausted: false };
        assert_eq!(plugin.record_detection(url, &answered), RemoteKind::Unknown);
        assert_eq!(plugin.remote_kind_cache().len(), 1, "an answered probe is cached");
        assert!(host.process_runs().is_empty());
    }

    #[test]
    fn a_legacy_probe_cache_is_not_trusted() {
        use openidea_plugin::ProcessOutput;

        let host = probe_host(&["process:git", "storage"]);
        // Older builds persisted a bare array in which ls-remote alone could
        // mark a remote not Gerrit; such an answer must not survive the upgrade.
        let legacy = format!(
            "[{{\"url\":\"https://git.example.com/u/p.git\",\"kind\":\"notGerrit\",\"at\":{}}}]",
            now_ms()
        );
        openidea_plugin::host::storage::set(REMOTE_KINDS_KEY, &legacy).expect("seed legacy cache");
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            assert!(joined.contains("ls-remote"), "{joined}");
            Ok(ProcessOutput { status: Some(0), stdout: "0123456789abcdef0123456789abcdef01234567\tHEAD\n".into(), stderr: String::new() })
        });
        let mut plugin = GerritPush::default();
        let url = "https://git.example.com/u/p.git";
        assert!(
            plugin.push_blocked_reason("/work/proj", "origin", url).is_none(),
            "a legacy notGerrit answer must not block"
        );
        assert!(
            host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "ls-remote")),
            "the legacy cache must be dropped and re-probed: {:?}",
            host.process_runs()
        );
    }

    #[test]
    fn a_probe_cache_from_another_schema_version_is_ignored() {
        let host = probe_host(&["process:git", "storage"]);
        let old = format!(
            "{{\"version\":1,\"entries\":[{{\"url\":\"https://git.example.com/u/p.git\",\"kind\":\"notGerrit\",\"at\":{}}}]}}",
            now_ms()
        );
        openidea_plugin::host::storage::set(REMOTE_KINDS_KEY, &old).expect("seed v1 cache");
        let mut plugin = GerritPush::default();
        let url = "https://git.example.com/u/p.git";
        assert_eq!(plugin.remote_kind("/work/proj", url, false), RemoteKind::Unknown, "a cache of another schema version is not trusted");
        assert!(plugin.remote_kind_cache().is_empty());
        assert!(host.process_runs().is_empty());
    }

    #[test]
    fn probe_cache_never_stores_credentials() {
        use openidea_plugin::ProcessOutput;

        let secret = format!("{}{}", "dummy", "pw");
        let host = probe_host(&["process:git", "storage"]);
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            assert!(joined.contains("ls-remote"), "{joined}");
            Ok(ProcessOutput {
                status: Some(0),
                stdout: "0123456789abcdef0123456789abcdef01234567\tHEAD\nd08dfd28efa88b644d2cfd2fde4f55d379134a84\trefs/notes/review\n".into(),
                stderr: String::new(),
            })
        });
        let url = format!("https://alice:{secret}@git.example.com/u/p.git");
        let mut plugin = GerritPush::default();
        assert_eq!(plugin.remote_kind("/work/proj", &url, true), RemoteKind::Gerrit);
        let stored = host.storage().get(REMOTE_KINDS_KEY).cloned().unwrap_or_default();
        assert!(stored.contains("https://git.example.com/u/p.git"), "{stored}");
        assert!(!stored.contains(&secret), "credentials must never reach storage: {stored}");
        // The cache is keyed by the redacted URL, so the same remote still hits it.
        assert_eq!(plugin.remote_kind("/work/proj", &url, true), RemoteKind::Gerrit);
        assert_eq!(host.process_runs().len(), 1, "{:?}", host.process_runs());
    }

    #[test]
    fn credentials_are_redacted_on_early_fatal_returns_too() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let secret = format!("{}{}", "dummy", "pw");
        let url = format!("https://alice:{secret}@git.example.com/u/proj.git");
        let mock_url = url.clone();
        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage", "vcs.read"]);
        host.set_project_root(Some("/work/proj"));
        host.set_vcs_repositories(vec![openidea_plugin::RepositoryInfo {
            root: "/work/proj".into(),
            branch: Some("master".into()),
            ..Default::default()
        }]);
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
            } else if joined.contains("remote -v") {
                out(0, &format!("origin\t{mock_url} (fetch)\norigin\t{mock_url} (push)\n"), "")
            } else if joined.contains("ls-remote") {
                out(0, "0123456789abcdef0123456789abcdef01234567\tHEAD\nd08dfd28efa88b644d2cfd2fde4f55d379134a84\trefs/notes/review\n", "")
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, "master\n", "")
            } else if joined.contains("for-each-ref") {
                out(0, "", "")
            } else if joined.contains("rev-parse --verify HEAD") {
                out(1, "", "fatal: Needed a single revision\n")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        assert!(state.fatal.is_some(), "an empty repository is a fatal state: {:?}", state.fatal);
        let json = serde_json::to_string(&state).expect("state json");
        assert!(!json.contains(&secret), "{json}");
        assert!(json.contains("https://git.example.com/u/proj.git"), "{json}");
    }

    #[test]
    fn program_states_reach_the_dialog_state() {
        let host = install_state_mock(GERRIT_REMOTE_LINES, 0, "");
        host.set_program_state("git", ProgramState::Changed);
        host.set_program_state("ssh", ProgramState::NotApproved);
        let mut plugin = GerritPush::default();
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        let json = serde_json::to_string(&state).expect("state json");
        assert!(json.contains("\"programs\":{\"git\":\"changed\",\"ssh\":\"not-approved\"}"), "{json}");
    }

    #[test]
    fn approve_program_message_asks_the_host_and_reports_the_new_state() {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage"]);
        host.set_project_root(Some("/work/proj"));
        host.set_program_state("git", ProgramState::NotApproved);
        host.on_process("git", |_args, _stdin| {
            Ok(ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        host.answer_next_prompt(Some(&["allow"]));
        let mut plugin = GerritPush::default();
        plugin.handle_message(r#"{"op":"approve-program","program":"git"}"#, &host.invocation());
        let texts = view_texts(&host);
        let msg = texts.iter().find(|m| m.contains("\"op\":\"program-result\"")).expect("program-result posted");
        assert!(msg.contains("\"ok\":true"), "{msg}");
        assert!(msg.contains("\"git\":\"ready\""), "{msg}");
    }

    #[test]
    fn unapproved_git_blocks_pushes_before_running_git() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage"]);
        host.set_project_root(Some("/work/proj"));
        host.set_program_state("git", ProgramState::NotApproved);
        host.on_process("git", |_args, _stdin| {
            Ok(openidea_plugin::ProcessOutput { status: Some(0), stdout: String::new(), stderr: String::new() })
        });
        let mut plugin = GerritPush::default();
        let form = PushForm {
            repo: "/work/proj".into(),
            remote: "origin".into(),
            target: "master".into(),
            ..Default::default()
        };
        let result = plugin.push_response(&PushReq { id: 71, form }, &host.invocation());
        assert!(!result.ok);
        let err = result.error.unwrap_or_default();
        assert!(err.contains("Git 授权尚未确认"), "{err}");
        assert!(host.process_runs().is_empty(), "no git may run: {:?}", host.process_runs());
    }

    #[test]
    fn ssh_program_state_has_a_specific_reason() {
        let host = probe_host(&[]);
        let plugin = GerritPush::default();
        let reason = plugin.ssh_blocked_reason(&host.invocation()).expect("ssh is not granted");
        assert!(reason.contains("process:ssh"), "{reason}");
        assert!(git_blocked_message(ProgramState::Changed).contains("Git"));
        assert!(host.process_runs().is_empty());
    }

    #[test]
    fn low_call_budget_skips_status_and_dialog_git_work() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install()
            .with_capabilities(&["project.read", "process:git", "process:ssh", "storage", "vcs.read", "events"]);
        host.set_project_root(Some("/work/proj"));
        host.on_process("git", |_args, _stdin| {
            Err(openidea_plugin::Error::Failed("no git process expected under a tiny call budget".into()))
        });
        host.on_process("ssh", |_args, _stdin| {
            Err(openidea_plugin::Error::Failed("no ssh process expected under a tiny call budget".into()))
        });
        host.set_call_budget(Some(80), 100);
        let mut plugin = GerritPush::default();
        plugin.update_status_item(&host.invocation());
        assert!(host.process_runs().is_empty(), "{:?}", host.process_runs());
        let state = plugin.build_state(&host.invocation(), &Prefs::default(), "", "", "");
        let fatal = state.fatal.unwrap_or_default();
        assert!(fatal.contains("预算"), "{fatal}");
        assert!(host.process_runs().is_empty(), "{:?}", host.process_runs());
    }

    #[test]
    fn low_call_budget_refuses_a_push_before_running_git() {
        let host = install_push_mock(0, "remote: SUCCESS\n");
        host.set_call_budget(Some(80), 100);
        let mut plugin = GerritPush::default();
        plugin.handle_message(PUSH_MSG, &host.invocation());
        let messages = view_texts(&host);
        let result = messages.iter().find(|m| m.contains("\"op\":\"push-result\"")).expect("push-result sent");
        assert!(result.contains("\"ok\":false"), "{result}");
        assert!(result.contains("预算"), "{result}");
        assert!(host.process_runs().is_empty(), "{:?}", host.process_runs());
    }

    #[test]
    fn low_call_budget_skips_auto_fetch() {
        let host = install_state_mock(GERRIT_REMOTE_LINES, 0, "");
        host.set_call_budget(Some(80), 100);
        let mut plugin = GerritPush::default();
        assert!(plugin.auto_fetch("/work/proj", "origin", "feature-6.7").is_none());
        assert!(host.process_runs().is_empty(), "{:?}", host.process_runs());
    }

    fn push_job_for_test(host: &openidea_plugin::mock::MockHost, id: u64) -> PushJob {
        let task = host::begin_detached_task("gerrit-push-test", "Gerrit Push").expect("detached task");
        let cmd = git::push_command("/work/proj", "origin", "HEAD:refs/for/master");
        let process = jobs::ChildProc::spawn(&cmd, None).expect("mock child");
        let meta = PushFlowMeta {
            req_id: id,
            form: PushForm {
                repo: "/work/proj".into(),
                remote: "origin".into(),
                target: "master".into(),
                ..Default::default()
            },
            repo: "/work/proj".into(),
            remote: "origin".into(),
            branch: "master".into(),
            source: "HEAD".into(),
            destination: "refs/for/master".into(),
            spec: "HEAD:refs/for/master".into(),
            command: "git -C /work/proj push origin HEAD:refs/for/master".into(),
            started: now_ms(),
            flow: PushFlowKind::Push { new_id: false, new_id_hash: None },
        };
        let _ = host;
        PushJob {
            job_id: "gerrit-push-test".into(),
            timer_id: "gerrit-job-test".into(),
            task,
            process,
            meta,
            window_key: None,
            cancel_requested: false,
        }
    }

    #[test]
    fn detached_push_job_polls_to_completion_and_posts_the_result() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage"]);
        host.set_project_root(None);
        let mut plugin = GerritPush::default();
        plugin.push_jobs.push(push_job_for_test(&host, 88));
        host::schedule("gerrit-job-test", jobs::JOB_POLL_MS).expect("timer scheduled");
        let event = host.fire_timer("gerrit-job-test").expect("timer fired");
        plugin.handle_events(&[event], &host.invocation());
        assert!(plugin.push_jobs.is_empty(), "job finishes and is removed");
        let texts = view_texts(&host);
        let result = texts
            .iter()
            .find(|m| m.contains("\"op\":\"push-result\""))
            .expect("push-result posted");
        assert!(result.contains("\"id\":88"), "{result}");
        assert!(result.contains("\"ok\":true"), "{result}");
        assert!(
            host.tasks()
                .iter()
                .any(|t| t.detached_id.as_deref() == Some("gerrit-push-test") && t.ended),
            "the detached task ends when dropped: {:?}",
            host.tasks()
        );
    }

    #[test]
    fn detached_push_job_waits_for_call_budget_before_polling() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage"]);
        host.set_project_root(None);
        host.set_call_budget(Some(40), 60);
        let mut plugin = GerritPush::default();
        plugin.push_jobs.push(push_job_for_test(&host, 89));
        plugin.poll_push_job("gerrit-job-test", &host.invocation());
        assert_eq!(plugin.push_jobs.len(), 1, "job must keep running");
        assert!(host.timers().contains_key("gerrit-job-test"), "poll rescheduled: {:?}", host.timers());
        assert!(view_texts(&host).iter().all(|m| !m.contains("push-result")));
    }

    #[test]
    fn cancelling_a_detached_push_job_kills_the_child_and_posts_a_cancel_result() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage"]);
        host.set_project_root(None);
        let mut plugin = GerritPush::default();
        plugin.push_jobs.push(push_job_for_test(&host, 90));
        plugin.handle_events(
            &[Event::Other { kind: "task-cancelled".into(), data: "\"gerrit-push-test\"".into() }],
            &host.invocation(),
        );
        assert!(plugin.push_jobs.is_empty(), "cancelled job is removed");
        let texts = view_texts(&host);
        let result = texts
            .iter()
            .find(|m| m.contains("\"op\":\"push-result\""))
            .expect("cancel result posted");
        assert!(result.contains("\"id\":90"), "{result}");
        assert!(result.contains("\"ok\":false"), "{result}");
        assert!(result.contains("已取消推送"), "{result}");
    }

    #[test]
    fn closing_a_window_drops_its_detached_jobs() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git", "storage"]);
        host.set_project_root(None);
        let mut plugin = GerritPush::default();
        let mut job = push_job_for_test(&host, 91);
        job.window_key = Some("/work/proj".into());
        plugin.push_jobs.push(job);
        plugin.handle_events(&[Event::ProjectClosed("/work/proj".into())], &host.invocation());
        assert!(plugin.push_jobs.is_empty(), "closed window's job is dropped");
        assert!(host.tasks().iter().all(|t| t.ended), "its detached task ends: {:?}", host.tasks());
    }
}
