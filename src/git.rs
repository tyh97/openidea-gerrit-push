//! Thin wrappers around the local `git` CLI through the `process:git` capability,
//! plus pure parsers that are unit-tested against the SDK mock host.

use openidea_plugin::{Error, ProcessOutput};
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
        hex.len() >= 8 && hex.chars().all(|c| c.is_ascii_hexdigit())
    })
}

/// Runs `git push <remote> <refspec>` in the repository.
pub fn push(repo: &str, remote: &str, refspec: &str) -> Result<ProcessOutput, Error> {
    git(repo, &["push", remote, refspec])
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
}
