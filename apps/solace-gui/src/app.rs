//! Application shell: menu, tab strip, status bar, dialogs.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Key, KeyboardShortcut, Layout, Modifiers, RichText};
use solace_core::{paths, AliasList, AppConfig, CollectorConfig, ConnectionInfo};
use solace_engine::{create_connector, BackendKind, Connector, Notify};

use crate::capture::Capture;
use crate::dialogs::new_tab::{NewTabAction, NewTabDialog};
use crate::tab::{Mode, SessionTab, Shared};
use crate::{fonts, theme, widgets, Options, StartMode};

const DARK_KEY: &str = "dark-mode";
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
    toast: Option<Toast>,
    capture: Option<Capture>,
}

impl SolaceApp {
    pub fn new(cc: &eframe::CreationContext<'_>, options: Options) -> Self {
        fonts::install(&cc.egui_ctx);
        let dark = cc.storage.and_then(|s| eframe::get_value(s, DARK_KEY)).unwrap_or(true);
        theme::apply(&cc.egui_ctx, dark);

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
            toast: None,
            capture: Capture::from_env(),
            options,
        };
        app.reload_config();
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
                None => app.toast(format!("Collector [{name}] is not defined (Collectors)"), true),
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
                None => app.toast(format!("Alias [{alias}] is not defined"), true),
            }
        }
        app
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(Toast { text: text.into(), error, at: Instant::now() });
    }

    fn reload_config(&mut self) {
        self.config_path = paths::resolve(self.options.config.as_deref(), paths::CONNECTION_FILE);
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
        if idx < self.tabs.len() {
            self.tabs.remove(idx);
            self.active = self.active.min(self.tabs.len().saturating_sub(1));
        }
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
            self.toast("no location to save connectioninfo.json", true);
            return;
        };
        // Re-read the file so unrelated edits made outside the app are kept.
        let mut cfg = AppConfig::load(&path).unwrap_or_else(|_| self.config.clone());
        change(&mut cfg);
        match cfg.save(&path) {
            Ok(()) => {
                self.toast(format!("Saved {}", path.display()), false);
                self.options.config = Some(path);
                self.reload_config();
            }
            Err(e) => self.toast(format!("{e:#}"), true),
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let (new, close, find, next) = ctx.input_mut(|i| {
            (
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::T)),
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::W)),
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::F)),
                i.consume_shortcut(&KeyboardShortcut::new(Modifiers::CTRL, Key::Tab)),
            )
        });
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
            ui.menu_button("File", |ui| {
                if ui.button("New session…  (Ctrl+T)").clicked() {
                    self.new_tab.open(&self.config);
                    ui.close_menu();
                }
                if ui.add_enabled(!self.tabs.is_empty(), egui::Button::new("Close tab  (Ctrl+W)")).clicked() {
                    self.close_tab(self.active);
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Reload configuration").clicked() {
                    self.reload_config();
                    self.toast("Configuration reloaded (open tabs keep their settings)", false);
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Quit").clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("View", |ui| {
                if ui.radio(self.dark, "Dark").clicked() {
                    self.dark = true;
                    theme::apply(ui.ctx(), true);
                    ui.close_menu();
                }
                if ui.radio(!self.dark, "Light").clicked() {
                    self.dark = false;
                    theme::apply(ui.ctx(), false);
                    ui.close_menu();
                }
            });
            ui.menu_button("Help", |ui| {
                ui.label(format!("Solace Client {}", env!("CARGO_PKG_VERSION")));
                ui.label("Ctrl+T new tab · Ctrl+W close · Ctrl+Tab next tab");
                ui.label("Ctrl+F search · Ctrl+Enter send · Alt+↑/↓ history");
            });
        });
    }

    fn tab_strip(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        let mut close = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (i, tab) in self.tabs.iter().enumerate() {
                let selected = i == self.active;
                let frame = egui::Frame::new()
                    .fill(if selected { p.bg } else { p.surface })
                    .stroke(egui::Stroke::new(1.0, if selected { p.accent } else { p.border }))
                    .inner_margin(egui::Margin::symmetric(8, 3));
                frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new("●").color(theme::conn_color(p, &tab.state)));
                        let title = RichText::new(tab.title()).color(if selected { p.text } else { p.text_dim });
                        if ui.add(egui::Label::new(title).sense(egui::Sense::click())).clicked() {
                            self.active = i;
                        }
                        if ui.add(egui::Button::new(RichText::new("×").color(p.text_dim)).frame(false)).on_hover_text("Close tab").clicked() {
                            close = Some(i);
                        }
                    });
                });
            }
            if ui.button("+").on_hover_text("New session (Ctrl+T)").clicked() {
                self.new_tab.open(&self.config);
            }
        });
        if let Some(i) = close {
            self.close_tab(i);
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        ui.horizontal(|ui| {
            ui.label(RichText::new(&self.backend).small().color(p.text_dim));
            ui.separator();
            let cfg = self.config_path.as_ref().map(|c| c.display().to_string()).unwrap_or_else(|| "no connectioninfo.json".into());
            ui.label(RichText::new(cfg).small().color(p.text_dim));
            ui.separator();
            ui.label(RichText::new(format!("{} tab(s)", self.tabs.len())).small().color(p.text_dim));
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
            ui.label(RichText::new("No open session").heading().color(p.text));
            ui.label(RichText::new("Each tab is one connection with its own Send / Receive and Browse modes.").color(p.text_dim));
            ui.add_space(12.0);
            let profiles: Vec<ConnectionInfo> = self.config.connections.clone();
            for info in profiles {
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - theme::LIST_HEADER_W).max(0.0) / 2.0);
                    if widgets::primary(ui, &format!("Connect {}", info.alias), true).clicked() {
                        self.open_tab(info.clone(), Mode::Exchange);
                    }
                    if ui.button("Browse").clicked() {
                        self.open_tab(info.clone(), Mode::Browse);
                    }
                    ui.label(RichText::new(&info.host_name).small().color(p.text_dim));
                });
            }
            ui.add_space(8.0);
            if ui.button("New session…").clicked() {
                self.new_tab.open(&self.config);
            }
            if self.config_path.is_none() {
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "connectioninfo.json not found. Put it in the working directory, next to the executable, or in {}",
                        paths::user_config_dir().map(|p| p.display().to_string()).unwrap_or_default()
                    ))
                    .small()
                    .color(p.warn),
                );
            }
        });
    }
}

impl eframe::App for SolaceApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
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
        match self.new_tab.show(ctx, &self.config) {
            NewTabAction::Connect(info, mode) => self.open_tab(info, mode),
            NewTabAction::Save(info) => self.save_profile(info),
            NewTabAction::None => {}
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, DARK_KEY, &self.dark);
    }
}
