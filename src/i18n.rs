//! UI language and message catalogs.
//!
//! The language comes from the plugin's `language` setting (`zh`, `en`, or
//! `auto` which follows the IDE UI locale from `host::locale()`: Chinese for
//! any `zh*` tag, English otherwise). All user-visible message texts live in
//! `i18n/zh.json` and `i18n/en.json`, embedded at build time; code refers to
//! them by key with `t!("key", name = value)`, where `{name}` placeholders in
//! the catalog entry are replaced by `value`.

#[cfg(test)]
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::LazyLock;

/// Supported UI languages.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Lang {
    Zh,
    En,
}

/// Maps a BCP 47 locale tag (`zh-CN`, `en`, `fr`, …) to a supported language.
pub(crate) fn detect(tag: &str) -> Lang {
    let t = tag.trim().to_ascii_lowercase();
    if t == "zh" || t.starts_with("zh-") || t.starts_with("zh_") {
        Lang::Zh
    } else {
        Lang::En
    }
}

/// Resolves the UI language: the `language` setting (`zh` or `en`) wins;
/// `auto` (or a missing/unknown value) follows the IDE locale.
pub(crate) fn resolve(configured: Option<&str>, locale: &str) -> Lang {
    match configured.map(str::trim) {
        Some("zh") => Lang::Zh,
        Some("en") => Lang::En,
        _ => detect(locale),
    }
}

#[cfg(test)]
std::thread_local! {
    static TEST_LANG: Cell<Option<Lang>> = const { Cell::new(None) };
}

/// The production language wiring: the `language` setting plus the IDE locale.
/// Kept separate from `current()` so a MockHost test can exercise it directly.
pub(crate) fn configured_lang() -> Lang {
    resolve(
        openidea_plugin::host::setting_string("language").as_deref(),
        &openidea_plugin::host::locale(),
    )
}

/// Current UI language: the settings value and `host::locale()` in production;
/// unit tests default to Chinese so existing Chinese message expectations
/// hold, and can switch with `with_test_lang`.
pub(crate) fn current() -> Lang {
    #[cfg(test)]
    {
        return TEST_LANG.with(|c| c.get()).unwrap_or(Lang::Zh);
    }
    #[cfg(not(test))]
    {
        configured_lang()
    }
}

#[cfg(test)]
pub(crate) fn set_test_lang(lang: Option<Lang>) {
    TEST_LANG.with(|c| c.set(lang));
}

#[cfg(test)]
pub(crate) struct TestLangGuard;

#[cfg(test)]
impl Drop for TestLangGuard {
    fn drop(&mut self) {
        set_test_lang(None);
    }
}

/// Sets the test language on this thread and restores the default on drop.
#[cfg(test)]
pub(crate) fn with_test_lang(lang: Lang) -> TestLangGuard {
    set_test_lang(Some(lang));
    TestLangGuard
}

/// Language code passed to the dialog page (`zh` or `en`).
pub(crate) fn web_lang() -> &'static str {
    match current() {
        Lang::Zh => "zh",
        Lang::En => "en",
    }
}

static ZH: LazyLock<HashMap<String, String>> = LazyLock::new(|| load(include_str!("../i18n/zh.json")));
static EN: LazyLock<HashMap<String, String>> = LazyLock::new(|| load(include_str!("../i18n/en.json")));

fn load(text: &str) -> HashMap<String, String> {
    serde_json::from_str(text).unwrap_or_default()
}

fn template(lang: Lang, key: &str) -> Option<&'static str> {
    let map: &'static HashMap<String, String> = match lang {
        Lang::Zh => &ZH,
        Lang::En => &EN,
    };
    map.get(key).map(String::as_str)
}

