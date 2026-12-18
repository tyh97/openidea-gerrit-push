//! Thin wrappers around the local `git` CLI through the `process:git` capability,
//! plus pure parsers that are unit-tested against the SDK mock host.

use openidea_plugin::host::{self, Command};
use openidea_plugin::{CommitDraft, Error, ProcessOutput};
use serde::Serialize;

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
}

/// Runs `git -C <repo> <args>` in the invoking project.
pub fn git(repo: &str, args: &[&str]) -> Result<ProcessOutput, Error> {
    let mut argv: Vec<String> = Vec::with_capacity(args.len() + 2);
    argv.push("-C".into());
    argv.push(repo.to_string());
    argv.extend(args.iter().map(|a| a.to_string()));
    openidea_plugin::host::run_process("git", &argv, None)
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
        return Err(Error::Failed("无法读取当前分支".into()));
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
    Err(Error::Failed("当前分支还没有任何提交".into()))
}

pub fn remotes(repo: &str) -> Result<Vec<RemoteInfo>, Error> {
    let out = git(repo, &["remote", "-v"])?;
    if out.status != Some(0) {
        return Err(Error::Failed(first_line(&out.stderr).unwrap_or_else(|| "git remote -v 失败".into())));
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
            "git log 失败：{}",
            first_line(&out.stderr).unwrap_or_default()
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
        commits.push(CommitInfo { hash, short_hash, author, email, date, subject, has_change_id });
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
        .map_err(|e| CommitFailure::message(format!("暂存改动失败：{e}")))?;
    if out.status != Some(0) {
        let detail = crate::compose_output(&out.stdout, &out.stderr);
        return Err(CommitFailure {
            error: format!("暂存改动失败：{}", first_line(&detail).unwrap_or_else(|| "git add 失败".into())),
            output: detail,
        });
    }
    Ok(())
}

fn commit_error_message(output: &str) -> String {
    let lower = output.to_lowercase();
    if lower.contains("please tell me who you are") || lower.contains("unable to auto-detect email address") {
        return "Git 提交身份未配置：请先设置 git config user.name 和 git config user.email。".into();
    }
    if lower.contains("nothing to commit") {
        return "没有可提交的改动。".into();
    }
    match first_line(output) {
        Some(line) => format!("git commit 失败：{line}"),
        None => "git commit 失败".into(),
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
        .map_err(|e| CommitFailure::message(format!("读取 HEAD 中的 `{rel}` 失败：{e}")))?;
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
        return Err(CommitFailure::message(format!(
            "`{rel}` 由 `{old_rel}` 重命名/复制而来，但 HEAD 中没有该旧路径，无法按勾选的改动块构造提交；请改用原生提交后再推送 Gerrit。"
        )));
    };
    let mut argv = args(&["update-index", "--add", "--cacheinfo"]);
    argv.push(mode);
    argv.push(sha);
    argv.push(rel.to_string());
    let out = git_with(repo, &argv, Some(env), None)
        .map_err(|e| CommitFailure::message(format!("准备重命名文件的提交内容失败（{rel}）：{e}")))?;
    if out.status != Some(0) {
        let detail = crate::compose_output(&out.stdout, &out.stderr);
        return Err(CommitFailure {
            error: format!(
                "准备重命名文件的提交内容失败（{rel}）：{}",
                first_line(&detail).unwrap_or_else(|| "git update-index 失败".into())
            ),
            output: detail,
        });
    }
    if status == "renamed" {
        let mut remove = args(&["update-index", "--force-remove"]);
        remove.push(old_rel.to_string());
        let out = git_with(repo, &remove, Some(env), None)
            .map_err(|e| CommitFailure::message(format!("准备重命名文件的提交内容失败（{old_rel}）：{e}")))?;
        if out.status != Some(0) {
            let detail = crate::compose_output(&out.stdout, &out.stderr);
            return Err(CommitFailure {
                error: format!(
                    "准备重命名文件的提交内容失败（{old_rel}）：{}",
                    first_line(&detail).unwrap_or_else(|| "git update-index 失败".into())
                ),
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
        return Err(CommitFailure::message("提交窗口中没有已勾选的改动。"));
    }
    if !draft.amend && draft.message.trim().is_empty() {
        return Err(CommitFailure::message("提交信息为空：请先在提交窗口填写提交信息。"));
    }
    for change in &draft.changes {
        if change.truncated {
            let name = relative_to_repo(repo, &change.path).unwrap_or_else(|| change.path.clone());
            return Err(CommitFailure::message(format!(
                "`{name}` 的改动摘要超过 1 MiB 上限，无法一步提交并推送；请改用原生提交后再推送 Gerrit。"
            )));
        }
    }

    let dir_out = git_with(repo, &args(&["rev-parse", "--absolute-git-dir"]), None, None)
        .map_err(|e| CommitFailure::message(format!("无法定位 Git 目录：{e}")))?;
    if dir_out.status != Some(0) {
        return Err(CommitFailure::message(format!(
            "无法定位 Git 目录：{}",
            first_line(&dir_out.stderr).unwrap_or_default()
        )));
    }
    let git_dir = normalized_path(dir_out.stdout.trim());
    if git_dir.is_empty() {
        return Err(CommitFailure::message("无法定位 Git 目录"));
    }
    let index_path = temp_index_path(repo, &git_dir);
    let env = ("GIT_INDEX_FILE", index_path.as_str());

    let head_out = git_with(repo, &args(&["rev-parse", "--verify", "--quiet", "HEAD"]), None, None)
        .map_err(|e| CommitFailure::message(format!("读取 HEAD 失败：{e}")))?;
    let seed_args = if head_out.status == Some(0) { args(&["read-tree", "HEAD"]) } else { args(&["read-tree", "--empty"]) };
    let seed = git_with(repo, &seed_args, Some(env), None)
        .map_err(|e| CommitFailure::message(format!("初始化提交索引失败：{e}")))?;
    if seed.status != Some(0) {
        return Err(CommitFailure::message(format!(
            "初始化提交索引失败：{}",
            first_line(&seed.stderr).unwrap_or_default()
        )));
    }

    let mut touched: Vec<String> = Vec::new();
    let total = draft.changes.len() as u32;
    for (i, change) in draft.changes.iter().enumerate() {
        let rel = match relative_to_repo(repo, &change.path) {
            Some(rel) if safe_rel(&rel) => rel,
            _ => {
                return Err(CommitFailure::message(format!(
                    "无法解析提交窗口中的文件路径：{}",
                    change.path
                )))
            }
        };
        let old_rel = match change.old_path.as_deref() {
            Some(path) => match relative_to_repo(repo, path) {
                Some(rel) if safe_rel(&rel) => Some(rel),
                _ => {
                    return Err(CommitFailure::message(format!(
                        "无法解析提交窗口中的旧文件路径：{path}"
                    )))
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
        if !progress(i as u32 + 1, &format!("正在构造提交内容（{}/{}）：{rel}", i + 1, total)) {
            return Err(CommitFailure::message("已取消：没有产生提交。"));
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
                .map_err(|e| CommitFailure::message(format!("构造提交内容失败（{rel}）：{e}")))?;
                if out.status != Some(0) {
                    let detail = crate::compose_output(&out.stdout, &out.stderr);
                    return Err(CommitFailure {
                        error: format!(
                            "无法按提交窗口的勾选内容构造提交（{rel}）：{}",
                            first_line(&detail).unwrap_or_else(|| "git apply 失败".into())
                        ),
                        output: detail,
                    });
                }
            }
            None => stage_paths(repo, &paths, env)?,
        }
    }

    if !progress(total, "正在执行 git commit…") {
        return Err(CommitFailure::message("已取消：没有产生提交。"));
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
        .map_err(|e| CommitFailure::message(format!("执行 git commit 失败：{e}")))?;
    if out.status != Some(0) {
        let output = crate::compose_output(&out.stdout, &out.stderr);
        return Err(CommitFailure { error: commit_error_message(&output), output });
    }
    let hash = head_commit(repo).map_err(|e| CommitFailure::message(format!("读取新提交失败：{e}")))?;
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
            warning = Some(format!(
                "已提交，但同步真实索引失败（{}）。这些文件可能仍显示为已暂存，请执行 git reset 修正。",
                first_line(&detail).unwrap_or_else(|| "git reset 失败".into())
            ));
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
}
