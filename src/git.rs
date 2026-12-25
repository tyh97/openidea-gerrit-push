//! Thin wrappers around the local `git` CLI through the `process:git` capability,
//! plus pure parsers that are unit-tested against the SDK mock host.

use openidea_plugin::host::{self, Command};
use openidea_plugin::{CommitDraft, Error, LogLevel, ProcessOutput};
use serde::Serialize;

/// Hard cap for the automatic `git fetch` (network): a dead remote must not
/// consume the whole host call budget.
const FETCH_TIMEOUT_MS: u32 = 20_000;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteInfo {
    pub name: String,
    pub fetch_url: String,
    pub push_url: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommitInfo {
    pub hash: String,
    pub short_hash: String,
    pub author: String,
    pub email: String,
    pub date: String,
    pub subject: String,
    pub has_change_id: bool,
    /// The `Change-Id: I…` footer value, when the message carries one.
    pub change_id: Option<String>,
}

/// Wall-clock milliseconds for lightweight slow-call logging (no extra host calls).
pub(crate) fn process_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Runs `git -C <repo> <args>` in the invoking project.
pub fn git(repo: &str, args: &[&str]) -> Result<ProcessOutput, Error> {
    let mut argv: Vec<String> = Vec::with_capacity(args.len() + 2);
    argv.push("-C".into());
    argv.push(repo.to_string());
    argv.extend(args.iter().map(|a| a.to_string()));
    let started = process_now_ms();
    let result = openidea_plugin::host::run_process("git", &argv, None);
    let ms = process_now_ms().saturating_sub(started);
    match &result {
        Ok(_) if ms >= 1_000 => host::log(LogLevel::Warn, &format!("slow host process: git {} ms={ms}", args.join(" "))),
        Err(e) => host::log(LogLevel::Warn, &format!("host process error: git {} ms={ms} err={e}", args.join(" "))),
        _ => {}
    }
    result
}

fn stdout_trimmed(out: &ProcessOutput) -> String {
    out.stdout.trim().to_string()
}

/// First non-empty trimmed line of a message.
pub fn first_line(text: &str) -> Option<String> {
    text.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_string)
}

/// `git rev-parse --show-toplevel` for a directory inside (or equal to) a repo.
pub fn toplevel(path: &str) -> Option<String> {
    let out = git(path, &["rev-parse", "--show-toplevel"]).ok()?;
    if out.status == Some(0) {
        let s = stdout_trimmed(&out);
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

pub fn current_branch(repo: &str) -> Result<String, Error> {
    let out = git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    if out.status != Some(0) {
        return Err(Error::Failed(t!("cannot_read_current_branch")));
    }
    Ok(stdout_trimmed(&out))
}

pub fn head_commit(repo: &str) -> Result<String, Error> {
    let out = git(repo, &["rev-parse", "--verify", "HEAD"])?;
    if out.status == Some(0) {
        let s = stdout_trimmed(&out);
        if !s.is_empty() {
            return Ok(s);
        }
    }
    Err(Error::Failed(t!("current_branch_has_no_commits_yet")))
}

pub fn remotes(repo: &str) -> Result<Vec<RemoteInfo>, Error> {
    let out = git(repo, &["remote", "-v"])?;
    if out.status != Some(0) {
        return Err(Error::Failed(
            first_line(&out.stderr).unwrap_or_else(|| t!("git_remote_v_failed")),
        ));
    }
    Ok(parse_remotes(&out.stdout))
}

/// Parses `git remote -v` output.
pub fn parse_remotes(text: &str) -> Vec<RemoteInfo> {
    let mut list: Vec<RemoteInfo> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        let Some((name, rest)) = line.split_once('\t') else { continue };
        let Some((url, kind)) = rest.rsplit_once(' ') else { continue };
        let name = name.trim();
        let url = url.trim();
        let kind = kind.trim_matches(|c| c == '(' || c == ')');
        if name.is_empty() || url.is_empty() {
            continue;
        }
        let idx = match list.iter().position(|r| r.name == name) {
            Some(i) => i,
            None => {
                list.push(RemoteInfo { name: name.into(), fetch_url: String::new(), push_url: String::new() });
                list.len() - 1
            }
        };
        if kind == "fetch" && list[idx].fetch_url.is_empty() {
            list[idx].fetch_url = url.into();
        } else if kind == "push" && list[idx].push_url.is_empty() {
            list[idx].push_url = url.into();
        }
    }
    for r in &mut list {
        if r.push_url.is_empty() {
            r.push_url = r.fetch_url.clone();
        }
    }
    list
}

/// Branch names offered as targets: remote-tracking branches of `remote`
/// (falling back to local branches when no remote-tracking ref exists).
pub fn branches(repo: &str, remote: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let spec = format!("refs/remotes/{remote}");
    if let Ok(out_cmd) = git(repo, &["for-each-ref", "--format=%(refname:short)", &spec]) {
        if out_cmd.status == Some(0) {
            let prefix = format!("{remote}/");
            for line in out_cmd.stdout.lines() {
                let name = line.trim();
                let Some(short) = name.strip_prefix(&prefix) else { continue };
                if short.is_empty() || short == "HEAD" {
                    continue;
                }
                if !out.iter().any(|b| b == short) {
                    out.push(short.to_string());
                }
            }
        }
    }
    if out.is_empty() {
        if let Ok(out_cmd) = git(repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]) {
            if out_cmd.status == Some(0) {
                for line in out_cmd.stdout.lines() {
                    let name = line.trim();
                    if !name.is_empty() && name != "HEAD" && !out.iter().any(|b| b == name) {
                        out.push(name.to_string());
                    }
                }
            }
        }
    }
    sort_branches(out)
}

/// Puts `master` and `main` first, then sorts case-insensitively.
pub fn sort_branches(mut branches: Vec<String>) -> Vec<String> {
    branches.sort_by(|a, b| {
        fn rank(s: &str) -> u8 {
            match s {
                "master" => 0,
                "main" => 1,
                _ => 2,
            }
        }
        rank(a).cmp(&rank(b)).then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
    });
    branches.dedup();
    branches
}

/// Number of changed (tracked or untracked) paths in the working tree.
pub fn changed_files(repo: &str) -> usize {
    match git(repo, &["status", "--porcelain"]) {
        Ok(out) if out.status == Some(0) => out.stdout.lines().filter(|l| !l.trim().is_empty()).count(),
        _ => 0,
    }
}

/// Commits reachable from HEAD but not from `base` (all of HEAD without one).
pub fn ahead_count(repo: &str, base: Option<&str>) -> Option<u32> {
    let range = match base {
        Some(b) => format!("{b}..HEAD"),
        None => "HEAD".to_string(),
    };
    let out = git(repo, &["rev-list", "--count", &range]).ok()?;
    if out.status != Some(0) {
        return None;
    }
    stdout_trimmed(&out).parse::<u32>().ok()
}

