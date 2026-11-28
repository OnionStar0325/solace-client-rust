//! Adds a system CJK font as fallback so Korean / Japanese / Chinese message
//! content renders on every OS (egui's bundled fonts have no Hangul).

use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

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

/// Returns `false` when no CJK font was found.
pub fn install(ctx: &egui::Context) -> bool {
    let mut fonts = FontDefinitions::default();
    let found = CANDIDATES.iter().find_map(|(path, index)| {
        std::fs::read(path).ok().map(|bytes| (path, *index, bytes))
    });
    let found = match found {
        Some((path, index, bytes)) => {
            let mut data = FontData::from_owned(bytes);
            data.index = index;
            fonts.font_data.insert("cjk-fallback".into(), Arc::new(data));
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push("cjk-fallback".into());
            }
            tracing::info!(font = %path, "CJK fallback font loaded");
            true
        }
        None => {
            tracing::warn!("no CJK font found; non-Latin text may render as boxes");
            false
        }
    };
    ctx.set_fonts(fonts);
    found
}
