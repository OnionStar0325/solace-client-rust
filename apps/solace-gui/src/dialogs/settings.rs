//! File > Settings: create or edit connectioninfo.json (connections,
//! general options, collector presets).
//!
//! The editor works on the file as written (`AppConfig::load_raw`), so
//! saving does not copy inherited values (TimeKeyVariable, ExcludePatterns)
//! into every profile.

use std::path::{Path, PathBuf};

use eframe::egui::{self, RichText};
use solace_core::{paths, AppConfig, CollectorConfig, ConnectionInfo, ExcludeFilter, ReconnectConfig};
use solace_engine::collect::{compile_patterns, CollectFormat};

use crate::{theme, widgets};
use solace_i18n::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Connections,
    General,
    Collectors,
}

pub enum SettingsAction {
    None,
    /// Write `config` to `path`. `original` is the file content the edit
    /// started from (to find which open connections changed).
    Save { path: PathBuf, config: Box<AppConfig>, original: Box<AppConfig> },
}

/// How an open tab's profile is affected by a settings change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabChange {
    /// Connection details changed: the tab must reconnect with them.
    Modified(Box<ConnectionInfo>),
    /// The profile was deleted (or renamed): the tab is closed.
    Removed,
}

/// Open tabs (by alias) whose profile differs between `original` and
/// `edited`. Both are compared after normalization, so a change of an
/// inherited global value (e.g. ExcludePatterns) counts too. Tabs opened
/// with ad-hoc settings (alias not in `original`) are not affected.
pub fn affected_tabs(original: &AppConfig, edited: &AppConfig, open_aliases: &[String]) -> Vec<(String, TabChange)> {
    let before = original.normalized();
    let after = edited.normalized();
    let mut out = Vec::new();
    for alias in open_aliases {
        let Some(old) = before.connections.iter().find(|c| &c.alias == alias) else { continue };
        match after.connections.iter().find(|c| &c.alias == alias) {
            None => out.push((alias.clone(), TabChange::Removed)),
            Some(new) if new != old => out.push((alias.clone(), TabChange::Modified(Box::new(new.clone())))),
            Some(_) => {}
        }
    }
    out
}

/// Problems that block saving.
pub fn validate(cfg: &AppConfig) -> Vec<String> {
    let mut errors = Vec::new();
    for (i, c) in cfg.connections.iter().enumerate() {
        let label = if c.alias.trim().is_empty() { tr!("settings.connection_n", n = i + 1) } else { c.alias.clone() };
        if c.alias.trim().is_empty() {
            errors.push(tr!("settings.alias_empty", label = label));
        } else if cfg.connections.iter().filter(|o| o.alias.trim() == c.alias.trim()).count() > 1 {
            errors.push(tr!("settings.alias_duplicate", label = label));
        }
        if c.host_name.trim().is_empty() {
            errors.push(tr!("settings.host_empty", label = label));
        } else if let Err(e) = c.hosts() {
            errors.push(format!("{label}: {e:#}"));
        }
        if let Err(e) = c.semp_hosts() {
            errors.push(format!("{label}: {e:#}"));
        }
        if let Some(Err(e)) = c.reconnect.as_ref().map(ReconnectConfig::validate) {
            errors.push(format!("{label}: {e:#}"));
        }
        if let Err(e) = ExcludeFilter::new(&non_empty(c.exclude_patterns())) {
            errors.push(format!("{label}: {e:#}"));
        }
    }
    if let Err(e) = ExcludeFilter::new(&non_empty(&cfg.exclude_patterns)) {
        errors.push(tr!("settings.global_exclude", error = format!("{e:#}")));
    }
    for (i, c) in cfg.collectors.iter().enumerate() {
        let label = if c.name.trim().is_empty() {
            tr!("settings.collector_n", n = i + 1)
        } else {
            tr!("settings.collector_named", name = c.name)
        };
        if c.name.trim().is_empty() {
            errors.push(tr!("settings.name_empty", label = label));
        } else if cfg.collectors.iter().filter(|o| o.name.trim().eq_ignore_ascii_case(c.name.trim())).count() > 1 {
            errors.push(tr!("settings.name_duplicate", label = label));
        }
        if let Err(e) = compile_patterns(&c.patterns) {
            errors.push(format!("{label}: {e:#}"));
        }
        if c.output.trim().is_empty() {
            errors.push(tr!("settings.output_empty", label = label));
        }
        if let Err(e) = CollectFormat::resolve(c) {
            errors.push(format!("{label}: {e:#}"));
        }
    }
    errors
}