/// `git merge-base --is-ancestor`; `None` when git could not tell.
pub fn is_ancestor(repo: &str, ancestor: &str, descendant: &str) -> Option<bool> {
    let out = git(repo, &["merge-base", "--is-ancestor", ancestor, descendant]).ok()?;
    match out.status {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

/// Commit of `<remote>/<target>` when it exists locally.
pub fn base_commit(repo: &str, remote: &str, target: &str) -> Option<String> {
    let spec = format!("refs/remotes/{remote}/{target}^{{commit}}");
    let out = git(repo, &["rev-parse", "--verify", "--quiet", &spec]).ok()?;
    if out.status == Some(0) {
        let s = stdout_trimmed(&out);
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

/// Outcome of an auto-fetch attempt.
pub enum FetchOutcome {
    Fetched,
    /// The remote has no such branch yet (first push of a new branch).
    MissingBranch,
}

/// Refreshes `<remote>/<branch>` from the remote with `git fetch <remote> <branch>`.
/// Names that git would parse as options are refused before spawning anything.
/// A missing remote branch is not a failure: a new branch has nothing to fetch
/// yet. Any other failure returns the first stderr line as the reason.
pub fn fetch(repo: &str, remote: &str, branch: &str) -> Result<FetchOutcome, String> {
    // The branch reaches git as a refspec argument: only a plain branch name is
    // accepted, so a `src:dst` mapping (which would rewrite a local branch) or a
    // forced/option-like value never reaches git.
    let safe_token = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && !s.starts_with('+')
            && !s.chars().any(|c| c.is_whitespace() || c.is_control())
    };
    let safe_branch = |s: &str| {
        safe_token(s)
            && s != "@"
            && !s.chars().any(|c| matches!(c, ':' | '~' | '^' | '?' | '*' | '[' | '\\'))
            && !s.contains("..")
            && !s.contains("//")
            && !s.contains("@{")
            && !s.starts_with('.')
            && !s.ends_with('.')
            && !s.ends_with(".lock")
    };
    if !safe_token(remote) || !safe_branch(branch) {
        return Err("invalid remote or branch name".into());
    }
    // A network fetch can hang on an unreachable host: bound it by a hard
    // timeout clamped to the remaining host call budget, so it cannot eat the
    // whole call budget and trap the plugin instance.
    let cmd = Command::new("git").args(["-C", repo, "fetch", remote, branch]);
    let started = process_now_ms();
    let result = crate::jobs::run_bounded(&cmd, None, FETCH_TIMEOUT_MS);
    let ms = process_now_ms().saturating_sub(started);
    if ms >= 1_000 {
        host::log(LogLevel::Warn, &format!("slow host process: git fetch ms={ms}"));
    }
    let out = result?;
    if out.status == Some(0) {
        return Ok(FetchOutcome::Fetched);
    }
    let reason = first_line(&out.stderr).or_else(|| first_line(&out.stdout)).unwrap_or_else(|| t!("git_fetch_failed"));
    let lower = reason.to_lowercase();
    if lower.contains("couldn't find remote ref") || lower.contains("could not find remote ref") {
        return Ok(FetchOutcome::MissingBranch);
    }
    Err(reason)
}

/// Commits reachable from HEAD but not from `base` (newest first), or the last
/// `limit` commits of HEAD when there is no base.
pub fn log_commits(repo: &str, base: Option<&str>, limit: u32) -> Result<Vec<CommitInfo>, Error> {
    let format = "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%B%x1e";
    let limit_arg = format!("-n{limit}");
    let out = match base {
        Some(b) => {
            let range = format!("{b}..HEAD");
            git(repo, &["log", &limit_arg, format, &range])?
        }
        None => git(repo, &["log", &limit_arg, format, "HEAD"])?,
    };
    if out.status != Some(0) {
        return Err(Error::Failed(format!(
            "{}",
            t!("git_log_failed", p0 = first_line(&out.stderr).unwrap_or_default())
        )));
    }
    Ok(parse_commits(&out.stdout))
}

/// Parses the `%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%B%x1e` log format.
pub fn parse_commits(output: &str) -> Vec<CommitInfo> {
    let mut commits = Vec::new();
    for record in output.split('\x1e') {
        let record = record.trim_matches(|c| c == '\n' || c == '\r');
        if record.is_empty() {
            continue;
        }
        let mut parts = record.splitn(7, '\x1f');
        let hash = parts.next().unwrap_or("").trim().to_string();
        if hash.is_empty() {
            continue;
        }
        let short_hash = parts.next().unwrap_or("").trim().to_string();
        let author = parts.next().unwrap_or("").trim().to_string();
        let email = parts.next().unwrap_or("").trim().to_string();
        let date = parts.next().unwrap_or("").trim().to_string();
        let subject = parts.next().unwrap_or("").trim().to_string();
        let body = parts.next().unwrap_or("");
        let has_change_id = has_change_id(body);
        let change_id = change_id_of(body);
        commits.push(CommitInfo { hash, short_hash, author, email, date, subject, has_change_id, change_id });
    }
    commits
}

/// True when the commit message carries a Gerrit `Change-Id: I<hex>` footer.
pub fn has_change_id(body: &str) -> bool {
    body.lines().any(|line| {
        let Some(rest) = line.trim_start().strip_prefix("Change-Id:") else {
            return false;
        };
        let Some(hex) = rest.trim().strip_prefix('I') else {
            return false;
        };
        hex.len() == 40 && hex.chars().all(|c| c.is_ascii_hexdigit())
    })
}

/// Runs `git push <remote> <refspec>` in the repository.
pub fn push(repo: &str, remote: &str, refspec: &str) -> Result<ProcessOutput, Error> {
    git(repo, &["push", remote, refspec])
}

/// The command for `git -C <repo> push <remote> <refspec>`, used to start the
/// push as a kept-running child behind a detached task (API 1.26) so a slow
/// network push is no longer bound by the host's 60 s single-call budget.
#[cfg_attr(test, allow(dead_code))]
pub fn push_command(repo: &str, remote: &str, refspec: &str) -> Command {
    Command::new("git").args(["-C", repo, "push", remote, refspec])
}

/// Result of the one-click HEAD amend that lets the commit-msg hook add a
/// missing Change-Id.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AmendResult {
    pub ok: bool,
    pub message: String,
    /// Raw output of `git commit --amend` (hook output, rejection reasons).
    pub output: String,
    pub old_hash: String,
    pub new_hash: Option<String>,
}

/// HEAD's full commit message, when HEAD exists.
pub fn head_message(repo: &str) -> Option<String> {
    let out = git(repo, &["log", "-1", "--format=%B", "HEAD"]).ok()?;
    if out.status == Some(0) { Some(out.stdout) } else { None }
}

/// Whether git would find a commit-msg hook to run. `rev-parse --git-path`
/// answers the effective path (it respects core.hooksPath and worktrees);
/// `hash-object` reads any readable file, so it doubles as an existence
/// check without needing fs grants on the repository.
fn commit_msg_hook_installed(repo: &str) -> bool {
    let Ok(out) = git(repo, &["rev-parse", "--git-path", "hooks/commit-msg"]) else { return false };
    if out.status != Some(0) { return false; }
    let path = stdout_trimmed(&out);
    if path.is_empty() { return false; }
    git(repo, &["hash-object", "--no-filters", &path]).map(|o| o.status == Some(0)).unwrap_or(false)
}

/// One-click `git commit --amend --no-edit` so the installed commit-msg hook
/// adds the missing Change-Id to HEAD. The amend commits a private temporary
/// index seeded from HEAD (the same mechanism as the one-step commit), so
/// staged changes are never swept into the rewritten commit and the real
/// index and working tree stay untouched. Refuses a moving target: detached
/// HEAD, an in-progress merge/cherry-pick/rebase, a missing hook, or a HEAD
/// that already carries a Change-Id. Only HEAD is fixed; older commits still
/// need an interactive rebase.
pub fn amend_head_change_id(repo: &str, progress: &mut dyn FnMut(&str) -> bool) -> AmendResult {
    let fail = |message: String| AmendResult { message, ..Default::default() };
    let head = match head_commit(repo) {
        Ok(h) => h,
        Err(_) => return fail(t!("repository_has_no_commits_yet_cannot_amend")),
    };
    let old_short: String = head.chars().take(7).collect();
    let branch = current_branch(repo).unwrap_or_default();
    if branch.is_empty() || branch == "HEAD" {
        return fail(t!("head_detached_switch_branch_before_adding_change_id"));
    }
    // Informational only: the private index below keeps staged changes out of
    // the amended commit, so a dirty staging area is no longer a refusal.
    let staged = git(repo, &["diff", "--cached", "--quiet"]).map(|o| o.status == Some(1)).unwrap_or(false);
    // Live operation state, not leftover refs: a quit or interrupted rebase
    // keeps REBASE_HEAD behind for reference while no rebase is running, so
    // the ref alone must not refuse. `git status` (forced C locale) reports
    // the sequencer's real state; MERGE_HEAD only exists during a real merge.
    let status_out = git_with(repo, &args(&["status"]), Some(("LC_ALL", "C")), None);
    let status_text = match status_out {
        Ok(out) if out.status == Some(0) => out.stdout,
        _ => return fail(t!("cannot_read_repository_status_git_status_amend_was")),
    };
    if status_text.contains("rebase in progress") {
        return fail(t!("rebase_progress_finish_it_git_rebase_continue_abort_3"));
    }
    if status_text.contains("You are currently cherry-picking") {
        return fail(t!("cherry_pick_progress_finish_abort_it_before_adding"));
    }
    if status_text.contains("You are currently reverting") {
        return fail(t!("revert_progress_finish_abort_it_before_adding_change"));
    }
    if let Ok(out) = git(repo, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]) {
        if out.status == Some(0) {
            return fail(t!("merge_progress_finish_abort_it_before_adding_change"));
        }
    }
    if !commit_msg_hook_installed(repo) {
        return fail(t!("no_commit_msg_hook_was_found_install_gerrit"));
    }
    if has_change_id(&head_message(repo).unwrap_or_default()) {
        return fail(t!("head_already_has_change_id_no_amend_needed"));
    }
    if !progress(&t!("preparing_temporary_index")) {
        return fail(t!("cancelled"));
    }
    let git_dir = match git(repo, &["rev-parse", "--absolute-git-dir"]) {
        Ok(out) if out.status == Some(0) => stdout_trimmed(&out),
        _ => return fail(t!("cannot_read_repository_s_git_directory")),
    };
    let index_path = temp_index_path(repo, &git_dir);
    let env = ("GIT_INDEX_FILE", index_path.as_str());
    // Seed the private index with exactly HEAD's tree: the amend then rewrites
    // only the message (hook adds Change-Id), never the staged content.
    match git_with(repo, &args(&["read-tree", "HEAD"]), Some(env), None) {
        Ok(out) if out.status == Some(0) => {}
        Ok(out) => {
            return fail(t!("failed_seed_temporary_index_2", p0 = first_line(&out.stderr).unwrap_or_default()));
        }
        Err(e) => return fail(t!("failed_seed_temporary_index", e = e)),
    }
    if !progress(&t!("amending_head")) {
        return fail(t!("cancelled"));
    }
    let out = match git_with(repo, &args(&["commit", "--amend", "--no-edit"]), Some(env), None) {
        Ok(out) => out,
        Err(e) => return fail(t!("failed_run_git_commit_amend", e = e)),
    };
    let mut output = out.stdout.trim().to_string();
    let stderr = out.stderr.trim();
    if !stderr.is_empty() {
        if !output.is_empty() { output.push('\n'); }
        output.push_str(stderr);
    }
    if out.status != Some(0) {
        let reason = first_line(&out.stderr).or_else(|| first_line(&out.stdout)).unwrap_or_else(|| t!("unknown_reason"));
        return AmendResult {
            ok: false,
            message: t!("amend_failed_rejected_git_hook_head_unchanged", reason = reason),
            output,
            old_hash: head,
            new_hash: None,
        };
    }
    let new_head = head_commit(repo).unwrap_or_default();
    let new_short: String = new_head.chars().take(7).collect();
    let new_message = head_message(repo).unwrap_or_default();
    if !has_change_id(&new_message) {
        return AmendResult {
            ok: false,
            message: t!("amended_but_commit_message_still_has_no_change", old_short = old_short, new_short = new_short),
            output,
            old_hash: head,
            new_hash: Some(new_head),
        };
    }
    let change_id = new_message
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("Change-Id:"))
        .map(|v| v.trim().to_string())
        .unwrap_or_default();
    let mut message = t!("amended_head_change_id_added_push_directly_update", old_short = old_short, new_short = new_short, change_id = change_id);
    if staged {
        message.push_str(&t!("staged_changes_were_left_they_are_were_not"));
    }
    AmendResult { ok: true, message, output, old_hash: head, new_hash: Some(new_head) }
}

/// A tracked file's worktree change relative to HEAD, as `git diff HEAD
/// --name-status -z` reports it. Untracked files are deliberately absent:
/// the amend flow never sweeps new files into the rewritten commit.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TrackedChange {
    pub path: String,
    /// Rename/copy source when git detected one (diff.renames).
    pub old_path: Option<String>,
    /// `added`, `modified`, `deleted`, `renamed`, `copied` or `type-changed`.
    pub status: String,
}

/// Parses `git diff HEAD --name-status -z` output. With `-z` paths are raw
/// (no quoting); rename/copy records carry the old path as an extra field.
pub fn parse_name_status_z(output: &str) -> Vec<TrackedChange> {
    let mut changes = Vec::new();
    let mut tokens = output.split('\0').filter(|t| !t.is_empty());
    while let Some(status) = tokens.next() {
        let kind = status.chars().next().unwrap_or(' ');
        let (label, old_path) = match kind {
            'R' => ("renamed", tokens.next().map(str::to_string)),
            'C' => ("copied", tokens.next().map(str::to_string)),
            'A' => ("added", None),
            'D' => ("deleted", None),
            'T' => ("type-changed", None),
            'M' => ("modified", None),
            _ => continue,
        };
        let Some(path) = tokens.next() else { break };
        changes.push(TrackedChange { path: path.to_string(), old_path, status: label.to_string() });
    }
    changes
}

/// Worktree changes of tracked files relative to HEAD (staged + unstaged).
pub fn tracked_changes(repo: &str) -> Vec<TrackedChange> {
    match git(repo, &["diff", "HEAD", "--name-status", "-z"]) {
        Ok(out) if out.status == Some(0) => parse_name_status_z(&out.stdout),
        _ => Vec::new(),
    }
}

/// Untracked files (`??` in porcelain status); the amend flow leaves them out.
pub fn untracked_count(repo: &str) -> usize {
    match git(repo, &["status", "--porcelain"]) {
        Ok(out) if out.status == Some(0) => out.stdout.lines().filter(|l| l.starts_with("??")).count(),
        _ => 0,
    }
}

