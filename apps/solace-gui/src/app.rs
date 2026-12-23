//! Application shell: menu, tab strip, status bar, dialogs.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Key, KeyboardShortcut, Layout, Modifiers, RichText};
use solace_core::{paths, AliasList, AppConfig, CollectorConfig, ConnectionInfo};
use solace_engine::{create_connector, BackendKind, Connector, Notify};

use crate::capture::Capture;
use crate::dialogs::font::{FontAction, FontDialog};
use crate::dialogs::new_tab::{NewTabAction, NewTabDialog};
use crate::dialogs::settings::{affected_tabs, SettingsAction, SettingsDialog, TabChange};
use crate::tab::{Mode, SessionTab, Shared};
use crate::{fonts, theme, widgets, Options, StartMode};
use solace_i18n::tr;

const DARK_KEY: &str = "dark-mode";
/// Chosen UI language code; empty = follow the system.
const LANGUAGE_KEY: &str = "language";
/// UI / message font settings (View > Font…).
const FONTS_KEY: &str = "fonts";
const TOAST_TIME: Duration = Duration::from_secs(6);

struct Toast {
    text: String,
    error: bool,
    at: Instant,
}

pub struct SolaceApp {
    options: Options,
    config: AppConfig,
    config_path: Option<PathBuf>,
    aliases: AliasList,
    connector: Arc<dyn Connector>,
    backend: String,
    notify: Notify,
    tabs: Vec<SessionTab>,
    active: usize,
    next_id: u64,
    new_tab: NewTabDialog,
    dark: bool,
    /// Language chosen in View > Language (`None` = system).
    language: Option<String>,
    cjk_font: bool,
    /// Fonts in use (saved); the dialog previews changes before they are kept.
    font_settings: crate::fonts::FontSettings,
    font_dialog: FontDialog,
    toast: Option<Toast>,
    capture: Option<Capture>,
    settings: SettingsDialog,
    /// Settings save waiting for the user to confirm resetting open tabs.
    pending_save: Option<PendingSave>,
    pending_close: Option<PendingClose>,
    renaming: Option<Renaming>,
    /// Index of the tab being dragged in the tab strip.
    dragging: Option<usize>,
    /// Tab rectangles of the last frame (drop targets).
    tab_rects: Vec<egui::Rect>,
    /// Screenshot helper: close all tabs once one receives or browses.
    debug_close: bool,
}

/// Tab close waiting for the user to confirm (tabs with running flows).
struct PendingClose {
    ids: Vec<u64>,
    /// (tab name, running flows) of the busy tabs.
    busy: Vec<(String, Vec<String>)>,
}

/// Tab being renamed in place.
struct Renaming {
    id: u64,
    text: String,
    /// Focus the field on the next frame.
    focus: bool,
}

enum TabAct {
    Select(usize),
    Rename(u64),
    CommitRename,
    CancelRename,
    Close(Vec<u64>),
    /// Move the tab at `from` so it ends up at index `to`.
    Move { from: usize, to: usize },
    /// Duplicate the tab at this index (opened right after it).
    Duplicate(usize),
}

struct PendingSave {
    path: PathBuf,
    config: AppConfig,
    changes: Vec<(String, TabChange)>,
}

impl SolaceApp {
    pub fn new(cc: &eframe::CreationContext<'_>, options: Options) -> Self {
        let font_settings: crate::fonts::FontSettings =
            cc.storage.and_then(|s| eframe::get_value(s, FONTS_KEY)).unwrap_or_default();
        let font_settings = font_settings.sanitized();
        let installed = fonts::install(&cc.egui_ctx, &font_settings);
        let cjk_font = installed.cjk;
        let dark = cc.storage.and_then(|s| eframe::get_value(s, DARK_KEY)).unwrap_or(true);
        theme::apply(&cc.egui_ctx, dark, &font_settings);
        // --lang > saved choice > system language.
        let saved: Option<String> =
            cc.storage.and_then(|s| eframe::get_value::<String>(s, LANGUAGE_KEY)).filter(|c| !c.is_empty());
        // `language` is the menu choice (saved); --lang only overrides this run.
        let language = saved;
        apply_language(options.lang.as_deref().or(language.as_deref()));

        let ctx = cc.egui_ctx.clone();
        let notify: Notify = Arc::new(move || ctx.request_repaint());

        let mut app = Self {
            config: AppConfig::default(),
            config_path: None,
            aliases: AliasList::default(),
            connector: create_connector(BackendKind::Mock, None),
            backend: String::new(),
            notify,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            new_tab: NewTabDialog::default(),
            dark,
            language,
            cjk_font,
            font_settings,
            font_dialog: FontDialog::default(),
            toast: None,
            capture: Capture::from_env(),
            settings: SettingsDialog::default(),
            pending_save: None,
            pending_close: None,
            renaming: None,
            dragging: None,
            tab_rects: Vec::new(),
            debug_close: false,
            options,
        };
        app.reload_config();
        app.check_font();
        app.report_font_failures(installed.failed);
        // Spool runs left behind by crashed instances (live runs are touched constantly).
        let spool_base = solace_engine::spool::SpoolConfig::from_app(&app.config).base_dir;
        let removed = solace_engine::spool::cleanup_stale(&spool_base, Duration::from_secs(24 * 3600));
        if removed > 0 {
            tracing::info!(removed, dir = %spool_base.display(), "stale spool runs removed");
        }
        let mode = match app.options.mode {
            StartMode::Exchange => Mode::Exchange,
            StartMode::Browse => Mode::Browse,
        };
        let topics = app.options.topics.clone();
        let mut collect = Vec::new();
        for name in app.options.collect.clone() {
            match app.config.collector(&name) {
                Some(c) => collect.push(c.clone()),
                None => app.toast(tr!("app.collector_undefined", name = name), true),
            }
        }
        let mode = if topics.is_some() { Mode::Browse } else { mode };
        for alias in app.options.open.clone() {
            match app.config.find(&alias).cloned() {
                Some(info) => {
                    app.open_tab(info, mode);
                    if let (Some(t), Some(tab)) = (&topics, app.tabs.last_mut()) {
                        tab.set_browse_topics(t);
                    }
                    if !collect.is_empty() {
                        if let Some(tab) = app.tabs.last() {
                            tab.set_collectors(collect.clone());
                        }
                    }
                }
                None => app.toast(tr!("app.alias_undefined", alias = alias), true),
            }
        }
        app.debug_open(&cc.egui_ctx);
        app
    }