fn non_empty(v: &[String]) -> Vec<String> {
    v.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).map(str::to_string).collect()
}

/// Trim list fields edited as multi-line text before saving.
fn cleaned(mut cfg: AppConfig) -> AppConfig {
    cfg.exclude_patterns = non_empty(&cfg.exclude_patterns);
    for c in &mut cfg.connections {
        c.alias = c.alias.trim().to_string();
        c.exclude_patterns = c.exclude_patterns.take().map(|v| non_empty(&v)).filter(|v| !v.is_empty());
        c.time_key_variable = c.time_key_variable.take().filter(|v| !v.trim().is_empty());
    }
    for c in &mut cfg.collectors {
        c.name = c.name.trim().to_string();
        c.patterns = non_empty(&c.patterns);
        c.table = c.table.take().filter(|t| !t.trim().is_empty());
        c.format = c.format.take().filter(|f| !f.trim().is_empty());
    }
    cfg.time_key_variable = cfg.time_key_variable.take().filter(|v| !v.trim().is_empty());
    cfg.solclient_library = cfg.solclient_library.take().filter(|v| !v.trim().is_empty());
    cfg.spool_dir = cfg.spool_dir.take().filter(|v| !v.trim().is_empty());
    cfg
}

pub struct SettingsDialog {
    pub open: bool,
    path: String,
    exists: bool,
    load_error: Option<String>,
    original: AppConfig,
    draft: AppConfig,
    section: Section,
    conn: usize,
    collector: usize,
    show_password: bool,
}

impl Default for SettingsDialog {
    fn default() -> Self {
        Self {
            open: false,
            path: String::new(),
            exists: false,
            load_error: None,
            original: AppConfig::default(),
            draft: AppConfig::default(),
            section: Section::Connections,
            conn: 0,
            collector: 0,
            show_password: false,
        }
    }
}

impl SettingsDialog {
    /// Open on `path` (the active configuration) or, without one, on a new
    /// file in the per-user config directory.
    pub fn open(&mut self, path: Option<&Path>) {
        let path = path
            .map(Path::to_path_buf)
            .or_else(|| paths::user_config_dir().map(|d| d.join(paths::CONNECTION_FILE)))
            .unwrap_or_else(|| PathBuf::from(paths::CONNECTION_FILE));
        self.path = path.display().to_string();
        self.reload();
        self.open = true;
    }

    fn reload(&mut self) {
        let path = PathBuf::from(&self.path);
        self.exists = path.is_file();
        self.load_error = None;
        self.original = if self.exists {
            match AppConfig::load_raw(&path) {
                Ok(c) => c,
                Err(e) => {
                    self.load_error = Some(format!("{e:#}"));
                    AppConfig::default()
                }
            }
        } else {
            AppConfig::default()
        };
        self.draft = self.original.clone();
        self.conn = 0;
        self.collector = 0;
    }

