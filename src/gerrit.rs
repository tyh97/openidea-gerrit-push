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
        return Err("请填写目标分支（例如 master）".into());
    }
    if let Some(rest) = t.strip_prefix("refs/for/") {
        t = rest;
    } else if let Some(rest) = t.strip_prefix("refs/heads/") {
        t = rest;
    } else if t.starts_with("refs/") {
        return Err("目标分支只需填写分支名（例如 master），不要带 refs/ 前缀".into());
    }
    let t = t.trim_matches('/');
    if t.is_empty() {
        return Err("目标分支不能为空".into());
    }
    if t.len() > 255 {
        return Err("目标分支名称过长".into());
    }
    if t == "@" || t.starts_with('.') || t.ends_with('.') || t.ends_with(".lock") || t.contains("..") || t.contains("//") || t.contains("@{") {
        return Err(format!("目标分支 `{t}` 不是有效的 Git 分支名"));
    }
    for c in t.chars() {
        if c.is_control()
            || c.is_whitespace()
            || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\' | '%' | ',' | '"' | '<' | '>' | '|')
        {
            return Err(format!("目标分支包含不允许的字符 `{}`", c.escape_default()));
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
            return Err(format!("`{}` 过长", clip(&token, 40)));
        }
        let valid_chars = token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-' | '@'));
        let valid = valid_chars && !token.starts_with('.') && !token.ends_with('.');
        if !valid {
            return Err(format!("`{}` 不是有效的邮箱或 Gerrit 用户名", clip(&token, 40)));
        }
        if let Some((local, domain)) = token.split_once('@') {
            if local.is_empty() || domain.is_empty() || domain.contains('@') {
                return Err(format!("`{}` 不是有效的邮箱地址", clip(&token, 40)));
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
        Some(_) => Err("所选提交标识无效".into()),
    }
}

/// Builds `refs/for/<target>` plus `%r=…,cc=…,topic=…` push options.
pub fn build_ref(form: &PushForm) -> Result<BuiltRef, String> {
    let branch = normalize_target(&form.target)?;
    let reviewers = parse_people(&form.reviewers).map_err(|e| format!("审核人：{e}"))?;
    let cc = parse_people(&form.cc).map_err(|e| format!("抄送人：{e}"))?;
    let topic = form.topic.trim();
    if topic.chars().count() > 256 {
        return Err("Topic 过长（最多 256 个字符）".into());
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
            return Err(format!("Hashtag `{}` 过长", clip(h, 30)));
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
        other => return Err(format!("未知的推送状态 `{other}`")),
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
}
