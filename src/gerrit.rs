//! Gerrit destination ref and push-option assembly. Pure logic, no I/O.

use serde::{Deserialize, Serialize};

/// Values of the push form sent by the web dialog.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PushForm {
    pub repo: String,
    pub remote: String,
    pub target: String,
    pub tip: Option<String>,
    pub reviewers: String,
    pub cc: String,
    pub topic: String,
    pub hashtags: String,
    /// "" (default), "wip" or "ready".
    pub wip: String,
    /// Checked tracked paths the amend-push flow folds into HEAD; `None`
    /// means every tracked change (a caller that sends no checklist).
    pub amend_paths: Option<Vec<String>>,
    /// Closed-change recovery chosen in the dialog: `restore` (restore the
    /// abandoned change, then push) or `new-id` (rewrite HEAD's Change-Id
    /// via the hook and push as a brand-new change). `None`: normal flow.
    pub recover: Option<String>,
}

/// Review fields marked required in Settings › Plugins › Gerrit Push.
/// All default off: an empty field only blocks pushes the user opted into.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequiredFields {
    pub reviewers: bool,
    pub cc: bool,
    pub topic: bool,
    pub hashtags: bool,
}

/// Labels of the required review fields this form leaves empty. "Filled" uses
/// the same token semantics as `build_ref`: a people list needs one token,
/// Topic one non-blank value, Hashtags one tag after stripping leading `#`.
pub fn missing_required(form: &PushForm, required: &RequiredFields) -> Vec<String> {
    let mut missing = Vec::new();
    if required.reviewers && split_list(&form.reviewers).is_empty() {
        missing.push(t!("reviewers_2"));
    }
    if required.cc && split_list(&form.cc).is_empty() {
        missing.push(t!("cc_2"));
    }
    if required.topic && form.topic.trim().is_empty() {
        missing.push("Topic".to_string());
    }
    if required.hashtags && !split_list(&form.hashtags).iter().any(|h| !h.trim_start_matches('#').is_empty()) {
        missing.push("Hashtags".to_string());
    }
    missing
}

/// A validated Gerrit destination: `refs/for/<branch>%<options>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltRef {
    pub branch: String,
    pub destination: String,
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// Validates a target branch name and strips `refs/for/` or `refs/heads/` prefixes.
pub fn normalize_target(input: &str) -> Result<String, String> {
    let mut t = input.trim();
    if t.is_empty() {
        return Err(t!("fill_target_branch_example_master"));
    }
    if let Some(rest) = t.strip_prefix("refs/for/") {
        t = rest;
    } else if let Some(rest) = t.strip_prefix("refs/heads/") {
        t = rest;
    } else if t.starts_with("refs/") {
        return Err(t!("enter_only_branch_name_example_master_without_refs"));
    }
    let t = t.trim_matches('/');
    if t.is_empty() {
        return Err(t!("target_branch_cannot_be_empty"));
    }
    if t.len() > 255 {
        return Err(t!("target_branch_name_too_long"));
    }
    if t == "@" || t.starts_with('.') || t.ends_with('.') || t.ends_with(".lock") || t.contains("..") || t.contains("//") || t.contains("@{") {
        return Err(t!("target_branch_not_valid_git_branch_name", t = t));
    }
    for c in t.chars() {
        if c.is_control()
            || c.is_whitespace()
            || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\' | '%' | ',' | '"' | '<' | '>' | '|')
        {
            return Err(t!("target_branch_contains_disallowed_character", p0 = c.escape_default()));
        }
    }
    Ok(t.to_string())
}