    pub fn show(&mut self, ctx: &egui::Context) -> SettingsAction {
        if !self.open {
            return SettingsAction::None;
        }
        let mut action = SettingsAction::None;
        let mut open = self.open;
        egui::Window::new(tr!("settings.title"))
            .id(egui::Id::new("settings-dialog"))
            .open(&mut open)
            .collapsible(false)
            .default_size([760.0, 560.0])
            .show(ctx, |ui| {
                let p = theme::palette(ui);
                ui.horizontal(|ui| {
                    widgets::caption(ui, tr!("field.file"));
                    ui.add(egui::TextEdit::singleline(&mut self.path).desired_width(520.0));
                    if ui.button(tr!("settings.load")).on_hover_text(tr!("settings.load_hover")).clicked() {
                        self.reload();
                    }
                });
                if let Some(e) = &self.load_error {
                    ui.label(RichText::new(e).small().color(p.err));
                } else if !self.exists {
                    ui.label(RichText::new(tr!("settings.not_exists")).small().color(p.warn));
                }
                ui.add_space(4.0);
                widgets::segmented(
                    ui,
                    &mut self.section,
                    &[
                        (Section::Connections, tr!("settings.connections")),
                        (Section::General, tr!("settings.general")),
                        (Section::Collectors, tr!("settings.collectors")),
                    ],
                );
                ui.separator();
                egui::ScrollArea::vertical().max_height(ui.available_height() - 90.0).auto_shrink([false, false]).show(ui, |ui| {
                    match self.section {
                        Section::Connections => self.connections_ui(ui),
                        Section::General => self.general_ui(ui),
                        Section::Collectors => self.collectors_ui(ui),
                    }
                });
                ui.separator();
                let errors = validate(&cleaned(self.draft.clone()));
                for e in errors.iter().take(4) {
                    ui.label(RichText::new(e).small().color(p.warn));
                }
                if errors.len() > 4 {
                    ui.label(RichText::new(tr!("settings.more", n = errors.len() - 4)).small().color(p.warn));
                }
                let dirty = self.draft != self.original || !self.exists;
                ui.horizontal(|ui| {
                    if widgets::primary(ui, if self.exists { tr!("settings.save") } else { tr!("settings.create") }, errors.is_empty() && dirty).clicked() {
                        action = SettingsAction::Save {
                            path: PathBuf::from(self.path.trim()),
                            config: Box::new(cleaned(self.draft.clone())),
                            original: Box::new(self.original.clone()),
                        };
                    }
                    if widgets::button(ui, tr!("settings.revert"), self.draft != self.original).clicked() {
                        self.draft = self.original.clone();
                    }
                    ui.label(
                        RichText::new(tr!("settings.apply_note")).small().color(p.text_dim),
                    );
                });
            });
        self.open = open;
        action
    }

    /// The save went through: the edited content is now the file content.
    pub fn saved(&mut self, config: &AppConfig) {
        self.original = config.clone();
        self.draft = config.clone();
        self.exists = true;
    }

