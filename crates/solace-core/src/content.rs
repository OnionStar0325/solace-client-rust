//! Message content helpers.

use std::sync::LazyLock;

use regex::Regex;

static ESCAPED_DQ: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)\\(")([\w\s\-_:\.]*)\\(")"#).unwrap());
static ESCAPED_SQ: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)\\(')([\w\s\-_]*)\\(')").unwrap());

/// Pretty-print JSON (key order preserved). `None` if `text` is not JSON.
pub fn pretty_json(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    serde_json::to_string_pretty(&value).ok()
}

/// Pretty JSON when possible, otherwise the input unchanged.
pub fn format_json_or_keep(text: &str) -> String {
    pretty_json(text).unwrap_or_else(|| text.to_owned())
}

/// Remove escaping around quoted words: `\"abc\"` becomes `"abc"`.
pub fn remove_escapes(text: &str) -> String {
    let step = ESCAPED_DQ.replace_all(text, "$1$2$3");
    ESCAPED_SQ.replace_all(&step, "$1$2$3").into_owned()
}

/// First line of `text`, truncated to `max_chars`, for list previews.
pub fn preview(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(text.len()) + 1);
    let mut count = 0;
    for ch in text.chars() {
        if count >= max_chars {
            out.push('…');
            break;
        }
        match ch {
            // Collapse any whitespace run (newlines + JSON indentation) to one space.
            c if c.is_whitespace() => {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                    count += 1;
                }
            }
            '\u{fffd}' => {}
            c => {
                out.push(c);
                count += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_pretty_keeps_order() {
        let out = pretty_json(r#"{"z":1,"a":[1,2]}"#).unwrap();
        assert!(out.find("\"z\"").unwrap() < out.find("\"a\"").unwrap());
        assert!(pretty_json("plain text").is_none());
    }

    #[test]
    fn removes_escapes() {
        assert_eq!(remove_escapes(r#"{\"key\": \"va lue\"}"#), r#"{"key": "va lue"}"#);
        assert_eq!(remove_escapes(r"\'x\'"), "'x'");
    }

    #[test]
    fn preview_collapses_whitespace() {
        assert_eq!(preview("{\n  \"a\": 1\n}", 100), "{ \"a\": 1 }");
        assert_eq!(preview("  lead", 100), "lead");
        assert_eq!(preview("abcdef", 3), "abc…");
    }
}