    /// Visual checks and manual screenshots with SOLACE_GUI_SCREENSHOT (no
    /// clicking available). `SOLACE_GUI_DEBUG_OPEN` is a comma separated list:
    /// `settings`, `confirm` (reset confirmation as if the hosts changed),
    /// `font`, `stream` (browse stream view), `light`, `new[=search]`, and for
    /// the last opened tab `collect`, `queues[=FILTER]` (picker + consumer counts),
    /// `send` (publish `SOLACE_GUI_DEBUG_BODY` to topic demo/orders/kr with
    /// Listen reply on the reply queue), `sendlist` (sample send list, sent
    /// to the profile queue), `search=TEXT`,
    /// `select` (newest message), `consume` (queue consume confirmation),
    /// `rename=TEXT` (edit the last tab name), `close` (close all tabs once a
    /// flow runs).
    fn debug_open(&mut self, ctx: &egui::Context) {
        let Ok(list) = std::env::var("SOLACE_GUI_DEBUG_OPEN") else { return };
        for token in list.split(',').map(str::trim) {
            let (what, arg) = token.split_once('=').unwrap_or((token, ""));
            self.debug_one(ctx, what, arg);
        }
    }

    fn debug_one(&mut self, ctx: &egui::Context, what: &str, arg: &str) {
        match what {
            "rename" => {
                if let Some(id) = self.tabs.last().map(|t| t.id()) {
                    self.renaming = Some(Renaming { id, text: arg.to_string(), focus: true });
                }
                return;
            }
            "close" => {
                self.debug_close = true;
                return;
            }
            _ => {}
        }
        let preset = self.config.collectors.first().cloned();
        let tab = self.tabs.last_mut();
        match (what, tab) {
            ("new", _) => {
                self.new_tab.open(&self.config);
                self.new_tab.debug_search(arg);
            }
            ("stream", _) => ctx.data_mut(|d| d.insert_persisted(crate::message_log::stream_key(), true)),
            ("font", _) => self.font_dialog.open(&self.font_settings, ctx),
            ("light", _) => {
                self.dark = false;
                theme::apply(ctx, false, &self.font_settings);
            }
            ("settings", _) => self.settings.open(self.config_path.as_deref()),
            ("collect", Some(tab)) => tab.debug_collect(preset.as_ref()),
            ("queues", Some(tab)) => tab.debug_queues(arg),
            ("send", Some(tab)) => {
                let body = std::env::var("SOLACE_GUI_DEBUG_BODY").unwrap_or_else(|_| arg.to_string());
                tab.debug_send(&body);
            }
            ("sendlist", Some(tab)) => tab.debug_send_list(),
            ("search", Some(tab)) => tab.debug_search(arg),
            ("select", Some(tab)) => tab.debug_select(),
            ("consume", Some(tab)) => tab.debug_consume(),
            ("confirm", _) => self.debug_confirm(),
            (other, _) => tracing::warn!(token = other, "unknown SOLACE_GUI_DEBUG_OPEN token"),
        }
    }

    fn debug_confirm(&mut self) {
        self.settings.open(self.config_path.as_deref());
        let original = self.config.clone();
        let mut edited = original.clone();
        for c in &mut edited.connections {
            c.host_name.push_str("-changed");
        }
        let open: Vec<String> = self.tabs.iter().map(|t| t.alias().to_string()).collect();
        let changes = affected_tabs(&original, &edited, &open);
        let path = self.config_path.clone().unwrap_or_default();
        self.pending_save = Some(PendingSave { path, config: edited, changes });
    }

    fn set_language(&mut self, code: Option<String>) {
        apply_language(code.as_deref());
        self.language = code;
        self.check_font();
    }

    /// Install `settings` (preview or kept) and re-apply the text sizes.
    fn apply_fonts(&mut self, ctx: &egui::Context, settings: &crate::fonts::FontSettings) {
        let installed = fonts::install(ctx, settings);
        theme::apply(ctx, self.dark, settings);
        self.report_font_failures(installed.failed);
    }

    fn report_font_failures(&mut self, failed: Vec<(String, String)>) {
        if let Some((name, error)) = failed.into_iter().next() {
            self.toast(tr!("font.load_failed", name = name, error = error), true);
        }
    }