    fn connections_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(180.0);
                for (i, c) in self.draft.connections.iter().enumerate() {
                    let label = if c.alias.is_empty() { tr!("settings.unnamed", n = i + 1) } else { c.alias.clone() };
                    if ui.selectable_label(i == self.conn, label).clicked() {
                        self.conn = i;
                    }
                }
                ui.horizontal(|ui| {
                    if ui.button(tr!("common.add")).clicked() {
                        self.draft.connections.push(ConnectionInfo {
                            alias: unique_name("New", self.draft.connections.iter().map(|c| c.alias.as_str())),
                            vpn_name: "default".into(),
                            ..Default::default()
                        });
                        self.conn = self.draft.connections.len() - 1;
                    }
                    if ui.add_enabled(self.conn < self.draft.connections.len(), egui::Button::new(tr!("common.copy"))).clicked() {
                        let mut c = self.draft.connections[self.conn].clone();
                        c.alias = unique_name(&c.alias, self.draft.connections.iter().map(|c| c.alias.as_str()));
                        self.draft.connections.push(c);
                        self.conn = self.draft.connections.len() - 1;
                    }
                    if ui.add_enabled(self.conn < self.draft.connections.len(), egui::Button::new(tr!("common.delete"))).clicked() {
                        self.draft.connections.remove(self.conn);
                        self.conn = self.conn.saturating_sub(1);
                    }
                });
            });
            ui.separator();
            let global_reconnect = self.draft.reconnect;
            let show_password = &mut self.show_password;
            let Some(c) = self.draft.connections.get_mut(self.conn) else {
                ui.label(tr!("settings.no_connection"));
                return;
            };
            egui::Grid::new("settings-conn").num_columns(2).spacing([theme::GAP, theme::ROW_PAD]).show(ui, |ui| {
                text_row(ui, tr!("field.alias"), &mut c.alias, tr!("hint.alias"));
                text_row(ui, tr!("field.host"), &mut c.host_name, tr!("hint.hosts"));
                text_row(ui, tr!("field.vpn"), &mut c.vpn_name, "default");
                text_row(ui, tr!("field.user"), &mut c.user_name, "");
                widgets::caption(ui, tr!("field.password"));
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut c.password).password(!*show_password).desired_width(300.0));
                        ui.checkbox(show_password, tr!("common.show"));
                    });
                    ui.label(
                        RichText::new(tr!("settings.password_plain")).small().color(theme::palette(ui).text_dim),
                    );
                });
                ui.end_row();
                text_row(ui, tr!("field.queue"), &mut c.queue_name, tr!("hint.queue"));
                text_row(ui, tr!("field.reply_queue"), &mut c.reply_queue_name, "");
                text_row(ui, tr!("field.semp_host"), &mut c.semp_host_name, tr!("hint.semp_hosts"));
                opt_text_row(ui, tr!("field.time_key"), &mut c.time_key_variable, tr!("hint.inherits_general"));
                widgets::caption(ui, tr!("field.exclude"));
                let mut list = c.exclude_patterns.clone().unwrap_or_default();
                if lines_edit(ui, &mut list, tr!("hint.exclude_profile")) {
                    c.exclude_patterns = Some(list);
                }
                ui.end_row();
                widgets::caption(ui, tr!("field.reconnect"));
                let mut own = c.reconnect.is_some();
                if ui.checkbox(&mut own, tr!("settings.reconnect_override")).changed() {
                    c.reconnect = own.then_some(global_reconnect);
                }
                ui.end_row();
                if let Some(r) = c.reconnect.as_mut() {
                    reconnect_rows(ui, r);
                }
            });
        });
    }

    fn general_ui(&mut self, ui: &mut egui::Ui) {
        let d = &mut self.draft;
        egui::Grid::new("settings-general").num_columns(2).spacing([theme::GAP, theme::ROW_PAD]).show(ui, |ui| {
            opt_text_row(ui, tr!("field.time_key_variable"), &mut d.time_key_variable, tr!("hint.time_key"));
            widgets::caption(ui, tr!("field.exclude_patterns"));
            lines_edit(ui, &mut d.exclude_patterns, tr!("hint.exclude_global"));
            ui.end_row();
            num_row(ui, tr!("field.max_records"), &mut d.max_records, 100..=10_000_000);
            num_row(ui, tr!("field.reply_timeout"), &mut d.reply_timeout_ms, 100..=600_000);
            num_row(ui, tr!("field.request_timeout"), &mut d.request_timeout_ms, 100..=600_000);
            opt_text_row(ui, tr!("field.solclient_library"), &mut d.solclient_library, tr!("hint.solclient_library"));
            widgets::caption(ui, tr!("field.browse_spool"));
            ui.checkbox(&mut d.spool_enabled, tr!("settings.spool_enabled"));
            ui.end_row();
            opt_text_row(ui, tr!("field.spool_dir"), &mut d.spool_dir, tr!("hint.spool_dir"));
            num_row(ui, tr!("field.spool_max"), &mut d.spool_max_mb, 1..=1_000_000);
            num_row(ui, tr!("field.spool_segment"), &mut d.spool_segment_mb, 1..=4_096);
            num_row(ui, tr!("field.hot_window"), &mut d.hot_max_mb, 1..=65_536);
            widgets::caption(ui, tr!("field.reconnect"));
            ui.label(RichText::new(tr!("settings.reconnect_note")).small().color(theme::palette(ui).text_dim));
            ui.end_row();
            reconnect_rows(ui, &mut d.reconnect);
        });
    }

    fn collectors_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(180.0);
                for (i, c) in self.draft.collectors.iter().enumerate() {
                    let label = if c.name.is_empty() { tr!("settings.unnamed", n = i + 1) } else { c.name.clone() };
                    if ui.selectable_label(i == self.collector, label).clicked() {
                        self.collector = i;
                    }
                }
                ui.horizontal(|ui| {
                    if ui.button(tr!("common.add")).clicked() {
                        self.draft.collectors.push(CollectorConfig {
                            name: unique_name("collector", self.draft.collectors.iter().map(|c| c.name.as_str())),
                            ..Default::default()
                        });
                        self.collector = self.draft.collectors.len() - 1;
                    }
                    if ui.add_enabled(self.collector < self.draft.collectors.len(), egui::Button::new(tr!("common.delete"))).clicked() {
                        self.draft.collectors.remove(self.collector);
                        self.collector = self.collector.saturating_sub(1);
                    }
                });
            });
            ui.separator();
            let Some(c) = self.draft.collectors.get_mut(self.collector) else {
                ui.label(tr!("settings.no_collector"));
                return;
            };
            egui::Grid::new("settings-collector").num_columns(2).spacing([theme::GAP, theme::ROW_PAD]).show(ui, |ui| {
                text_row(ui, tr!("field.name"), &mut c.name, "");
                widgets::caption(ui, tr!("field.patterns"));
                lines_edit(ui, &mut c.patterns, tr!("hint.patterns"));
                ui.end_row();
                text_row(ui, tr!("field.output"), &mut c.output, tr!("hint.output"));
                opt_text_row(ui, tr!("field.format"), &mut c.format, tr!("hint.format"));
                opt_text_row(ui, tr!("field.table"), &mut c.table, tr!("hint.table"));
            });
        });
    }
}

