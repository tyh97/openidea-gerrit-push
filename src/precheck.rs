//! Gerrit server-side dry-run precheck over the remote's SSH channel
//! (`process:ssh`, optional): change status per Change-Id and one-click
//! restore of an abandoned change. Pure parsers are unit-tested; every SSH
//! call degrades to a readable "unavailable" reason when the grant, the ssh
//! binary or the network is missing, so the push flow keeps working as before.

use openidea_plugin::{host, LogLevel};
use serde::Serialize;

/// Hard cap for one `ssh ... gerrit query/review` call. A stalled handshake or
/// unreachable server must not exhaust the host call budget; the precheck
/// renews its task per 25-Change batch, so even four stalled batches stay
/// inside one 60 s budget.
const SSH_TIMEOUT_MS: u32 = 12_000;

/// SSH coordinates of a Gerrit remote: `ssh://[user@]host[:port]/path` or the
/// scp-like `[user@]host:path`. HTTP(S) remotes yield `None` (no SSH channel).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
}

/// Parses the SSH destination of a remote URL; anything that is not an SSH
/// form (or has an empty host, or a `-`-leading user/host that ssh would
/// read as an option) yields `None`.
pub fn parse_ssh_target(url: &str) -> Option<SshTarget> {
    let url = url.trim();
    let (authority, path) = if let Some(rest) = url.strip_prefix("ssh://") {
        match rest.split_once('/') {
            Some((a, p)) => (a, format!("/{p}")),
            None => (rest, String::new()),
        }
    } else if !url.contains("://") {
        match url.split_once(':') {
            Some((a, p)) if !a.contains('/') => (a, p.to_string()),
            _ => return None,
        }
    } else {
        return None;
    };
    if path.trim_matches('/').is_empty() {
        return None;
    }
    let (user, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u.to_string()), h),
        None => (None, authority),
    };
    if let Some(u) = &user {
        // A colon would make `user:secret@host` an ssh destination whose
        // password ssh may echo back in its error text; ssh usernames never
        // carry one.
        if u.is_empty()
            || u.starts_with('-')
            || u.contains(':')
            || u.chars().any(|c| c.is_control() || c.is_whitespace() || c == '@' || c == '/')
        {
            return None;
        }
    }
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
            (h, p.parse::<u16>().ok())
        }
        _ => (hostport, None),
    };
    if host.is_empty()
        || host.starts_with('-')
        || host.chars().any(|c| c.is_control() || c.is_whitespace() || c == '/' || c == '@')
    {
        return None;
    }
    Some(SshTarget { user, host: host.to_string(), port })
}

/// Characters a Gerrit project path (the remote URL path) may contain. The
/// path ends up inside the remote `gerrit query` command, so anything a shell
/// or the query parser could read as syntax — whitespace, control characters,
/// quotes, `;`, `$`, `(`, … — is refused instead of passed on.
///
/// The whitelist is deliberately narrow: a project name outside it (Gerrit
/// itself also allows some punctuation and non-ASCII names) only loses the
/// server-side precheck, never the push.
fn safe_project_path(path: &str) -> bool {
    !path.is_empty()
        && path.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
        && !path.contains("..")
        && !path.contains("//")
        && !path.starts_with('/')
        && !path.ends_with('/')
}

