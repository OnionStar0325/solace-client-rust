//! Message content helpers.

use std::borrow::Cow;
use std::io::{self, Write};
use std::sync::LazyLock;

use regex::Regex;

static ESCAPED_DQ: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?m)\\(")([\w\s\-_:\.]*)\\(")"#).unwrap());
static ESCAPED_SQ: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)\\(')([\w\s\-_]*)\\(')").unwrap());

/// Line ending of the running OS, used for every text file the app writes.
pub const LINE_ENDING: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// Convert line breaks to the OS line ending ([`LINE_ENDING`]). Existing
/// CRLF pairs are kept, so the conversion is idempotent.
pub fn to_os_newlines(text: &str) -> Cow<'_, str> {
    to_newlines(text, LINE_ENDING)
}

fn to_newlines<'a>(text: &'a str, ending: &str) -> Cow<'a, str> {
    if ending == "\n" {
        if !text.contains('\r') {
            return Cow::Borrowed(text);
        }
        return Cow::Owned(text.replace("\r\n", "\n"));
    }
    if !text.contains('\n') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut prev = '\0';
    for c in text.chars() {
        if c == '\n' && prev != '\r' {
            out.push('\r');
        }
        out.push(c);
        prev = c;
    }
    Cow::Owned(out)
}

/// `io::Write` adapter that writes `\n` as the OS line ending (log files).
pub struct OsNewlineWriter<W: Write>(pub W);

impl<W: Write> Write for OsNewlineWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if LINE_ENDING == "\n" || !buf.contains(&b'\n') {
            return self.0.write_all(buf).map(|()| buf.len());
        }
        let mut out = Vec::with_capacity(buf.len() + 8);
        let mut prev = 0u8;
        for &b in buf {
            if b == b'\n' && prev != b'\r' {
                out.push(b'\r');
            }
            out.push(b);
            prev = b;
        }
        self.0.write_all(&out).map(|()| buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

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
    fn newline_conversion() {
        assert_eq!(to_newlines("a\nb\r\nc", "\r\n"), "a\r\nb\r\nc");
        assert_eq!(to_newlines("a\r\nb\nc", "\n"), "a\nb\nc");
        assert!(matches!(to_newlines("no breaks", "\r\n"), Cow::Borrowed(_)));
        let once = to_os_newlines("x\ny").into_owned();
        assert_eq!(to_os_newlines(&once), once, "idempotent");
        let mut w = OsNewlineWriter(Vec::new());
        w.write_all(b"one\ntwo\n").unwrap();
        assert_eq!(w.0, format!("one{LINE_ENDING}two{LINE_ENDING}").into_bytes());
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
