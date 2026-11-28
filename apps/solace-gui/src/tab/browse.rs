//! Browse mode: non-destructive queue browsing with pause/resume.
//!
//! Pause stops the broker flow (`solClient_flow_stop`) instead of buffering
//! messages in memory, so a paused browser costs nothing while it waits.
//!
//! With `SpoolEnabled` (default) every browse run writes its records to a
//! spool file; the log keeps an index plus the newest records in memory.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use eframe::egui::{self, RichText};
use solace_core::{AppConfig, ConnectionInfo};
use solace_engine::spool::SpoolFiles;
use solace_engine::{CollectInfo, DestKind, FlowKind, FlowSource, FlowState, Record, SessionHandle};

use super::exchange::flow_label;
use super::ViewAction;
use crate::dialogs::queue_list::QueueTarget;
use crate::dialogs::collect::CollectDialog;
use crate::message_log::{LogStore, MessageLog};
use crate::{theme, widgets};

pub struct BrowseView {
    /// Queue (browse, non-destructive) or topic subscriptions (live monitor).
    source_kind: DestKind,
    queue: String,
    topics: String,
    active_queue: String,
    state: FlowState,
    exclude_count: usize,
    hot_max_records: usize,
    hot_max_bytes: usize,
    /// Active collection filters (from the session).
    collectors: Vec<CollectInfo>,
    pub collect_dialog: CollectDialog,
    pub log: MessageLog,
}

impl BrowseView {
    pub fn new(id: egui::Id, info: &ConnectionInfo, config: &AppConfig) -> Self {
        Self {
            source_kind: DestKind::Queue,
            queue: info.queue_name.clone(),
            topics: String::new(),
            active_queue: String::new(),
            state: FlowState::Idle,
            exclude_count: info.exclude_patterns().len(),
            hot_max_records: config.max_records,
            hot_max_bytes: (config.hot_max_mb as usize).saturating_mul(1024 * 1024),
            collectors: Vec::new(),
            collect_dialog: CollectDialog::new(id.with("collect")),
            log: MessageLog::new(id.with("log"), LogStore::memory(config.max_records)),
        }
    }

    pub fn on_collect_started(&mut self, collectors: Vec<CollectInfo>) {
        self.collectors = collectors;
    }

    pub fn collecting(&self) -> bool {
        !self.collectors.is_empty()
    }

    /// A browse run started spooling: show it in a fresh spool-backed log.
    pub fn on_spool_started(&mut self, files: Arc<SpoolFiles>) {
        self.log.replace_store(LogStore::spool(files, self.hot_max_records, self.hot_max_bytes));
    }

    pub fn reset_flow(&mut self) {
        self.state = FlowState::Idle;
    }

    /// Start browsing the current queue (used when a tab opens in Browse mode).
    pub fn auto_start(&mut self, handle: &SessionHandle) {
        let source = self.source();
        if self.state == FlowState::Idle && !source.is_empty() {
            handle.start_source(FlowKind::Browse, source);
        }
    }

    /// Switch the source to topic subscriptions (comma separated list).
    pub fn set_topics(&mut self, topics: &str) {
        self.source_kind = DestKind::Topic;
        self.topics = topics.to_string();
    }

    pub fn set_queue(&mut self, queue: String) {
        self.source_kind = DestKind::Queue;
        self.queue = queue;
    }

    fn source(&self) -> FlowSource {
        match self.source_kind {
            DestKind::Queue => FlowSource::Queue(self.queue.trim().to_string()),
            DestKind::Topic => FlowSource::topics_from(&self.topics),
        }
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
            ui.add_enabled_ui(!busy, |ui| {
                widgets::segmented(ui, &mut self.source_kind, &[(DestKind::Queue, "Queue"), (DestKind::Topic, "Topic")]);
            });
            match self.source_kind {
                DestKind::Queue => {
                    ui.add_enabled(
                        !busy,
                        egui::TextEdit::singleline(&mut self.queue).desired_width(theme::FIELD_W).hint_text("queue to browse"),
                    );
                    if ui.add_enabled(!busy, egui::Button::new("…")).on_hover_text("Pick a queue (SEMP)").clicked() {
                        action = ViewAction::PickQueue(QueueTarget::BrowseQueue);
                    }
                }
                DestKind::Topic => {
                    ui.add_enabled(
                        !busy,
                        egui::TextEdit::singleline(&mut self.topics)
                            .desired_width(theme::FIELD_W + 60.0)
                            .hint_text("topics to monitor, e.g. orders/>, alerts/*"),
                    )
                    .on_hover_text(
                        "Live topic monitor (direct subscription, comma separated, wildcards * and >). \
                         Only messages published while subscribed are shown.",
                    );
                }
            }
            match self.state {
                FlowState::Running => {
                    let pause = ui.button("Pause");
                    let pause = if self.source_kind == DestKind::Topic {
                        pause.on_hover_text("Unsubscribes: messages published while paused are not received")
                    } else {
                        pause
                    };
                    if pause.clicked() {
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
                    let source = self.source();
                    let label = if self.source_kind == DestKind::Queue { "Browse" } else { "Subscribe" };
                    if widgets::primary(ui, label, connected && !source.is_empty()).clicked() {
                        self.log.clear();
                        handle.start_source(FlowKind::Browse, source);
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
            if let Some(files) = self.log.store().files() {
                let mut keep = files.keep();
                if ui
                    .checkbox(&mut keep, "Keep spool")
                    .on_hover_text(format!(
                        "Spool: {}
Kept spools are moved to {} when the run ends; otherwise they are deleted.",
                        files.dir().display(),
                        files.kept_dir().display()
                    ))
                    .changed()
                {
                    files.set_keep(keep);
                }
            }
            ui.separator();
            if ui.button("Collect…").on_hover_text("Store matching messages to JSON Lines or SQLite").clicked() {
                self.collect_dialog.open = true;
            }
            for c in &self.collectors {
                let s = &c.stats;
                let errors = s.errors.load(Ordering::Relaxed);
                let text = format!(
                    "⬇ {} {} · {} written",
                    c.name,
                    s.matched.load(Ordering::Relaxed),
                    s.written.load(Ordering::Relaxed)
                );
                let color = if errors > 0 { p.err } else { p.ok };
                let mut hover = format!("{} ({})", c.output.display(), c.format.label());
                if let Some(e) = s.last_error.lock().ok().and_then(|g| g.clone()) {
                    hover.push_str(&format!("\n{errors} error(s), last: {e}"));
                }
                ui.label(RichText::new(text).small().color(color)).on_hover_text(hover);
            }
            if !self.collectors.is_empty() {
                // Counters change without session events: keep them fresh.
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            }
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
