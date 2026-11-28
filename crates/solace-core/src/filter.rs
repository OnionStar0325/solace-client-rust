//! Exclude patterns (drop matching messages) and search queries.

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

/// Case-insensitive substring search. The haystack is expected to be
/// lower-cased once at ingest time (see `Record::search_key`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchQuery {
    needle: String,
}

impl SearchQuery {
    pub fn new(text: &str) -> Self {
        Self { needle: text.trim().to_lowercase() }
    }

    pub fn is_empty(&self) -> bool {
        self.needle.is_empty()
    }

    /// The lower-cased, trimmed search text.
    pub fn needle(&self) -> &str {
        &self.needle
    }

    pub fn matches_lowercase(&self, haystack_lower: &str) -> bool {
        self.needle.is_empty() || haystack_lower.contains(&self.needle)
    }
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
    fn search_is_case_insensitive() {
        let q = SearchQuery::new("  HeLLo ");
        assert!(q.matches_lowercase("say hello world"));
        assert!(!q.matches_lowercase("bye"));
    }
}