    /// Hangul needs a system CJK font (egui's bundled fonts have none).
    fn check_font(&mut self) {
        if !self.cjk_font && solace_i18n::language().code == "ko" {
            self.toast(tr!("app.no_cjk_font"), true);
        }
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast { text: text.into(), error, at: Instant::now() });
    }

    fn reload_config(&mut self) {
        self.config_path = paths::resolve(self.options.config.as_deref(), paths::CONNECTION_FILE);
        if let Some(path) = self.config_path.as_ref().filter(|p| self.options.config.is_none() && paths::from_work_dir(p)) {
            tracing::warn!(
                path = %path.display(),
                "connectioninfo.json is read from the working folder; make sure you trust this folder \
                 (it can name the solClient library to load)"
            );
        }
        self.config = match &self.config_path {
            Some(path) => match AppConfig::load(path) {
                Ok(cfg) => cfg,
                Err(e) => {
                    self.toast(format!("{e:#}"), true);
                    AppConfig::default()
                }
            },
            None => AppConfig::default(),
        };
        if self.config.connections.is_empty() && self.options.mock {
            self.config.connections.push(ConnectionInfo {
                alias: "Mock".into(),
                host_name: "mock".into(),
                vpn_name: "default".into(),
                user_name: "admin".into(),
                queue_name: "DEMO/TICKER".into(),
                reply_queue_name: "REPLY/DEV/QUEUE".into(),
                exclude_patterns: Some(vec!["\"TESTID\"".into()]),
                time_key_variable: Some("TimeKey".into()),
                ..Default::default()
            });
        }
        self.aliases = match paths::resolve(self.options.aliases.as_deref(), paths::ALIAS_FILE) {
            Some(path) => AliasList::load(&path).unwrap_or_else(|e| {
                self.toast(format!("{e:#}"), true);
                AliasList::default()
            }),
            None => AliasList::default(),
        };
        let kind = if self.options.mock { BackendKind::Mock } else { BackendKind::Solclient };
        let lib = self.options.lib.clone().or_else(|| self.config.solclient_library.as_ref().map(PathBuf::from));
        self.connector = create_connector(kind, lib);
        self.backend = self.connector.describe();
    }

    fn open_tab(&mut self, info: ConnectionInfo, mode: Mode) {
        let tab = SessionTab::new(self.next_id, info, mode, self.connector.clone(), self.notify.clone(), &self.config);
        self.next_id += 1;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
    }

    fn close_tab(&mut self, idx: usize) {
        if let Some(tab) = self.tabs.get(idx) {
            let id = tab.id();
            self.request_close(vec![id]);
        }
    }

    /// Popup: open tabs are reset when their connection settings change.
    fn confirm_settings(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.pending_save else { return };
        let mut decision = None;
        let modal = egui::Modal::new(egui::Id::new("confirm-settings")).show(ctx, |ui| {
            let p = theme::palette(ui);
            ui.set_width(460.0);
            ui.heading(tr!("confirm.title"));
            ui.add_space(6.0);
            ui.label(tr!("confirm.intro"));
            for (alias, change) in &pending.changes {
                let what = match change {
                    TabChange::Modified(_) => tr!("confirm.modified"),
                    TabChange::Removed => tr!("confirm.removed"),
                };
                ui.label(RichText::new(format!("• {alias} — {what}")).color(p.warn));
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(tr!("confirm.note"))
                    .small()
                    .color(p.text_dim),
            );
            ui.separator();
            ui.horizontal(|ui| {
                if widgets::primary(ui, tr!("common.ok"), true).clicked() {
                    decision = Some(true);
                }
                if ui.button(tr!("common.cancel")).clicked() {
                    decision = Some(false);
                }
            });
        });
        if modal.should_close() && decision.is_none() {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                let p = self.pending_save.take().expect("checked above");
                self.apply_settings(p.path, p.config, p.changes);
            }
            Some(false) => {
                self.pending_save = None;
                self.toast(tr!("app.settings_not_saved"), false);
            }
            None => {}
        }
    }

    /// Write the settings file, reload it and reset / close affected tabs.
    fn apply_settings(&mut self, path: PathBuf, config: AppConfig, changes: Vec<(String, TabChange)>) {
        if let Err(e) = config.save(&path) {
            self.toast(format!("{e:#}"), true);
            return;
        }
        self.settings.saved(&config);
        self.options.config = Some(path.clone());
        self.reload_config();
        let (reset, closed) = reset_tabs(
            &mut self.tabs,
            &changes,
            &mut self.next_id,
            &self.connector,
            &self.notify,
            &self.config,
        );
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        let mut msg = tr!("app.saved", path = path.display());
        if reset > 0 {
            msg.push_str(" · ");
            msg.push_str(&tr!("app.tabs_reconnected", n = reset));
        }
        if closed > 0 {
            msg.push_str(" · ");
            msg.push_str(&tr!("app.tabs_closed", n = closed));
        }
        self.toast(msg, false);
    }

    fn save_collector(&mut self, preset: CollectorConfig) {
        self.update_config_file(|cfg| match cfg.collectors.iter_mut().find(|c| c.name.eq_ignore_ascii_case(&preset.name)) {
            Some(existing) => *existing = preset,
            None => cfg.collectors.push(preset),
        });
    }

    fn save_profile(&mut self, profile: ConnectionInfo) {
        self.update_config_file(|cfg| match cfg.connections.iter_mut().find(|c| c.alias == profile.alias) {
            Some(existing) => *existing = profile,
            None => cfg.connections.push(profile),
        });
    }

    /// Re-read connectioninfo.json, apply `change`, write it back and reload.
    fn update_config_file(&mut self, change: impl FnOnce(&mut AppConfig)) {
        let path = self
            .config_path
            .clone()
            .or_else(|| paths::user_config_dir().map(|d| d.join(paths::CONNECTION_FILE)));
        let Some(path) = path else {
            self.toast(tr!("app.no_save_location"), true);
            return;
        };
        // Re-read the file so unrelated edits made outside the app are kept.
        // Raw: keep inherited values (TimeKey, ExcludePatterns) out of the profiles.
        let mut cfg = AppConfig::load_raw(&path).unwrap_or_else(|_| self.config.clone());
        change(&mut cfg);
        match cfg.save(&path) {
            Ok(()) => {
                self.toast(tr!("app.saved", path = path.display()), false);
                self.options.config = Some(path);
                self.reload_config();
            }
            Err(e) => self.toast(format!("{e:#}"), true),
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let move_mods = Modifiers::COMMAND | Modifiers::SHIFT;
        let (new, close, find, next, move_left, move_right) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::T)),
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::W)),
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::F)),
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::CTRL, Key::Tab)),
                i.consume_shortcut(&KeyboardShortcut::new(move_mods, Key::PageUp)),
                i.consume_shortcut(&KeyboardShortcut::new(move_mods, Key::PageDown)),
            )
        });
        if move_left && self.active > 0 {
            self.active = move_tab(&mut self.tabs, self.active, self.active, self.active - 1);
        }
        if move_right && self.active + 1 < self.tabs.len() {
            self.active = move_tab(&mut self.tabs, self.active, self.active, self.active + 1);
        }
        if new {
            self.new_tab.open(&self.config);
        }
        if close {
            self.close_tab(self.active);
        }
        if find {
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.focus_search();
            }
        }
        if next && !self.tabs.is_empty() {
            self.active = (self.active + 1) % self.tabs.len();
        }
    }

    fn menu(&mut self, ui: &mut egui::Ui) {
        egui::menu::bar(ui, |ui| {
            ui.menu_button(tr!("menu.file"), |ui| {
                if ui.button(tr!("menu.new_session")).clicked() {
                    self.new_tab.open(&self.config);
                    ui.close_menu();
                }
                if ui.add_enabled(!self.tabs.is_empty(), egui::Button::new(tr!("menu.close_tab"))).clicked() {
                    self.close_tab(self.active);
                    ui.close_menu();
                }
                ui.separator();
                let label = if self.config_path.is_some() { tr!("menu.settings") } else { tr!("menu.create_settings") };
                if ui.button(label).on_hover_text(tr!("menu.settings_hover")).clicked() {
                    self.settings.open(self.config_path.as_deref());
                    ui.close_menu();
                }
                ui.separator();
                if ui.button(tr!("menu.reload")).clicked() {
                    self.reload_config();
                    self.toast(tr!("app.reloaded"), false);
                    ui.close_menu();
                }
                ui.separator();
                if ui.button(tr!("menu.quit")).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button(tr!("menu.view"), |ui| {
                if ui.radio(self.dark, tr!("menu.dark")).clicked() {
                    self.dark = true;
                    theme::apply(ui.ctx(), true, self.font_dialog.shown().unwrap_or(&self.font_settings));
                    ui.close_menu();
                }
                if ui.radio(!self.dark, tr!("menu.light")).clicked() {
                    self.dark = false;
                    theme::apply(ui.ctx(), false, self.font_dialog.shown().unwrap_or(&self.font_settings));
                    ui.close_menu();
                }
                ui.separator();
                if ui.button(tr!("menu.font")).clicked() {
                    self.font_dialog.open(&self.font_settings, ui.ctx());
                    ui.close_menu();
                }
                ui.menu_button(tr!("menu.language"), |ui| {
                    let system = solace_i18n::system_language().name;
                    if ui.radio(self.language.is_none(), tr!("menu.language_system", name = system)).clicked() {
                        self.set_language(None);
                        ui.close_menu();
                    }
                    for lang in solace_i18n::LANGUAGES {
                        if ui.radio(self.language.as_deref() == Some(lang.code), lang.name).clicked() {
                            self.set_language(Some(lang.code.to_string()));
                            ui.close_menu();
                        }
                    }
                });
            });
            ui.menu_button(tr!("menu.help"), |ui| {
                ui.label(format!("Solace Client {}", env!("CARGO_PKG_VERSION")));
                ui.label(tr!("menu.shortcuts_tabs"));
                ui.label(tr!("menu.shortcuts_edit"));
            });
        });
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        let ids: Vec<u64> = self.tabs.iter().map(|t| t.id()).collect();
        let count = ids.len();
        let mut acts = Vec::new();
        let mut rects: Vec<egui::Rect> = Vec::with_capacity(count);
        let mut drag_started = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (i, tab) in self.tabs.iter().enumerate() {
                let id = tab.id();
                let selected = i == self.active;
                let dragged = self.dragging == Some(i);
                let frame = egui::Frame::new()
                    .fill(if dragged { p.accent.gamma_multiply(0.25) } else if selected { p.bg } else { p.surface })
                    .stroke(egui::Stroke::new(1.0_f32, if selected { p.accent } else { p.border }))
                    .inner_margin(egui::Margin::symmetric(8, 3));
                // Whole tab (padding, dot) draggable / clickable: an area from
                // the last frame, registered first so the title and the close
                // button keep their own clicks.
                if let Some(rect) = self.tab_rects.get(i).copied() {
                    let bg = ui.interact(rect, egui::Id::new(("tab-bg", id)), egui::Sense::click_and_drag());
                    tab_response(&bg, i, id, count, &ids, &mut acts, &mut drag_started);
                }
                let shown = frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        // Plain (not selectable) so a drag here moves the tab.
                        ui.add(egui::Label::new(RichText::new("●").color(theme::conn_color(p, &tab.state))).selectable(false));
                        match &mut self.renaming {
                            Some(r) if r.id == id => {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut r.text)
                                        .desired_width(160.0)
                                        .hint_text(tab.default_title()),
                                );
                                if std::mem::take(&mut r.focus) {
                                    resp.request_focus();
                                }
                                if ui.input(|i| i.key_pressed(Key::Escape)) {
                                    acts.push(TabAct::CancelRename);
                                } else if resp.lost_focus() {
                                    acts.push(TabAct::CommitRename);
                                }
                            }
                            _ => {
                                let title = RichText::new(tab.title()).color(if selected { p.text } else { p.text_dim });
                                // Not selectable: dragging the name moves the tab
                                // instead of selecting its text.
                                let resp = ui
                                    .add(egui::Label::new(title).selectable(false).sense(egui::Sense::click_and_drag()))
                                    .on_hover_text(tr!("tabs.hover"));
                                tab_response(&resp, i, id, count, &ids, &mut acts, &mut drag_started);
                            }
                        }
                        if close_button(ui, p).on_hover_text(tr!("app.close_tab")).clicked() {
                            acts.push(TabAct::Close(vec![id]));
                        }
                    });
                });
                rects.push(shown.response.rect);
            }
            if ui.button("+").on_hover_text(tr!("app.new_tab")).clicked() {
                self.new_tab.open(&self.config);
            }
        });
        self.tab_rects = rects.clone();
        if let Some(i) = drag_started {
            self.dragging = Some(i);
        }
        if let Some(from) = self.dragging.filter(|&f| f < rects.len()) {
            let pointer = ui.ctx().pointer_latest_pos();
            let target = pointer.and_then(|pos| drop_index(&rects, pos));
            if let Some(to) = target {
                // Insertion marker: before the tab `to` (or after the last one).
                let x = if to < rects.len() { rects[to].left() - 2.0 } else { rects[rects.len() - 1].right() + 2.0 };
                let row = rects[to.min(rects.len() - 1)];
                ui.painter().vline(x, row.y_range(), egui::Stroke::new(3.0_f32, p.accent));
            }
            if !ui.ctx().input(|i| i.pointer.any_down()) {
                self.dragging = None;
                if let Some(to) = target {
                    // `to` is an insertion point; after removing `from` it shifts by one.
                    let to = if to > from { to - 1 } else { to };
                    if to != from {
                        acts.push(TabAct::Move { from, to });
                    }
                }
            }
        }
        for act in acts {
            match act {
                TabAct::Select(i) => self.active = i,
                TabAct::Move { from, to } => self.active = move_tab(&mut self.tabs, self.active, from, to),
                TabAct::Duplicate(i) => self.duplicate_tab(i),
                TabAct::Rename(id) => {
                    if let Some(tab) = self.tabs.iter().find(|t| t.id() == id) {
                        self.renaming = Some(Renaming { id, text: tab.title().to_string(), focus: true });
                    }
                }
                TabAct::CommitRename => {
                    if let Some(r) = self.renaming.take() {
                        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id() == r.id) {
                            tab.set_title(Some(r.text));
                        }
                    }
                }
                TabAct::CancelRename => self.renaming = None,
                TabAct::Close(ids) => self.request_close(ids),
            }
        }
    }

    /// Open a copy of tab `idx` right after it (flows not started) and show it.
    fn duplicate_tab(&mut self, idx: usize) {
        let Some(tab) = self.tabs.get(idx) else { return };
        let copy = tab.duplicate(self.next_id, &self.config);
        self.next_id += 1;
        self.tabs.insert(idx + 1, copy);
        self.active = idx + 1;
    }

    /// Close tabs; asks first when any of them still receives or browses.
    fn request_close(&mut self, ids: Vec<u64>) {
        let busy: Vec<(String, Vec<String>)> = self
            .tabs
            .iter()
            .filter(|t| ids.contains(&t.id()))
            .map(|t| (t.title().to_string(), t.activity()))
            .filter(|(_, activity)| !activity.is_empty())
            .collect();
        if busy.is_empty() {
            self.close_ids(&ids);
        } else {
            self.pending_close = Some(PendingClose { ids, busy });
        }
    }

    fn close_ids(&mut self, ids: &[u64]) {
        self.active = remove_tabs(&mut self.tabs, self.active, ids);
        if self.renaming.as_ref().is_some_and(|r| ids.contains(&r.id)) {
            self.renaming = None;
        }
    }

    /// Popup: tabs about to close still receive or browse.
    fn confirm_close(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.pending_close else { return };
        let mut decision = None;
        let modal = egui::Modal::new(egui::Id::new("confirm-close")).show(ctx, |ui| {
            let p = theme::palette(ui);
            ui.set_width(460.0);
            ui.heading(tr!("close.title"));
            ui.add_space(6.0);
            ui.label(tr!("close.intro"));
            for (title, activity) in &pending.busy {
                ui.label(RichText::new(format!("• {title} — {}", activity.join(", "))).color(p.warn));
            }
            ui.add_space(4.0);
            ui.label(RichText::new(tr!("close.note")).small().color(p.text_dim));
            ui.separator();
            ui.horizontal(|ui| {
                if widgets::primary(ui, tr!("common.ok"), true).clicked() {
                    decision = Some(true);
                }
                if ui.button(tr!("common.cancel")).clicked() {
                    decision = Some(false);
                }
            });
        });
        if modal.should_close() && decision.is_none() {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                let p = self.pending_close.take().expect("checked above");
                self.close_ids(&p.ids);
            }
            Some(false) => self.pending_close = None,
            None => {}
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        ui.horizontal(|ui| {
            ui.label(RichText::new(&self.backend).small().color(p.text_dim));
            ui.separator();
            let cfg = self.config_path.as_ref().map(|c| c.display().to_string()).unwrap_or_else(|| tr!("app.no_config").into());
            ui.label(RichText::new(cfg).small().color(p.text_dim));
            ui.separator();
            ui.label(RichText::new(tr!("app.tab_count", n = self.tabs.len())).small().color(p.text_dim));
            if let Some(t) = &self.toast {
                if t.at.elapsed() < TOAST_TIME {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(&t.text).small().color(if t.error { p.err } else { p.ok }));
                    });
                } else {
                    self.toast = None;
                }
            }
        });
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.22);
            ui.label(RichText::new(tr!("welcome.title")).heading().color(p.text));
            ui.label(RichText::new(tr!("welcome.hint")).color(p.text_dim));
            ui.add_space(12.0);
            let profiles: Vec<ConnectionInfo> = self.config.connections.clone();
            for info in profiles {
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - theme::LIST_HEADER_W).max(0.0) / 2.0);
                    if widgets::primary(ui, &tr!("welcome.connect", alias = info.alias), true).clicked() {
                        self.open_tab(info.clone(), Mode::Exchange);
                    }
                    if ui.button(tr!("mode.browse")).clicked() {
                        self.open_tab(info.clone(), Mode::Browse);
                    }
                    ui.label(RichText::new(&info.host_name).small().color(p.text_dim));
                });
            }
            ui.add_space(8.0);
            if ui.button(tr!("welcome.new_session")).clicked() {
                self.new_tab.open(&self.config);
            }
            if self.config_path.is_none() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(tr!(
                        "welcome.no_config",
                        dir = paths::user_config_dir().map(|p| p.display().to_string()).unwrap_or_default()
                    ))
                    .small()
                    .color(p.warn),
                );
            }
        });
    }
}