/// The `Change-Id: I…` footer value of a commit message, when present.
pub fn change_id_of(body: &str) -> Option<String> {
    let value = body.lines().find_map(|l| l.trim_start().strip_prefix("Change-Id:"))?.trim().to_string();
    if has_change_id(&format!("Change-Id: {value}")) { Some(value) } else { None }
}

/// Full commit message of an arbitrary revision (`git log -1 --format=%B`).
pub fn message_of(repo: &str, rev: &str) -> Option<String> {
    let out = git(repo, &["log", "-1", "--format=%B", rev]).ok()?;
    if out.status == Some(0) { Some(out.stdout) } else { None }
}

/// The message without its `Change-Id: I…` footer line(s): trailing blank
/// lines trimmed, one final newline kept, everything else preserved. The
/// installed commit-msg hook then generates a fresh Change-Id on amend.
pub fn strip_change_id(message: &str) -> String {
    let kept: Vec<&str> = message
        .lines()
        .filter(|line| {
            let Some(rest) = line.trim_start().strip_prefix("Change-Id:") else { return true };
            let v = rest.trim();
            !(v.len() == 41 && v.starts_with('I') && v[1..].chars().all(|c| c.is_ascii_hexdigit()))
        })
        .collect();
    let mut out = kept.join("\n").trim_end().to_string();
    out.push('\n');
    out
}

/// What `amend_with_worktree` produced: the rewritten HEAD and whether the
/// original Change-Id survived the commit-msg hook.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeAmendOutcome {
    pub hash: String,
    pub short_hash: String,
    pub old_hash: String,
    pub output: String,
    pub warning: Option<String>,
    pub file_count: usize,
    /// False when the amended message lost (or changed) its Change-Id; the
    /// caller must not push then, or Gerrit would open a different Change.
    pub change_id_preserved: bool,
}

/// Amends HEAD with the checked tracked worktree changes (staged and
/// unstaged) and keeps the commit message, so the existing Change-Id rides
/// along and the next push updates the same Gerrit Change as a new patch set.
/// `selected` is the confirmation panel's checklist; `None` folds in every
/// tracked change. A checked path that is no longer a live tracked change
/// refuses the amend, so a stale checklist cannot sweep in unrelated work.
/// Untracked files are never swept in. Uses the same private temporary index
/// as the one-step commit; the real index is aligned afterwards and the
/// working tree stays untouched. Refuses detached HEAD, an in-progress merge/
/// cherry-pick/rebase/revert, a HEAD without Change-Id, and an empty
/// tracked diff.
pub fn amend_with_worktree(repo: &str, selected: Option<&[String]>, progress: &mut dyn FnMut(&str) -> bool) -> Result<WorktreeAmendOutcome, CommitFailure> {
    let fail = |message: String| CommitFailure::message(message);
    let head = head_commit(repo).map_err(|_| fail(t!("repository_has_no_commits_yet_cannot_amend")))?;
    let branch = current_branch(repo).unwrap_or_default();
    if branch.is_empty() || branch == "HEAD" {
        return Err(fail(t!("head_detached_switch_branch_before_amending_updating_patch")));
    }
    // Live operation state, not leftover refs (same guard as the Change-Id amend).
    let status_out = git_with(repo, &args(&["status"]), Some(("LC_ALL", "C")), None);
    let status_text = match status_out {
        Ok(out) if out.status == Some(0) => out.stdout,
        _ => return Err(fail(t!("cannot_read_repository_status_git_status_amend_was"))),
    };
    if status_text.contains("rebase in progress") {
        return Err(fail(t!("rebase_progress_finish_it_git_rebase_continue_abort_2")));
    }
    if status_text.contains("You are currently cherry-picking") {
        return Err(fail(t!("cherry_pick_progress_finish_abort_it_before_amending")));
    }
    if status_text.contains("You are currently reverting") {
        return Err(fail(t!("revert_progress_finish_abort_it_before_amending_updating")));
    }
    if let Ok(out) = git(repo, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]) {
        if out.status == Some(0) {
            return Err(fail(t!("merge_progress_finish_abort_it_before_amending_updating")));
        }
    }
    let old_message = head_message(repo).unwrap_or_default();
    let Some(old_change_id) = change_id_of(&old_message) else {
        return Err(fail(t!("head_has_no_change_id_use_amend_head")));
    };
    // Live truth, not the dialog's earlier snapshot: the worktree may have
    // changed since the confirmation list was rendered.
    let changes = tracked_changes(repo);
    if changes.is_empty() {
        return Err(fail(t!("worktree_has_no_tracked_changes_fold_head_untracked")));
    }
    // The panel may fold in only a checked subset. Every checked path must
    // still be a live tracked change, or the user's agreement is stale.
    let changes = match selected {
        None => changes,
        Some(picked) => {
            for path in picked {
                if !changes.iter().any(|c| &c.path == path) {
                    return Err(fail(t!("checked_file_no_longer_among_worktree_changes_refresh", path = path)));
                }
            }
            let subset: Vec<TrackedChange> = changes.into_iter().filter(|c| picked.iter().any(|p| p == &c.path)).collect();
            if subset.is_empty() {
                return Err(fail(t!("no_files_were_checked_fold_head")));
            }
            subset
        }
    };
    let file_count = changes.len();
    if !progress(&t!("preparing_temporary_index")) {
        return Err(fail(t!("cancelled_no_commit_was_created")));
    }
    let git_dir = match git(repo, &["rev-parse", "--absolute-git-dir"]) {
        Ok(out) if out.status == Some(0) => stdout_trimmed(&out),
        _ => return Err(fail(t!("cannot_read_repository_s_git_directory"))),
    };
    let index_path = temp_index_path(repo, &git_dir);
    let env = ("GIT_INDEX_FILE", index_path.as_str());
    match git_with(repo, &args(&["read-tree", "HEAD"]), Some(env), None) {
        Ok(out) if out.status == Some(0) => {}
        Ok(out) => return Err(fail(t!("failed_seed_temporary_index_2", p0 = first_line(&out.stderr).unwrap_or_default()))),
        Err(e) => return Err(fail(t!("failed_seed_temporary_index", e = e))),
    }
    let mut paths: Vec<String> = Vec::new();
    for change in &changes {
        if !safe_rel(&change.path) {
            return Err(fail(t!("unsafe_change_path_amend_was_refused_2", p0 = change.path)));
        }
        paths.push(change.path.clone());
        if let Some(old) = &change.old_path {
            if old != &change.path {
                if !safe_rel(old) {
                    return Err(fail(t!("unsafe_change_path_amend_was_refused", old = old)));
                }
                paths.push(old.clone());
            }
        }
    }
    // Chunked staging keeps the command line short and the host budget alive.
    let total = paths.len();
    for (i, chunk) in paths.chunks(80).enumerate() {
        if !progress(&t!("folding_worktree_changes_paths", p0 = i * 80, p1 = total)) {
            return Err(fail(t!("cancelled_no_commit_was_created")));
        }
        stage_paths(repo, chunk, env)?;
    }
    if !progress(&t!("amending_head_file_s_folded", p0 = file_count)) {
        return Err(fail(t!("cancelled_no_commit_was_created")));
    }
    let out = git_with(repo, &args(&["commit", "--amend", "--no-edit"]), Some(env), None)
        .map_err(|e| fail(t!("failed_run_git_commit_amend", e = e)))?;
    let output = crate::compose_output(&out.stdout, &out.stderr);
    if out.status != Some(0) {
        let reason = first_line(&out.stderr).or_else(|| first_line(&out.stdout)).unwrap_or_else(|| t!("unknown_reason"));
        return Err(CommitFailure { error: t!("amend_failed_rejected_git_hook_head_unchanged", reason = reason), output });
    }
    let new_head = head_commit(repo).map_err(|e| fail(t!("failed_read_new_commit", e = e)))?;
    let new_message = head_message(repo).unwrap_or_default();
    let preserved = change_id_of(&new_message).as_deref() == Some(old_change_id.as_str());
    // Align the real index for the amended paths so they no longer show as
    // staged; the working tree itself is never touched.
    let mut warning = None;
    let mut reset_args = args(&["--literal-pathspecs", "reset", "-q", "HEAD", "--"]);
    reset_args.extend(paths.iter().cloned());
    let detail = match git_with(repo, &reset_args, None, None) {
        Ok(out) if out.status == Some(0) => String::new(),
        Ok(out) => crate::compose_output(&out.stdout, &out.stderr),
        Err(e) => e.to_string(),
    };
    if !detail.trim().is_empty() {
        warning = Some(t!("amended_but_syncing_real_index_failed_these_files", p0 = first_line(&detail).unwrap_or_else(|| t!("git_reset_failed"))));
    }
    Ok(WorktreeAmendOutcome {
        short_hash: new_head.chars().take(7).collect(),
        hash: new_head,
        old_hash: head,
        output,
        warning,
        file_count,
        change_id_preserved: preserved,
    })
}
/// What `amend_new_change_id` produced: the rewritten HEAD and the fresh
/// Change-Id the commit-msg hook generated (None when it did not).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RewriteOutcome {
    pub hash: String,
    pub short_hash: String,
    pub old_hash: String,
    pub output: String,
    pub warning: Option<String>,
    pub file_count: usize,
    pub old_change_id: String,
    pub new_change_id: Option<String>,
}