/// Splits on commas, semicolons and whitespace (ASCII and full-width).
fn split_list(input: &str) -> Vec<String> {
    input
        .split(|c: char| c == ',' || c == ';' || c == '，' || c == '；' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Parses a reviewer / CC list into unique, validated identifiers.
///
/// Each token must be an email address or a Gerrit username made of ASCII
/// letters, digits and `. _ % + - @` (no whitespace or commas).
pub fn parse_people(input: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for token in split_list(input) {
        if token.chars().count() > 254 {
            return Err(t!("too_long", p0 = clip(&token, 40)));
        }
        let valid_chars = token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-' | '@'));
        let valid = valid_chars && !token.starts_with('.') && !token.ends_with('.');
        if !valid {
            return Err(t!("not_valid_email_address_gerrit_username", p0 = clip(&token, 40)));
        }
        if let Some((local, domain)) = token.split_once('@') {
            if local.is_empty() || domain.is_empty() || domain.contains('@') {
                return Err(t!("not_valid_email_address", p0 = clip(&token, 40)));
            }
        }
        let key = token.to_ascii_lowercase();
        if !seen.contains(&key) {
            seen.push(key);
            out.push(token);
        }
    }
    Ok(out)
}

/// Percent-encodes a value placed inside a Gerrit ref option.
/// Keeps ASCII alphanumerics and `- _ . /`, encodes everything else (UTF-8).
pub fn encode_ref_value(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Validates the optional full 40-hex commit selected as the push tip.
pub fn parse_tip(tip: Option<&str>) -> Result<Option<String>, String> {
    match tip.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) if s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()) => Ok(Some(s.to_ascii_lowercase())),
        Some(_) => Err(t!("invalid_selected_commit_id")),
    }
}

/// Builds `refs/for/<target>` plus `%r=…,cc=…,topic=…` push options.
pub fn build_ref(form: &PushForm) -> Result<BuiltRef, String> {
    let branch = normalize_target(&form.target)?;
    let reviewers = parse_people(&form.reviewers).map_err(|e| t!("reviewers", e = e))?;
    let cc = parse_people(&form.cc).map_err(|e| t!("cc", e = e))?;
    let topic = form.topic.trim();
    if topic.chars().count() > 256 {
        return Err(t!("topic_too_long_most_256_characters"));
    }
    let mut parts: Vec<String> = Vec::new();
    for r in &reviewers {
        parts.push(format!("r={r}"));
    }
    for c in &cc {
        parts.push(format!("cc={c}"));
    }
    if !topic.is_empty() {
        parts.push(format!("topic={}", encode_ref_value(topic)));
    }
    let mut seen_hashtags: Vec<String> = Vec::new();
    for raw in split_list(&form.hashtags) {
        let h = raw.trim_start_matches('#');
        if h.is_empty() {
            continue;
        }
        if h.chars().count() > 128 {
            return Err(t!("hashtag_too_long", p0 = clip(h, 30)));
        }
        let encoded = encode_ref_value(h);
        if !seen_hashtags.contains(&encoded) {
            seen_hashtags.push(encoded.clone());
            parts.push(format!("hashtag={encoded}"));
        }
    }
    match form.wip.trim() {
        "" | "default" => {}
        "wip" => parts.push("wip".into()),
        "ready" => parts.push("ready".into()),
        other => return Err(t!("unknown_push_status", other = other)),
    }
    let destination = if parts.is_empty() {
        format!("refs/for/{branch}")
    } else {
        format!("refs/for/{branch}%{}", parts.join(","))
    };
    Ok(BuiltRef { branch, destination })
}

/// `<source>:<destination>` as passed to `git push`.
pub fn refspec(source: &str, destination: &str) -> String {
    format!("{source}:{destination}")
}

/// Human-readable command shown in the dialog (not executed through a shell).
pub fn command_preview(remote: &str, source: &str, destination: &str) -> String {
    format!("git push {remote} {}", refspec(source, destination))
}

/// What a remote URL looks like: a Gerrit server, a known non-Gerrit host,
/// or an unrecognized (possibly self-hosted Gerrit) server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteKind {
    Gerrit,
    NotGerrit,
    Unknown,
}

/// Splits a remote URL into (host, port, path). Understands ssh://, http(s)://
/// and scp-like `user@host:path` forms; anything else yields empty parts.
fn split_remote_url(url: &str) -> (String, String, String) {
    let (authority, path) = if let Some(rest) = url
        .strip_prefix("ssh://")
        .or_else(|| url.strip_prefix("https://"))
        .or_else(|| url.strip_prefix("http://"))
    {
        match rest.split_once('/') {
            Some((a, p)) => (a.to_string(), format!("/{p}")),
            None => (rest.to_string(), String::new()),
        }
    } else if !url.contains("://") {
        match url.split_once(':') {
            Some((left, right)) if !left.contains('/') => (left.to_string(), right.to_string()),
            _ => (String::new(), String::new()),
        }
    } else {
        (String::new(), String::new())
    };
    let authority = authority.rsplit_once('@').map(|(_, h)| h.to_string()).unwrap_or(authority);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (h.to_string(), p.to_string()),
        _ => (authority.clone(), String::new()),
    };
    (host, port, path)
}

