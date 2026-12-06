//! "New session tab" dialog: pick a profile, adjust it, choose the start mode.

use eframe::egui::{self, RichText};
use solace_core::{AppConfig, ConnectionInfo};

use crate::tab::Mode;
use crate::{theme, widgets};
use solace_i18n::tr;

pub enum NewTabAction {
    None,
    Connect(ConnectionInfo, Mode),
    /// Add or replace (by alias) the profile in connectioninfo.json.
    Save(ConnectionInfo),
}

pub struct NewTabDialog {
    pub open: bool,
    profile: usize,
    draft: ConnectionInfo,
    mode: Mode,
    show_password: bool,
    /// Profile search text and highlighted hit (keyboard).
    search: String,
    highlight: usize,
    focus_search: bool,
    /// The form holds `profile` (not yet edited away by another pick).
    loaded: bool,
}

impl Default for NewTabDialog {
    fn default() -> Self {
        Self {
            open: false,
            profile: 0,
            draft: ConnectionInfo::default(),
            mode: Mode::Exchange,
            show_password: false,
            search: String::new(),
            highlight: 0,
            focus_search: false,
            loaded: false,
        }
    }
}

impl NewTabDialog {
    pub fn open(&mut self, config: &AppConfig) {
        self.open = true;
        self.search.clear();
        self.highlight = 0;
        self.focus_search = true;
        self.select(config, self.profile.min(config.connections.len().saturating_sub(1)));
    }

    /// Screenshot helper: pre-typed search text.
    pub fn debug_search(&mut self, text: &str) {
        self.search = text.to_string();
    }

    fn select(&mut self, config: &AppConfig, idx: usize) {
        self.profile = idx;
        self.draft = config.connections.get(idx).cloned().unwrap_or_default();
        self.loaded = idx < config.connections.len();
    }

    /// Searchable profile list. Typing filters by alias, host, VPN, queue
    /// and user; Up/Down move the highlight, Enter loads the highlighted
    /// profile, Enter on the loaded profile asks to connect (returns `true`).
    fn profile_picker(&mut self, ui: &mut egui::Ui, config: &AppConfig) -> bool {
        let p = theme::palette(ui);
        let mut connect = false;
        let hits = filter_profiles(&config.connections, &self.search);
        self.highlight = self.highlight.min(hits.len().saturating_sub(1));
        let mut moved = false;
        ui.horizontal(|ui| {
            widgets::caption(ui, tr!("field.profile"));
            let resp = ui
                .add(
                    egui::TextEdit::singleline(&mut self.search)
                        .id(egui::Id::new("new-tab-profile-search"))
                        .desired_width(theme::FIELD_W + 60.0)
                        .hint_text(tr!("new_tab.search_hint")),
                )
                .on_hover_text(tr!("new_tab.search_hover"));
            if std::mem::take(&mut self.focus_search) {
                resp.request_focus();
            }
            if resp.changed() {
                self.highlight = 0;
            }
            if resp.has_focus() {
                let (up, down) = ui.input_mut(|i| {
                    (i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp), i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown))
                });
                if down && self.highlight + 1 < hits.len() {
                    self.highlight += 1;
                    moved = true;
                }
                if up && self.highlight > 0 {
                    self.highlight -= 1;
                    moved = true;
                }
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if let Some(&idx) = hits.get(self.highlight) {
                    if idx == self.profile && self.loaded {
                        connect = true;
                    } else {
                        self.select(config, idx);
                    }
                }
                resp.request_focus();
            }
        });
        egui::Frame::new().stroke(egui::Stroke::new(1.0_f32, p.border)).inner_margin(egui::Margin::same(2)).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("new-tab-profiles").max_height(140.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.set_width(theme::FIELD_W + 160.0);
                if hits.is_empty() {
                    ui.label(RichText::new(tr!("new_tab.no_match")).small().color(p.text_dim));
                }
                for (pos, &idx) in hits.iter().enumerate() {
                    let c = &config.connections[idx];
                    let mut text = RichText::new(format!("{}   {} · {}", c.alias, c.host_name, c.vpn_name));
                    if pos == self.highlight {
                        text = text.strong();
                    }
                    let resp = ui.selectable_label(idx == self.profile && self.loaded, text);
                    if pos == self.highlight {
                        ui.painter().rect_stroke(resp.rect, 2.0, egui::Stroke::new(1.0_f32, p.accent), egui::StrokeKind::Inside);
                        if moved {
                            resp.scroll_to_me(None);
                        }
                    }
                    if resp.clicked() {
                        self.highlight = pos;
                        self.select(config, idx);
                    }
                    if resp.double_clicked() {
                        connect = true;
                    }
                }
            });
        });
        connect
    }

    pub fn show(&mut self, ctx: &egui::Context, config: &AppConfig) -> NewTabAction {
        if !self.open {
            return NewTabAction::None;
        }
        let mut action = NewTabAction::None;
        let mut open = self.open;
        egui::Window::new(tr!("new_tab.title"))
            .id(egui::Id::new("new-session-dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let p = theme::palette(ui);
                if config.connections.is_empty() {
                    ui.horizontal(|ui| {
                        widgets::caption(ui, tr!("field.profile"));
                        ui.label(tr!("new_tab.new_profile"));
                    });
                } else if self.profile_picker(ui, config) && self.draft.validate().is_ok() {
                    action = NewTabAction::Connect(self.draft.clone(), self.mode);
                }
                ui.add_space(4.0);
                egui::Grid::new("new-tab-grid").num_columns(2).spacing([theme::GAP, theme::ROW_PAD]).show(ui, |ui| {
                    let w = theme::FIELD_W + 60.0;
                    let row = |ui: &mut egui::Ui, label: &str, v: &mut String, hint: &str| {
                        widgets::caption(ui, label);
                        ui.add(egui::TextEdit::singleline(v).desired_width(w).hint_text(hint));
                        ui.end_row();
                    };
                    row(ui, tr!("field.alias"), &mut self.draft.alias, tr!("hint.alias"));
                    row(ui, tr!("field.host"), &mut self.draft.host_name, tr!("hint.hosts"));
                    row(ui, tr!("field.vpn"), &mut self.draft.vpn_name, "default");
                    row(ui, tr!("field.user"), &mut self.draft.user_name, "");
                    widgets::caption(ui, tr!("field.password"));
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.draft.password).password(!self.show_password).desired_width(w - 60.0));
                        ui.checkbox(&mut self.show_password, tr!("common.show"));
                    });
                    ui.end_row();
                    row(ui, tr!("field.queue"), &mut self.draft.queue_name, tr!("hint.queue"));
                    row(ui, tr!("field.reply_queue"), &mut self.draft.reply_queue_name, tr!("hint.reply_queue"));
                    row(ui, tr!("field.semp_host"), &mut self.draft.semp_host_name, tr!("hint.semp_hosts"));
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    widgets::caption(ui, tr!("new_tab.start_in"));
                    widgets::segmented(ui, &mut self.mode, &[(Mode::Exchange, Mode::Exchange.label()), (Mode::Browse, Mode::Browse.label())]);
                });
                let invalid = self.draft.validate().err();
                if let Some(e) = &invalid {
                    ui.label(RichText::new(e.to_string()).small().color(p.warn));
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if widgets::primary(ui, tr!("new_tab.connect"), invalid.is_none()).clicked() {
                        action = NewTabAction::Connect(self.draft.clone(), self.mode);
                    }
                    if widgets::button(ui, tr!("new_tab.save_profile"), !self.draft.alias.trim().is_empty())
                        .on_hover_text(tr!("new_tab.save_profile_hover"))
                        .clicked()
                    {
                        action = NewTabAction::Save(self.draft.clone());
                    }
                });
            });
        self.open = open && !matches!(action, NewTabAction::Connect(..));
        action
    }
}