impl eframe::App for SolaceApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if let Some(capture) = &mut self.capture {
            capture.tick(ctx);
        }
        // Drain every tab (background tabs keep streaming).
        let mut more = false;
        for tab in &mut self.tabs {
            more |= tab.pump();
        }
        if more {
            ctx.request_repaint();
        }
        self.shortcuts(ctx);

        egui::TopBottomPanel::top("menu").show(ctx, |ui| self.menu(ui));
        egui::TopBottomPanel::top("tabs")
            .frame(egui::Frame::new().fill(theme::palette_for(self.dark).panel).inner_margin(egui::Margin::symmetric(6, 4)))
            .show(ctx, |ui| self.tab_strip(ui));
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| self.status_bar(ui));

        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::palette_for(self.dark).panel)).show(ctx, |ui| {
            if self.active >= self.tabs.len() {
                self.welcome(ui);
            } else {
                let shared = Shared { config: &self.config, aliases: &self.aliases };
                self.tabs[self.active].ui(ui, &shared);
            }
        });

        let mut save = Vec::new();
        for tab in &mut self.tabs {
            save.extend(tab.windows(ctx, &self.config));
        }
        for preset in save {
            self.save_collector(preset);
        }
        if let SettingsAction::Save { path, config, original } = self.settings.show(ctx) {
            let open: Vec<String> = self.tabs.iter().map(|t| t.alias().to_string()).collect();
            let changes = affected_tabs(&original, &config, &open);
            if changes.is_empty() {
                self.apply_settings(path, *config, Vec::new());
            } else {
                self.pending_save = Some(PendingSave { path, config: *config, changes });
            }
        }
        self.confirm_settings(ctx);
        if self.debug_close && self.tabs.iter().any(|t| !t.activity().is_empty()) {
            self.debug_close = false;
            let ids = self.tabs.iter().map(|t| t.id()).collect();
            self.request_close(ids);
        }
        self.confirm_close(ctx);
        match self.font_dialog.show(ctx) {
            FontAction::Preview(settings) => self.apply_fonts(ctx, &settings),
            FontAction::Commit(settings) => {
                if settings != self.font_settings {
                    self.font_settings = settings;
                    // Persist now, not only at the next autosave.
                    if let Some(storage) = frame.storage_mut() {
                        eframe::set_value(storage, FONTS_KEY, &self.font_settings);
                    }
                }
            }
            FontAction::None => {}
        }
        match self.new_tab.show(ctx, &self.config) {
            NewTabAction::Connect(info, mode) => self.open_tab(info, mode),
            NewTabAction::Save(info) => self.save_profile(info),
            NewTabAction::None => {}
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, DARK_KEY, &self.dark);
        eframe::set_value(storage, LANGUAGE_KEY, &self.language.clone().unwrap_or_default());
        eframe::set_value(storage, FONTS_KEY, &self.font_settings);
    }
}