/// Classifies a remote by URL shape and well-known hosts. Only known public
/// non-Gerrit hosts are `NotGerrit`; self-hosted servers stay `Unknown` so a
/// company Gerrit on a custom host keeps working. Positive Gerrit signals:
/// the default Gerrit SSH port 29418, a gerrit/review host label, a /gerrit/
/// path segment, or a remote literally named `gerrit`.
pub fn classify_remote(name: &str, url: &str) -> RemoteKind {
    if name.trim().eq_ignore_ascii_case("gerrit") {
        return RemoteKind::Gerrit;
    }
    let (host, port, path) = split_remote_url(url.trim());
    let host = host.to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    const NOT_GERRIT: &[&str] = &[
        "github.com",
        "gitlab.com",
        "bitbucket.org",
        "gitee.com",
        "codeberg.org",
        "sourceforge.net",
        "coding.net",
        "gitcode.com",
        "atomgit.com",
        "dev.azure.com",
    ];
    if NOT_GERRIT.contains(&host) || host.ends_with(".visualstudio.com") || host.ends_with(".github.com") {
        return RemoteKind::NotGerrit;
    }
    if port == "29418" {
        return RemoteKind::Gerrit;
    }
    let first_label = host.split('.').next().unwrap_or("");
    if first_label == "gerrit" || first_label == "review" {
        return RemoteKind::Gerrit;
    }
    if path.contains("/gerrit/") || path.starts_with("gerrit/") {
        return RemoteKind::Gerrit;
    }
    RemoteKind::Unknown
}

