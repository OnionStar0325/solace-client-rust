//! Translated UI text.
//!
//! * One catalog per language: `locales/<code>.json`, embedded at build
//!   time. Keys are grouped by screen (`{"menu": {"file": "File"}}` is the
//!   key `menu.file`).
//! * English (`en`) is the reference catalog: every key exists there, and a
//!   key missing from another catalog falls back to English.
//! * Text with arguments uses named placeholders: `"Saved {path}"`. Write
//!   `{{` / `}}` for literal braces in such text. Text looked up without
//!   arguments ([`t`]) is returned as written.
//! * The current language is process-wide ([`set_language`]); the GUI sets
//!   it at startup and from View > Language. Code that never sets it (CLI,
//!   tests) gets English.
//!
//! Adding a language: add `locales/<code>.json` (same keys as `en.json`) and
//! one entry in [`LANGUAGES`]. The tests check keys and placeholders.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

/// A built-in language.
#[derive(Debug)]
pub struct Language {
    /// BCP 47 primary language subtag (`en`, `ko`).
    pub code: &'static str,
    /// Name in the language itself, for the language menu.
    pub name: &'static str,
    source: &'static str,
}

/// Built-in languages; the first one is the reference and fallback.
pub const LANGUAGES: &[Language] = &[
    Language { code: "en", name: "English", source: include_str!("../locales/en.json") },
    Language { code: "ko", name: "한국어", source: include_str!("../locales/ko.json") },
];

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static CATALOGS: OnceLock<Vec<HashMap<String, String>>> = OnceLock::new();

fn catalogs() -> &'static [HashMap<String, String>] {
    CATALOGS.get_or_init(|| LANGUAGES.iter().map(|l| parse(l.code, l.source)).collect())
}

/// Flatten nested objects into dotted keys.
fn parse(code: &str, source: &str) -> HashMap<String, String> {
    let value: serde_json::Value =
        serde_json::from_str(source).unwrap_or_else(|e| panic!("locales/{code}.json is not valid JSON: {e}"));
    let mut out = HashMap::new();
    flatten("", &value, &mut out);
    out
}

fn flatten(prefix: &str, value: &serde_json::Value, out: &mut HashMap<String, String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&key, v, out);
            }
        }
        serde_json::Value::String(s) => {
            out.insert(prefix.to_string(), s.clone());
        }
        other => panic!("locale key `{prefix}` must be a string, found {other}"),
    }
}

fn index_of(code: &str) -> Option<usize> {
    let primary = code.split(['-', '_', '.']).next().unwrap_or("").to_ascii_lowercase();
    LANGUAGES.iter().position(|l| l.code == primary)
}

/// Built-in language for a locale or language code (`ko`, `ko-KR`, `ko_KR.UTF-8`).
pub fn find(code: &str) -> Option<&'static Language> {
    index_of(code).map(|i| &LANGUAGES[i])
}

