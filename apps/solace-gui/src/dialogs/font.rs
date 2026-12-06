//! View > Font…: UI font and message font (family + size), applied live.
//! OK keeps the change, Cancel / closing restores the fonts from before.

use std::sync::Arc;

use crossbeam_channel::{bounded, Receiver};
use eframe::egui::{self, RichText, TextStyle};
use solace_i18n::tr;

use crate::font_catalog::{self, SystemFont};
use crate::fonts::{FontChoice, FontSettings, MAX_SIZE, MIN_SIZE};
use crate::{theme, widgets};

const UI_SAMPLE: &str = "The quick brown fox jumps over the lazy dog 0123456789 · 다람쥐 헌 쳇바퀴에 타고파";
const MONO_SAMPLE: &str = "{\n  \"seq\": 1, \"type\": \"ORDER\",\n  \"name\": \"주문-0001\", \"amount\": 13.7\n}\n0O 1lI {}[]() <> == != ->";

pub enum FontAction {
    None,
    /// Show these settings now (preview, not saved yet).
    Preview(FontSettings),
    /// Keep these settings (saved with the app state).
    Commit(FontSettings),
}

#[derive(Default)]
pub struct FontDialog {
    pub open: bool,
    /// Settings when the dialog opened (Cancel restores them).
    original: FontSettings,
    draft: FontSettings,
    catalog: Option<Arc<Vec<SystemFont>>>,
    loading: Option<Receiver<Vec<SystemFont>>>,
    ui_filter: String,
    mono_filter: String,
    mono_all: bool,
}

impl FontDialog {
    pub fn open(&mut self, current: &FontSettings, ctx: &egui::Context) {
        self.open = true;
        self.original = current.clone();
        self.draft = current.clone();
        // A chosen message font that is not monospace: show all fonts so it is listed.
        self.mono_all = self.mono_all || self.is_proportional_choice();
        if self.catalog.is_none() && self.loading.is_none() {
            let (tx, rx) = bounded(1);
            self.loading = Some(rx);
            let ctx = ctx.clone();
            let spawned = std::thread::Builder::new().name("font-scan".into()).spawn(move || {
                let started = std::time::Instant::now();
                let fonts = font_catalog::scan();
                tracing::info!(families = fonts.len(), ms = started.elapsed().as_millis() as u64, "system fonts scanned");
                let _ = tx.send(fonts);
                ctx.request_repaint();
            });
            if let Err(e) = spawned {
                tracing::error!(error = %e, "cannot spawn font scan");
                self.loading = None;
                self.catalog = Some(Arc::new(Vec::new()));
            }
        }
    }

    /// Settings shown while the dialog is open (the live preview).
    pub fn shown(&self) -> Option<&FontSettings> {
        self.open.then_some(&self.draft)
    }

    fn is_proportional_choice(&self) -> bool {
        let (Some(catalog), Some(mono)) = (&self.catalog, &self.draft.mono) else { return false };
        catalog.iter().any(|f| f.family == mono.family && !f.monospace)
    }

    pub fn show(&mut self, ctx: &egui::Context) -> FontAction {
        if let Some(rx) = &self.loading {
            if let Ok(fonts) = rx.try_recv() {
                self.catalog = Some(Arc::new(fonts));
                self.loading = None;
                self.mono_all = self.mono_all || self.is_proportional_choice();
            }
        }
        if !self.open {
            return FontAction::None;
        }
        let before = self.draft.clone();
        let mut action = FontAction::None;
        let mut open = self.open;
        let mut close = None;
        egui::Window::new(tr!("font.title"))
            .id(egui::Id::new("font-dialog"))
            .open(&mut open)
            .collapsible(false)
            .default_size([760.0, 560.0])
            .show(ctx, |ui| {
                let p = theme::palette(ui);
                match &self.catalog {
                    None => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new(tr!("font.loading")).color(p.text_dim));
                        });
                    }
                    Some(c) if c.is_empty() => {
                        ui.label(RichText::new(tr!("font.none_found")).color(p.warn));
                    }
                    Some(c) => {
                        ui.label(RichText::new(tr!("font.count", n = c.len())).small().color(p.text_dim));
                    }
                }
                let catalog = self.catalog.clone().unwrap_or_default();
                ui.columns(2, |cols| {
                    font_column(
                        &mut cols[0],
                        "ui",
                        tr!("font.ui"),
                        tr!("font.ui_hint"),
                        &catalog,
                        &mut self.ui_filter,
                        None,
                        &mut self.draft.ui,
                        &mut self.draft.ui_size,
                    );
                    font_column(
                        &mut cols[1],
                        "mono",
                        tr!("font.message"),
                        tr!("font.message_hint"),
                        &catalog,
                        &mut self.mono_filter,
                        Some(&mut self.mono_all),
                        &mut self.draft.mono,
                        &mut self.draft.mono_size,
                    );
                });
                ui.separator();
                widgets::caption(ui, tr!("font.preview"));
                egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(UI_SAMPLE);
                    ui.add_space(4.0);
                    ui.label(RichText::new(MONO_SAMPLE).text_style(TextStyle::Monospace));
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if widgets::primary(ui, tr!("common.ok"), true).clicked() {
                        close = Some(true);
                    }
                    if ui.button(tr!("common.cancel")).clicked() {
                        close = Some(false);
                    }
                    if widgets::button(ui, tr!("font.reset"), self.draft != FontSettings::default()).clicked() {
                        self.draft = FontSettings::default();
                    }
                });
            });
        if !open && close.is_none() {
            close = Some(false);
        }
        match close {
            Some(ok) => action = self.finish(ok),
            None if self.draft != before => action = FontAction::Preview(self.draft.clone()),
            None => {}
        }
        action
    }

    /// OK keeps the draft; Cancel (or closing) brings the original back.
    fn finish(&mut self, ok: bool) -> FontAction {
        self.open = false;
        if ok {
            FontAction::Commit(self.draft.clone())
        } else {
            self.draft = self.original.clone();
            FontAction::Preview(self.original.clone())
        }
    }
}

