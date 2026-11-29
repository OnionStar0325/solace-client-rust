//! Collection filter editor (Browse mode): regex patterns + output file.

use eframe::egui::{self, RichText};
use solace_core::CollectorConfig;
use solace_engine::collect::{compile_patterns, CollectFormat, DEFAULT_TABLE};

use crate::{theme, widgets};
use solace_i18n::tr;

pub enum CollectAction {
    None,
    /// Start (or replace) collecting with this filter.
    Apply(CollectorConfig),
    /// Stop collecting.
    Disable,
    /// Add or replace (by name) the preset in connectioninfo.json.
    SavePreset(CollectorConfig),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormatChoice {
    Auto,
    Jsonl,
    Sqlite,
}

pub struct CollectDialog {
    id: egui::Id,
    pub open: bool,
    name: String,
    patterns: String,
    output: String,
    format: FormatChoice,
    table: String,
}

impl CollectDialog {
    pub fn new(id: egui::Id) -> Self {
        Self {
            id,
            open: false,
            name: "collector".into(),
            patterns: String::new(),
            output: String::new(),
            format: FormatChoice::Auto,
            table: DEFAULT_TABLE.into(),
        }
    }

    pub fn load(&mut self, cfg: &CollectorConfig) {
        self.name = cfg.name.clone();
        self.patterns = cfg.patterns.join("\n");
        self.output = cfg.output.clone();
        self.format = match cfg.format.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("jsonl" | "json" | "ndjson") => FormatChoice::Jsonl,
            Some("sqlite" | "sqlite3" | "db") => FormatChoice::Sqlite,
            _ => FormatChoice::Auto,
        };
        self.table = cfg.table.clone().unwrap_or_else(|| DEFAULT_TABLE.into());
    }

    fn draft(&self) -> CollectorConfig {
        CollectorConfig {
            name: self.name.trim().to_string(),
            patterns: self.patterns.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect(),
            output: self.output.trim().to_string(),
            format: match self.format {
                FormatChoice::Auto => None,
                FormatChoice::Jsonl => Some("jsonl".into()),
                FormatChoice::Sqlite => Some("sqlite".into()),
            },
            table: (self.table.trim() != DEFAULT_TABLE && !self.table.trim().is_empty()).then(|| self.table.trim().to_string()),
        }
    }

    /// Error text when the draft cannot be used.
    fn validate(cfg: &CollectorConfig) -> Result<CollectFormat, String> {
        if cfg.name.is_empty() {
            return Err(tr!("collect.name_empty").into());
        }
        compile_patterns(&cfg.patterns).map_err(|e| format!("{e:#}"))?;
        if cfg.output.is_empty() {
            return Err(tr!("collect.output_empty").into());
        }
        CollectFormat::resolve(cfg).map_err(|e| format!("{e:#}"))
    }

    pub fn show(&mut self, ctx: &egui::Context, title: &str, presets: &[CollectorConfig], active: bool) -> CollectAction {
        if !self.open {
            return CollectAction::None;
        }
        let mut action = CollectAction::None;
        let mut open = self.open;
        egui::Window::new(tr!("collect.title", title = title))
            .id(self.id)
            .open(&mut open)
            .collapsible(false)
            .default_width(560.0)
            .show(ctx, |ui| {
                let p = theme::palette(ui);
                ui.label(
                    RichText::new(tr!("collect.intro"))
                    .small()
                    .color(p.text_dim),
                );
                ui.add_space(4.0);
                if !presets.is_empty() {
                    ui.horizontal(|ui| {
                        widgets::caption(ui, tr!("collect.preset"));
                        egui::ComboBox::from_id_salt(self.id.with("preset")).selected_text(tr!("collect.load")).show_ui(ui, |ui| {
                            for c in presets {
                                if ui.selectable_label(false, &c.name).clicked() {
                                    self.load(c);
                                }
                            }
                        });
                    });
                }
                egui::Grid::new(self.id.with("grid")).num_columns(2).spacing([theme::GAP, theme::ROW_PAD]).show(ui, |ui| {
                    widgets::caption(ui, tr!("field.name"));
                    ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(theme::FIELD_W));
                    ui.end_row();
                    widgets::caption(ui, tr!("field.patterns"));
                    ui.add(
                        egui::TextEdit::multiline(&mut self.patterns)
                            .code_editor()
                            .desired_rows(4)
                            .desired_width(400.0)
                            .hint_text("\"type\":\\s*\"ORDER\"\n^URGENT"),
                    );
                    ui.end_row();
                    widgets::caption(ui, tr!("field.output"));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.output)
                            .desired_width(400.0)
                            .hint_text(tr!("collect.output_hint")),
                    )
                    .on_hover_text(tr!("collect.output_hover"));
                    ui.end_row();
                    widgets::caption(ui, tr!("field.format"));
                    ui.horizontal(|ui| {
                        widgets::segmented(
                            ui,
                            &mut self.format,
                            &[(FormatChoice::Auto, tr!("collect.auto")), (FormatChoice::Jsonl, "JSONL"), (FormatChoice::Sqlite, "SQLite")],
                        );
                    });
                    ui.end_row();
                    let draft = self.draft();
                    if CollectFormat::resolve(&draft).ok() == Some(CollectFormat::Sqlite) {
                        widgets::caption(ui, tr!("field.table"));
                        ui.add(egui::TextEdit::singleline(&mut self.table).desired_width(theme::FIELD_W_SHORT));
                        ui.end_row();
                    }
                });
                let draft = self.draft();
                let check = Self::validate(&draft);
                match &check {
                    Ok(fmt) => ui.label(RichText::new(format!("→ {} {}", fmt.label(), draft.output)).small().color(p.ok)),
                    Err(e) => ui.label(RichText::new(e).small().color(p.warn)),
                };
                ui.separator();
                ui.horizontal(|ui| {
                    if widgets::primary(ui, if active { tr!("collect.apply_replace") } else { tr!("collect.start") }, check.is_ok()).clicked() {
                        action = CollectAction::Apply(draft.clone());
                    }
                    if widgets::button(ui, tr!("collect.stop"), active).clicked() {
                        action = CollectAction::Disable;
                    }
                    if widgets::button(ui, tr!("collect.save_preset"), check.is_ok())
                        .on_hover_text(tr!("collect.save_preset_hover"))
                        .clicked()
                    {
                        action = CollectAction::SavePreset(draft.clone());
                    }
                });
            });
        self.open = open && !matches!(action, CollectAction::Apply(_) | CollectAction::Disable);
        action
    }
}
