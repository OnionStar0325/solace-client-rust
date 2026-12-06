//! Exclude patterns (drop matching messages) and search queries.

use std::ops::Range;
use std::sync::Arc;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use anyhow::{Context as _, Result};
use regex::{Regex, RegexBuilder};

/// Pre-compiled `ExcludePatterns`. Build once per session, not per message.
#[derive(Debug, Clone, Default)]
pub struct ExcludeFilter {
    patterns: Vec<Regex>,
}

impl ExcludeFilter {
    pub fn new<S: AsRef<str>>(patterns: &[S]) -> Result<Self> {
        let patterns = patterns
            .iter()
            .map(|p| {
                RegexBuilder::new(p.as_ref())
                    .multi_line(true)
                    .build()
                    .with_context(|| format!("invalid exclude pattern: {}", p.as_ref()))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { patterns })
    }

    /// Like [`ExcludeFilter::new`] but skips invalid patterns, returning their errors.
    pub fn lenient<S: AsRef<str>>(patterns: &[S]) -> (Self, Vec<String>) {
        let mut ok = Vec::new();
        let mut errors = Vec::new();
        for p in patterns {
            match RegexBuilder::new(p.as_ref()).multi_line(true).build() {
                Ok(r) => ok.push(r),
                Err(e) => errors.push(format!("invalid exclude pattern `{}`: {e}", p.as_ref())),
            }
        }
        (Self { patterns: ok }, errors)
    }

    pub fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    pub fn len(&self) -> usize {
        self.patterns.len()
    }

    pub fn is_excluded(&self, content: &str) -> bool {
        self.patterns.iter().any(|r| r.is_match(content))
    }
}

/// Substring search, ASCII case-insensitive, run directly on the original
/// bytes (no lower-cased copy per record). Non-ASCII text such as Hangul has
/// no case and matches exactly.
///
/// Strategy (chosen once per query, measured on ~300 MB of JSON):
/// * needle without ASCII letters: exact SIMD `memmem`;
/// * needle with a letter-free run of >= 3 bytes (e.g. `": 7,` in
///   `"seq": 7,`): `memmem` on that anchor, then a case-insensitive check
///   around each candidate;
/// * otherwise: ASCII case-insensitive Aho-Corasick.
#[derive(Debug, Clone, Default)]
pub struct SearchQuery {
    needle: String,
    matcher: Option<Arc<Matcher>>,
}

#[derive(Debug)]
struct Matcher {
    needle: Vec<u8>,
    kind: MatchKind,
    /// Used for highlighting (all match ranges).
    ac: AhoCorasick,
}

#[derive(Debug)]
enum MatchKind {
    Exact(memchr::memmem::Finder<'static>),
    Anchored { anchor: memchr::memmem::Finder<'static>, offset: usize },
    Ac,
}

const MIN_ANCHOR: usize = 3;

impl Matcher {
    fn new(needle: &str) -> Self {
        let bytes = needle.as_bytes().to_vec();
        let ac = AhoCorasickBuilder::new()
            .ascii_case_insensitive(true)
            .build([&bytes])
            .expect("single literal pattern always builds");
        let kind = if !bytes.iter().any(u8::is_ascii_alphabetic) {
            MatchKind::Exact(memchr::memmem::Finder::new(&bytes).into_owned())
        } else {
            // Longest run without ASCII letters.
            let (mut best, mut start) = ((0, 0), None::<usize>);
            for (i, b) in bytes.iter().chain(std::iter::once(&b'a')).enumerate() {
                match (b.is_ascii_alphabetic(), start) {
                    (false, None) => start = Some(i),
                    (true, Some(s)) => {
                        if i - s > best.1 - best.0 {
                            best = (s, i);
                        }
                        start = None;
                    }
                    _ => {}
                }
            }
            if best.1 - best.0 >= MIN_ANCHOR {
                MatchKind::Anchored {
                    anchor: memchr::memmem::Finder::new(&bytes[best.0..best.1]).into_owned(),
                    offset: best.0,
                }
            } else {
                MatchKind::Ac
            }
        };
        Self { needle: bytes, kind, ac }
    }

    fn is_match(&self, hay: &[u8]) -> bool {
        match &self.kind {
            MatchKind::Exact(f) => f.find(hay).is_some(),
            MatchKind::Anchored { anchor, offset } => {
                let n = self.needle.len();
                anchor.find_iter(hay).any(|pos| {
                    pos >= *offset
                        && pos - offset + n <= hay.len()
                        && hay[pos - offset..pos - offset + n].eq_ignore_ascii_case(&self.needle)
                })
            }
            MatchKind::Ac => self.ac.is_match(hay),
        }
    }
}

impl PartialEq for SearchQuery {
    fn eq(&self, other: &Self) -> bool {
        self.needle == other.needle
    }
}

impl Eq for SearchQuery {}

impl SearchQuery {
    pub fn new(text: &str) -> Self {
        let needle = text.trim().to_string();
        let matcher = (!needle.is_empty()).then(|| Arc::new(Matcher::new(&needle)));
        Self { needle, matcher }
    }

    pub fn is_empty(&self) -> bool {
        self.matcher.is_none()
    }

    /// The trimmed search text.
    pub fn needle(&self) -> &str {
        &self.needle
    }

    /// An empty query matches everything.
    pub fn matches(&self, haystack: &[u8]) -> bool {
        self.matcher.as_ref().is_none_or(|m| m.is_match(haystack))
    }

    /// Byte ranges of all matches (for highlighting).
    pub fn find_ranges<'a>(&'a self, haystack: &'a str) -> impl Iterator<Item = Range<usize>> + 'a {
        self.matcher.iter().flat_map(move |m| m.ac.find_iter(haystack).map(|x| x.range()))
    }
}

/// Name filter of the queue lists (GUI picker, `queues --filter`).
///
/// * no wildcard: case-insensitive substring (`dev` matches `DEV/QUEUE`);
/// * `*` (any characters) / `?` (one character): case-insensitive match of
///   the whole name (`dev/*` matches `DEV/QUEUE`, not `REPLY/DEV/QUEUE`).
#[derive(Debug, Clone, Default)]
pub struct NameFilter {
    pattern: Vec<char>,
    glob: bool,
}

impl NameFilter {
    pub fn new(pattern: &str) -> Self {
        let pattern = pattern.trim().to_lowercase();
        Self { glob: pattern.contains(['*', '?']), pattern: pattern.chars().collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.pattern.is_empty()
    }

    pub fn matches(&self, name: &str) -> bool {
        if self.pattern.is_empty() {
            return true;
        }
        let name: Vec<char> = name.to_lowercase().chars().collect();
        if self.glob {
            glob_match(&self.pattern, &name)
        } else {
            name.windows(self.pattern.len()).any(|w| w == self.pattern.as_slice())
        }
    }
}

/// Wildcard match with backtracking on the last `*` (linear in practice).
fn glob_match(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some('*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == '?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp + 1;
                    t = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclude_matches_any_pattern() {
        let f = ExcludeFilter::new(&["\"TESTID\"", "^def"]).unwrap();
        assert!(f.is_excluded("{\"TESTID\": 1}"));
        assert!(f.is_excluded("abc\ndef"));
        assert!(!f.is_excluded("abc"));
    }

    #[test]
    fn lenient_reports_bad_patterns() {
        let (f, errors) = ExcludeFilter::lenient(&["(", "ok"]);
        assert_eq!(f.len(), 1);
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn search_is_ascii_case_insensitive() {
        let q = SearchQuery::new("  HeLLo ");
        assert!(q.matches(b"say hello world"));
        assert!(!q.matches(b"bye"));
        assert_eq!(q.find_ranges("HELLO hello").collect::<Vec<_>>(), vec![0..5, 6..11]);
        assert!(SearchQuery::new("상품").matches("상품-1".as_bytes()));
        assert!(SearchQuery::new("").matches(b"anything"));
    }

    #[test]
    fn strategies_agree_with_reference() {
        let hay = "{
  \"SEQ\": 7,
  \"name\": \"상품-7-1\", \"desc\": \"Lorem IPSUM\" }";
        let cases = [
            ("\"seq\": 7,", true),   // anchored on `": 7,`
            ("\"seq\": 8,", false),
            ("상품-7-", true),        // exact (no ASCII letters)
            ("상품-8-", false),
            ("lorem ipsum", true),    // Aho-Corasick (no letter-free run)
            ("ipsum dolor", false),
            ("ab", false),
            ("\": 7", true),          // starts at offset 0 of the needle
        ];
        for (needle, expected) in cases {
            let q = SearchQuery::new(needle);
            let reference = hay.to_ascii_lowercase().contains(&needle.to_ascii_lowercase());
            assert_eq!(reference, expected, "reference for {needle}");
            assert_eq!(q.matches(hay.as_bytes()), expected, "{needle}");
        }
        // Candidate anchor near the haystack start must not underflow.
        assert!(!SearchQuery::new("xx: 1,").matches(b": 1,"));
    }
    #[test]
    fn name_filter_substring_and_wildcards() {
        let names = ["DEV/QUEUE", "REPLY/DEV/QUEUE", "IT/QUEUE", "orders/kr/new", "orders/us/new"];
        let hits = |p: &str| names.iter().filter(|n| NameFilter::new(p).matches(n)).copied().collect::<Vec<_>>();
        assert_eq!(hits("dev"), ["DEV/QUEUE", "REPLY/DEV/QUEUE"], "no wildcard: substring");
        assert_eq!(hits("dev/*"), ["DEV/QUEUE"], "wildcard: whole name");
        assert_eq!(hits("*dev*"), ["DEV/QUEUE", "REPLY/DEV/QUEUE"]);
        assert_eq!(hits("*/QUEUE"), ["DEV/QUEUE", "REPLY/DEV/QUEUE", "IT/QUEUE"]);
        assert_eq!(hits("orders/??/new"), ["orders/kr/new", "orders/us/new"]);
        assert_eq!(hits("orders/*/new"), ["orders/kr/new", "orders/us/new"]);
        assert_eq!(hits("i?/queue"), ["IT/QUEUE"]);
        assert_eq!(hits("*").len(), 5);
        assert_eq!(hits("").len(), 5);
        assert!(hits("dev/?").is_empty());
        assert!(NameFilter::new("주문*").matches("주문/큐"));
    }
}