/// Switch the UI language. Unknown codes keep the current language and
/// return `false`.
pub fn set_language(code: &str) -> bool {
    match index_of(code) {
        Some(i) => {
            CURRENT.store(i, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

/// Current language.
pub fn language() -> &'static Language {
    &LANGUAGES[CURRENT.load(Ordering::Relaxed)]
}

/// Language of the operating system (`SOLACE_LANG` overrides it), or English
/// when it is not one of [`LANGUAGES`].
pub fn system_language() -> &'static Language {
    let wanted = std::env::var("SOLACE_LANG").ok().filter(|v| !v.trim().is_empty()).or_else(sys_locale::get_locale);
    wanted.as_deref().and_then(find).unwrap_or(&LANGUAGES[0])
}

/// Text of `key` in `lang`, falling back to English, then to the key itself.
pub fn lookup(lang: &Language, key: &'static str) -> &'static str {
    let all = catalogs();
    let idx = LANGUAGES.iter().position(|l| l.code == lang.code).unwrap_or(0);
    all[idx].get(key).or_else(|| all[0].get(key)).map(String::as_str).unwrap_or(key)
}

/// Text of `key` in the current language.
pub fn t(key: &'static str) -> &'static str {
    lookup(language(), key)
}

/// Text of `key` in the current language with `{name}` placeholders filled.
pub fn tf(key: &'static str, args: &[(&str, &dyn Display)]) -> String {
    format_text(t(key), args)
}

/// Fill `{name}` placeholders; `{{` and `}}` are literal braces. Unknown
/// placeholders are kept as written.
pub fn format_text(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(pos) = rest.find(['{', '}']) {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
        } else if let (true, Some(end)) = (tail.starts_with('{'), tail.find('}')) {
            let name = &tail[1..end];
            match args.iter().find(|(n, _)| *n == name) {
                Some((_, v)) => out.push_str(&v.to_string()),
                None => out.push_str(&tail[..=end]),
            }
            rest = &tail[end + 1..];
        } else {
            out.push_str(&tail[..1]);
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// `tr!("menu.file")` or `tr!("app.saved", path = p.display())`.
#[macro_export]
macro_rules! tr {
    ($key:literal) => {
        $crate::t($key)
    };
    ($key:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::tf($key, &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    fn placeholders(text: &str) -> BTreeSet<String> {
        let unescaped = text.replace("{{", "").replace("}}", "");
        regex::Regex::new(r"\{([A-Za-z_][A-Za-z0-9_]*)\}")
            .unwrap()
            .captures_iter(&unescaped)
            .map(|c| c[1].to_string())
            .collect()
    }

    #[test]
    fn formats_named_placeholders() {
        assert_eq!(format_text("Saved {path} ({n})", &[("path", &"a.json"), ("n", &3)]), "Saved a.json (3)");
        assert_eq!(format_text("${{{key}}} = time key", &[("key", &"TimeKey")]), "${TimeKey} = time key");
        assert_eq!(format_text("{missing} {", &[]), "{missing} {");
        assert_eq!(format_text("탭 {n}개", &[("n", &2)]), "탭 2개");
    }

    #[test]
    fn language_codes_resolve() {
        assert_eq!(find("ko-KR").unwrap().code, "ko");
        assert_eq!(find("ko_KR.UTF-8").unwrap().code, "ko");
        assert_eq!(find("EN-us").unwrap().code, "en");
        assert!(find("fr").is_none());
        assert_eq!(lookup(&LANGUAGES[1], "menu.file"), "파일");
        assert_eq!(lookup(&LANGUAGES[0], "menu.file"), "File");
        assert_eq!(lookup(&LANGUAGES[1], "no.such.key"), "no.such.key");
    }

    /// Every catalog has exactly the English keys, with the same placeholders.
    #[test]
    fn catalogs_match_the_reference() {
        let all = catalogs();
        let reference = &all[0];
        for (lang, catalog) in LANGUAGES.iter().zip(all).skip(1) {
            let missing: Vec<_> = reference.keys().filter(|k| !catalog.contains_key(*k)).collect();
            let extra: Vec<_> = catalog.keys().filter(|k| !reference.contains_key(*k)).collect();
            assert!(missing.is_empty() && extra.is_empty(), "{}: missing {missing:?}, extra {extra:?}", lang.code);
            for (key, en) in reference {
                assert_eq!(placeholders(en), placeholders(&catalog[key]), "{}: placeholders of `{key}`", lang.code);
                assert!(!catalog[key].trim().is_empty(), "{}: `{key}` is empty", lang.code);
            }
        }
    }

    /// Every `tr!("…")` / `t("…")` key used in the workspace exists in the
    /// reference catalog, and its placeholders are the arguments passed.
    #[test]
    fn keys_used_in_code_exist() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let call = regex::Regex::new(r#"(?:\btr!|\bt)\(\s*"([a-z0-9_]+(?:\.[a-z0-9_]+)+)""#).unwrap();
        let arg = regex::Regex::new(r"^\s*([a-z_][a-z0-9_]*)\s*=[^=]").unwrap();
        let reference = &catalogs()[0];
        let mut used = 0;
        let mut files = Vec::new();
        for dir in ["apps", "crates"] {
            collect_rs(&root.join(dir), &mut files);
        }
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            for c in call.captures_iter(&text) {
                let key = &c[1];
                used += 1;
                let Some(en) = reference.get(key) else { panic!("{}: unknown key `{key}`", file.display()) };
                // Without arguments the text is used as written.
                let args = top_level_args(&text[c.get(0).unwrap().end()..]);
                if !args.is_empty() {
                    let passed: BTreeSet<String> =
                        args.iter().filter_map(|a| arg.captures(a)).map(|a| a[1].to_string()).collect();
                    assert_eq!(placeholders(en), passed, "{}: arguments of `{key}`", file.display());
                }
            }
        }
        assert!(used > 100, "only {used} lookups found; is the scan broken?");
    }

    /// Arguments after the key up to the call's closing parenthesis, split at
    /// top-level commas (nested calls and string literals are skipped).
    fn top_level_args(rest: &str) -> Vec<String> {
        let (mut depth, mut in_str, mut escaped) = (0usize, false, false);
        let mut args = Vec::new();
        let mut current = String::new();
        for ch in rest.chars() {
            if in_str {
                current.push(ch);
                match ch {
                    _ if escaped => escaped = false,
                    '\\' => escaped = true,
                    '"' => in_str = false,
                    _ => {}
                }
                continue;
            }
            match ch {
                '"' => in_str = true,
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' if depth == 0 => break,
                ')' | ']' | '}' => depth -= 1,
                ',' if depth == 0 => {
                    args.push(std::mem::take(&mut current));
                    continue;
                }
                _ => {}
            }
            current.push(ch);
        }
        args.push(current);
        args.into_iter().filter(|a| !a.trim().is_empty()).collect()
    }

    fn collect_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() && path.file_name().is_some_and(|n| n != "target") {
                collect_rs(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
}