/// Project path a remote URL carries, before any validation.
fn raw_project_path(url: &str) -> Option<String> {
    let url = url.trim();
    let path = if let Some(rest) = url.strip_prefix("ssh://") {
        rest.split_once('/').map(|(_, p)| p.to_string()).unwrap_or_default()
    } else if !url.contains("://") {
        url.split_once(':').map(|(_, p)| p.to_string()).unwrap_or_default()
    } else {
        return None;
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if path.is_empty() { None } else { Some(path.to_string()) }
}

/// The Gerrit project name carried by a remote URL path (`/kaitian/jxc.git`
/// -> `kaitian/jxc`); `None` when the path is empty or carries characters that
/// are not safe to put into a remote `gerrit query`.
pub fn project_of_remote(url: &str) -> Option<String> {
    let path = raw_project_path(url)?;
    safe_project_path(&path).then_some(path)
}

/// True when the remote URL carries a project path that cannot be used in a
/// `gerrit query` (see [`safe_project_path`]).
pub fn project_path_invalid(url: &str) -> bool {
    raw_project_path(url).is_some_and(|p| !safe_project_path(&p))
}

/// A Gerrit Change-Id: `I` plus 40 hex digits. Anything else would go into the
/// remote query expression as syntax, so it is refused.
fn is_change_id(id: &str) -> bool {
    id.len() == 41 && id.starts_with('I') && id[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// ssh joins its arguments into one remote command string, so a token carrying
/// a line break or another control character could start a second remote
/// command. Every argv passed to ssh is checked here first.
fn ssh_argv_safe(argv: &[String]) -> bool {
    argv.iter().all(|a| !a.chars().any(|c| c.is_control()))
}

/// `ssh` arguments for a Gerrit CLI command: batch mode (never prompt), a
/// connection timeout, the URL's port when present, then `--` (so a
/// `-`-leading destination can never be read as an option), the destination
/// and `gerrit <args>`.
pub fn ssh_args(target: &SshTarget, gerrit_args: &[String]) -> Vec<String> {
    let mut argv: Vec<String> = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
    ];
    if let Some(port) = target.port {
        argv.push("-p".into());
        argv.push(port.to_string());
    }
    argv.push("--".into());
    argv.push(match &target.user {
        Some(u) => format!("{u}@{}", target.host),
        None => target.host.clone(),
    });
    argv.push("gerrit".into());
    argv.extend(gerrit_args.iter().cloned());
    argv
}

/// One Gerrit change as `gerrit query --format=JSON --current-patch-set`
/// reports it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChangeInfo {
    pub change_id: String,
    pub number: u64,
    /// NEW, MERGED, ABANDONED, … (server vocabulary).
    pub status: String,
    pub branch: String,
    pub url: String,
    /// Current patch set number; 0 when the answer carried none.
    pub patch_set: u32,
    /// Revision of the current patch set; empty when absent.
    pub current_revision: String,
}

/// Parses the JSON-lines answer of `gerrit query`, skipping the trailing
/// stats record and any line without the identifying fields.
pub fn parse_query_json(text: &str) -> Vec<ChangeInfo> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v.get("type").and_then(|t| t.as_str()) == Some("stats") {
            continue;
        }
        let Some(id) = v.get("id").and_then(|x| x.as_str()) else { continue };
        let Some(number) = v.get("number").and_then(|x| x.as_u64()) else { continue };
        let Some(status) = v.get("status").and_then(|x| x.as_str()) else { continue };
        let ps = v.get("currentPatchSet");
        out.push(ChangeInfo {
            change_id: id.to_string(),
            number,
            status: status.to_string(),
            branch: v.get("branch").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            url: v.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            patch_set: ps.and_then(|p| p.get("number")).and_then(|n| n.as_u64()).unwrap_or(0) as u32,
            current_revision: ps
                .and_then(|p| p.get("revision"))
                .and_then(|r| r.as_str())
                .unwrap_or("")
                .to_string(),
        });
    }
    out
}

