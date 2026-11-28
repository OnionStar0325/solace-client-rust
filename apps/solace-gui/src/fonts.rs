//! Fonts: the user's UI / message font choice (View > Font…) plus a system
//! CJK font as fallback so Korean / Japanese / Chinese text renders on every
//! OS (egui's bundled fonts have no Hangul).
//!
//! Font order per family: chosen font → egui's bundled fonts → CJK fallback,
//! so glyphs missing from the chosen font still render.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};
use serde::{Deserialize, Serialize};

pub const DEFAULT_UI_SIZE: f32 = 14.0;
pub const DEFAULT_MONO_SIZE: f32 = 13.0;
pub const MIN_SIZE: f32 = 8.0;
pub const MAX_SIZE: f32 = 32.0;

const CANDIDATES: &[(&str, u32)] = &[
    // Windows
    ("C:\\Windows\\Fonts\\malgun.ttf", 0),
    ("C:\\Windows\\Fonts\\msyh.ttc", 0),
    ("C:\\Windows\\Fonts\\msgothic.ttc", 0),
    // macOS
    ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
    ("/System/Library/Fonts/Supplemental/AppleGothic.ttf", 0),
    ("/Library/Fonts/Arial Unicode.ttf", 0),
    // Linux
    ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 1),
    ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 1),
    ("/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc", 1),
    ("/usr/share/fonts/truetype/nanum/NanumGothic.ttf", 0),
    ("/usr/share/fonts/nanum/NanumGothic.ttf", 0),
];

/// One installed font face, remembered by file so startup needs no font scan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FontChoice {
    pub family: String,
    pub path: PathBuf,
    /// Face index inside a font collection (.ttc).
    #[serde(default)]
    pub index: u32,
}

/// Per-user font settings (saved with the app state, not in connectioninfo.json).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FontSettings {
    /// Menus, buttons, labels. `None` = bundled font.
    pub ui: Option<FontChoice>,
    pub ui_size: f32,
    /// Message list, detail view, editor. `None` = bundled monospace font.
    pub mono: Option<FontChoice>,
    pub mono_size: f32,
}

impl Default for FontSettings {
    fn default() -> Self {
        Self { ui: None, ui_size: DEFAULT_UI_SIZE, mono: None, mono_size: DEFAULT_MONO_SIZE }
    }
}

impl FontSettings {
    /// Sizes inside the supported range (stored values may be edited by hand).
    pub fn sanitized(mut self) -> Self {
        let fix = |v: f32, d: f32| if v.is_finite() { v.clamp(MIN_SIZE, MAX_SIZE) } else { d };
        self.ui_size = fix(self.ui_size, DEFAULT_UI_SIZE);
        self.mono_size = fix(self.mono_size, DEFAULT_MONO_SIZE);
        self
    }
}

/// Result of [`install`].
#[derive(Debug, Default)]
pub struct Installed {
    /// A CJK fallback font was found.
    pub cjk: bool,
    /// Chosen fonts that could not be used: (family, reason).
    pub failed: Vec<(String, String)>,
}

/// Read a font face and check that it parses (egui panics on a bad font).
pub fn load_face(path: &std::path::Path, index: u32) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    ttf_parser::Face::parse(&bytes, index).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(bytes)
}

/// System CJK fallback, read once per process.
fn cjk_fallback() -> Option<&'static (String, u32, Vec<u8>)> {
    static CJK: OnceLock<Option<(String, u32, Vec<u8>)>> = OnceLock::new();
    CJK.get_or_init(|| {
        CANDIDATES.iter().find_map(|(path, index)| {
            load_face(std::path::Path::new(path), *index).ok().map(|bytes| (path.to_string(), *index, bytes))
        })
    })
    .as_ref()
}

/// Install the fonts for `settings` (call again after a change).
pub fn install(ctx: &egui::Context, settings: &FontSettings) -> Installed {
    let mut fonts = FontDefinitions::default();
    let mut result = Installed::default();
    for (choice, family, key) in [
        (&settings.ui, FontFamily::Proportional, "user-ui"),
        (&settings.mono, FontFamily::Monospace, "user-mono"),
    ] {
        let Some(choice) = choice else { continue };
        match load_face(&choice.path, choice.index) {
            Ok(bytes) => {
                let mut data = FontData::from_owned(bytes);
                data.index = choice.index;
                fonts.font_data.insert(key.into(), Arc::new(data));
                fonts.families.entry(family).or_default().insert(0, key.into());
                tracing::info!(family = %choice.family, path = %choice.path.display(), "font installed");
            }
            Err(e) => {
                tracing::warn!(family = %choice.family, error = %e, "font not usable, using the default");
                result.failed.push((choice.family.clone(), e));
            }
        }
    }
    match cjk_fallback() {
        Some((path, index, bytes)) => {
            let mut data = FontData::from_static(bytes);
            data.index = *index;
            fonts.font_data.insert("cjk-fallback".into(), Arc::new(data));
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push("cjk-fallback".into());
            }
            tracing::debug!(font = %path, "CJK fallback font loaded");
            result.cjk = true;
        }
        None => tracing::warn!("no CJK font found; non-Latin text may render as boxes"),
    }
    ctx.set_fonts(fonts);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_clamped() {
        let s = FontSettings { ui_size: 100.0, mono_size: f32::NAN, ..Default::default() }.sanitized();
        assert_eq!((s.ui_size, s.mono_size), (MAX_SIZE, DEFAULT_MONO_SIZE));
    }

    /// A missing or broken font file is reported, never handed to egui.
    #[test]
    fn unusable_font_falls_back() {
        let bad = std::env::temp_dir().join(format!("not-a-font-{}.ttf", std::process::id()));
        std::fs::write(&bad, b"definitely not a font").unwrap();
        let settings = FontSettings {
            ui: Some(FontChoice { family: "Broken".into(), path: bad.clone(), index: 0 }),
            mono: Some(FontChoice { family: "Missing".into(), path: "/no/such/font.ttf".into(), index: 0 }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let installed = install(&ctx, &settings);
        assert_eq!(installed.failed.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["Broken", "Missing"]);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| ui.label("text renders"));
        });
        let _ = std::fs::remove_file(bad);
    }

    /// Real installed fonts are used for both families (Windows CI machine).
    #[cfg(windows)]
    #[test]
    fn installs_chosen_system_fonts() {
        let settings = FontSettings {
            ui: Some(FontChoice { family: "Malgun Gothic".into(), path: "C:/Windows/Fonts/malgun.ttf".into(), index: 0 }),
            mono: Some(FontChoice { family: "Consolas".into(), path: "C:/Windows/Fonts/consola.ttf".into(), index: 0 }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let installed = install(&ctx, &settings);
        assert!(installed.failed.is_empty(), "{:?}", installed.failed);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| ui.label("가나다 abc"));
        });
    }

    /// Settings saved by an older build (or edited by hand) still load.
    #[test]
    fn settings_deserialize_with_defaults() {
        let s: FontSettings = serde_json::from_str(r#"{"ui_size": 16}"#).unwrap();
        assert_eq!((s.ui, s.ui_size, s.mono_size), (None, 16.0, DEFAULT_MONO_SIZE));
    }
}
