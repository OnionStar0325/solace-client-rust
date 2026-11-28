//! Installed font families (Windows / macOS / Linux font directories),
//! scanned on a background thread for the font dialog.

use std::path::PathBuf;

use crate::fonts::FontChoice;

#[derive(Debug, Clone)]
pub struct SystemFont {
    /// Family name (English when the font has one).
    pub family: String,
    /// Other names of the family, e.g. the Korean name "맑은 고딕".
    pub local_name: Option<String>,
    pub monospace: bool,
    pub path: PathBuf,
    pub index: u32,
}

impl SystemFont {
    /// Text shown in the list.
    pub fn label(&self) -> String {
        match &self.local_name {
            Some(local) => format!("{} ({local})", self.family),
            None => self.family.clone(),
        }
    }

    /// Case-insensitive match on any name.
    pub fn matches(&self, needle: &str) -> bool {
        needle.is_empty()
            || self.family.to_lowercase().contains(needle)
            || self.local_name.as_deref().is_some_and(|l| l.to_lowercase().contains(needle))
    }

    pub fn choice(&self) -> FontChoice {
        FontChoice { family: self.family.clone(), path: self.path.clone(), index: self.index }
    }
}

/// One entry per family, using its regular face (normal style, weight
/// closest to 400), sorted by name.
pub fn scan() -> Vec<SystemFont> {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let mut best: std::collections::HashMap<String, (u16, SystemFont)> = std::collections::HashMap::new();
    for face in db.faces() {
        let path = match &face.source {
            fontdb::Source::File(p) => p.clone(),
            fontdb::Source::SharedFile(p, _) => p.clone(),
            fontdb::Source::Binary(_) => continue,
        };
        let Some((family, _)) = face.families.first() else { continue };
        // Distance from a regular upright face; lower wins.
        let mut score = face.weight.0.abs_diff(400);
        if face.style != fontdb::Style::Normal {
            score += 1000;
        }
        let local_name = face
            .families
            .iter()
            .map(|(name, _)| name)
            .find(|name| name != &family && !name.is_ascii())
            .cloned();
        let font = SystemFont {
            family: family.clone(),
            local_name,
            monospace: face.monospaced,
            path,
            index: face.index,
        };
        match best.get(family) {
            Some((s, _)) if *s <= score => {}
            _ => {
                best.insert(family.clone(), (score, font));
            }
        }
    }
    let mut fonts: Vec<SystemFont> = best.into_values().map(|(_, f)| f).collect();
    fonts.sort_by_key(|f| f.family.to_lowercase());
    fonts
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The machine running the tests has fonts, and every listed face loads.
    #[test]
    fn scans_installed_fonts() {
        let fonts = scan();
        if fonts.is_empty() {
            eprintln!("no system fonts on this machine; skipping");
            return;
        }
        let names: Vec<&str> = fonts.iter().map(|f| f.family.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort_by_key(|n| n.to_lowercase());
        assert_eq!(names, sorted, "sorted by family");
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "one entry per family");
        for f in fonts.iter().take(20) {
            crate::fonts::load_face(&f.path, f.index).unwrap_or_else(|e| panic!("{}: {e}", f.family));
        }
        if cfg!(windows) {
            let malgun = fonts.iter().find(|f| f.family == "Malgun Gothic").expect("Malgun Gothic on Windows");
            assert_eq!(malgun.local_name.as_deref(), Some("맑은 고딕"));
            assert!(fonts.iter().any(|f| f.monospace && f.family == "Consolas"));
        }
    }
}
