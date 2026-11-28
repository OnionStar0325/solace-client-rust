//! Browse mode: non-destructive queue browsing with pause/resume.
//!
//! Pause stops the broker flow (`solClient_flow_stop`) instead of buffering
//! messages in memory, so a paused browser costs nothing while it waits.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use eframe::egui::{self, RichText};
use solace_core::ConnectionInfo;
use solace_engine::{FlowKind, FlowState, Record, SessionHandle};

use super::exchange::flow_label;
use super::ViewAction;
use crate::dialogs::queue_list::QueueTarget;
use crate::message_log::MessageLog;
use crate::{theme, widgets};

pub struct BrowseView {
    queue: String,
    active_queue: String,
    state: FlowState,
    exclude_count: usize,
    pub log: MessageLog,
}

impl BrowseView {
    pub fn new(id: egui::Id, info: &ConnectionInfo, capacity: usize) -> Self {
        Self {
            queue: info.queue_name.clone(),
            active_queue: String::new(),
            state: FlowState::Idle,
            exclude_count: info.exclude_patterns().len(),
            log: MessageLog::new(id.with("log"), capacity),
        }
    }

    pub fn reset_flow(&mut self) {
        self.state = FlowState::Idle;
    }

    /// Start browsing the current queue (used when a tab opens in Browse mode).
    pub fn auto_start(&mut self, handle: &SessionHandle) {
        if self.state == FlowState::Idle && !self.queue.trim().is_empty() {
            handle.start_flow(FlowKind::Browse, self.queue.trim());
        }
    }

    pub fn set_queue(&mut self, queue: String) {
        self.queue = queue;
    }

    pub fn on_flow(&mut self, state: FlowState, queue: String) {
        if let FlowState::Failed(why) = &state {
            self.log.push(Arc::new(Record::error(format!("Browse {queue}: {why}"))));
        }
        self.active_queue = queue;
        self.state = state;
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, handle: &SessionHandle, connected: bool) -> ViewAction {
        let mut action = ViewAction::None;
        let p = theme::palette(ui);
        let busy = matches!(self.state, FlowState::Running | FlowState::Starting | FlowState::Paused);

        widgets::toolbar(ui, |ui| {
            widgets::caption(ui, "Queue");
            ui.add_enabled(
                !busy,
                egui::TextEdit::singleline(&mut self.queue).desired_width(theme::FIELD_W).hint_text("queue to browse"),
            );
            if ui.add_enabled(!busy, egui::Button::new("…")).on_hover_text("Pick a queue (SEMP)").clicked() {
                action = ViewAction::PickQueue(QueueTarget::BrowseQueue);
            }
            match self.state {
                FlowState::Running => {
                    if ui.button("Pause").clicked() {
                        handle.pause_flow(FlowKind::Browse);
                    }
                }
                FlowState::Paused => {
                    if widgets::primary(ui, "Resume", true).clicked() {
                        handle.resume_flow(FlowKind::Browse);
                    }
                }
                FlowState::Starting => {
                    ui.spinner();
                }
                FlowState::Idle | FlowState::Failed(_) => {
                    if widgets::primary(ui, "Browse", connected && !self.queue.trim().is_empty()).clicked() {
                        self.log.clear();
                        handle.start_flow(FlowKind::Browse, self.queue.trim());
                    }
                }
            }
            if widgets::button(ui, "Stop", busy).clicked() {
                handle.stop_flow(FlowKind::Browse);
            }
            widgets::status(ui, theme::flow_color(p, &self.state), flow_label(&self.state));
            ui.separator();
            let settings = handle.settings(FlowKind::Browse);
            widgets::atomic_checkbox(ui, &settings.exclude, &format!("Exclude ({})", self.exclude_count))
                .on_hover_text("Drop messages matching ExcludePatterns");
            widgets::atomic_checkbox(ui, &settings.format_json, "Format JSON");
            let stats = handle.stats(FlowKind::Browse);
            ui.label(
                RichText::new(format!(
                    "received {} · excluded {}",
                    stats.received.load(Ordering::Relaxed),
                    stats.excluded.load(Ordering::Relaxed)
                ))
                .small()
                .color(p.text_dim),
            );
        });

        egui::CentralPanel::default().frame(egui::Frame::new()).show_inside(ui, |ui| {
            self.log.ui(ui, false);
        });
        action
    }
}