fn text_row(ui: &mut egui::Ui, label: &str, v: &mut String, hint: &str) {
    widgets::caption(ui, label);
    ui.add(egui::TextEdit::singleline(v).desired_width(360.0).hint_text(hint));
    ui.end_row();
}

fn opt_text_row(ui: &mut egui::Ui, label: &str, v: &mut Option<String>, hint: &str) {
    widgets::caption(ui, label);
    let mut text = v.clone().unwrap_or_default();
    if ui.add(egui::TextEdit::singleline(&mut text).desired_width(360.0).hint_text(hint)).changed() {
        *v = (!text.is_empty()).then_some(text);
    }
    ui.end_row();
}

/// Connect / reconnect fields (`-1` = retry forever).
fn reconnect_rows(ui: &mut egui::Ui, r: &mut ReconnectConfig) {
    num_row(ui, tr!("field.connect_timeout"), &mut r.connect_timeout_ms, 100..=600_000);
    num_row(ui, tr!("field.connect_retries"), &mut r.connect_retries, -1..=10_000);
    num_row(ui, tr!("field.connect_retries_per_host"), &mut r.connect_retries_per_host, -1..=10_000);
    num_row(ui, tr!("field.reconnect_retries"), &mut r.reconnect_retries, -1..=10_000);
    num_row(ui, tr!("field.reconnect_wait"), &mut r.reconnect_retry_wait_ms, 0..=600_000);
}

fn num_row<T: egui::emath::Numeric>(ui: &mut egui::Ui, label: &str, v: &mut T, range: std::ops::RangeInclusive<T>) {
    widgets::caption(ui, label);
    ui.add(egui::DragValue::new(v).range(range));
    ui.end_row();
}

/// Edit a list as one item per line. Empty lines are kept while editing and
/// dropped on save. Returns `true` when changed.
fn lines_edit(ui: &mut egui::Ui, list: &mut Vec<String>, hint: &str) -> bool {
    let mut text = list.join("\n");
    let changed = ui
        .add(egui::TextEdit::multiline(&mut text).code_editor().desired_rows(3).desired_width(360.0).hint_text(hint))
        .changed();
    if changed {
        *list = text.split('\n').map(str::to_string).collect();
    }
    changed
}