/// Amends HEAD so the commit-msg hook generates a NEW Change-Id, turning the
/// next push into a brand-new Gerrit change: the old `Change-Id:` footer is
/// stripped from the message (everything else preserved) and the amend reads
/// it from stdin (`-F -`). `fold` optionally folds checked tracked worktree
/// changes into the same amend (the amend-push recovery); `None` rewrites
/// only the message (the plain-push recovery). Uses the same private HEAD-
/// seeded temporary index, so unrelated staged/worktree content is never
/// swept in. Refuses detached HEAD, in-progress merge/cherry-pick/rebase/
/// revert, a missing commit-msg hook, and a HEAD without Change-Id.
pub fn amend_new_change_id(repo: &str, fold: Option<&[String]>, progress: &mut dyn FnMut(&str) -> bool) -> Result<RewriteOutcome, CommitFailure> {
    let fail = |message: String| CommitFailure::message(message);
    let head = head_commit(repo).map_err(|_| fail(t!("repository_has_no_commits_yet_cannot_amend")))?;
    let branch = current_branch(repo).unwrap_or_default();
    if branch.is_empty() || branch == "HEAD" {
        return Err(fail(t!("head_detached_switch_branch_before_rewriting_change_id")));
    }
    let status_out = git_with(repo, &args(&["status"]), Some(("LC_ALL", "C")), None);
    let status_text = match status_out {
        Ok(out) if out.status == Some(0) => out.stdout,
        _ => return Err(fail(t!("cannot_read_repository_status_git_status_amend_was"))),
    };
    if status_text.contains("rebase in progress") {
        return Err(fail(t!("rebase_progress_finish_it_git_rebase_continue_abort")));
    }
    if status_text.contains("You are currently cherry-picking") {
        return Err(fail(t!("cherry_pick_progress_finish_abort_it_before_rewriting")));
    }
    if status_text.contains("You are currently reverting") {
        return Err(fail(t!("revert_progress_finish_abort_it_before_rewriting_change")));
    }
    if let Ok(out) = git(repo, &["rev-parse", "--verify", "--quiet", "MERGE_HEAD"]) {
        if out.status == Some(0) {
            return Err(fail(t!("merge_progress_finish_abort_it_before_rewriting_change")));
        }
    }
    if !commit_msg_hook_installed(repo) {
        return Err(fail(t!("no_commit_msg_hook_was_found_new_change")));
    }
    let old_message = head_message(repo).unwrap_or_default();
    let Some(old_change_id) = change_id_of(&old_message) else {
        return Err(fail(t!("head_has_no_change_id_so_there_nothing")));
    };
    // Optional fold of checked tracked changes (amend-push recovery). Live
    // truth, not the dialog's earlier snapshot; same rules as amend_with_worktree.
    let changes: Vec<TrackedChange> = match fold {
        None => Vec::new(),
        Some(picked) => {
            let live = tracked_changes(repo);
            for path in picked {
                if !live.iter().any(|c| &c.path == path) {
                    return Err(fail(t!("checked_file_no_longer_among_worktree_changes_refresh", path = path)));
                }
            }
            let subset: Vec<TrackedChange> = live.into_iter().filter(|c| picked.iter().any(|p| p == &c.path)).collect();
            if subset.is_empty() {
                return Err(fail(t!("no_files_were_checked_fold_head")));
            }
            subset
        }
    };
    let file_count = changes.len();
    if !progress(&t!("preparing_temporary_index")) {
        return Err(fail(t!("cancelled_no_commit_was_created")));
    }
    let git_dir = match git(repo, &["rev-parse", "--absolute-git-dir"]) {
        Ok(out) if out.status == Some(0) => stdout_trimmed(&out),
        _ => return Err(fail(t!("cannot_read_repository_s_git_directory"))),
    };
    let index_path = temp_index_path(repo, &git_dir);
    let env = ("GIT_INDEX_FILE", index_path.as_str());
    match git_with(repo, &args(&["read-tree", "HEAD"]), Some(env), None) {
        Ok(out) if out.status == Some(0) => {}
        Ok(out) => return Err(fail(t!("failed_seed_temporary_index_2", p0 = first_line(&out.stderr).unwrap_or_default()))),
        Err(e) => return Err(fail(t!("failed_seed_temporary_index", e = e))),
    }
    let mut paths: Vec<String> = Vec::new();
    for change in &changes {
        if !safe_rel(&change.path) {
            return Err(fail(t!("unsafe_change_path_amend_was_refused_2", p0 = change.path)));
        }
        paths.push(change.path.clone());
        if let Some(old) = &change.old_path {
            if old != &change.path {
                if !safe_rel(old) {
                    return Err(fail(t!("unsafe_change_path_amend_was_refused", old = old)));
                }
                paths.push(old.clone());
            }
        }
    }
    let total = paths.len();
    for (i, chunk) in paths.chunks(80).enumerate() {
        if !progress(&t!("folding_worktree_changes_paths", p0 = i * 80, p1 = total)) {
            return Err(fail(t!("cancelled_no_commit_was_created")));
        }
        stage_paths(repo, chunk, env)?;
    }
    if !progress(&t!("rewriting_change_id_amending_head")) {
        return Err(fail(t!("cancelled_no_commit_was_created")));
    }
    let new_message = strip_change_id(&old_message);
    let out = git_with(repo, &args(&["commit", "--amend", "-F", "-"]), Some(env), Some(&new_message))
        .map_err(|e| fail(t!("failed_run_git_commit_amend", e = e)))?;
    let output = crate::compose_output(&out.stdout, &out.stderr);
    if out.status != Some(0) {
        let reason = first_line(&out.stderr).or_else(|| first_line(&out.stdout)).unwrap_or_else(|| t!("unknown_reason"));
        return Err(CommitFailure { error: t!("amend_failed_rejected_git_hook_head_unchanged", reason = reason), output });
    }
    let new_head = head_commit(repo).map_err(|e| fail(t!("failed_read_new_commit", e = e)))?;
    let new_change_id = change_id_of(&head_message(repo).unwrap_or_default());
    let mut warning = None;
    if !paths.is_empty() {
        let mut reset_args = args(&["--literal-pathspecs", "reset", "-q", "HEAD", "--"]);
        reset_args.extend(paths.iter().cloned());
        let detail = match git_with(repo, &reset_args, None, None) {
            Ok(out) if out.status == Some(0) => String::new(),
            Ok(out) => crate::compose_output(&out.stdout, &out.stderr),
            Err(e) => e.to_string(),
        };
        if !detail.trim().is_empty() {
            warning = Some(t!("amended_but_syncing_real_index_failed_these_files", p0 = first_line(&detail).unwrap_or_else(|| t!("git_reset_failed"))));
        }
    }
    Ok(RewriteOutcome {
        short_hash: new_head.chars().take(7).collect(),
        hash: new_head,
        old_hash: head,
        output,
        warning,
        file_count,
        old_change_id,
        new_change_id,
    })
}
/// What a successful `commit_draft` created.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CommitOutcome {
    pub hash: String,
    pub short_hash: String,
    /// What `git commit` printed (hook output, the commit summary).
    pub output: String,
    /// Something the user should see although the commit itself succeeded.
    pub warning: Option<String>,
}

/// A failed commit: a user-facing reason plus any raw Git output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommitFailure {
    pub error: String,
    pub output: String,
}

impl CommitFailure {
    fn message(message: impl Into<String>) -> Self {
        Self { error: message.into(), output: String::new() }
    }
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|a| a.to_string()).collect()
}

/// Runs `git -C <repo> ...` with an appended environment variable and optional stdin.
fn git_with(
    repo: &str,
    argv: &[String],
    env: Option<(&str, &str)>,
    stdin: Option<&str>,
) -> Result<ProcessOutput, Error> {
    let mut command = Command::new("git").arg("-C").arg(repo).args(argv);
    if let Some((name, value)) = env {
        command = command.env(name, value);
    }
    host::run_command(&command, None, stdin)
}

fn normalized_path(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_string()
}

/// Whether a path is Windows-shaped (a drive letter, backslashes, or a UNC
/// prefix), whose comparisons are case-insensitive. Decided from the path itself,
/// not the compile target: the plugin runs as WASM (`target_os = "wasi"`) on every
/// host OS, so `cfg!(windows)` would be false even on a Windows host.
pub fn windows_style_path(path: &str) -> bool {
    let p = path.trim_start();
    let b = p.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return true;
    }
    p.contains('\\') || p.starts_with("//")
}