/// Looks `key` up in `lang`'s catalog (falling back to the English entry and
/// then to the key itself) and substitutes `{name}` placeholders from `args`.
pub(crate) fn message(lang: Lang, key: &str, args: &[(&str, String)]) -> String {
    let tpl = template(lang, key).or_else(|| template(Lang::En, key)).unwrap_or(key);
    if args.is_empty() {
        return tpl.to_string();
    }
    let mut out = String::with_capacity(tpl.len());
    let mut rest = tpl;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        if let Some(close) = after.find('}') {
            let name = &after[..close];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                if let Some((_, value)) = args.iter().find(|(k, _)| *k == name) {
                    out.push_str(value);
                    rest = &after[close + 1..];
                    continue;
                }
            }
        }
        out.push('{');
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Formats one catalog entry in the current UI language.
macro_rules! t {
    ($key:literal $(,)?) => {
        $crate::i18n::message($crate::i18n::current(), $key, &[])
    };
    ($key:literal, $($name:ident = $val:expr),+ $(,)?) => {{
        let args: &[(&str, String)] = &[$( (stringify!($name), format!("{}", $val)) ),+];
        $crate::i18n::message($crate::i18n::current(), $key, args)
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_test_lang(None);
        }
    }

    #[test]
    fn detects_chinese_tags_and_defaults_to_english() {
        for tag in ["zh", "zh-CN", "zh-TW", "zh-Hans", "ZH-cn", " zh_CN "] {
            assert_eq!(detect(tag), Lang::Zh, "{tag}");
        }
        for tag in ["", "en", "en-US", "fr", "ja", "zhx"] {
            assert_eq!(detect(tag), Lang::En, "{tag}");
        }
    }

    #[test]
    fn configured_language_wins_over_the_locale() {
        assert_eq!(resolve(Some("zh"), "en-US"), Lang::Zh);
        assert_eq!(resolve(Some("en"), "zh-CN"), Lang::En);
        assert_eq!(resolve(Some("auto"), "zh-CN"), Lang::Zh);
        assert_eq!(resolve(Some("auto"), "en"), Lang::En);
        assert_eq!(resolve(Some("fr"), "zh-CN"), Lang::Zh);
        assert_eq!(resolve(None, "zh-TW"), Lang::Zh);
        assert_eq!(resolve(None, "de"), Lang::En);
    }

    #[test]
    fn catalogs_have_the_same_non_empty_keys() {
        assert!(!ZH.is_empty());
        assert_eq!(ZH.len(), EN.len());
        for (key, zh) in ZH.iter() {
            assert!(!zh.is_empty(), "empty zh value for {key}");
            assert!(EN.get(key).is_some_and(|en| !en.is_empty()), "en lacks or empties {key}");
        }
        for key in EN.keys() {
            assert!(ZH.contains_key(key), "zh lacks {key}");
        }
    }

    #[test]
    fn configured_language_reads_the_setting_and_locale() {
        use openidea_plugin::mock::MockHost;

        let host = MockHost::install();
        host.set_locale("zh-CN");
        host.set_setting("language", "\"en\"");
        assert_eq!(configured_lang(), Lang::En);
        host.set_setting("language", "\"zh\"");
        host.set_locale("en-US");
        assert_eq!(configured_lang(), Lang::Zh);
        host.set_setting("language", "\"auto\"");
        host.set_locale("zh-CN");
        assert_eq!(configured_lang(), Lang::Zh);
        host.set_locale("fr-FR");
        assert_eq!(configured_lang(), Lang::En);
    }

    fn placeholders(text: &str) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < text.len() {
            let ch = text[i..].chars().next().unwrap();
            if ch == '{' {
                let rest = &text[i + 1..];
                let close = rest.find('}').ok_or_else(|| "unclosed brace".to_string())?;
                let name = &rest[..close];
                if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return Err(format!("bad placeholder `{name}`"));
                }
                out.push(name.to_string());
                i += 1 + close + 1;
            } else if ch == '}' {
                return Err("stray closing brace".to_string());
            } else {
                i += ch.len_utf8();
            }
        }
        out.sort();
        Ok(out)
    }

    #[test]
    fn catalogs_have_matching_placeholders() {
        for (key, zh) in ZH.iter() {
            let en = EN.get(key).expect("en key");
            let pz = placeholders(zh).unwrap_or_else(|e| panic!("zh {key}: {e}"));
            let pe = placeholders(en).unwrap_or_else(|e| panic!("en {key}: {e}"));
            assert_eq!(pz, pe, "placeholder mismatch for {key}");
        }
    }

    #[test]
    fn t_switches_language_and_substitutes_args() {
        let _reset = Reset;
        set_test_lang(Some(Lang::Zh));
        assert_eq!(t!("amend_failed"), "Amend 失败");
        assert_eq!(
            t!("amended_but_push_failed", short = "abc1234", p0 = "boom"),
            "已 Amend abc1234，但推送失败：boom"
        );
        assert_eq!(web_lang(), "zh");
        set_test_lang(Some(Lang::En));
        assert_eq!(t!("amend_failed"), "Amend failed");
        assert_eq!(
            t!("amended_but_push_failed", short = "abc1234", p0 = "boom"),
            "Amended abc1234, but the push failed: boom"
        );
        assert_eq!(t!("push_failed_see_output_below"), "Push failed; see the output below.");
        assert_eq!(web_lang(), "en");
    }
}