/// What pushing this commit would do on the server, given the queried change
/// (if any), the commit hash and the destination branch.
pub fn verdict(change: Option<&ChangeInfo>, hash: &str, target_branch: &str) -> &'static str {
    let Some(c) = change else { return "new" };
    if c.status == "MERGED" {
        // Merged into the destination branch: the commit already sits in the
        // remote history and Gerrit skips it on push. Merged into a different
        // branch: pushing here would open a new change, like any mismatch.
        if !c.branch.is_empty() && !target_branch.is_empty() && c.branch != target_branch {
            return "branch-mismatch";
        }
        return "merged";
    }
    if c.status == "ABANDONED" {
        // Abandoned on a different branch: the target branch has no change
        // for this Change-Id, so pushing here opens a new one, exactly like
        // a merged-elsewhere mismatch.
        if !c.branch.is_empty() && !target_branch.is_empty() && c.branch != target_branch {
            return "branch-mismatch";
        }
        return "abandoned";
    }
    if !c.branch.is_empty() && !target_branch.is_empty() && c.branch != target_branch {
        return "branch-mismatch";
    }
    if !c.current_revision.is_empty() && c.current_revision.eq_ignore_ascii_case(hash) {
        return "noop";
    }
    "update"
}

/// Whether this verdict means Gerrit would refuse the push (closed change).
#[allow(dead_code)] // exercised by tests; kept for verdict consumers
pub fn is_closed(verdict: &str) -> bool {
    matches!(verdict, "merged" | "abandoned")
}

/// The `gerrit query` search expression for a batch of Change-Ids, scoped to
/// the remote's project when known.
pub fn query_string(project: Option<&str>, ids: &[String]) -> String {
    let inner = ids.iter().map(|id| format!("change:{id}")).collect::<Vec<_>>().join(" OR ");
    let inner = if ids.len() > 1 { format!("({inner})") } else { inner };
    match project {
        Some(p) if !p.is_empty() => format!("project:{p} {inner}"),
        _ => inner,
    }
}

fn ssh_run(target: &SshTarget, gerrit_args: &[String]) -> Result<String, String> {
    let argv = ssh_args(target, gerrit_args);
    if !ssh_argv_safe(&argv) {
        return Err(t!("ssh_command_contains_control_characters_refused"));
    }
    let started = crate::git::process_now_ms();
    // SSH can wait on an unreachable server or a stalled handshake: cap every
    // command at SSH_TIMEOUT_MS and clamp it to the remaining call budget.
    let cmd = host::Command::new("ssh").args(argv);
    let result = crate::jobs::run_bounded(&cmd, None, SSH_TIMEOUT_MS);
    let ms = crate::git::process_now_ms().saturating_sub(started);
    match &result {
        Ok(_) if ms >= 1_000 => host::log(LogLevel::Warn, &format!("slow host process: ssh {} ms={ms}", gerrit_args.join(" "))),
        Err(e) => host::log(LogLevel::Warn, &format!("host process error: ssh {} ms={ms} err={e}", gerrit_args.join(" "))),
        _ => {}
    }
    match result {
        Ok(out) if out.status == Some(0) => Ok(out.stdout),
        Ok(out) => {
            // ssh quotes the destination in its own errors (`user@host: ...`):
            // mask anything credential-shaped before it reaches the page or a log.
            let detail = crate::probe::redact_urls(
                &crate::git::first_line(&out.stderr)
                    .or_else(|| crate::git::first_line(&out.stdout))
                    .unwrap_or_else(|| t!("unknown_reason")),
            );
            Err(t!("gerrit_ssh_command_failed", detail = detail))
        }
        Err(e) if e.starts_with("timed out after") || e.starts_with("call budget exhausted") => {
            Err(t!("ssh_command_timed_out", e = e))
        }
        Err(e) => Err(t!("cannot_run_ssh_requires_process_ssh_permission_local", e = e)),
    }
}