/// Switch the UI language: `code`, or the system language for `None`.
fn apply_language(code: Option<&str>) {
    let ok = code.is_some_and(solace_i18n::set_language);
    if !ok {
        if let Some(c) = code {
            tracing::warn!(language = c, "unknown language, using the system language");
        }
        solace_i18n::set_language(solace_i18n::system_language().code);
    }
    tracing::info!(language = solace_i18n::language().code, "UI language");
}

/// Move the item at `from` to index `to`; returns where the item that was
/// at `active` is now (the active tab stays selected).
fn move_tab<T>(items: &mut Vec<T>, active: usize, from: usize, to: usize) -> usize {
    if from >= items.len() || to >= items.len() || from == to {
        return active;
    }
    let item = items.remove(from);
    items.insert(to, item);
    if active == from {
        to
    } else if from < active && to >= active {
        active - 1
    } else if from > active && to <= active {
        active + 1
    } else {
        active
    }
}

/// Insertion point (0..=len) for a tab dropped at `pos`, among the tabs of
/// the row under the pointer (the strip wraps): before the first tab whose
/// centre is right of the pointer, else after the row's last tab. Gaps,
/// the `+` button and the empty space right of the tabs count too. `None`
/// when the pointer is not on a tab row (the drop is cancelled).
fn drop_index(rects: &[egui::Rect], pos: egui::Pos2) -> Option<usize> {
    let row: Vec<usize> = (0..rects.len()).filter(|&i| rects[i].expand2(egui::vec2(0.0, 3.0)).y_range().contains(pos.y)).collect();
    let (&first, &last) = (row.first()?, row.last()?);
    Some(row.iter().copied().find(|&i| pos.x < rects[i].center().x).unwrap_or(last + 1).max(first))
}

