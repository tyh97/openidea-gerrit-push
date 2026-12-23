//! Gerrit Push — an OpenIDEA plugin that pushes commits to Gerrit review
//! (`refs/for/<branch>%r=…,cc=…,topic=…`) from a dialog similar to IntelliJ's
//! Gerrit push window.

mod gerrit;
mod git;
mod precheck;

use gerrit::PushForm;
use git::{CommitInfo, RemoteInfo};
use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    CommitDraft, Context, Error, Event, EventKind, Invocation, LogLevel, NotificationAction, NotificationLevel, Plugin,
    StatusItem, host, register_plugin,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

const VIEW: &str = "push";
const PREFS_KEY: &str = "prefs";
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
        tooltip: Some(format!("{reason}\n点击打开 Gerrit 推送窗口")),
        command: Some("open-push".into()),
    }
}

/// Item for a known ahead count. `None`: the remote branch is not present
/// locally (new branch or not fetched), count unknown.
fn status_item_for(repo: &str, multi_repo: bool, branch: &str, remote: &str, target: &str, ahead: Option<u32>) -> StatusItem {
    let (text, detail) = match ahead {
        Some(0) => ("Gerrit ✓".to_string(), format!("分支 {branch} 没有领先 {remote}/{target} 的提交")),
        Some(n) => (
            format!("Gerrit ⇡ {n}"),
            format!("分支 {branch} 领先 {remote}/{target} {n} 个提交（含已推送待合入）"),
        ),
        None => (
            "Gerrit ⇡ ?".to_string(),
            format!("远端分支 {remote}/{target} 本地不存在（新分支或未 fetch），无法统计提交数"),
        ),
    };
    let mut tooltip = detail;
    if multi_repo {
        tooltip.push_str(&format!("\n仓库：{repo}（仅统计默认仓库，可在推送窗口切换）"));
    }
    tooltip.push_str("\n点击打开 Gerrit 推送窗口");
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
    missing_change_ids: Vec<String>,
    hook_hint: String,
    /// Known non-Gerrit remote (GitHub/GitLab…): push is refused with this reason.
    push_blocked: Option<String>,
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

#[derive(Default)]
struct GerritPush {
    prefs: Option<Prefs>,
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

impl GerritPush {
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

    /// Dry-run precheck switch from Settings › Plugins (default on). Off skips
    /// every server-side precheck operation, including the amend-push gate.
    fn precheck_enabled(&self) -> bool {
        host::setting_bool("precheck").unwrap_or(true)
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
            return ComputedStatus { item: plain_item("打开项目后显示未推送提交数；点击打开 Gerrit 推送窗口"), ahead: None, blocked: false };
        };
        // update_status_item borrows the 60 s call budget with a task it drops
        // at once, so here we only do local reads on host-cached data.
        // The host's mapped roots are already cached: no git rev-parse
        // --show-toplevel spawn per refresh (it was 110-260 ms even when
        // idle and seconds while language servers start).
        let root = project.root().unwrap_or_default();
        let repos = status_repos(&project, &root);
        let Some(repo) = self.status_repo(&repos) else {
            return ComputedStatus { item: plain_item("未在当前项目中找到 Git 仓库；点击打开 Gerrit 推送窗口"), ahead: None, blocked: false };
        };
        // vcs_repository_at answers branch/upstream/ahead with one in-process
        // gix call. Its remotes are fetch URLs only (no pushurl), so keep
        // git::remotes for the exact old URL/push-url behavior.
        let info = project.vcs_repository_at(&repo).ok().flatten();
        let remotes = git::remotes(&repo).unwrap_or_default();
        if remotes.is_empty() {
            return ComputedStatus { item: plain_item("该仓库没有配置 Git 远端；点击打开 Gerrit 推送窗口"), ahead: None, blocked: false };
        }
        let prefs = self.prefs();
        let remote = choose_remote(&remotes, "", &prefs.last_remote);
        let remote_url = remote_url_of(&remotes, &remote);
        host::log(
            LogLevel::Info,
            &format!(
                "refresh repo={repo} remote={remote} url={remote_url} kind={:?}",
                gerrit::classify_remote(&remote, &remote_url)
            ),
        );
        if let Some(reason) = gerrit::not_gerrit_reason(&remote, &remote_url) {
            return ComputedStatus { item: blocked_item(&reason), ahead: None, blocked: true };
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
                    tooltip: Some("点击打开 Gerrit 推送窗口".into()),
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
        let task = host::begin_task("Gerrit 状态刷新", false);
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
            warnings.push(format!("提交窗口的改动来自 {} 个仓库，本插件一次只支持提交并推送一个仓库。", roots.len()));
        }
        if draft.changes.iter().any(|c| c.truncated) {
            warnings.push("有文件的改动摘要超过 1 MiB 上限，无法一步提交并推送，请改用原生提交后再推送 Gerrit。".into());
        }
        if draft.message.trim().is_empty() && !draft.amend {
            warnings.push("提交信息为空：请先在提交窗口填写提交信息。".into());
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

    fn build_state(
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
        state.precheck_enabled = host::setting_bool("precheck").unwrap_or(true);
        state.required = self.required_fields();
        let Some(project) = ctx.project() else {
            state.fatal = Some("没有打开的项目，无法读取 Git 仓库。".into());
            return state;
        };
        state.project_root = project.root().unwrap_or_default();
        state.repos = discover_repos(&project, &state.project_root);
        if state.repos.is_empty() {
            state.fatal = Some("未在当前项目中找到 Git 仓库。请确认项目已打开且处于受信任模式。".into());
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
                state.fatal = Some(format!("读取 Git 远端失败：{e}"));
                return state;
            }
        }
        if state.remotes.is_empty() {
            state.fatal = Some("该仓库没有配置 Git 远端（remote），无法推送。请先执行 git remote add origin <gerrit-url>。".into());
            return state;
        }
        state.remote = choose_remote(&state.remotes, remote_override, &prefs.last_remote);
        state.branch = git::current_branch(&repo).unwrap_or_else(|_| "HEAD".into());
        match git::head_commit(&repo) {
            Ok(head) => state.head = head,
            Err(_) => {
                if self.pending.is_none() {
                    state.fatal = Some("当前分支还没有任何提交，暂无可推送的内容。".into());
                    return state;
                }
            }
        }
        state.branches = git::branches(&repo, &state.remote);
        state.target = choose_target(target_override, &state.branch);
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
        state.dirty_files = git::changed_files(&repo);
        let remote_url = remote_url_of(&state.remotes, &state.remote);
        state.hook_hint = hook_hint(&remote_url);
        state.push_blocked = gerrit::not_gerrit_reason(&state.remote, &remote_url);
        state.pending = self.pending_view(&repo);
        if let Some(pending) = &mut state.pending {
            if !state.repos.iter().any(|r| same_root(r, &pending.repo)) {
                let warning = format!(
                    "提交窗口的仓库 `{}` 不在当前项目已识别的仓库中，无法一步提交并推送。",
                    pending.repo
                );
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
                let _task = host::begin_task("Gerrit Push", false);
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
                let _task = host::begin_task("Gerrit Push", false);
                let started = now_ms();
                let state = self.build_state(ctx, &prefs, &req.repo, &req.remote, &req.target);
                host::log(LogLevel::Info, &format!("dialog refresh: state built ms={}", now_ms().saturating_sub(started)));
                if state.fatal.is_none() {
                    let mut prefs = self.prefs();
                    prefs.last_repo = normalize_root(&state.repo);
                    prefs.last_remote = state.remote.clone();
                    self.save_prefs(prefs);
                    // Follow the dialog only while its target is the default
                    // (current branch); a typed target is a one-off push.
                    if req.target.trim().is_empty() {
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
                let resp = self.push_response(&req, ctx);
                if let Ok(v) = serde_json::to_value(&resp) {
                    post(v);
                }
                notify_push_result(&resp);
            }
            "commit-push" => {
                let req: PushReq = serde_json::from_value(value).unwrap_or_default();
                let resp = self.commit_push_response(&req, ctx);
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
                let resp = self.amend_push_response(&req, ctx);
                if let Ok(v) = serde_json::to_value(&resp) {
                    post(v);
                }
                notify_push_result(&resp);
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
            return failed_result(req.id, "请选择仓库".into(), String::new(), None, None, started);
        }
        if remote.is_empty() {
            return failed_result(req.id, "请选择远端".into(), String::new(), None, None, started);
        }
        if remote.starts_with('-') || remote.chars().any(|c| c.is_whitespace()) {
            return failed_result(req.id, "远端名称无效".into(), String::new(), None, None, started);
        }
        let Some(project) = ctx.project() else {
            return failed_result(req.id, "没有打开的项目".into(), String::new(), None, None, started);
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, &repo)) {
            return failed_result(
                req.id,
                "所选仓库不在当前项目中，已拒绝执行。".into(),
                String::new(),
                None,
                None,
                started,
            );
        }
        let remotes = git::remotes(&repo).unwrap_or_default();
        if !remotes.iter().any(|r| r.name == remote) {
            return failed_result(req.id, format!("远端 `{remote}` 不存在"), String::new(), None, None, started);
        }
        if let Some(reason) = gerrit::not_gerrit_reason(&remote, &remote_url_of(&remotes, &remote)) {
            return failed_result(req.id, reason, String::new(), None, None, started);
        }
        if let Some(tip_hash) = tip.as_deref() {
            // Defence in depth: only a commit on HEAD's history may be pushed.
            if git::is_ancestor(&repo, tip_hash, "HEAD") == Some(false) {
                return failed_result(
                    req.id,
                    "所选提交不在当前分支的历史中，已拒绝推送。请刷新后重新选择。".into(),
                    String::new(),
                    None,
                    None,
                    started,
                );
            }
        }
        let recover = form.recover.as_deref().unwrap_or("").trim().to_string();
        if !matches!(recover.as_str(), "" | "restore" | "new-id") {
            return failed_result(req.id, format!("未知的恢复方式 `{recover}`"), String::new(), None, None, started);
        }
        // new-id recovery: rewrite HEAD's Change-Id first (message only), then
        // push it as a brand-new change. Only HEAD can be rewritten this way.
        let mut new_id_hash: Option<String> = None;
        if recover == "new-id" {
            let head = match git::head_commit(&repo) {
                Ok(h) => h,
                Err(_) => return failed_result(req.id, "仓库还没有任何提交，无法 amend。".into(), String::new(), None, None, started),
            };
            if let Some(t) = &tip {
                if !t.eq_ignore_ascii_case(&head) {
                    return failed_result(req.id, "换新 Change-Id 只重写 HEAD（最新提交）：请把「推送至此」选回最新提交后再试。".into(), String::new(), None, None, started);
                }
            }
            let task = host::begin_task("换新 Change-Id", true);
            task.report(0, Some(2), Some("正在重写 HEAD 的 Change-Id…"));
            let mut progress = |m: &str| {
                task.report(1, Some(2), Some(m));
                !task.is_cancelled()
            };
            let rewritten = git::amend_new_change_id(&repo, None, &mut progress);
            task.report(2, Some(2), Some("完成"));
            drop(task);
            match rewritten {
                Ok(o) => {
                    let fresh = o.new_change_id.as_deref().filter(|id| *id != o.old_change_id);
                    if fresh.is_none() {
                        self.update_status_item(ctx);
                        let old_short: String = o.old_hash.chars().take(7).collect();
                        return failed_result(
                            req.id,
                            format!("已 Amend（{old_short} → {}），但钩子没有生成新的 Change-Id，未执行推送：请确认 commit-msg 钩子是 Gerrit 官方版本，且未设置 gerrit.createChangeId=false。", o.short_hash),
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
                return failed_result(req.id, "所选提交没有 Change-Id，无法定位要恢复的 Change。".into(), String::new(), None, None, started);
            };
            let url = remote_url_of(&remotes, &remote);
            let task = host::begin_task("恢复 Gerrit Change", true);
            task.report(0, Some(2), Some("正在查询并恢复 Change…"));
            let result = match precheck::query_changes(&url, std::slice::from_ref(&cid), &mut |_| true) {
                Ok(list) => match precheck::find_for_target(&list, &cid, &built.branch) {
                    Some(c) if c.status == "ABANDONED" => precheck::restore_change(&url, c.number, c.patch_set)
                        .and_then(|_| precheck::query_changes(&url, std::slice::from_ref(&cid), &mut |_| true))
                        .and_then(|list| match precheck::find_for_target(&list, &cid, &built.branch) {
                            Some(c) if c.status == "NEW" => Ok(Some(c.clone())),
                            other => Err(format!("恢复命令已执行，但 Change 状态仍为 {}，请到 Gerrit 网页确认。", other.map(|x| x.status.clone()).unwrap_or_else(|| "未知".into()))),
                        }),
                    Some(c) if c.status == "MERGED" => Err(format!("Change #{} 已合并，无法恢复；如仍需提交请换新 Change-Id。", c.number)),
                    _ => Ok(None),
                },
                Err(e) => Err(format!("无法连接 Gerrit 服务端：{e}")),
            };
            task.report(2, Some(2), Some("完成"));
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
                        summary: format!("Change #{} 已恢复并处于评审中；本地提交已是其当前补丁集，无需推送。如有新改动请用「Amend 并更新补丁集」。", c.number),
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
        let destination = Some(built.destination.clone());
        let task = host::begin_task("Gerrit Push", false);
        task.report(0, Some(1), Some("正在推送到 Gerrit…"));
        let outcome = git::push(&repo, &remote, &spec);
        task.report(1, Some(1), Some("推送完成"));
        drop(task);
        self.save_prefs_from_form(form);
        self.update_status_item(ctx);
        match outcome {
            Ok(out) => {
                let ok = out.status == Some(0);
                let output = compose_output(&out.stdout, &out.stderr);
                let links = extract_links(&output);
                let error = if ok { None } else { Some(friendly_error(&output)) };
                if !ok {
                    maybe_post_closed_change(req.id, &repo, &remote, &source, &output, &built.branch);
                }
                let summary = if ok {
                    if new_id_hash.is_some() {
                        "已换新 Change-Id 并推送，作为新 Change 提交".to_string()
                    } else if links.is_empty() {
                        "推送完成".to_string()
                    } else {
                        format!("推送成功，已创建/更新 {} 个 Change", links.len())
                    }
                } else {
                    error.clone().unwrap_or_else(|| "推送失败".to_string())
                };
                PushResult {
                    op: "push-result",
                    id: req.id,
                    ok,
                    error,
                    summary,
                    output,
                    links,
                    command,
                    exit_code: out.status,
                    duration_ms: now_ms().saturating_sub(started),
                    destination,
                    refspec: Some(spec),
                    committed: new_id_hash.is_some(),
                    commit_hash: new_id_hash.clone(),
                    amended: new_id_hash.is_some(),
                }
            }
            Err(e) => {
                let message = format!("执行 git push 失败：{e}");
                failed_result(req.id, message, command, destination, Some(spec), started)
            }
        }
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
        let built = match gerrit::build_ref(form) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        let repo = normalize_root(&form.repo);
        let remote = form.remote.trim().to_string();
        if repo.is_empty() {
            return fail("请选择仓库".into());
        }
        if remote.is_empty() {
            return fail("请选择远端".into());
        }
        if remote.starts_with('-') || remote.chars().any(|c| c.is_whitespace()) {
            return fail("远端名称无效".into());
        }
        let Some(project) = ctx.project() else {
            return fail("没有打开的项目".into());
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, &repo)) {
            return fail("所选仓库不在当前项目中，已拒绝执行。".into());
        }
        let remotes = git::remotes(&repo).unwrap_or_default();
        if !remotes.iter().any(|r| r.name == remote) {
            return fail(format!("远端 `{remote}` 不存在"));
        }
        if let Some(reason) = gerrit::not_gerrit_reason(&remote, &remote_url_of(&remotes, &remote)) {
            return fail(reason);
        }
        let Some(draft) = self.pending.clone() else {
            return fail("当前没有待提交的改动：请关闭本窗口，从提交窗口消息上方的「提交并推送 Gerrit…」按钮重新打开。".into());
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
                        "提交窗口中的改动或提交信息已发生变化，请关闭本窗口后重新执行「提交并推送 Gerrit…」。".into(),
                    );
                }
            }
            _ => {
                if let Some(expected) = self.pending_head.clone() {
                    if let Ok(head) = git::head_commit(&repo) {
                        if !head.eq_ignore_ascii_case(&expected) {
                            return fail(
                                "仓库在这个窗口打开后出现了新的提交，提交窗口中的改动可能已经过期；请关闭本窗口后重新执行「提交并推送 Gerrit…」。"
                                    .into(),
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
            return fail("提交窗口的改动来自多个仓库，本插件一次只支持单仓库提交并推送。".into());
        }
        if let Some(root) = change_repos.first() {
            if !same_root(root, &repo) {
                return fail(format!("提交窗口的仓库（{root}）与当前选择的仓库不一致，请重新打开窗口。"));
            }
        }
        if draft.changes.is_empty() && !draft.amend {
            return fail("提交窗口中没有已勾选的改动。".into());
        }
        if draft.message.trim().is_empty() && !draft.amend {
            return fail("提交信息为空：请先在提交窗口填写提交信息。".into());
        }

        let destination = Some(built.destination.clone());
        let source = "HEAD";
        let spec = gerrit::refspec(source, &built.destination);
        let command = gerrit::command_preview(&remote, source, &built.destination);
        let task = host::begin_task("Commit & Push to Gerrit", true);
        // One unit per staged file, plus the commit and the push, so the progress
        // bar never reads e.g. "5/3" on a many-file commit.
        let units = draft.changes.len() as u32 + 2;
        task.report(0, Some(units), Some("正在提交…"));
        // `report` renews the host's 60 s budget (events.wit); the hook keeps a
        // commit of many files, or a slow Git hook, from being cut off midway.
        let mut progress = |done: u32, message: &str| -> bool {
            task.report(done, Some(units), Some(message));
            !task.is_cancelled()
        };
        let outcome = match git::commit_draft(&repo, &draft, &mut progress) {
            Ok(outcome) => outcome,
            Err(failure) => {
                task.report(0, Some(units), Some("提交失败"));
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
        task.report(draft.changes.len() as u32 + 1, Some(units), Some("提交完成，正在推送到 Gerrit…"));
        let pushed = git::push(&repo, &remote, &spec);
        task.report(units, Some(units), Some("完成"));
        drop(task);
        self.save_prefs_from_form(form);
        self.update_status_item(ctx);

        let short = outcome.short_hash.clone();
        let mut combined = outcome.output.trim().to_string();
        if let Some(warning) = outcome.warning.clone() {
            if !combined.is_empty() {
                combined.push_str("\n\n");
            }
            combined.push_str(&warning);
        }
        match pushed {
            Ok(out) => {
                let ok = out.status == Some(0);
                let push_output = compose_output(&out.stdout, &out.stderr);
                if !push_output.is_empty() {
                    if !combined.is_empty() {
                        combined.push_str("\n\n");
                    }
                    combined.push_str(&push_output);
                }
                let output = clip_output(&combined);
                let links = extract_links(&output);
                let error = if ok { None } else { Some(friendly_error(&output)) };
                if !ok {
                    maybe_post_closed_change(req.id, &repo, &remote, "HEAD", &output, &built.branch);
                }
                let summary = if ok {
                    if links.is_empty() {
                        format!("已提交 {short} 并推送到 Gerrit")
                    } else {
                        format!("已提交 {short}，推送成功，已创建/更新 {} 个 Change", links.len())
                    }
                } else {
                    format!("已提交 {short}，但推送失败：{}", error.clone().unwrap_or_default())
                };
                PushResult {
                    op: "push-result",
                    id: req.id,
                    ok,
                    error,
                    summary,
                    output,
                    links,
                    command,
                    exit_code: out.status,
                    duration_ms: now_ms().saturating_sub(started),
                    destination,
                    refspec: Some(spec),
                    committed: true,
                    commit_hash: Some(outcome.hash),
                    amended: false,
                }
            }
            Err(e) => {
                let message = format!("已提交 {short}，但执行 git push 失败：{e}");
                PushResult {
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
                    amended: false,
                }
            }
        }
    }

    /// One-click amend of HEAD so the installed commit-msg hook adds the
    /// missing Change-Id; the page refreshes its commit list afterwards.
    fn amend_head_response(&mut self, id: u64, repo: &str, ctx: &Invocation) -> serde_json::Value {
        let fail = |message: String| serde_json::json!({ "op": "amend-result", "id": id, "ok": false, "message": message });
        if repo.is_empty() {
            return fail("请选择仓库".into());
        }
        let Some(project) = ctx.project() else {
            return fail("没有打开的项目".into());
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, repo)) {
            return fail("所选仓库不在当前项目中，已拒绝执行。".into());
        }
        let task = host::begin_task("Amend HEAD (Change-Id)", true);
        let mut progress = |message: &str| -> bool {
            task.report(0, Some(2), Some(message));
            !task.is_cancelled()
        };
        let result = git::amend_head_change_id(repo, &mut progress);
        task.report(2, Some(2), Some("完成"));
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
            "output": result.output,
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
        let built = match gerrit::build_ref(form) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        let repo = normalize_root(&form.repo);
        let remote = form.remote.trim().to_string();
        if repo.is_empty() {
            return fail("请选择仓库".into());
        }
        if remote.is_empty() {
            return fail("请选择远端".into());
        }
        if remote.starts_with('-') || remote.chars().any(|c| c.is_whitespace()) {
            return fail("远端名称无效".into());
        }
        let Some(project) = ctx.project() else {
            return fail("没有打开的项目".into());
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, &repo)) {
            return fail("所选仓库不在当前项目中，已拒绝执行。".into());
        }
        let remotes = git::remotes(&repo).unwrap_or_default();
        if !remotes.iter().any(|r| r.name == remote) {
            return fail(format!("远端 `{remote}` 不存在"));
        }
        if let Some(reason) = gerrit::not_gerrit_reason(&remote, &remote_url_of(&remotes, &remote)) {
            return fail(reason);
        }
        let head = match git::head_commit(&repo) {
            Ok(h) => h,
            Err(_) => return fail("仓库还没有任何提交，无法 amend。".into()),
        };
        // Amending rewrites HEAD, so pushing an older selected tip would carry
        // commits the user did not agree to send; only HEAD itself is allowed.
        match gerrit::parse_tip(form.tip.as_deref()) {
            Ok(Some(tip)) if !tip.eq_ignore_ascii_case(&head) => {
                return fail("Amend 并更新补丁集只推送 HEAD（最新提交）：请把「推送至此」选回最新提交后再试。".into());
            }
            Ok(_) => {}
            Err(e) => return fail(e),
        }
        let recover = form.recover.as_deref().unwrap_or("").trim().to_string();
        if !matches!(recover.as_str(), "" | "restore" | "new-id") {
            return fail(format!("未知的恢复方式 `{recover}`"));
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
                        return gate_fail("HEAD 没有 Change-Id，无法定位要恢复的 Change。".into(), None);
                    }
                }
                Some(cid) => {
                    let gate_task = host::begin_task("Gerrit 预检", true);
                    let mut gp = |m: &str| {
                        gate_task.report(0, Some(1), Some(m));
                        !gate_task.is_cancelled()
                    };
                    let queried = precheck::query_changes(&remote_url, std::slice::from_ref(cid), &mut gp);
                    drop(gate_task);
                    match queried {
                        Ok(list) => {
                            if let Some(c) = precheck::find_for_target(&list, cid, &built.branch) {
                                if c.status == "MERGED" {
                                    return gate_fail(
                                        format!("原 Change #{} 已合并（Merged），修复已进入远端分支，无法再更新补丁集。如仍需提交，请换新 Change-Id 作为新 Change。", c.number),
                                        Some(c),
                                    );
                                }
                                if c.status == "ABANDONED" {
                                    if recover == "restore" {
                                        let task = host::begin_task("恢复 Gerrit Change", true);
                                        task.report(0, Some(2), Some("正在恢复已废弃的 Change…"));
                                        let confirm = precheck::restore_change(&remote_url, c.number, c.patch_set).and_then(|_| {
                                            precheck::query_changes(&remote_url, std::slice::from_ref(cid), &mut |_| true)
                                        });
                                        task.report(2, Some(2), Some("完成"));
                                        drop(task);
                                        match confirm {
                                            Ok(list)
                                                if precheck::find_for_target(&list, cid, &built.branch).map(|x| x.status.as_str()) == Some("NEW") => {}
                                            Ok(list) => {
                                                let st = precheck::find_for_target(&list, cid, &built.branch).map(|x| x.status.clone()).unwrap_or_default();
                                                return gate_fail(format!("恢复命令已执行，但 Change #{} 状态仍为 {st}，请到 Gerrit 网页确认后再试。", c.number), None);
                                            }
                                            Err(e) => return gate_fail(format!("恢复 Change #{} 失败：{e}", c.number), None),
                                        }
                                    } else {
                                        return gate_fail(
                                            format!("原 Change #{} 已废弃（Abandoned），Gerrit 拒收新补丁集。可恢复该 Change 继续更新，或换新 Change-Id 作为新 Change 提交。", c.number),
                                            Some(c),
                                        );
                                    }
                                }
                            }
                        }
                        Err(reason) => {
                            if recover == "restore" {
                                return gate_fail(format!("无法连接 Gerrit 服务端，恢复失败：{reason}"), None);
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
        task.report(0, Some(4), Some("正在检查工作区…"));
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
                task.report(0, Some(4), Some("Amend 失败"));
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
            task.report(4, Some(4), Some("Change-Id 丢失，未推送"));
            drop(task);
            self.update_status_item(ctx);
            let message = if new_id_flow {
                format!("已 Amend（{old_short} → {short}），但钩子没有生成新的 Change-Id（或未变化），未执行推送：请确认 commit-msg 钩子是 Gerrit 官方版本，且未设置 gerrit.createChangeId=false。")
            } else {
                format!("已 Amend（{old_short} → {short}），但提交信息的 Change-Id 丢失或变化，未执行推送：请确认 commit-msg 钩子是 Gerrit 官方版本。可返回修改后重新推送。")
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
        task.report(2, Some(4), Some("Amend 完成，正在推送到 Gerrit…"));
        let pushed = git::push(&repo, &remote, &spec);
        task.report(4, Some(4), Some("完成"));
        drop(task);
        self.save_prefs_from_form(form);
        self.update_status_item(ctx);
        match pushed {
            Ok(out) => {
                let ok = out.status == Some(0);
                let push_output = compose_output(&out.stdout, &out.stderr);
                if !push_output.is_empty() {
                    if !combined.is_empty() {
                        combined.push_str("\n\n");
                    }
                    combined.push_str(&push_output);
                }
                let output = clip_output(&combined);
                let links = extract_links(&output);
                let error = if ok { None } else { Some(friendly_error(&output)) };
                if !ok {
                    maybe_post_closed_change(req.id, &repo, &remote, "HEAD", &output, &built.branch);
                }
                let summary = if ok {
                    if new_id_flow {
                        format!("已换新 Change-Id，Amend {short}（并入 {} 个文件）并推送成功，作为新 Change 提交", outcome.file_count)
                    } else if links.is_empty() {
                        format!("已 Amend {short}（并入 {} 个文件）并推送到 Gerrit", outcome.file_count)
                    } else {
                        format!("已 Amend {short}（并入 {} 个文件），推送成功，已更新 {} 个 Change", outcome.file_count, links.len())
                    }
                } else {
                    format!("已 Amend {short}，但推送失败：{}", error.clone().unwrap_or_default())
                };
                PushResult {
                    op: "push-result",
                    id: req.id,
                    ok,
                    error,
                    summary,
                    output,
                    links,
                    command,
                    exit_code: out.status,
                    duration_ms: now_ms().saturating_sub(started),
                    destination,
                    refspec: Some(spec),
                    committed: true,
                    commit_hash: Some(outcome.hash),
                    amended: true,
                }
            }
            Err(e) => {
                let message = format!("已 Amend {short}，但执行 git push 失败：{e}");
                PushResult {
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
                }
            }
        }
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
                "server": { "available": false, "reason": "预检已在评审设置中关闭" },
                "commits": [],
            });
        }
        // The git reads below spawn children before the SSH query; give the whole
        // call the background budget so a slow host spawn cannot trap at 5 s.
        let task = host::begin_task("Gerrit 预检", true);
        let built = match gerrit::build_ref(form) {
            Ok(b) => b,
            Err(e) => return fail(e),
        };
        let repo = normalize_root(&form.repo);
        let remote = form.remote.trim().to_string();
        if repo.is_empty() {
            return fail("请选择仓库".into());
        }
        if remote.is_empty() {
            return fail("请选择远端".into());
        }
        let Some(project) = ctx.project() else {
            return fail("没有打开的项目".into());
        };
        let repos = discover_repos(&project, &project.root().unwrap_or_default());
        if !repos.iter().any(|r| same_root(r, &repo)) {
            return fail("所选仓库不在当前项目中，已拒绝预检。".into());
        }
        let remotes = git::remotes(&repo).unwrap_or_default();
        if !remotes.iter().any(|r| r.name == remote) {
            return fail(format!("远端 `{remote}` 不存在"));
        }
        let url = remote_url_of(&remotes, &remote);
        if let Some(reason) = gerrit::not_gerrit_reason(&remote, &url) {
            return fail(reason);
        }
        let tip = match gerrit::parse_tip(form.tip.as_deref()) {
            Ok(t) => t,
            Err(e) => return fail(e),
        };
        let base = git::base_commit(&repo, &remote, &built.branch);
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
        let (queried, reason): (Option<Vec<precheck::ChangeInfo>>, Option<String>) = if ids.is_empty() {
            (Some(Vec::new()), None)
        } else {
            match precheck::query_changes(&url, &ids, &mut progress) {
                Ok(list) => (Some(list), None),
                Err(e) => (None, Some(e)),
            }
        };
        task.report(1, Some(1), Some("预检完成"));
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
fn required_gate_message(missing: &[&str]) -> String {
    format!(
        "评审设置必填项未填写：{}。请补齐后再推送；必填项可在 设置 › 插件 › Gerrit Push 中调整。",
        missing.join("、")
    )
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

/// Tell the user the push landed even after the dialog closes: a success
/// notification carries the Change links as buttons. Failures stay in the
/// dialog, which is still open showing the error and the raw output.
fn notify_push_result(result: &PushResult) {
    if !result.ok {
        return;
    }
    if result.links.is_empty() {
        host::notify(NotificationLevel::Info, "Gerrit 推送完成", &result.summary);
        return;
    }
    let open_label = match result.links.len() {
        1 => "打开 Change".to_string(),
        n if n <= OPEN_LINKS_LIMIT => format!("打开全部 {n} 个 Change"),
        n => format!("打开前 {OPEN_LINKS_LIMIT} 个 Change（共 {n} 个）"),
    };
    let copy_label = if result.links.len() == 1 { "复制链接" } else { "复制全部链接" };
    let open_arg = result.links.iter().take(OPEN_LINKS_LIMIT).map(String::as_str).collect::<Vec<_>>().join("\n");
    let actions = [
        NotificationAction::new(open_label, "open-change").argument(open_arg),
        NotificationAction::new(copy_label, "copy-change-link").argument(result.links.join("\n")),
    ];
    let title = if result.amended { "Gerrit 补丁集已更新" } else { "Gerrit 推送成功" };
    if let Err(e) = host::notify_with_actions(NotificationLevel::Info, title, &result.summary, &actions) {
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
        return fail("请选择远端".into());
    }
    if remote.starts_with('-') || remote.chars().any(|c| c.is_whitespace()) {
        return fail("远端名称无效".into());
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
    const MAX: usize = 20_000;
    if out.chars().count() > MAX {
        let mut cut: String = out.chars().take(MAX).collect();
        cut.push_str("\n…（输出过长，已截断）");
        return cut;
    }
    out
}

fn clip_output(text: &str) -> String {
    const MAX: usize = 20_000;
    let trimmed = text.trim();
    if trimmed.chars().count() > MAX {
        let mut cut: String = trimmed.chars().take(MAX).collect();
        cut.push_str("\n…（输出过长，已截断）");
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
        return "提交缺少 Change-Id，Gerrit 拒绝了推送。请安装 commit-msg 钩子后执行 git commit --amend --no-edit 补齐 Change-Id。"
            .into();
    }
    if lower.contains("no new changes") {
        return "没有产生新的 Change（提交内容与已有 Change 相同）。".into();
    }
    if lower.contains("permission denied")
        || lower.contains("not authorized")
        || lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
    {
        return "认证失败或没有推送权限：请检查 Git 凭据、SSH Key 或远端地址。".into();
    }
    if lower.contains("is closed") || lower.contains("[change closed]") || lower.contains("change is closed") {
        return "目标 Change 已关闭（已合并或已废弃），无法更新补丁集。".into();
    }
    if lower.contains("non-fast-forward") || lower.contains("fetch first") {
        return "推送被拒绝：远端有更新，请先 pull/rebase 后重试。".into();
    }
    if lower.contains("does not appear to be a git repository")
        || lower.contains("could not read from remote repository")
    {
        return "无法访问远端仓库：请检查远端地址、网络与权限。".into();
    }
    "推送失败，请查看下方输出。".into()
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
        if host::set_window_status_item(STATUS_ITEM, &plain_item("点击打开 Gerrit 推送窗口")).is_ok() {
            host::log(LogLevel::Info, "activate window-bound; poll chain armed");
            let _ = host::schedule(STATUS_POLL_TIMER, 1000);
            return Ok(());
        }
        // Windowless activation cannot know the focused window: leave the
        // global item neutral ("normal state") for untouched windows. The
        // current window initializes on its first focus/caret signal, other
        // windows when the user switches to them.
        host::set_status_item(STATUS_ITEM, &plain_item("点击打开 Gerrit 推送窗口"));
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
                    post(serde_json::json!({ "op": "settings-changed", "precheck": self.precheck_enabled(), "required": required }));
                }
                // A closed window forgets its initialization: the next open
                // initializes it again on the first focus/caret signal.
                Event::ProjectClosed(root) => {
                    self.initialized_roots.remove(&root_key(root));
                }
                Event::Timer(id) if id == STATUS_TIMER => self.update_status_item(ctx),
                Event::Timer(id) if id == STATUS_POLL_TIMER => self.update_status_item(ctx),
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
                let _task = host::begin_task("Gerrit Push", false);
                if ctx.project().is_none() {
                    return Err(Error::Failed("请先打开一个项目".into()));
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
                    return Err(Error::Failed("请先打开一个项目".into()));
                }
                self.pending = None;
                let draft = match host::pending_commit() {
                    Ok(Some(draft)) => draft,
                    Ok(None) => {
                        return Err(Error::Failed(
                            "当前没有待提交的改动：请先在提交窗口勾选要提交的文件并填写提交信息。".into(),
                        ))
                    }
                    Err(e) => {
                        return Err(Error::Failed(format!(
                            "无法读取提交窗口的待提交内容（{e}）：请从提交窗口消息上方的「提交并推送 Gerrit…」按钮执行。"
                        )))
                    }
                };
                if draft.changes.is_empty() && !draft.amend {
                    return Err(Error::Failed(
                        "提交窗口中没有已勾选的改动：请勾选要提交的文件后再点「提交并推送 Gerrit…」。".into(),
                    ));
                }
                if draft.message.trim().is_empty() && !draft.amend {
                    return Err(Error::Failed(
                        "请先在提交窗口填写提交信息，再点「提交并推送 Gerrit…」。".into(),
                    ));
                }
                let mut roots: Vec<String> = Vec::new();
                for change in &draft.changes {
                    let root = normalize_root(&change.repository);
                    if !root.is_empty() && !roots.iter().any(|r| same_root(r, &root)) {
                        roots.push(root);
                    }
                }
                if roots.len() > 1 {
                    return Err(Error::Failed(format!(
                        "当前提交包含多个仓库的改动（{}），不支持一步提交并推送；请先使用原生提交，再通过「推送到 Gerrit…」推送。",
                        roots.join("、")
                    )));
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
                    return Err(Error::Failed("没有可打开的 Change 链接：请先推送到 Gerrit。".into()));
                }
                let mut opened = 0usize;
                for link in links.iter().take(OPEN_LINKS_LIMIT) {
                    match host::open_url(link) {
                        Ok(()) => opened += 1,
                        Err(e) => host::log(LogLevel::Warn, &format!("打开 {link} 失败：{e}")),
                    }
                }
                if opened == 0 {
                    return Err(Error::Failed("打开 Change 链接失败，请查看 IDE 日志。".into()));
                }
                if links.len() > OPEN_LINKS_LIMIT {
                    host::notify(
                        NotificationLevel::Warning,
                        "Gerrit Change",
                        &format!("已打开前 {OPEN_LINKS_LIMIT} 个 Change，其余 {} 个请在推送窗口复制。", links.len() - OPEN_LINKS_LIMIT),
                    );
                }
                Ok(None)
            }
            "copy-change-link" => {
                let Some(text) = arg.map(str::trim).filter(|t| !t.is_empty()) else {
                    return Err(Error::Failed("没有可复制的 Change 链接：请先推送到 Gerrit。".into()));
                };
                host::copy_to_clipboard(text)
                    .map_err(|e| Error::Failed(format!("复制失败（{e}）：请在 Settings › Plugins 允许 clipboard 权限。")))?;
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
            Ok(View::message("Gerrit Push 由 web/index.html 渲染"))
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
        assert_eq!(runs.len(), 1, "status refresh should only run git remote -v: {runs:?}");
        assert!(runs[0].args.iter().any(|a| a == "remote"), "{runs:?}");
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
                out(0, "[master 3333333] feat: test\n", "")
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
            if joined.contains("--restore") {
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
        assert!(!host.process_runs().iter().any(|r| r.program == "ssh"), "{:?}", host.process_runs());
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
        assert!(messages.iter().any(|m| m.contains("\"op\":\"settings-changed\"") && m.contains("\"precheck\":true")), "{messages:?}");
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
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;

        let caps: Vec<&str> = if with_ssh {
            vec!["project.read", "process:git", "process:ssh", "storage", "vcs.read"]
        } else {
            vec!["project.read", "process:git", "storage", "vcs.read"]
        };
        let host = MockHost::install().with_capabilities(&caps);
        host.set_project_root(Some("/work/proj"));
        host.on_process("git", |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            if joined.contains("remote -v") {
                out(0, "origin\tssh://u@gerrit.example.com:29418/team/proj.git (fetch)\norigin\tssh://u@gerrit.example.com:29418/team/proj.git (push)\n", "")
            } else if joined.contains("rev-parse --show-toplevel") {
                out(0, "/work/proj\n", "")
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
                if joined.contains("query") {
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
}