/// Indexes of profiles matching every word of `query` (case-insensitive) in
/// alias, host, VPN, queue or user; all profiles for an empty query.
pub fn filter_profiles(profiles: &[ConnectionInfo], query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    profiles
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            let hay = [&c.alias, &c.host_name, &c.vpn_name, &c.queue_name, &c.user_name]
                .iter()
                .map(|s| s.to_lowercase())
                .collect::<Vec<_>>()
                .join("\u{1f}");
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(alias: &str, host: &str, queue: &str) -> ConnectionInfo {
        ConnectionInfo { alias: alias.into(), host_name: host.into(), vpn_name: "default".into(), queue_name: queue.into(), ..Default::default() }
    }

    #[test]
    fn filters_by_any_field_and_all_words() {
        let p = vec![conn("Local", "tcp://127.0.0.1:55555", "DEV/QUEUE"), conn("Oci-개발", "tcp://oci:55555", "IT/QUEUE"), conn("Prod", "tcp://prod:55555", "ORDERS")];
        assert_eq!(filter_profiles(&p, ""), vec![0, 1, 2]);
        assert_eq!(filter_profiles(&p, "oci"), vec![1]);
        assert_eq!(filter_profiles(&p, "QUEUE"), vec![0, 1]);
        assert_eq!(filter_profiles(&p, "개발"), vec![1]);
        assert_eq!(filter_profiles(&p, "queue it"), vec![1], "every word must match");
        assert!(filter_profiles(&p, "nothing").is_empty());
    }

    /// Keyboard flow: type, Enter loads the hit, Enter again connects.
    #[test]
    fn type_enter_loads_then_connects() {
        let config = AppConfig {
            connections: vec![conn("Local", "tcp://127.0.0.1:55555", "DEV/QUEUE"), {
                let mut c = conn("Oci", "tcp://oci:55555", "IT/QUEUE");
                c.user_name = "admin".into();
                c
            }],
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let mut d = NewTabDialog::default();
        d.open(&config);
        let run = |d: &mut NewTabDialog, events: Vec<egui::Event>| {
            let mut action = NewTabAction::None;
            let input = egui::RawInput { events, ..Default::default() };
            let _ = ctx.run(input, |ctx| action = d.show(ctx, &config));
            action
        };
        let enter = || egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        run(&mut d, vec![]);
        run(&mut d, vec![egui::Event::Text("oci".into())]);
        assert_eq!(d.search, "oci", "search field has focus on open");
        assert!(matches!(run(&mut d, vec![enter()]), NewTabAction::None));
        assert_eq!(d.draft.alias, "Oci", "Enter loads the hit");
        run(&mut d, vec![]);
        assert!(matches!(run(&mut d, vec![enter()]), NewTabAction::Connect(ref c, _) if c.alias == "Oci"), "Enter again connects");
    }
}