/// Queries the server state of the given Change-Ids in batches of 25.
/// `progress` is called before each batch; returning false cancels.
pub fn query_changes(
    remote_url: &str,
    ids: &[String],
    progress: &mut dyn FnMut(&str) -> bool,
) -> Result<Vec<ChangeInfo>, String> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let target = parse_ssh_target(remote_url)
        .ok_or_else(|| t!("remote_not_ssh_address_gerrit_server_status_cannot"))?;
    if project_path_invalid(remote_url) {
        return Err(t!("remote_project_path_invalid_gerrit_query_refused"));
    }
    if ids.iter().any(|id| !is_change_id(id)) {
        return Err(t!("invalid_change_id_gerrit_query_refused"));
    }
    let project = project_of_remote(remote_url);
    let mut out = Vec::new();
    for chunk in ids.chunks(25) {
        if !progress(&t!("querying_gerrit_change_status")) {
            return Err(t!("cancelled_2"));
        }
        let q = query_string(project.as_deref(), chunk);
        let argv: Vec<String> = vec![
            "query".into(),
            "--format=JSON".into(),
            "--current-patch-set".into(),
            q,
        ];
        out.extend(parse_query_json(&ssh_run(&target, &argv)?));
    }
    Ok(out)
}

/// Restores an abandoned change (`gerrit review --restore <n>,<ps>`).
pub fn restore_change(remote_url: &str, number: u64, patch_set: u32) -> Result<(), String> {
    let target = parse_ssh_target(remote_url)
        .ok_or_else(|| t!("remote_not_ssh_address_change_cannot_be_restored"))?;
    let ps = if patch_set == 0 { 1 } else { patch_set };
    let argv: Vec<String> = vec!["review".into(), "--restore".into(), format!("{number},{ps}")];
    ssh_run(&target, &argv).map(|_| ())
}

/// Finds the queried change carrying this Change-Id.
pub fn find_by_id<'a>(changes: &'a [ChangeInfo], change_id: &str) -> Option<&'a ChangeInfo> {
    changes.iter().find(|c| c.change_id == change_id)
}