fn unique_name<'a>(base: &str, taken: impl Iterator<Item = &'a str> + Clone) -> String {
    if !taken.clone().any(|t| t == base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base}-{i}")).find(|n| !taken.clone().any(|t| t == n)).expect("infinite range")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(alias: &str, host: &str) -> ConnectionInfo {
        ConnectionInfo { alias: alias.into(), host_name: host.into(), vpn_name: "v".into(), user_name: "u".into(), ..Default::default() }
    }

    fn cfg(conns: Vec<ConnectionInfo>) -> AppConfig {
        AppConfig { connections: conns, ..Default::default() }
    }

    #[test]
    fn detects_modified_and_removed_open_tabs() {
        let before = cfg(vec![conn("A", "h1"), conn("B", "h2"), conn("C", "h3")]);
        let mut after = before.clone();
        after.connections[0].host_name = "h1-new".into(); // A modified
        after.connections.remove(1); // B removed
        after.connections.push(conn("D", "h4")); // new, not open
        let open = vec!["A".to_string(), "B".to_string(), "C".to_string(), "adhoc".to_string()];
        let got = affected_tabs(&before, &after, &open);
        assert_eq!(got.len(), 2);
        assert!(matches!(&got[0], (a, TabChange::Modified(c)) if a == "A" && c.host_name == "h1-new"));
        assert_eq!(got[1], ("B".to_string(), TabChange::Removed));
    }

    #[test]
    fn inherited_global_change_affects_tabs() {
        let before = cfg(vec![conn("A", "h1")]);
        let mut after = before.clone();
        after.exclude_patterns = vec!["SKIP".into()];
        let got = affected_tabs(&before, &after, &["A".to_string()]);
        assert!(matches!(&got[0].1, TabChange::Modified(c) if c.exclude_patterns() == ["SKIP"]));
        // Non-connection changes do not reset anything.
        let mut other = before.clone();
        other.max_records = 123;
        other.collectors.push(CollectorConfig { name: "x".into(), ..Default::default() });
        assert!(affected_tabs(&before, &other, &["A".to_string()]).is_empty());
    }

    #[test]
    fn validation_reports_problems() {
        let mut c = cfg(vec![conn("A", "h"), conn("A", ""), conn("", "h")]);
        c.connections[0].exclude_patterns = Some(vec!["(".into()]);
        c.collectors.push(CollectorConfig { name: "k".into(), patterns: vec![], output: "".into(), ..Default::default() });
        let errors = validate(&c).join("\n");
        for needle in ["used more than once", "host is empty", "alias is empty", "unclosed group", "at least one pattern", "output is empty"] {
            assert!(errors.contains(needle), "missing `{needle}` in:\n{errors}");
        }
        assert!(validate(&cfg(vec![conn("A", "h")])).is_empty());
    }

    #[test]
    fn cleaning_drops_blank_lines() {
        let mut c = cfg(vec![conn("A", "h")]);
        c.exclude_patterns = vec!["x".into(), "".into(), "  ".into()];
        c.connections[0].exclude_patterns = Some(vec!["".into()]);
        let c = cleaned(c);
        assert_eq!(c.exclude_patterns, vec!["x"]);
        assert_eq!(c.connections[0].exclude_patterns, None);
        assert_eq!(unique_name("New", ["New", "New-2"].into_iter()), "New-3");
    }

    /// Every section and the empty / file-backed states render without panicking.
    #[test]
    fn renders_all_sections_headless() {
        let dir = std::env::temp_dir().join(format!("settings-render-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("connectioninfo.json");
        let mut c = cfg(vec![conn("A", "h")]);
        c.collectors.push(CollectorConfig { name: "k".into(), patterns: vec!["x".into()], output: "o.db".into(), ..Default::default() });
        c.save(&file).unwrap();

        let ctx = egui::Context::default();
        let mut d = SettingsDialog::default();
        d.open(Some(&file));
        assert!(d.exists && d.draft.connections.len() == 1);
        for section in [Section::Connections, Section::General, Section::Collectors] {
            d.section = section;
            for _ in 0..2 {
                let _ = ctx.run(egui::RawInput::default(), |ctx| {
                    assert!(matches!(d.show(ctx), SettingsAction::None));
                });
            }
        }
        // Missing file: opens empty, Save becomes Create.
        d.path = dir.join("new.json").display().to_string();
        d.reload();
        assert!(!d.exists && d.draft.connections.is_empty());
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let _ = d.show(ctx);
        });
        let _ = std::fs::remove_dir_all(dir);
    }
}