/// Why pushing to this remote is refused, or `None` when it may be Gerrit.
pub fn not_gerrit_reason(name: &str, url: &str) -> Option<String> {
    if classify_remote(name, url) != RemoteKind::NotGerrit {
        return None;
    }
    let (host, _, _) = split_remote_url(url.trim());
    Some(t!("remote_known_non_gerrit_service_such_github_gitlab", name = name, host = host))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(target: &str) -> PushForm {
        PushForm { target: target.into(), remote: "origin".into(), ..Default::default() }
    }

    #[test]
    fn bare_target_builds_refs_for() {
        let built = build_ref(&form("master")).unwrap();
        assert_eq!(built.branch, "master");
        assert_eq!(built.destination, "refs/for/master");
    }

    #[test]
    fn strips_refs_prefixes() {
        assert_eq!(normalize_target("refs/for/master").unwrap(), "master");
        assert_eq!(normalize_target("refs/heads/release/1.0").unwrap(), "release/1.0");
        assert_eq!(normalize_target(" /master/ ").unwrap(), "master");
        assert!(normalize_target("refs/tags/v1").is_err());
        assert!(normalize_target("ma ster").is_err());
        assert!(normalize_target("a..b").is_err());
        assert!(normalize_target("").is_err());
    }

    #[test]
    fn assembles_reviewers_cc_topic_hashtags_and_wip() {
        let f = PushForm {
            target: "master".into(),
            reviewers: "alice@example.com, bob".into(),
            cc: "carol@example.com；dave@example.com".into(),
            topic: "driver/i42".into(),
            hashtags: "#stable-fix, perf".into(),
            wip: "wip".into(),
            ..Default::default()
        };
        let built = build_ref(&f).unwrap();
        assert_eq!(
            built.destination,
            "refs/for/master%r=alice@example.com,r=bob,cc=carol@example.com,cc=dave@example.com,topic=driver/i42,hashtag=stable-fix,hashtag=perf,wip"
        );
    }

    #[test]
    fn dedupes_people_case_insensitively_and_rejects_bad_tokens() {
        assert_eq!(parse_people("A@x.com a@x.com  b").unwrap(), vec!["A@x.com", "b"]);
        assert_eq!(parse_people("alice@x.com, bob").unwrap(), vec!["alice@x.com", "bob"]);
        assert!(parse_people("@x.com").is_err());
        assert!(parse_people("a@b@c").is_err());
        assert!(parse_people("a,b@x.com").is_ok());
        assert!(parse_people(".hidden").is_err());
    }

    #[test]
    fn required_fields_report_only_empty_opted_in_fields() {
        let all = RequiredFields { reviewers: true, cc: true, topic: true, hashtags: true };
        let empty = PushForm { target: "master".into(), ..Default::default() };
        assert_eq!(missing_required(&empty, &all), vec!["审核人", "抄送人", "Topic", "Hashtags"]);
        assert!(missing_required(&empty, &RequiredFields::default()).is_empty());
        let filled = PushForm {
            target: "master".into(),
            reviewers: "alice@example.com".into(),
            cc: "carol@example.com".into(),
            topic: "driver/i42".into(),
            hashtags: "#stable-fix".into(),
            ..Default::default()
        };
        assert!(missing_required(&filled, &all).is_empty());
        // Whitespace and bare '#' do not count as filled.
        let blanks = PushForm {
            target: "master".into(),
            reviewers: " ,; ".into(),
            cc: "\t".into(),
            topic: "   ".into(),
            hashtags: "#, ##".into(),
            ..Default::default()
        };
        assert_eq!(missing_required(&blanks, &all), vec!["审核人", "抄送人", "Topic", "Hashtags"]);
        let only_reviewers = RequiredFields { reviewers: true, ..Default::default() };
        assert_eq!(missing_required(&empty, &only_reviewers), vec!["审核人"]);
        assert!(missing_required(&filled, &only_reviewers).is_empty());
    }

    #[test]
    fn encodes_ref_values_and_keeps_safe_characters() {
        assert_eq!(encode_ref_value("driver/i42"), "driver/i42");
        assert_eq!(encode_ref_value("a b,c%d"), "a%20b%2Cc%25d");
        assert_eq!(encode_ref_value("中文"), "%E4%B8%AD%E6%96%87");
    }

    #[test]
    fn tip_must_be_a_full_sha() {
        let sha = "a".repeat(40);
        assert_eq!(parse_tip(Some(&sha)).unwrap(), Some(sha.clone()));
        assert!(parse_tip(Some("abc1234")).is_err());
        assert_eq!(parse_tip(None).unwrap(), None);
    }

    #[test]
    fn refspec_and_command_preview() {
        assert_eq!(
            command_preview("origin", "HEAD", "refs/for/master%r=a@b.com"),
            "git push origin HEAD:refs/for/master%r=a@b.com"
        );
    }

    #[test]
    fn classifies_remotes_into_gerrit_and_known_non_gerrit() {
        use RemoteKind::*;
        assert_eq!(classify_remote("origin", "https://github.com/tyh97/openidea-gerrit-push.git"), NotGerrit);
        assert_eq!(classify_remote("origin", "git@github.com:tyh97/openidea-gerrit-push.git"), NotGerrit);
        assert_eq!(classify_remote("origin", "ssh://git@github.com:22/tyh97/repo.git"), NotGerrit);
        assert_eq!(classify_remote("origin", "https://gitlab.com/team/proj.git"), NotGerrit);
        assert_eq!(classify_remote("origin", "https://gitee.com/team/proj.git"), NotGerrit);
        assert_eq!(classify_remote("origin", "ssh://u@gerrit.example.com:29418/team/proj.git"), Gerrit);
        assert_eq!(classify_remote("origin", "ssh://u@gerrit.example.com/team/proj.git"), Gerrit);
        assert_eq!(classify_remote("origin", "ssh://u@10.0.0.8:29418/team/proj.git"), Gerrit);
        assert_eq!(classify_remote("origin", "https://example.com/gerrit/team/proj"), Gerrit);
        assert_eq!(classify_remote("gerrit", "https://example.com/team/proj"), Gerrit);
        // Self-hosted servers of unknown kind must keep working.
        assert_eq!(classify_remote("origin", "https://git.internal.example.com/team/proj.git"), Unknown);
        assert_eq!(classify_remote("origin", "/local/path/repo.git"), Unknown);
        let reason = not_gerrit_reason("origin", "https://github.com/a/b.git").expect("reason");
        assert!(reason.contains("GitHub"), "{reason}");
        assert!(reason.contains("github.com"), "{reason}");
        assert!(not_gerrit_reason("origin", "ssh://u@gerrit.example.com:29418/p.git").is_none());
        assert!(not_gerrit_reason("origin", "https://git.internal.example.com/p.git").is_none());
    }
}