/// A cherry-picked commit carries the same Change-Id on several branches, so
/// the query can return one change per branch. The change a push to `target`
/// would touch is the one living on `target`; only when none exists there do
/// we fall back to any branch (which then reads as a branch mismatch).
pub fn find_for_target<'a>(changes: &'a [ChangeInfo], change_id: &str, target: &str) -> Option<&'a ChangeInfo> {
    if !target.is_empty() {
        if let Some(c) = changes.iter().find(|c| c.change_id == change_id && c.branch == target) {
            return Some(c);
        }
    }
    find_by_id(changes, change_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_path_must_be_safe_for_the_remote_query() {
        assert_eq!(project_of_remote("ssh://u@h:29418/kaitian/jxc.git").as_deref(), Some("kaitian/jxc"));
        assert_eq!(project_of_remote("u@h:team/proj").as_deref(), Some("team/proj"));
        assert_eq!(project_of_remote("ssh://u@h:29418/"), None);
        // A malicious remote URL must not reach the remote command string.
        assert_eq!(project_of_remote("ssh://u@h:29418/a b"), None);
        assert_eq!(project_of_remote("ssh://u@h:29418/a;id"), None);
        assert_eq!(project_of_remote("ssh://u@h:29418/a$(id)"), None);
        assert_eq!(project_of_remote("ssh://u@h:29418/a`id`"), None);
        assert_eq!(project_of_remote("u@h:team/proj\nproject:other"), None);
        assert!(project_path_invalid("ssh://u@h:29418/a b"));
        assert!(!project_path_invalid("ssh://u@h:29418/team/proj"));
        assert!(!project_path_invalid("ssh://u@h:29418/"));
    }

    #[test]
    fn query_changes_refuses_unsafe_project_paths_and_change_ids() {
        // Both checks run before any ssh process is spawned.
        let err = query_changes("ssh://u@h:29418/a b", &["I0123456789abcdef0123456789abcdef01234567".into()], &mut |_| true)
            .expect_err("unsafe project path");
        assert!(err.contains("项目路径"), "{err}");
        let err = query_changes("ssh://u@h:29418/team/proj", &["Iabc".into()], &mut |_| true)
            .expect_err("bad change id");
        assert!(err.contains("Change-Id"), "{err}");
    }

    #[test]
    fn ssh_argv_rejects_control_characters() {
        let ok = ssh_args(&SshTarget { user: None, host: "h".into(), port: None }, &["version".into()]);
        assert!(ssh_argv_safe(&ok));
        let bad = ssh_args(
            &SshTarget { user: None, host: "h".into(), port: None },
            &["query".into(), "project:a\nproject:b".into()],
        );
        assert!(!ssh_argv_safe(&bad));
    }

    #[test]
    fn parses_ssh_urls_with_user_and_port() {
        let t = parse_ssh_target("ssh://dztyh97@47.109.61.119:29418/kaitian/jxc").unwrap();
        assert_eq!(t.user.as_deref(), Some("dztyh97"));
        assert_eq!(t.host, "47.109.61.119");
        assert_eq!(t.port, Some(29418));
    }

    #[test]
    fn parses_scp_like_and_plain_ssh_urls() {
        let t = parse_ssh_target("git@gerrit.example.com:team/proj.git").unwrap();
        assert_eq!(t.user.as_deref(), Some("git"));
        assert_eq!(t.host, "gerrit.example.com");
        assert_eq!(t.port, None);
        let t = parse_ssh_target("ssh://gerrit.example.com/team/proj").unwrap();
        assert_eq!(t.user, None);
        assert_eq!(t.port, None);
    }

    #[test]
    fn rejects_non_ssh_and_malformed_urls() {
        assert!(parse_ssh_target("https://gerrit.example.com/team/proj").is_none());
        assert!(parse_ssh_target("http://gerrit.example.com/team/proj").is_none());
        assert!(parse_ssh_target("ssh://host/").is_none());
        assert!(parse_ssh_target("ssh://").is_none());
        assert!(parse_ssh_target("not a url").is_none());
        assert!(parse_ssh_target("ssh://u ser@host/p").is_none());
        // A `user:pw@host` destination would put the password in ssh's error text.
        assert!(parse_ssh_target("ssh://user:pw@host/team/proj").is_none());
    }

    #[test]
    fn project_strips_leading_slash_and_git_suffix() {
        assert_eq!(project_of_remote("ssh://u@h:29418/kaitian/jxc.git").as_deref(), Some("kaitian/jxc"));
        assert_eq!(project_of_remote("u@h:team/proj").as_deref(), Some("team/proj"));
        assert_eq!(project_of_remote("ssh://u@h:29418/").as_deref(), None);
    }

    #[test]
    fn ssh_args_put_options_before_destination_and_gerrit_command() {
        let t = parse_ssh_target("ssh://u@h:29418/p").unwrap();
        let argv = ssh_args(&t, &["query".into(), "change:I1".into()]);
        assert_eq!(
            argv,
            vec!["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-p", "29418", "--", "u@h", "gerrit", "query", "change:I1"]
        );
        let t = parse_ssh_target("h:p").unwrap();
        let argv = ssh_args(&t, &["review".into()]);
        assert!(!argv.iter().any(|a| a == "-p"));
        assert_eq!(argv[4], "--");
        assert_eq!(argv[5], "h");
    }

    #[test]
    fn rejects_dash_leading_user_and_host() {
        // A malicious remote URL must not turn into ssh options (-oProxyCommand=…).
        assert!(parse_ssh_target("ssh://-oProxyCommand=id/team/proj").is_none());
        assert!(parse_ssh_target("-oProxyCommand=id:team/proj").is_none());
        assert!(parse_ssh_target("ssh://-oProxyCommand=id@host/team/proj").is_none());
        assert!(parse_ssh_target("-oProxyCommand=id@host:team/proj").is_none());
        assert!(parse_ssh_target("ssh://user@-oProxyCommand=id/team/proj").is_none());
        assert!(parse_ssh_target("ssh://gerrit.example.com/team/proj").is_some());
    }

    #[test]
    fn ssh_args_place_double_dash_immediately_before_destination() {
        // Even if a `-`-leading host slipped past the parser, `--` keeps ssh
        // from reading the destination as an option.
        let t = SshTarget { user: Some("u".into()), host: "-oProxyCommand=id".into(), port: Some(29418) };
        let argv = ssh_args(&t, &["query".into()]);
        let dash = argv.iter().position(|a| a == "--").expect("-- terminator");
        assert_eq!(argv[..dash], ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-p", "29418"]);
        assert_eq!(argv[dash + 1], "u@-oProxyCommand=id");
        assert_eq!(argv[dash + 2], "gerrit");
    }

    fn change_json(id: &str, number: u64, status: &str, branch: &str, revision: &str) -> String {
        format!(
            r#"{{"id":"{id}","number":{number},"status":"{status}","branch":"{branch}","url":"http://g/{number}","currentPatchSet":{{"number":2,"revision":"{revision}"}}}}"#,
        )
    }

    #[test]
    fn parses_query_lines_and_skips_stats() {
        let text = format!(
            "{}\n{}\n{{\"type\":\"stats\",\"rowCount\":2}}\n",
            change_json("Ia", 1, "NEW", "master", "aaa"),
            change_json("Ib", 2, "ABANDONED", "master", "bbb"),
        );
        let list = parse_query_json(&text);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].number, 1);
        assert_eq!(list[0].patch_set, 2);
        assert_eq!(list[0].current_revision, "aaa");
        assert_eq!(list[1].status, "ABANDONED");
    }

    #[test]
    fn parses_change_without_current_patch_set() {
        let list = parse_query_json(r#"{"id":"Ia","number":9,"status":"MERGED","branch":"m","url":"u"}"#);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].patch_set, 0);
        assert_eq!(list[0].current_revision, "");
    }

    #[test]
    fn verdicts_cover_new_update_noop_closed_and_branch_mismatch() {
        let c = ChangeInfo {
            change_id: "Ia".into(),
            number: 1,
            status: "NEW".into(),
            branch: "master".into(),
            url: "u".into(),
            patch_set: 1,
            current_revision: "abc".into(),
        };
        assert_eq!(verdict(None, "abc", "master"), "new");
        assert_eq!(verdict(Some(&c), "def", "master"), "update");
        assert_eq!(verdict(Some(&c), "ABC", "master"), "noop");
        assert_eq!(verdict(Some(&c), "def", "release"), "branch-mismatch");
        let merged = ChangeInfo { status: "MERGED".into(), ..c.clone() };
        assert_eq!(verdict(Some(&merged), "abc", "master"), "merged");
        let merged_elsewhere = ChangeInfo { status: "MERGED".into(), branch: "release".into(), ..c.clone() };
        assert_eq!(verdict(Some(&merged_elsewhere), "abc", "master"), "branch-mismatch");
        let abandoned = ChangeInfo { status: "ABANDONED".into(), ..c.clone() };
        assert_eq!(verdict(Some(&abandoned), "abc", "master"), "abandoned");
        let abandoned_elsewhere = ChangeInfo { status: "ABANDONED".into(), branch: "release".into(), ..c.clone() };
        assert_eq!(verdict(Some(&abandoned_elsewhere), "abc", "master"), "branch-mismatch");
        assert!(is_closed("merged") && is_closed("abandoned"));
        assert!(!is_closed("update") && !is_closed("new") && !is_closed("noop"));
    }

    #[test]
    fn query_string_scopes_project_and_groups_or() {
        let ids = vec!["Ia".to_string(), "Ib".to_string()];
        assert_eq!(query_string(Some("team/proj"), &ids), "project:team/proj (change:Ia OR change:Ib)");
        assert_eq!(query_string(None, &ids[..1]), "change:Ia");
    }

    #[test]
    fn find_by_id_matches_exact_change_id() {
        let list = parse_query_json(&change_json("Ia", 1, "NEW", "m", "aaa"));
        assert!(find_by_id(&list, "Ia").is_some());
        assert!(find_by_id(&list, "Ib").is_none());
    }
}
