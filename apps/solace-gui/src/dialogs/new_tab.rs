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
}

impl Default for NewTabDialog {
    fn default() -> Self {
        Self { open: false, profile: 0, draft: ConnectionInfo::default(), mode: Mode::Exchange, show_password: false }
    }
}

impl NewTabDialog {
    pub fn open(&mut self, config: &AppConfig) {
        self.open = true;
        self.select(config, self.profile.min(config.connections.len().saturating_sub(1)));
    }

    fn select(&mut self, config: &AppConfig, idx: usize) {
        self.profile = idx;
        self.draft = config.connections.get(idx).cloned().unwrap_or_default();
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
                ui.horizontal(|ui| {
                    widgets::caption(ui, tr!("field.profile"));
                    let current = config.connections.get(self.profile).map(|c| c.alias.clone()).unwrap_or_else(|| tr!("new_tab.new_profile").into());
                    egui::ComboBox::from_id_salt("new-tab-profile").selected_text(current).show_ui(ui, |ui| {
                        for (i, c) in config.connections.iter().enumerate() {
                            if ui.selectable_label(i == self.profile, &c.alias).clicked() {
                                self.select(config, i);
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                egui::Grid::new("new-tab-grid").num_columns(2).spacing([theme::GAP, theme::ROW_PAD]).show(ui, |ui| {
                    let w = theme::FIELD_W + 60.0;
                    let row = |ui: &mut egui::Ui, label: &str, v: &mut String, hint: &str| {
                        widgets::caption(ui, label);
                        ui.add(egui::TextEdit::singleline(v).desired_width(w).hint_text(hint));
                        ui.end_row();
                    };
                    row(ui, tr!("field.alias"), &mut self.draft.alias, tr!("hint.alias"));
                    row(ui, tr!("field.host"), &mut self.draft.host_name, "tcp://host:55555");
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
                    row(ui, tr!("field.semp_host"), &mut self.draft.semp_host_name, "http://host:8080");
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