/// Family list with search, plus the size. `mono_all`: message font list
/// (monospace fonts unless the toggle is on).
#[allow(clippy::too_many_arguments)]
fn font_column(
    ui: &mut egui::Ui,
    id: &str,
    title: &str,
    hint: &str,
    catalog: &[SystemFont],
    filter: &mut String,
    mono_all: Option<&mut bool>,
    choice: &mut Option<FontChoice>,
    size: &mut f32,
) {
    let p = theme::palette(ui);
    ui.label(RichText::new(title).strong());
    ui.label(RichText::new(hint).small().color(p.text_dim));
    let mut monospace_only = false;
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(filter).desired_width(200.0).hint_text(tr!("font.search")));
        if let Some(all) = mono_all {
            ui.checkbox(all, tr!("font.show_all"));
            monospace_only = !*all;
        }
    });
    let needle = filter.trim().to_lowercase();
    let rows: Vec<&SystemFont> =
        catalog.iter().filter(|f| (!monospace_only || f.monospace) && f.matches(&needle)).collect();
    let row_h = ui.text_style_height(&TextStyle::Body) + 4.0;
    egui::Frame::new().stroke(egui::Stroke::new(1.0_f32, p.border)).inner_margin(egui::Margin::same(2)).show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt(("font-list", id)).max_height(240.0).auto_shrink([false, false]).show_rows(
            ui,
            row_h,
            rows.len() + 1,
            |ui, range| {
                for i in range {
                    if i == 0 {
                        if ui.selectable_label(choice.is_none(), tr!("font.default")).clicked() {
                            *choice = None;
                        }
                        continue;
                    }
                    let font = rows[i - 1];
                    let selected = choice.as_ref().is_some_and(|c| c.family == font.family);
                    let mut label = RichText::new(font.label());
                    if font.monospace && !monospace_only {
                        label = label.italics();
                    }
                    if ui.selectable_label(selected, label).clicked() && !selected {
                        *choice = Some(font.choice());
                    }
                }
            },
        );
    });
    ui.horizontal(|ui| {
        widgets::caption(ui, tr!("font.size"));
        ui.add(egui::Slider::new(size, MIN_SIZE..=MAX_SIZE).step_by(0.5).suffix(" pt"));
    });
    if let Some(c) = choice {
        ui.label(RichText::new(c.path.display().to_string()).small().color(p.text_dim));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font(family: &str, local: Option<&str>, monospace: bool) -> SystemFont {
        SystemFont { family: family.into(), local_name: local.map(Into::into), monospace, path: "/x.ttf".into(), index: 0 }
    }

    /// Renders, previews edits live, Cancel restores and OK commits.
    #[test]
    fn preview_cancel_and_commit() {
        let ctx = egui::Context::default();
        let original = FontSettings { ui_size: 16.0, ..Default::default() };
        let mut d = FontDialog {
            catalog: Some(Arc::new(vec![font("Test Mono", Some("테스트"), true), font("Test Sans", None, false)])),
            ..Default::default()
        };
        d.open(&original, &ctx);
        let run = |d: &mut FontDialog| {
            let mut got = FontAction::None;
            let _ = ctx.run(egui::RawInput::default(), |ctx| got = d.show(ctx));
            got
        };
        assert!(matches!(run(&mut d), FontAction::None), "no change, nothing to apply");
        d.draft.ui_size = 20.0;
        assert!(matches!(run(&mut d), FontAction::None), "edits made inside show() are previewed, not external ones");
        assert!(matches!(d.finish(false), FontAction::Preview(ref s) if *s == original), "Cancel restores");
        assert_eq!(d.draft, original);

        d.open(&original, &ctx);
        d.draft.mono = Some(font("Test Mono", None, true).choice());
        assert!(matches!(d.finish(true), FontAction::Commit(ref s) if s.mono.as_ref().unwrap().family == "Test Mono"));
        assert!(!d.open);
    }

    #[test]
    fn search_matches_local_names_and_proportional_message_font_shows_all() {
        assert!(font("Malgun Gothic", Some("맑은 고딕"), false).matches("맑은"));
        assert!(font("Malgun Gothic", None, false).matches("malgun"));
        assert!(!font("Consolas", None, true).matches("gothic"));
        let mut d = FontDialog { catalog: Some(Arc::new(vec![font("Test Sans", None, false)])), ..Default::default() };
        let current = FontSettings { mono: Some(font("Test Sans", None, false).choice()), ..Default::default() };
        d.open(&current, &egui::Context::default());
        assert!(d.mono_all, "a proportional message font must stay visible in the list");
    }
}