/// Case-insensitive only when either side is Windows-shaped.
fn same_path_text(a: &str, b: &str) -> bool {
    if windows_style_path(a) || windows_style_path(b) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Repository-relative path, accepting the absolute path the host reports in
/// `CommitChange::path` or an already relative one.
pub fn relative_to_repo(repo: &str, path: &str) -> Option<String> {
    let root = normalized_path(repo);
    let full = path.replace('\\', "/");
    if full.is_empty() {
        return None;
    }
    if root.is_empty() {
        return Some(full.trim_start_matches('/').to_string());
    }
    if full.len() > root.len() && full.is_char_boundary(root.len()) {
        let prefix = &full[..root.len()];
        if same_path_text(prefix, &root) && full.as_bytes().get(root.len()) == Some(&b'/') {
            return Some(full[root.len() + 1..].to_string());
        }
    }
    if full.starts_with('/') || (full.len() > 1 && full.as_bytes().get(1) == Some(&b':')) {
        return None;
    }
    Some(full.trim_start_matches("./").to_string())
}

fn safe_rel(rel: &str) -> bool {
    !rel.is_empty() && !rel.split('/').any(|part| part.is_empty() || part == ".." || part == ".") && !rel.contains('\0')
}

fn quote_path(path: &str) -> String {
    let needs_quotes = path.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\'));
    if !needs_quotes {
        return path.to_string();
    }
    let mut out = String::from("\"");
    for c in path.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => out.push_str(&format!("\\{:03o}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Byte offset of the first hunk header line (`@@`), or the diff's length when it
/// holds none. A headerless diff starts with `@@`, so its first hunk is at 0.
fn first_hunk_offset(diff: &str) -> usize {
    let mut offset = 0;
    for line in diff.split_inclusive('\n') {
        if line.starts_with("@@") {
            return offset;
        }
        offset += line.len();
    }
    diff.len()
}

/// True when the region before the first hunk carries a file header.
///
/// Only that region is inspected: a hunk that deletes a line starting with `--`
/// (an SQL `--` comment, for instance) shows up as `--- …`, which must not be
/// mistaken for a `---` file header.
fn has_file_header(diff: &str) -> bool {
    let head = &diff[..first_hunk_offset(diff)];
    head.lines().any(|line| {
        line.starts_with("diff --git ") || line.starts_with("--- ") || line.starts_with("rename from ")
    })
}

/// Builds a patch `git apply --cached` can apply to an index seeded at HEAD.
/// The host's diff usually carries file headers already; when it only has the
/// hunks (starting at `@@`), the `diff --git` / `---` / `+++` lines are added.
fn apply_patch(rel: &str, diff: &str) -> String {
    let mut out = String::new();
    if !has_file_header(diff) {
        let quoted = quote_path(rel);
        out.push_str(&format!("diff --git a/{quoted} b/{quoted}\n--- a/{quoted}\n+++ b/{quoted}\n"));
    }
    out.push_str(diff);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn stage_paths(repo: &str, paths: &[String], env: (&str, &str)) -> Result<(), CommitFailure> {
    let mut argv = args(&["--literal-pathspecs", "add", "-A", "-f", "--"]);
    argv.extend(paths.iter().cloned());
    let out = git_with(repo, &argv, Some(env), None)
        .map_err(|e| CommitFailure::message(t!("failed_stage_changes", e = e)))?;
    if out.status != Some(0) {
        let detail = crate::compose_output(&out.stdout, &out.stderr);
        return Err(CommitFailure {
            error: t!("failed_stage_changes_2", p0 = first_line(&detail).unwrap_or_else(|| t!("git_add_failed"))),
            output: detail,
        });
    }
    Ok(())
}

fn commit_error_message(output: &str) -> String {
    let lower = output.to_lowercase();
    if lower.contains("please tell me who you are") || lower.contains("unable to auto-detect email address") {
        return t!("git_commit_identity_not_configured_set_git_config");
    }
    if lower.contains("nothing to commit") {
        return t!("there_are_no_changes_commit");
    }
    match first_line(output) {
        Some(line) => t!("git_commit_failed_2", line = line),
        None => t!("git_commit_failed"),
    }
}

/// A stable per-repository index file in the plugin's private directory.
///
/// The plugin's own WASI has no preopened directory (fs.wit), so it cannot delete
/// files itself; a fresh name per call would therefore litter `.git` forever.
/// Instead the name is fixed per repository and `read-tree` re-seeds it from HEAD
/// on every commit, so it never accumulates and never holds stale content. The
/// host removes `plugin-dir` on uninstall; Git's own `<index>.lock` serialises
/// concurrent commits in the same repository. Falls back to `.git` (still a fixed,
/// re-seeded name) only if the private directory is unavailable.
fn temp_index_path(repo: &str, git_dir: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in normalized_path(repo).bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let dir = host::fs::plugin_dir().unwrap_or_else(|_| git_dir.to_string());
    format!("{dir}/openidea-gerrit-push-{hash:016x}.index")
}

/// Mode and blob of `rel` at HEAD, when HEAD has that path.
fn head_tree_entry(repo: &str, rel: &str) -> Result<Option<(String, String)>, CommitFailure> {
    let mut argv = args(&["ls-tree", "-z", "--full-tree", "HEAD", "--"]);
    argv.push(rel.to_string());
    let out = git_with(repo, &argv, None, None)
        .map_err(|e| CommitFailure::message(t!("failed_read_head_2", rel = rel, e = e)))?;
    if out.status != Some(0) {
        return Ok(None);
    }
    for record in out.stdout.split('\0') {
        let Some((meta, path)) = record.split_once('\t') else { continue };
        if path != rel {
            continue;
        }
        let mut parts = meta.split_whitespace();
        let (Some(mode), Some(kind), Some(sha)) = (parts.next(), parts.next(), parts.next()) else { continue };
        if kind == "blob" {
            return Ok(Some((mode.to_string(), sha.to_string())));
        }
    }
    Ok(None)
}

/// `git update-index --add --cacheinfo <mode>,<sha>,<path>` as one comma
/// separated argument: the path stays a data argument even when it starts with
/// `-`.
fn cacheinfo_args(mode: &str, sha: &str, rel: &str) -> Vec<String> {
    let cacheinfo = format!("{mode},{sha},{rel}");
    args(&["update-index", "--add", "--cacheinfo", cacheinfo.as_str()])
}

/// `git update-index --force-remove -- <old_rel>`: `--` stops a `-`-leading
/// path from being parsed as an option.
fn force_remove_args(old_rel: &str) -> Vec<String> {
    args(&["update-index", "--force-remove", "--", old_rel])
}

/// Gives the temporary index the content HEAD holds at `old_rel` for the new path
/// of a rename or copy whose diff arrived without a file header, so its hunks
/// apply. A rename also drops the old path from the index; a copy keeps it.
fn seed_old_content(
    repo: &str,
    old_rel: &str,
    rel: &str,
    status: &str,
    env: (&str, &str),
) -> Result<(), CommitFailure> {
    let Some((mode, sha)) = head_tree_entry(repo, old_rel)? else {
        return Err(CommitFailure::message(t!("was_renamed_copied_but_head_has_no_such", rel = rel, old_rel = old_rel)));
    };
    let out = git_with(repo, &cacheinfo_args(&mode, &sha, rel), Some(env), None)
        .map_err(|e| CommitFailure::message(t!("failed_prepare_renamed_file_s_content_2", rel = rel, e = e)))?;
    if out.status != Some(0) {
        let detail = crate::compose_output(&out.stdout, &out.stderr);
        return Err(CommitFailure {
            error: t!("failed_prepare_renamed_file_s_content_4", rel = rel, p0 = first_line(&detail).unwrap_or_else(|| t!("git_update_index_failed"))),
            output: detail,
        });
    }
    if status == "renamed" {
        let out = git_with(repo, &force_remove_args(old_rel), Some(env), None)
            .map_err(|e| CommitFailure::message(t!("failed_prepare_renamed_file_s_content", old_rel = old_rel, e = e)))?;
        if out.status != Some(0) {
            let detail = crate::compose_output(&out.stdout, &out.stderr);
            return Err(CommitFailure {
                error: t!("failed_prepare_renamed_file_s_content_3", old_rel = old_rel, p0 = first_line(&detail).unwrap_or_else(|| t!("git_update_index_failed"))),
                output: detail,
            });
        }
    }
    Ok(())
}

/// Progress hook for a commit: `done` units finished plus a short status; return
/// `false` to stop before anything is committed.
pub type Progress<'a> = dyn FnMut(u32, &str) -> bool + 'a;

/// Commits exactly what the Commit window holds (message, included files and
/// hunks, Amend) through a temporary index seeded at HEAD, then aligns the real
/// index for the committed paths. Git hooks run normally, so a Gerrit
/// `commit-msg` hook adds the Change-Id. The working tree and the real index are
/// untouched until the commit itself succeeds.
pub fn commit_draft(
    repo: &str,
    draft: &CommitDraft,
    progress: &mut Progress<'_>,
) -> Result<CommitOutcome, CommitFailure> {
    if draft.changes.is_empty() && !draft.amend {
        return Err(CommitFailure::message(t!("no_changes_are_checked_commit_window")));
    }
    if !draft.amend && draft.message.trim().is_empty() {
        return Err(CommitFailure::message(t!("commit_message_empty_fill_it_commit_window_first")));
    }
    for change in &draft.changes {
        if change.truncated {
            let name = relative_to_repo(repo, &change.path).unwrap_or_else(|| change.path.clone());
            return Err(CommitFailure::message(t!("change_summary_exceeds_1_mib_limit_so_commit", name = name)));
        }
    }

    let dir_out = git_with(repo, &args(&["rev-parse", "--absolute-git-dir"]), None, None)
        .map_err(|e| CommitFailure::message(t!("cannot_locate_git_directory_3", e = e)))?;
    if dir_out.status != Some(0) {
        return Err(CommitFailure::message(t!("cannot_locate_git_directory_2", p0 = first_line(&dir_out.stderr).unwrap_or_default())));
    }
    let git_dir = normalized_path(dir_out.stdout.trim());
    if git_dir.is_empty() {
        return Err(CommitFailure::message(t!("cannot_locate_git_directory")));
    }
    let index_path = temp_index_path(repo, &git_dir);
    let env = ("GIT_INDEX_FILE", index_path.as_str());

    let head_out = git_with(repo, &args(&["rev-parse", "--verify", "--quiet", "HEAD"]), None, None)
        .map_err(|e| CommitFailure::message(t!("failed_read_head", e = e)))?;
    let seed_args = if head_out.status == Some(0) { args(&["read-tree", "HEAD"]) } else { args(&["read-tree", "--empty"]) };
    let seed = git_with(repo, &seed_args, Some(env), None)
        .map_err(|e| CommitFailure::message(t!("failed_initialize_commit_index_2", e = e)))?;
    if seed.status != Some(0) {
        return Err(CommitFailure::message(t!("failed_initialize_commit_index", p0 = first_line(&seed.stderr).unwrap_or_default())));
    }

    let mut touched: Vec<String> = Vec::new();
    let total = draft.changes.len() as u32;
    for (i, change) in draft.changes.iter().enumerate() {
        let rel = match relative_to_repo(repo, &change.path) {
            Some(rel) if safe_rel(&rel) => rel,
            _ => {
                return Err(CommitFailure::message(t!("cannot_resolve_file_path_commit_window", p0 = change.path)))
            }
        };
        let old_rel = match change.old_path.as_deref() {
            Some(path) => match relative_to_repo(repo, path) {
                Some(rel) if safe_rel(&rel) => Some(rel),
                _ => {
                    return Err(CommitFailure::message(t!("cannot_resolve_old_file_path_commit_window", path = path)))
                }
            },
            None => None,
        };
        let mut paths: Vec<String> = vec![rel.clone()];
        if let Some(old) = &old_rel {
            if old != &rel {
                paths.push(old.clone());
            }
        }
        for path in &paths {
            if !touched.contains(path) {
                touched.push(path.clone());
            }
        }
        // Keep the host's 60 s commit budget alive and honour a cancel before the
        // commit exists; nothing has been committed yet, so stopping is safe.
        if !progress(i as u32 + 1, &t!("building_commit_content", p0 = i + 1, p1 = total, p2 = rel)) {
            return Err(CommitFailure::message(t!("cancelled_no_commit_was_created")));
        }
        // A new or removed file is in the commit as a whole; every other status
        // carries only the blocks the user kept, so stage exactly those blocks.
        let partial = change.status != "added" && change.status != "deleted";
        let diff = if partial { change.diff.as_deref().map(str::trim).filter(|d| !d.is_empty()) } else { None };
        match diff {
            Some(diff) => {
                if !has_file_header(diff) {
                    if let Some(old) = old_rel.as_deref() {
                        if old != rel {
                            seed_old_content(repo, old, &rel, change.status.as_str(), env)?;
                        }
                    }
                }
                let patch = apply_patch(&rel, diff);
                let out = git_with(
                    repo,
                    &args(&["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn", "-"]),
                    Some(env),
                    Some(&patch),
                )
                .map_err(|e| CommitFailure::message(t!("failed_build_commit_content", rel = rel, e = e)))?;
                if out.status != Some(0) {
                    let detail = crate::compose_output(&out.stdout, &out.stderr);
                    return Err(CommitFailure {
                        error: t!("cannot_build_commit_checked_content_commit_window", rel = rel, p0 = first_line(&detail).unwrap_or_else(|| t!("git_apply_failed"))),
                        output: detail,
                    });
                }
            }
            None => stage_paths(repo, &paths, env)?,
        }
    }

    if !progress(total, &t!("running_git_commit")) {
        return Err(CommitFailure::message(t!("cancelled_no_commit_was_created")));
    }
    let mut commit_args = args(&["commit", "--cleanup=whitespace"]);
    if draft.amend {
        commit_args.push("--amend".into());
    }
    let send_message = !(draft.amend && draft.message.trim().is_empty());
    if send_message {
        commit_args.push("-F".into());
        commit_args.push("-".into());
    } else {
        commit_args.push("--no-edit".into());
    }
    let out = git_with(repo, &commit_args, Some(env), if send_message { Some(draft.message.as_str()) } else { None })
        .map_err(|e| CommitFailure::message(t!("failed_run_git_commit", e = e)))?;
    if out.status != Some(0) {
        let output = crate::compose_output(&out.stdout, &out.stderr);
        return Err(CommitFailure { error: commit_error_message(&output), output });
    }
    let hash = head_commit(repo).map_err(|e| CommitFailure::message(t!("failed_read_new_commit", e = e)))?;
    let mut warning = None;
    if !touched.is_empty() {
        let mut reset_args = args(&["--literal-pathspecs", "reset", "-q", "HEAD", "--"]);
        reset_args.extend(touched.iter().cloned());
        let detail = match git_with(repo, &reset_args, None, None) {
            Ok(out) if out.status == Some(0) => String::new(),
            Ok(out) => crate::compose_output(&out.stdout, &out.stderr),
            Err(e) => e.to_string(),
        };
        if !detail.trim().is_empty() {
            warning = Some(t!("committed_but_syncing_real_index_failed_these_files", p0 = first_line(&detail).unwrap_or_else(|| t!("git_reset_failed"))));
        }
    }
    Ok(CommitOutcome {
        short_hash: hash.chars().take(7).collect(),
        hash,
        output: crate::compose_output(&out.stdout, &out.stderr),
        warning,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_remote_verbose_output() {
        let text = "origin\tssh://user@gerrit.example.com:29418/team/proj.git (fetch)\n\
                    origin\tssh://user@gerrit.example.com:29418/team/proj.git (push)\n\
                    upstream\thttps://git.example.com/team/proj.git (fetch)\n\
                    upstream\thttps://git.example.com/team/proj.git (push)\n";
        let remotes = parse_remotes(text);
        assert_eq!(remotes.len(), 2);
        assert_eq!(remotes[0].name, "origin");
        assert_eq!(remotes[0].push_url, "ssh://user@gerrit.example.com:29418/team/proj.git");
        assert_eq!(remotes[1].fetch_url, "https://git.example.com/team/proj.git");
    }

    #[test]
    fn remote_without_push_url_uses_fetch_url() {
        let remotes = parse_remotes("origin\thttps://host/proj.git (fetch)\n");
        assert_eq!(remotes[0].push_url, "https://host/proj.git");
    }

    #[test]
    fn detects_change_id_footer() {
        assert!(has_change_id("Fix foo\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n"));
        assert!(!has_change_id("Fix foo\n\nSigned-off-by: A <a@b.com>\n"));
        assert!(!has_change_id("Change-Id: I123\n"));
        assert!(!has_change_id("Change-Id: not-a-sha\n"));
        // Gerrit wants I + 40 hex: a short id must not be reported as present.
        assert!(!has_change_id("Change-Id: I0123456789abcdef0123456789abcdef0123456\n"));
    }

    #[test]
    fn parses_commits_from_log_format() {
        let record = |hash: &str, subject: &str, body: &str| {
            format!("{hash}\x1f{}\x1fAlice\x1fa@x.com\x1f2026-01-02T03:04:05+08:00\x1f{subject}\x1f{body}\x1e\n", &hash[..7])
        };
        let mut text = record("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "first", "body\nChange-Id: Iaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n");
        text.push_str(&record("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "second", "body only\n"));
        let commits = parse_commits(&text);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].subject, "first");
        assert!(commits[0].has_change_id);
        assert_eq!(commits[1].short_hash, "bbbbbbb");
        assert!(!commits[1].has_change_id);
        assert_eq!(commits[1].author, "Alice");
    }

    #[test]
    fn sorts_branches_with_master_and_main_first() {
        let sorted = sort_branches(vec!["zeta".into(), "main".into(), "alpha".into(), "master".into()]);
        assert_eq!(sorted, vec!["master", "main", "alpha", "zeta"]);
    }

    #[test]
    fn relativizes_host_paths_and_accepts_relative_ones() {
        assert_eq!(
            relative_to_repo("D:/work/proj", "D:\\work\\proj\\src\\a.rs").as_deref(),
            Some("src/a.rs")
        );
        // Case handling follows the path's shape, not the build/host target, so
        // both branches are exercised no matter where the test runs.
        assert_eq!(
            relative_to_repo("d:/Work/Proj/", "D:/work/proj/src/a.rs").as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(relative_to_repo("/work/proj", "/Work/Proj/src/a.rs"), None);
        assert_eq!(
            relative_to_repo("/work/proj", "/work/proj/src/a.rs").as_deref(),
            Some("src/a.rs")
        );
        assert_eq!(relative_to_repo("/work/proj", "src/a.rs").as_deref(), Some("src/a.rs"));
        assert_eq!(relative_to_repo("/work/proj", "/other/a.rs"), None);
    }

    #[test]
    fn patch_adds_headers_only_when_the_host_diff_has_none() {
        let hunks = "@@ -1,1 +1,1 @@\n-old\n+new\n";
        let patch = apply_patch("src/a.rs", hunks);
        assert!(patch.starts_with(
            "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,1 +1,1 @@"
        ));
        let headered = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(apply_patch("src/a.rs", headered), headered);
        let with_dashes = "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(apply_patch("src/a.rs", with_dashes), with_dashes);
    }

    #[test]
    fn patch_is_not_fooled_by_deleted_double_dash_lines() {
        // An SQL comment deleted inside the only hunk reads `--- note` in the diff.
        let headerless = "@@ -1,3 +1,3 @@\n select 1;\n--- old note\n+-- new note\n select 2;\n";
        let patch = apply_patch("db/schema.sql", headerless);
        assert!(
            patch.starts_with("diff --git a/db/schema.sql b/db/schema.sql\n--- a/db/schema.sql\n+++ b/db/schema.sql\n@@"),
            "{patch}"
        );
        // Two headerless hunks: the deletion inside the first one is still a hunk line.
        let two_hunks = "@@ -1,2 +1,2 @@\n--- a\n+-- b\n@@ -9,2 +9,2 @@\n-x\n+y\n";
        assert!(apply_patch("db/other.sql", two_hunks).starts_with("diff --git a/db/other.sql"));
        // A real header is kept as it is, even when a hunk deletes a `--` line.
        let headered = "diff --git a/db/schema.sql b/db/schema.sql\nindex 111..222 100644\n--- a/db/schema.sql\n+++ b/db/schema.sql\n@@ -1,2 +1,2 @@\n--- old\n+-- new\n";
        assert_eq!(apply_patch("db/schema.sql", headered), headered);
        // A rename header without hunks counts as a header too.
        let rename = "diff --git a/a.txt b/b.txt\nsimilarity index 100%\nrename from a.txt\nrename to b.txt\n";
        assert_eq!(apply_patch("b.txt", rename), rename);
    }

    /// Mock git for the amend-HEAD flow; the HEAD hash/message answers flip
    /// once `git commit --amend` has run.
    struct AmendMockCfg {
        staged: bool,
        detached: bool,
        hook: bool,
        head_has_id: bool,
        merge: bool,
        rebase: bool,
        cherry: bool,
        commit_fails: bool,
        new_has_id: bool,
    }
    impl Default for AmendMockCfg {
        fn default() -> Self {
            Self { staged: false, detached: false, hook: true, head_has_id: false, merge: false, rebase: false, cherry: false, commit_fails: false, new_has_id: true }
        }
    }
    fn install_amend_mock(cfg: AmendMockCfg) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git"]);
        host.set_project_root(Some("/work/proj"));
        let amended = Rc::new(RefCell::new(false));
        let state = amended.clone();
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            let done = *state.borrow();
            if joined.contains("commit --amend") {
                if cfg.commit_fails {
                    out(1, "", "pre-commit hook failed: lint errors")
                } else {
                    *state.borrow_mut() = true;
                    out(0, "[master 3333333] feat: x\n 1 file changed, 0 insertions(+), 0 deletions(-)\n", "")
                }
            } else if joined.contains("rev-parse --verify HEAD") {
                if done { out(0, "3333333333333333333333333333333333333333\n", "") } else { out(0, "1111111111111111111111111111111111111111\n", "") }
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, if cfg.detached { "HEAD\n" } else { "master\n" }, "")
            } else if joined.contains("diff --cached --quiet") {
                out(if cfg.staged { 1 } else { 0 }, "", "")
            } else if joined.ends_with(" status") {
                if cfg.rebase {
                    out(0, "interactive rebase in progress; onto 1111111\nLast command done (1 command done):\n   pick 2222222 feat\n", "")
                } else if cfg.cherry {
                    out(0, "On branch master\nYou are currently cherry-picking commit 2222222.\n", "")
                } else {
                    out(0, "On branch master\nnothing to commit, working tree clean\n", "")
                }
            } else if joined.contains("rev-parse --verify --quiet MERGE_HEAD") {
                out(if cfg.merge { 0 } else { 1 }, if cfg.merge { "9999999999999999999999999999999999999999\n" } else { "" }, "")
            } else if joined.contains("rev-parse --verify --quiet") {
                out(1, "", "")
            } else if joined.contains("rev-parse --absolute-git-dir") {
                out(0, "/work/proj/.git\n", "")
            } else if joined.contains("read-tree HEAD") {
                out(0, "", "")
            } else if joined.contains("rev-parse --git-path hooks/commit-msg") {
                out(0, ".git/hooks/commit-msg\n", "")
            } else if joined.contains("hash-object --no-filters") {
                if cfg.hook { out(0, "abcabcabcabcabcabcabcabcabcabcabcabcabca\n", "") } else { out(128, "", "fatal: could not open '.git/hooks/commit-msg' for reading: No such file or directory") }
            } else if joined.contains("log -1 --format=%B HEAD") {
                let with_id = if done { cfg.new_has_id } else { cfg.head_has_id };
                if with_id { out(0, "feat: x\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n", "") } else { out(0, "feat: x\n", "") }
            } else {
                out(1, "", "unexpected git call")
            }
        });
        host
    }

    #[test]
    fn amend_head_adds_change_id_via_hook() {
        let host = install_amend_mock(AmendMockCfg::default());
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(result.ok, "{}", result.message);
        assert!(result.message.contains("1111111 → 3333333"), "{}", result.message);
        assert!(result.message.contains("I0123456789abcdef0123456789abcdef01234567"));
        assert_eq!(result.old_hash, "1111111111111111111111111111111111111111");
        assert_eq!(result.new_hash.as_deref(), Some("3333333333333333333333333333333333333333"));
        assert!(host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn amend_head_leaves_staged_changes_alone() {
        let host = install_amend_mock(AmendMockCfg { staged: true, ..Default::default() });
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(result.ok, "{}", result.message);
        assert!(result.message.contains("暂存区改动保持原样"), "{}", result.message);
        // The amend commits the private index seeded from HEAD, not the real one.
        let runs = host.process_runs();
        let seed = runs.iter().find(|r| r.args.iter().any(|a| a == "read-tree")).expect("read-tree ran");
        assert!(seed.env.iter().any(|(k, v)| k == "GIT_INDEX_FILE" && v.contains("openidea-gerrit-push-")));
        let commit = runs.iter().find(|r| r.args.iter().any(|a| a == "--amend")).expect("amend ran");
        assert!(commit.env.iter().any(|(k, v)| k == "GIT_INDEX_FILE" && v.contains("openidea-gerrit-push-")));
    }

    #[test]
    fn amend_head_stops_when_cancelled() {
        let host = install_amend_mock(AmendMockCfg::default());
        let result = amend_head_change_id("/work/proj", &mut |_| false);
        assert!(!result.ok);
        assert!(result.message.contains("已取消"), "{}", result.message);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn amend_head_refuses_detached_head() {
        let host = install_amend_mock(AmendMockCfg { detached: true, ..Default::default() });
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(!result.ok);
        assert!(result.message.contains("分离头指针"), "{}", result.message);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn amend_head_refuses_without_hook() {
        let host = install_amend_mock(AmendMockCfg { hook: false, ..Default::default() });
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(!result.ok);
        assert!(result.message.contains("钩子"), "{}", result.message);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn amend_head_refuses_when_head_already_has_id() {
        let host = install_amend_mock(AmendMockCfg { head_has_id: true, ..Default::default() });
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(!result.ok);
        assert!(result.message.contains("无需 amend"), "{}", result.message);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn amend_head_refuses_during_merge() {
        let host = install_amend_mock(AmendMockCfg { merge: true, ..Default::default() });
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(!result.ok);
        assert!(result.message.contains("merge 过程中"), "{}", result.message);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn amend_head_refuses_during_rebase() {
        let host = install_amend_mock(AmendMockCfg { rebase: true, ..Default::default() });
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(!result.ok);
        assert!(result.message.contains("rebase 过程中"), "{}", result.message);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn amend_head_ignores_leftover_rebase_head_ref() {
        // A quit rebase leaves REBASE_HEAD behind on a clean branch: the guard
        // must consult git status, not the leftover ref.
        let host = install_amend_mock(AmendMockCfg::default());
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(result.ok, "{}", result.message);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "REBASE_HEAD")));
    }

    #[test]
    fn amend_head_reports_hook_rejection() {
        let host = install_amend_mock(AmendMockCfg { commit_fails: true, ..Default::default() });
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(!result.ok);
        assert!(result.message.contains("HEAD 未变"), "{}", result.message);
        assert!(result.output.contains("pre-commit hook failed"));
        assert!(result.new_hash.is_none());
        assert_eq!(result.old_hash, "1111111111111111111111111111111111111111");
        let _ = host;
    }

    #[test]
    fn amend_head_flags_missing_generated_id() {
        let host = install_amend_mock(AmendMockCfg { new_has_id: false, ..Default::default() });
        let result = amend_head_change_id("/work/proj", &mut |_| true);
        assert!(!result.ok);
        assert!(result.message.contains("gerrit.createChangeId"), "{}", result.message);
        assert_eq!(result.new_hash.as_deref(), Some("3333333333333333333333333333333333333333"));
        let _ = host;
    }

    /// Mock git for the worktree-amend flow; HEAD hash/message flip once
    /// `git commit --amend` has run.
    struct WorktreeAmendCfg {
        detached: bool,
        rebase: bool,
        merge: bool,
        head_has_id: bool,
        no_changes: bool,
        rename: bool,
        commit_fails: bool,
        id_lost: bool,
        reset_fails: bool,
    }
    impl Default for WorktreeAmendCfg {
        fn default() -> Self {
        Self { detached: false, rebase: false, merge: false, head_has_id: true, no_changes: false, rename: false, commit_fails: false, id_lost: false, reset_fails: false }
        }
    }
    fn install_worktree_amend_mock(cfg: WorktreeAmendCfg) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git"]);
        host.set_project_root(Some("/work/proj"));
        let amended = Rc::new(RefCell::new(false));
        let state = amended.clone();
        host.on_process("git", move |args, _stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            let done = *state.borrow();
            if joined.contains("diff HEAD --name-status") {
                if cfg.no_changes {
                    out(0, "", "")
                } else if cfg.rename {
                    out(0, "M\0src/a.rs\0R100\0src/old.rs\0src/new.rs\0", "")
                } else {
                    out(0, "M\0src/a.rs\0D\0src/gone.rs\0", "")
                }
            } else if joined.contains("commit --amend") {
                if cfg.commit_fails {
                    out(1, "", "pre-commit hook failed: lint errors")
                } else {
                    *state.borrow_mut() = true;
                    out(0, "[master 3333333] feat: x\n 2 files changed\n", "")
                }
            } else if joined.contains("rev-parse --verify HEAD") {
                if done { out(0, "3333333333333333333333333333333333333333\n", "") } else { out(0, "1111111111111111111111111111111111111111\n", "") }
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, if cfg.detached { "HEAD\n" } else { "master\n" }, "")
            } else if joined.ends_with(" status") {
                if cfg.rebase {
                    out(0, "interactive rebase in progress; onto 1111111\n", "")
                } else {
                    out(0, "On branch master\nChanges not staged for commit:\n  modified: src/a.rs\n", "")
                }
            } else if joined.contains("rev-parse --verify --quiet MERGE_HEAD") {
                out(if cfg.merge { 0 } else { 1 }, "", "")
            } else if joined.contains("rev-parse --absolute-git-dir") {
                out(0, "/work/proj/.git\n", "")
            } else if joined.contains("read-tree HEAD") {
                out(0, "", "")
            } else if joined.contains(" add ") {
                out(0, "", "")
            } else if joined.contains("reset -q HEAD") {
                if cfg.reset_fails { out(1, "", "fatal: unable to write index") } else { out(0, "", "") }
            } else if joined.contains("log -1 --format=%B HEAD") {
                let with_id = if done { cfg.head_has_id && !cfg.id_lost } else { cfg.head_has_id };
                if with_id { out(0, "feat: x\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n", "") } else { out(0, "feat: x\n", "") }
            } else {
                out(1, "", "unexpected git call")
            }
        });
        host
    }

    #[test]
    fn parses_name_status_z_records() {
        let text = "M\0src/a.rs\0A\0src/new.rs\0D\0old.rs\0T\0link\0R100\0from.rs\0to.rs\0";
        let changes = parse_name_status_z(text);
        assert_eq!(changes.len(), 5);
        assert_eq!(changes[0], TrackedChange { path: "src/a.rs".into(), old_path: None, status: "modified".into() });
        assert_eq!(changes[1].status, "added");
        assert_eq!(changes[2].status, "deleted");
        assert_eq!(changes[3].status, "type-changed");
        assert_eq!(changes[4].status, "renamed");
        assert_eq!(changes[4].old_path.as_deref(), Some("from.rs"));
        assert_eq!(changes[4].path, "to.rs");
        assert!(parse_name_status_z("").is_empty());
    }

    #[test]
    fn update_index_args_keep_dash_paths_as_data() {
        assert_eq!(
            cacheinfo_args("100644", "abc", "-dash.txt"),
            vec!["update-index", "--add", "--cacheinfo", "100644,abc,-dash.txt"]
        );
        assert_eq!(
            force_remove_args("-dash.txt"),
            vec!["update-index", "--force-remove", "--", "-dash.txt"]
        );
    }

    #[test]
    fn fetch_refuses_refspec_like_branch_names() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install().with_capabilities(&["process:git"]);
        for branch in ["a:refs/heads/master", "+feature", "--upload-pack=x", "main..dev", "a b"] {
            match fetch("/work/proj", "origin", branch) {
                Err(err) => assert!(err.contains("invalid remote or branch name"), "{branch}: {err}"),
                Ok(_) => panic!("{branch} must be refused"),
            }
        }
        assert!(host.process_runs().is_empty(), "unsafe names must never reach git");
    }

    #[test]
    fn extracts_change_id_value() {
        assert_eq!(
            change_id_of("feat\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n").as_deref(),
            Some("I0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(change_id_of("feat\n"), None);
        assert_eq!(change_id_of("Change-Id: I123\n"), None);
    }

    #[test]
    fn worktree_amend_folds_changes_and_keeps_change_id() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg::default());
        let outcome = amend_with_worktree("/work/proj", None, &mut |_| true).expect("amend ok");
        assert!(outcome.change_id_preserved);
        assert_eq!(outcome.file_count, 2);
        assert_eq!(outcome.old_hash, "1111111111111111111111111111111111111111");
        assert_eq!(outcome.hash, "3333333333333333333333333333333333333333");
        assert!(outcome.warning.is_none());
        let runs = host.process_runs();
        let add = runs.iter().find(|r| r.args.iter().any(|a| a == "add")).expect("git add ran");
        assert!(add.env.iter().any(|(k, v)| k == "GIT_INDEX_FILE" && v.contains("openidea-gerrit-push-")));
        assert!(add.args.iter().any(|a| a == "src/a.rs") && add.args.iter().any(|a| a == "src/gone.rs"));
        let commit = runs.iter().find(|r| r.args.iter().any(|a| a == "--amend")).expect("amend ran");
        assert!(commit.args.iter().any(|a| a == "--no-edit"));
        assert!(commit.env.iter().any(|(k, _)| k == "GIT_INDEX_FILE"));
        // The real index is aligned for the amended paths afterwards.
        assert!(runs.iter().any(|r| r.args.iter().any(|a| a == "reset") && r.env.is_empty()));
    }

    #[test]
    fn worktree_amend_refuses_without_tracked_changes() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg { no_changes: true, ..Default::default() });
        let err = amend_with_worktree("/work/proj", None, &mut |_| true).unwrap_err();
        assert!(err.error.contains("没有已跟踪文件的改动"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn worktree_amend_refuses_detached_head() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg { detached: true, ..Default::default() });
        let err = amend_with_worktree("/work/proj", None, &mut |_| true).unwrap_err();
        assert!(err.error.contains("分离头指针"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn worktree_amend_refuses_head_without_change_id() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg { head_has_id: false, ..Default::default() });
        let err = amend_with_worktree("/work/proj", None, &mut |_| true).unwrap_err();
        assert!(err.error.contains("没有 Change-Id"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn worktree_amend_refuses_during_rebase() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg { rebase: true, ..Default::default() });
        let err = amend_with_worktree("/work/proj", None, &mut |_| true).unwrap_err();
        assert!(err.error.contains("rebase 过程中"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn worktree_amend_refuses_during_merge() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg { merge: true, ..Default::default() });
        let err = amend_with_worktree("/work/proj", None, &mut |_| true).unwrap_err();
        assert!(err.error.contains("merge 过程中"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn worktree_amend_reports_hook_rejection() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg { commit_fails: true, ..Default::default() });
        let err = amend_with_worktree("/work/proj", None, &mut |_| true).unwrap_err();
        assert!(err.error.contains("HEAD 未变"), "{}", err.error);
        assert!(err.output.contains("pre-commit hook failed"));
        let _ = host;
    }

    #[test]
    fn worktree_amend_flags_lost_change_id() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg { id_lost: true, ..Default::default() });
        let outcome = amend_with_worktree("/work/proj", None, &mut |_| true).expect("amend ran");
        assert!(!outcome.change_id_preserved);
        assert_eq!(outcome.hash, "3333333333333333333333333333333333333333");
        let _ = host;
    }

    #[test]
    fn worktree_amend_warns_when_index_sync_fails() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg { reset_fails: true, ..Default::default() });
        let outcome = amend_with_worktree("/work/proj", None, &mut |_| true).expect("amend ok");
        assert!(outcome.warning.as_deref().unwrap_or("").contains("同步真实索引失败"));
        let _ = host;
    }

    #[test]
    fn worktree_amend_stops_when_cancelled() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg::default());
        let err = amend_with_worktree("/work/proj", None, &mut |_| false).unwrap_err();
        assert!(err.error.contains("已取消"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn worktree_amend_folds_only_checked_paths() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg::default());
        let picked = vec!["src/a.rs".to_string()];
        let outcome = amend_with_worktree("/work/proj", Some(&picked), &mut |_| true).expect("amend ok");
        assert_eq!(outcome.file_count, 1);
        assert!(outcome.change_id_preserved);
        let runs = host.process_runs();
        let add = runs.iter().find(|r| r.args.iter().any(|a| a == "add")).expect("git add ran");
        assert!(add.args.iter().any(|a| a == "src/a.rs"));
        assert!(!add.args.iter().any(|a| a == "src/gone.rs"));
        // The real index is aligned only for the checked path.
        let reset = runs.iter().find(|r| r.args.iter().any(|a| a == "reset")).expect("git reset ran");
        assert!(reset.args.iter().any(|a| a == "src/a.rs"));
        assert!(!reset.args.iter().any(|a| a == "src/gone.rs"));
    }

    #[test]
    fn worktree_amend_checked_rename_includes_old_path() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg { rename: true, ..Default::default() });
        let picked = vec!["src/new.rs".to_string()];
        let outcome = amend_with_worktree("/work/proj", Some(&picked), &mut |_| true).expect("amend ok");
        assert_eq!(outcome.file_count, 1);
        let runs = host.process_runs();
        let add = runs.iter().find(|r| r.args.iter().any(|a| a == "add")).expect("git add ran");
        assert!(add.args.iter().any(|a| a == "src/new.rs"));
        assert!(add.args.iter().any(|a| a == "src/old.rs"));
        assert!(!add.args.iter().any(|a| a == "src/a.rs"));
    }

    #[test]
    fn worktree_amend_refuses_stale_checked_path() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg::default());
        let picked = vec!["src/other.rs".to_string()];
        let err = amend_with_worktree("/work/proj", Some(&picked), &mut |_| true).unwrap_err();
        assert!(err.error.contains("已不在工作区改动中"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn worktree_amend_refuses_empty_checklist() {
        let host = install_worktree_amend_mock(WorktreeAmendCfg::default());
        let err = amend_with_worktree("/work/proj", Some(&[]), &mut |_| true).unwrap_err();
        assert!(err.error.contains("没有勾选"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    /// Mock git for the new-Change-Id rewrite flow; captures the message
    /// handed to `git commit --amend -F -` and flips HEAD answers after amend.
    struct RewriteMockCfg {
        hook: bool,
        detached: bool,
        head_has_id: bool,
        new_id: String,
        commit_fails: bool,
    }
    impl Default for RewriteMockCfg {
        fn default() -> Self {
            Self { hook: true, detached: false, head_has_id: true, new_id: format!("I{}", "f".repeat(40)), commit_fails: false }
        }
    }
    fn install_rewrite_mock(cfg: RewriteMockCfg, capture: Option<std::rc::Rc<std::cell::RefCell<String>>>) -> openidea_plugin::mock::MockHost {
        use openidea_plugin::ProcessOutput;
        use openidea_plugin::mock::MockHost;
        use std::cell::RefCell;
        use std::rc::Rc;

        let host = MockHost::install().with_capabilities(&["project.read", "process:git"]);
        host.set_project_root(Some("/work/proj"));
        let amended = Rc::new(RefCell::new(false));
        let state = amended.clone();
        host.on_process("git", move |args, stdin| {
            let joined = args.join(" ");
            let out = |status: i32, stdout: &str, stderr: &str| {
                Ok(ProcessOutput { status: Some(status), stdout: stdout.to_string(), stderr: stderr.to_string() })
            };
            let done = *state.borrow();
            if joined.contains("commit --amend") {
                if let (Some(text), Some(cap)) = (stdin, capture.as_ref()) {
                    *cap.borrow_mut() = text.to_string();
                }
                if cfg.commit_fails {
                    out(1, "", "pre-commit hook failed")
                } else {
                    *state.borrow_mut() = true;
                    out(0, "[master 3333333] feat: x\n 1 file changed\n", "")
                }
            } else if joined.contains("rev-parse --verify HEAD") {
                if done { out(0, "3333333333333333333333333333333333333333\n", "") } else { out(0, "1111111111111111111111111111111111111111\n", "") }
            } else if joined.contains("--abbrev-ref HEAD") {
                out(0, if cfg.detached { "HEAD\n" } else { "master\n" }, "")
            } else if joined.ends_with(" status") {
                out(0, "On branch master\nnothing to commit, working tree clean\n", "")
            } else if joined.contains("rev-parse --verify --quiet MERGE_HEAD") {
                out(1, "", "")
            } else if joined.contains("rev-parse --git-path hooks/commit-msg") {
                out(0, ".git/hooks/commit-msg\n", "")
            } else if joined.contains("hash-object --no-filters") {
                if cfg.hook { out(0, "abcabcabcabcabcabcabcabcabcabcabcabcabca\n", "") } else { out(128, "", "fatal: could not open") }
            } else if joined.contains("log -1 --format=%B") {
                if done {
                    if cfg.new_id.is_empty() { out(0, "feat: x\n", "") } else { out(0, &format!("feat: x\n\nChange-Id: {}\n", cfg.new_id), "") }
                } else if cfg.head_has_id {
                    out(0, "feat: x\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n", "")
                } else {
                    out(0, "feat: x\n", "")
                }
            } else if joined.contains("rev-parse --absolute-git-dir") {
                out(0, "/work/proj/.git\n", "")
            } else if joined.contains("read-tree HEAD") {
                out(0, "", "")
            } else if joined.contains("diff HEAD --name-status") {
                out(0, "M\0src/a.rs\0M\0src/b.rs\0", "")
            } else if joined.contains(" add ") {
                out(0, "", "")
            } else if joined.contains("reset -q HEAD") {
                out(0, "", "")
            } else {
                out(1, "", "unexpected git call")
            }
        });
        host
    }

    #[test]
    fn strip_change_id_removes_footer_and_keeps_the_rest() {
        let msg = "feat: x\n\nbody line\n\nChange-Id: I0123456789abcdef0123456789abcdef01234567\n";
        assert_eq!(strip_change_id(msg), "feat: x\n\nbody line\n");
        assert_eq!(strip_change_id("feat: x\n"), "feat: x\n");
        // Not a valid footer: kept.
        assert_eq!(strip_change_id("feat: x\n\nChange-Id: oops\n"), "feat: x\n\nChange-Id: oops\n");
    }

    #[test]
    fn rewrite_sends_message_without_change_id_via_stdin() {
        let capture = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let host = install_rewrite_mock(RewriteMockCfg::default(), Some(capture.clone()));
        let outcome = amend_new_change_id("/work/proj", None, &mut |_| true).expect("rewrite ok");
        assert_eq!(outcome.file_count, 0);
        assert_eq!(outcome.old_change_id, "I0123456789abcdef0123456789abcdef01234567");
        assert_eq!(outcome.new_change_id.as_deref(), Some(format!("I{}", "f".repeat(40)).as_str()));
        let sent = capture.borrow().clone();
        assert!(sent.contains("feat: x"), "{sent}");
        assert!(!sent.contains("Change-Id:"), "{sent}");
        let runs = host.process_runs();
        assert!(!runs.iter().any(|r| r.args.iter().any(|a| a == "add")));
        let commit = runs.iter().find(|r| r.args.iter().any(|a| a == "--amend")).expect("amend ran");
        assert!(commit.args.iter().any(|a| a == "-F"));
        assert!(commit.env.iter().any(|(k, v)| k == "GIT_INDEX_FILE" && v.contains("openidea-gerrit-push-")));
    }

    #[test]
    fn rewrite_folds_only_checked_paths() {
        let host = install_rewrite_mock(RewriteMockCfg::default(), None);
        let outcome = amend_new_change_id("/work/proj", Some(&["src/a.rs".to_string()]), &mut |_| true).expect("rewrite ok");
        assert_eq!(outcome.file_count, 1);
        let add = host.process_runs().into_iter().find(|r| r.args.iter().any(|a| a == "add")).expect("add ran");
        assert!(add.args.iter().any(|a| a == "src/a.rs"));
        assert!(!add.args.iter().any(|a| a == "src/b.rs"));
    }

    #[test]
    fn rewrite_refuses_stale_checked_path() {
        let host = install_rewrite_mock(RewriteMockCfg::default(), None);
        let err = amend_new_change_id("/work/proj", Some(&["src/gone.rs".to_string()]), &mut |_| true).unwrap_err();
        assert!(err.error.contains("已不在工作区改动中"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn rewrite_refuses_without_hook() {
        let host = install_rewrite_mock(RewriteMockCfg { hook: false, ..Default::default() }, None);
        let err = amend_new_change_id("/work/proj", None, &mut |_| true).unwrap_err();
        assert!(err.error.contains("commit-msg 钩子"), "{}", err.error);
        assert!(!host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }

    #[test]
    fn rewrite_refuses_head_without_change_id() {
        let _host = install_rewrite_mock(RewriteMockCfg { head_has_id: false, ..Default::default() }, None);
        let err = amend_new_change_id("/work/proj", None, &mut |_| true).unwrap_err();
        assert!(err.error.contains("没有 Change-Id"), "{}", err.error);
    }

    #[test]
    fn rewrite_refuses_detached_head() {
        let _host = install_rewrite_mock(RewriteMockCfg { detached: true, ..Default::default() }, None);
        let err = amend_new_change_id("/work/proj", None, &mut |_| true).unwrap_err();
        assert!(err.error.contains("分离头指针"), "{}", err.error);
    }

    #[test]
    fn rewrite_reports_when_hook_generates_nothing() {
        let host = install_rewrite_mock(RewriteMockCfg { new_id: String::new(), ..Default::default() }, None);
        let outcome = amend_new_change_id("/work/proj", None, &mut |_| true).expect("amend itself ok");
        assert!(outcome.new_change_id.is_none());
        assert!(host.process_runs().iter().any(|r| r.args.iter().any(|a| a == "--amend")));
    }
}
