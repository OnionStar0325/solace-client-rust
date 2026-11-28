//! Editor aliases (`aliases.yaml`): typing an alias followed by space/enter
//! replaces it with its keyword.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AliasItem {
    pub alias: String,
    pub keyword: String,
}

/// Alias table with O(1) lookup.
#[derive(Debug, Clone, Default)]
pub struct AliasList {
    items: Vec<AliasItem>,
    index: HashMap<String, usize>,
}

impl AliasList {
    pub fn new(items: Vec<AliasItem>) -> Self {
        let mut index = HashMap::with_capacity(items.len());
        for (i, item) in items.iter().enumerate() {
            // First definition wins, like the original `FirstOrDefault`.
            index.entry(item.alias.clone()).or_insert(i);
        }
        Self { items, index }
    }

    pub fn from_yaml(text: &str) -> Result<Self> {
        let items: Option<Vec<AliasItem>> = serde_yaml::from_str(text).context("invalid aliases YAML")?;
        Ok(Self::new(items.unwrap_or_default()))
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::from_yaml(&text)
    }

    pub fn items(&self) -> &[AliasItem] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, alias: &str) -> Option<&str> {
        self.index.get(alias).map(|&i| self.items[i].keyword.as_str())
    }

    /// Expand the word that ends right before the trailing whitespace at
    /// `cursor` (a char index). Returns the new text and new cursor position.
    pub fn expand_at(&self, text: &str, cursor: usize) -> Option<(String, usize)> {
        let chars: Vec<char> = text.chars().collect();
        let cursor = cursor.min(chars.len());
        let mut i = cursor;
        // Skip the trigger whitespace (space / newline) right before the cursor.
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        let end = i;
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        let start = i;
        if start == end {
            return None;
        }
        let word: String = chars[start..end].iter().collect();
        let keyword = self.get(&word)?;
        let keyword = normalize_newlines(keyword);
        let keyword_len = keyword.chars().count();

        let mut out = String::with_capacity(text.len() + keyword.len());
        out.extend(&chars[..start]);
        out.push_str(&keyword);
        out.extend(&chars[end..]);
        let new_cursor = start + keyword_len + (cursor - end);
        Some((out, new_cursor))
    }
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> AliasList {
        AliasList::from_yaml("- Alias: tst\n  Keyword: TestKeyword\n- Alias: my\n  Keyword: |\n    {\n      a: 1\n    }\n").unwrap()
    }

    #[test]
    fn expands_word_before_cursor() {
        let (text, cur) = list().expand_at("hello tst ", 10).unwrap();
        assert_eq!(text, "hello TestKeyword ");
        assert_eq!(cur, 18);
    }

    #[test]
    fn expands_multiline_keyword_in_middle() {
        let (text, cur) = list().expand_at("x my\nrest", 5).unwrap();
        assert_eq!(text, "x {\n  a: 1\n}\n\nrest");
        assert_eq!(cur, 14);
    }

    #[test]
    fn ignores_unknown_word() {
        assert!(list().expand_at("unknown ", 8).is_none());
        assert!(list().expand_at("   ", 3).is_none());
    }
}