/// Tab close button: dim `×`, red background with a white `×` on hover.
fn close_button(ui: &mut egui::Ui, p: &theme::Palette) -> egui::Response {
    let side = ui.text_style_height(&egui::TextStyle::Body) + 2.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
    let hot = resp.hovered() || resp.is_pointer_button_down_on();
    if hot {
        ui.painter().rect_filled(rect, 3.0, p.err);
    }
    let color = if hot { egui::Color32::WHITE } else { p.text_dim };
    let font = egui::TextStyle::Body.resolve(ui.style());
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, "×", font, color);
    resp
}

/// Interaction shared by a tab's background and its title: select, rename,
/// start dragging, context menu.
fn tab_response(
    resp: &egui::Response,
    i: usize,
    id: u64,
    count: usize,
    ids: &[u64],
    acts: &mut Vec<TabAct>,
    drag_started: &mut Option<usize>,
) {
    if resp.drag_started() {
        *drag_started = Some(i);
    }
    if resp.dragged() {
        resp.ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    if resp.clicked() {
        acts.push(TabAct::Select(i));
    }
    if resp.double_clicked() {
        acts.push(TabAct::Rename(id));
    }
    resp.context_menu(|ui| {
        if ui.button(tr!("tabs.rename")).clicked() {
            acts.push(TabAct::Rename(id));
            ui.close_menu();
        }
        if ui.button(tr!("tabs.duplicate")).on_hover_text(tr!("tabs.duplicate_hover")).clicked() {
            acts.push(TabAct::Duplicate(i));
            ui.close_menu();
        }
        ui.separator();
        if ui.add_enabled(i > 0, egui::Button::new(tr!("tabs.move_left"))).clicked() {
            acts.push(TabAct::Move { from: i, to: i - 1 });
            ui.close_menu();
        }
        if ui.add_enabled(i + 1 < count, egui::Button::new(tr!("tabs.move_right"))).clicked() {
            acts.push(TabAct::Move { from: i, to: i + 1 });
            ui.close_menu();
        }
        ui.separator();
        if ui.button(tr!("app.close_tab")).clicked() {
            acts.push(TabAct::Close(vec![id]));
            ui.close_menu();
        }
        let others: Vec<u64> = ids.iter().copied().filter(|&o| o != id).collect();
        if ui.add_enabled(!others.is_empty(), egui::Button::new(tr!("tabs.close_others"))).clicked() {
            acts.push(TabAct::Close(others));
            ui.close_menu();
        }
        if ui.button(tr!("tabs.close_all")).clicked() {
            acts.push(TabAct::Close(ids.to_vec()));
            ui.close_menu();
        }
    });
}

/// Remove the tabs `ids`; returns the new active index (the same tab if it
/// stays open, else the tab at the same position or the last one).
fn remove_tabs(tabs: &mut Vec<SessionTab>, active: usize, ids: &[u64]) -> usize {
    let active_id = tabs.get(active).map(|t| t.id());
    tabs.retain(|t| !ids.contains(&t.id()));
    active_id
        .and_then(|a| tabs.iter().position(|t| t.id() == a))
        .unwrap_or_else(|| active.min(tabs.len().saturating_sub(1)))
}

/// Apply settings changes to open tabs: a tab whose profile changed is
/// replaced by a new one with the new settings (dropping the old tab drops its
/// session, so flows unbind and the connection closes); a tab whose profile
/// was deleted is closed. Returns (reset, closed).
fn reset_tabs(
    tabs: &mut Vec<SessionTab>,
    changes: &[(String, TabChange)],
    next_id: &mut u64,
    connector: &Arc<dyn Connector>,
    notify: &Notify,
    config: &AppConfig,
) -> (usize, usize) {
    let (mut reset, mut closed) = (0, 0);
    for (alias, change) in changes {
        match change {
            TabChange::Modified(info) => {
                for tab in tabs.iter_mut().filter(|t| t.alias() == alias) {
                    let mode = tab.mode;
                    let title = tab.custom_title().map(str::to_string);
                    *tab = SessionTab::new(*next_id, (**info).clone(), mode, connector.clone(), notify.clone(), config);
                    tab.set_title(title);
                    *next_id += 1;
                    reset += 1;
                }
            }
            TabChange::Removed => {
                let before = tabs.len();
                tabs.retain(|t| t.alias() != alias);
                closed += before - tabs.len();
            }
        }
    }
    (reset, closed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::settings::affected_tabs;
    use solace_engine::spool::SpoolConfig;

    fn conn(alias: &str, host: &str) -> ConnectionInfo {
        ConnectionInfo {
            alias: alias.into(),
            host_name: host.into(),
            vpn_name: "default".into(),
            user_name: "u".into(),
            queue_name: "DEV/QUEUE".into(),
            ..Default::default()
        }
    }

    fn tab(id: u64, alias: &str, mode: Mode, connector: &Arc<dyn Connector>, config: &AppConfig) -> SessionTab {
        SessionTab::new(id, conn(alias, "mock"), mode, connector.clone(), Arc::new(|| {}), config)
    }

    impl SolaceApp {
        /// App without eframe (no window, mock backend).
        fn for_test() -> Self {
            Self {
                config: AppConfig { spool_enabled: false, ..Default::default() },
                config_path: None,
                aliases: AliasList::default(),
                connector: Arc::new(solace_engine::backend::MockConnector::isolated()),
                backend: String::new(),
                notify: Arc::new(|| {}),
                tabs: Vec::new(),
                active: 0,
                next_id: 1,
                new_tab: NewTabDialog::default(),
                dark: true,
                language: None,
                cjk_font: true,
                font_settings: crate::fonts::FontSettings::default(),
                font_dialog: FontDialog::default(),
                toast: None,
                capture: None,
                settings: SettingsDialog::default(),
                pending_save: None,
                pending_close: None,
                renaming: None,
                dragging: None,
                tab_rects: Vec::new(),
                debug_close: false,
                options: <Options as clap::Parser>::parse_from(["solace-client", "--mock"]),
            }
        }
    }

    /// Dragging tab A onto the right half of tab C moves A to the end;
    /// A stays the active tab.
    #[test]
    fn drag_reorders_tabs() {
        let ctx = egui::Context::default();
        let mut app = SolaceApp::for_test();
        for alias in ["A", "B", "C"] {
            app.open_tab(conn(alias, "mock"), Mode::Exchange);
        }
        app.active = 0;
        let frame = |app: &mut SolaceApp, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::TopBottomPanel::top("tabs").show(ctx, |ui| app.tab_strip(ui));
            });
        };
        frame(&mut app, vec![]);
        frame(&mut app, vec![]);
        let rects = app.tab_rects.clone();
        assert_eq!(rects.len(), 3);
        // Grab A by its padding (left of the status dot), drop right of all tabs.
        let start = egui::pos2(rects[0].left() + 3.0, rects[0].center().y);
        let end = egui::pos2(rects[2].right() + 80.0, rects[2].center().y);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut app, vec![egui::Event::PointerMoved(start)]);
        frame(&mut app, vec![button(start, true)]);
        for k in 1..=10 {
            let t = k as f32 / 10.0;
            frame(&mut app, vec![egui::Event::PointerMoved(start + (end - start) * t)]);
        }
        assert_eq!(app.dragging, Some(0), "drag in progress");
        frame(&mut app, vec![button(end, false)]);
        frame(&mut app, vec![]);
        let order: Vec<&str> = app.tabs.iter().map(|t| t.alias()).collect();
        assert_eq!(order, ["B", "C", "A"]);
        assert_eq!(app.tabs[app.active].alias(), "A", "dragged tab stays active");
        assert!(app.dragging.is_none());
    }

    /// Duplicate of a browsing tab: same connection, name and inputs, opened
    /// next to it and active; it does not browse.
    #[test]
    fn duplicate_tab_does_not_start_flows() {
        let mut app = SolaceApp::for_test();
        app.open_tab(conn("A", "mock"), Mode::Browse);
        app.open_tab(conn("B", "mock"), Mode::Exchange);
        app.tabs[0].set_title(Some("주문 모니터".into()));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while app.tabs[0].activity().is_empty() && std::time::Instant::now() < deadline {
            for t in &mut app.tabs {
                t.pump();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!app.tabs[0].activity().is_empty(), "original browses");

        app.duplicate_tab(0);
        assert_eq!(app.tabs.iter().map(|t| t.alias()).collect::<Vec<_>>(), ["A", "A", "B"]);
        assert_eq!(app.active, 1, "the copy is shown");
        let copy = &app.tabs[1];
        assert_eq!((copy.title(), copy.mode), ("주문 모니터", Mode::Browse));
        assert_ne!(copy.id(), app.tabs[0].id());
        // Connected, but nothing started.
        let deadline = std::time::Instant::now() + Duration::from_millis(800);
        while std::time::Instant::now() < deadline {
            for t in &mut app.tabs {
                t.pump();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(app.tabs[1].state.is_connected());
        assert!(app.tabs[1].activity().is_empty(), "copy must not browse / receive");
        assert!(!app.tabs[0].activity().is_empty(), "original keeps browsing");
    }

    #[test]
    fn move_tab_keeps_the_active_tab() {
        // [A B C D], active C (2).
        let mut v = vec!['A', 'B', 'C', 'D'];
        assert_eq!(move_tab(&mut v, 2, 0, 3), 1);
        assert_eq!(v, ['B', 'C', 'D', 'A']);
        assert_eq!(v[1], 'C');
        let mut v = vec!['A', 'B', 'C', 'D'];
        assert_eq!(move_tab(&mut v, 2, 3, 0), 3);
        assert_eq!(v, ['D', 'A', 'B', 'C']);
        let mut v = vec!['A', 'B', 'C', 'D'];
        assert_eq!(move_tab(&mut v, 2, 2, 0), 0, "moving the active tab");
        assert_eq!(v, ['C', 'A', 'B', 'D']);
        let mut v = vec!['A', 'B'];
        assert_eq!(move_tab(&mut v, 0, 1, 5), 0, "out of range: no change");
        assert_eq!(v, ['A', 'B']);
    }

    #[test]
    fn drop_index_uses_tab_halves() {
        let r = |x: f32| egui::Rect::from_min_size(egui::pos2(x, 0.0), egui::vec2(100.0, 20.0));
        let rects = [r(0.0), r(102.0), r(204.0)];
        assert_eq!(drop_index(&rects, egui::pos2(10.0, 10.0)), Some(0));
        assert_eq!(drop_index(&rects, egui::pos2(90.0, 10.0)), Some(1));
        assert_eq!(drop_index(&rects, egui::pos2(101.0, 10.0)), Some(1), "gap between tabs");
        assert_eq!(drop_index(&rects, egui::pos2(290.0, 10.0)), Some(3), "after the last tab");
        assert_eq!(drop_index(&rects, egui::pos2(500.0, 10.0)), Some(3), "empty space right of the tabs");
        assert_eq!(drop_index(&rects, egui::pos2(100.0, 60.0)), None, "below the strip: cancelled");
        // Wrapped strip: second row.
        let r2 = |x: f32| egui::Rect::from_min_size(egui::pos2(x, 24.0), egui::vec2(100.0, 20.0));
        let wrapped = [r(0.0), r(102.0), r2(0.0), r2(102.0)];
        assert_eq!(drop_index(&wrapped, egui::pos2(10.0, 30.0)), Some(2));
        assert_eq!(drop_index(&wrapped, egui::pos2(400.0, 30.0)), Some(4));
        assert_eq!(drop_index(&wrapped, egui::pos2(400.0, 10.0)), Some(2), "end of the first row");
    }

    /// Rename: custom name, cleared by empty or the profile name.
    #[test]
    fn tab_rename() {
        let connector: Arc<dyn Connector> = Arc::new(solace_engine::backend::MockConnector::isolated());
        let config = AppConfig { spool_enabled: false, ..Default::default() };
        let mut t = tab(1, "Dev", Mode::Exchange, &connector, &config);
        assert_eq!(t.title(), "Dev");
        t.set_title(Some("  주문 모니터 ".into()));
        assert_eq!((t.title(), t.custom_title()), ("주문 모니터", Some("주문 모니터")));
        t.set_title(Some("   ".into()));
        assert_eq!((t.title(), t.custom_title()), ("Dev", None));
        t.set_title(Some("Dev".into()));
        assert_eq!(t.custom_title(), None);
    }

    /// A browsing tab reports its running flow; idle tabs report none.
    /// Closing keeps the active tab when it stays open.
    #[test]
    fn busy_tabs_and_close() {
        let connector: Arc<dyn Connector> = Arc::new(solace_engine::backend::MockConnector::isolated());
        let config = AppConfig { spool_enabled: false, ..Default::default() };
        let mut tabs = vec![
            tab(1, "A", Mode::Browse, &connector, &config),
            tab(2, "B", Mode::Exchange, &connector, &config),
            tab(3, "C", Mode::Exchange, &connector, &config),
        ];
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while tabs[0].activity().is_empty() && std::time::Instant::now() < deadline {
            for t in &mut tabs {
                t.pump();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let activity = tabs[0].activity();
        assert_eq!(activity.len(), 1, "{activity:?}");
        assert!(activity[0].contains("DEV/QUEUE"), "{activity:?}");
        assert!(tabs[1].activity().is_empty() && tabs[2].activity().is_empty());

        // Active C (index 2); close A: C stays active at its new index.
        assert_eq!(remove_tabs(&mut tabs, 2, &[1]), 1);
        assert_eq!(tabs.iter().map(|t| t.id()).collect::<Vec<_>>(), vec![2, 3]);
        // Close the active tab: the neighbour becomes active.
        assert_eq!(remove_tabs(&mut tabs, 1, &[3]), 0);
        // Close all.
        assert_eq!(remove_tabs(&mut tabs, 0, &[2]), 0);
        assert!(tabs.is_empty());
    }

    /// Settings change with open tabs: the changed tab reconnects with the
    /// new settings, the deleted one closes, the untouched one keeps running.
    /// The old browse session of the changed tab really goes away: its spool
    /// directory is deleted once the session is dropped.
    #[test]
    fn settings_change_resets_and_closes_tabs() {
        let base = std::env::temp_dir().join(format!("gui-reset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let mut config = AppConfig {
            connections: vec![conn("A", "mock-a"), conn("B", "mock-b"), conn("C", "mock-c")],
            spool_enabled: true,
            spool_dir: Some(base.display().to_string()),
            ..Default::default()
        };
        config.normalize();
        let connector: Arc<dyn Connector> = Arc::new(solace_engine::backend::MockConnector::isolated());
        let notify: Notify = Arc::new(|| {});
        let mut next_id = 1;
        let mut tabs: Vec<SessionTab> = config
            .connections
            .iter()
            .map(|c| {
                next_id += 1;
                SessionTab::new(next_id, c.clone(), Mode::Browse, connector.clone(), notify.clone(), &config)
            })
            .collect();
        assert_eq!(SpoolConfig::from_app(&config).base_dir, base);

        // Let tab A connect and start browsing (auto-start in Browse mode) -> spool dir exists.
        let session_dir = base.join("session");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::fs::read_dir(&session_dir).map(|d| d.count()).unwrap_or(0) < 3 && std::time::Instant::now() < deadline {
            for t in &mut tabs {
                t.pump();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_dir(&session_dir).unwrap().count(), 3, "three browsing tabs, three spools");

        let mut edited = config.clone();
        edited.connections[0].host_name = "mock-a2".into();
        edited.connections.remove(1);
        let open: Vec<String> = tabs.iter().map(|t| t.alias().to_string()).collect();
        let changes = affected_tabs(&config, &edited, &open);
        assert_eq!(changes.len(), 2);

        let (reset, closed) = reset_tabs(&mut tabs, &changes, &mut next_id, &connector, &notify, &edited.normalized());
        assert_eq!((reset, closed), (1, 1));
        assert_eq!(tabs.iter().map(|t| t.alias()).collect::<Vec<_>>(), vec!["A", "C"]);

        // Old sessions of A and B are gone (their spools deleted); A's new
        // session and C keep one spool each once A browses again.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut runs = Vec::new();
        while std::time::Instant::now() < deadline {
            for t in &mut tabs {
                t.pump();
            }
            runs = std::fs::read_dir(&session_dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            if runs.len() == 2 && runs.iter().any(|r| r.starts_with("A-")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        runs.sort();
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert!(runs.iter().any(|r| r.starts_with("A-")) && runs.iter().any(|r| r.starts_with("C-")), "{runs:?}");
        drop(tabs);
        let _ = std::fs::remove_dir_all(base);
    }
}
