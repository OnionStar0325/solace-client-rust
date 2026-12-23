//! One tab = one broker session. Each tab owns a send/receive view and a
//! browse view; both stay alive while the other mode is shown, so a browse
//! keeps streaming in the background.

mod browse;
mod exchange;
mod send_list;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use eframe::egui::{self, Align, Layout, RichText};
use solace_core::{AliasList, AppConfig, CollectorConfig, ConnectionInfo};
use solace_engine::spool::SpoolConfig;
use solace_engine::{ConnState, Connector, FlowKind, LogTarget, Notify, SessionConfig, SessionEvent, SessionHandle};

use crate::dialogs::collect::CollectAction;
use crate::dialogs::queue_list::{QueueListDialog, QueueTarget};
use crate::{theme, widgets};
use solace_i18n::tr;

use browse::BrowseView;
use exchange::ExchangeView;

/// Max events handled per tab per frame; the rest waits for the next frame.
const EVENTS_PER_FRAME: usize = 4_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Send messages, see replies and consumed messages.
    Exchange,
    /// Non-destructive queue browsing.
    Browse,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Mode::Exchange => tr!("mode.exchange"),
            Mode::Browse => tr!("mode.browse"),
        }
    }
}

/// Translated connection state.
pub fn conn_label(state: &ConnState) -> &'static str {
    match state {
        ConnState::Connecting => tr!("conn.connecting"),
        ConnState::Connected => tr!("conn.connected"),
        ConnState::Reconnecting => tr!("conn.reconnecting"),
        ConnState::Disconnected(_) => tr!("conn.disconnected"),
        ConnState::Failed(_) => tr!("conn.failed"),
    }
}

/// Translated queue / topic label.
pub fn dest_label(kind: solace_engine::DestKind) -> &'static str {
    match kind {
        solace_engine::DestKind::Queue => tr!("dest.queue"),
        solace_engine::DestKind::Topic => tr!("dest.topic"),
    }
}

/// Read-only app state the views need.
pub struct Shared<'a> {
    pub config: &'a AppConfig,
    pub aliases: &'a AliasList,
}

/// What a view asks its tab to do.
pub enum ViewAction {
    None,
    PickQueue(QueueTarget),
    /// Add a message body to the send list of the exchange view.
    AddToSendList(String),
}

pub struct SessionTab {
    id: u64,
    /// Name given by the user (tab rename); `None` = profile name.
    custom_title: Option<String>,
    info: ConnectionInfo,
    connector: Arc<dyn Connector>,
    notify: Notify,
    handle: SessionHandle,
    session_config: SessionConfig,
    pub state: ConnState,
    pub mode: Mode,
    exchange: ExchangeView,
    browse: BrowseView,
    queues: QueueListDialog,
    unseen: [usize; 2],
    auto_browse: bool,
    /// Screenshot helper: open the queue picker with this name filter once
    /// browsing runs.
    debug_queues: Option<String>,
}

impl SessionTab {
    pub fn new(
        id: u64,
        info: ConnectionInfo,
        mode: Mode,
        connector: Arc<dyn Connector>,
        notify: Notify,
        config: &AppConfig,
    ) -> Self {
        let session_config = SessionConfig { spool: config.spool_enabled.then(|| SpoolConfig::from_app(config)) };
        let handle = SessionHandle::spawn_with(connector.clone(), info.clone(), notify.clone(), session_config.clone());
        let base = egui::Id::new(("tab", id));
        Self {
            exchange: ExchangeView::new(base.with("exchange"), &info, config.max_records),
            browse: BrowseView::new(base.with("browse"), &info, config),
            queues: QueueListDialog::new(base.with("queues")),
            id,
            custom_title: None,
            info,
            connector,
            notify,
            handle,
            session_config,
            state: ConnState::Connecting,
            mode,
            unseen: [0; 2],
            auto_browse: mode == Mode::Browse,
            debug_queues: None,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    /// Tab name: the user's name for it, else the profile name.
    pub fn title(&self) -> &str {
        self.custom_title.as_deref().unwrap_or_else(|| self.info.display_name())
    }

    /// Profile name (shown when the custom name is cleared).
    pub fn default_title(&self) -> &str {
        self.info.display_name()
    }

    pub fn custom_title(&self) -> Option<&str> {
        self.custom_title.as_deref()
    }

    /// New tab on the same connection with the same mode, name, inputs and
    /// flow options. Receive / browse do not start (not even in Browse mode)
    /// and the logs start empty.
    pub fn duplicate(&self, id: u64, config: &AppConfig) -> SessionTab {
        let mut tab = SessionTab::new(id, self.info.clone(), self.mode, self.connector.clone(), self.notify.clone(), config);
        tab.auto_browse = false;
        tab.custom_title = self.custom_title.clone();
        tab.exchange.copy_inputs_from(&self.exchange);
        tab.browse.copy_inputs_from(&self.browse);
        for kind in [FlowKind::Browse, FlowKind::Consume] {
            let (from, to) = (self.handle.settings(kind), tab.handle.settings(kind));
            to.exclude.store(from.exclude.load(Ordering::Relaxed), Ordering::Relaxed);
            to.format_json.store(from.format_json.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        tab
    }

    /// Rename the tab; empty or the profile name restores the default.
    pub fn set_title(&mut self, title: Option<String>) {
        self.custom_title = title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty() && t != self.info.display_name());
    }

    /// Running receive / browse flows and list sends, as text for the close confirmation.
    pub fn activity(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(source) = self.exchange.receiving() {
            out.push(tr!("close.receiving", source = source));
        }
        if let Some(source) = self.browse.browsing() {
            out.push(tr!("close.browsing", source = source));
        }
        if let Some((done, total)) = self.exchange.send_list_progress() {
            out.push(tr!("close.sending", done = done, total = total));
        }
        out
    }

    /// Profile alias this tab was opened with.
    pub fn alias(&self) -> &str {
        &self.info.alias
    }

    fn reconnect(&mut self) {
        self.handle = SessionHandle::spawn_with(
            self.connector.clone(),
            self.info.clone(),
            self.notify.clone(),
            self.session_config.clone(),
        );
        self.state = ConnState::Connecting;
        self.exchange.reset_flow();
        self.browse.reset_flow();
    }

    /// Apply pending session events. Returns `true` if more are queued.
    pub fn pump(&mut self) -> bool {
        for ev in self.handle.drain(EVENTS_PER_FRAME) {
            match ev {
                SessionEvent::State(s) => {
                    let text = match &s {
                        ConnState::Failed(why) | ConnState::Disconnected(why) => format!("{}: {why}", conn_label(&s)),
                        other => conn_label(other).to_string(),
                    };
                    let record = Arc::new(match s {
                        ConnState::Failed(_) | ConnState::Disconnected(_) => solace_engine::Record::error(text),
                        _ => solace_engine::Record::info(text),
                    });
                    self.exchange.log.push(record.clone());
                    self.browse.log.push(record);
                    if s.is_connected() && std::mem::take(&mut self.auto_browse) {
                        self.browse.auto_start(&self.handle);
                    }
                    self.state = s;
                }
                SessionEvent::Flow { kind: FlowKind::Browse, state, queue } => self.browse.on_flow(state, queue),
                SessionEvent::Flow { kind: FlowKind::Consume, state, queue } => self.exchange.on_flow(state, queue),
                SessionEvent::Record { target, record } => {
                    let (log, idx, mode) = match target {
                        LogTarget::Exchange => (&mut self.exchange.log, 0, Mode::Exchange),
                        LogTarget::Browse => (&mut self.browse.log, 1, Mode::Browse),
                    };
                    log.push(record);
                    if self.mode != mode {
                        self.unseen[idx] += 1;
                    }
                }
                SessionEvent::SendFinished { ticket, ok } => self.exchange.on_send_finished(ticket, ok),
                SessionEvent::BatchFinished { first_ticket } => self.exchange.on_batch_finished(first_ticket),
                SessionEvent::SpoolStarted { files } => self.browse.on_spool_started(files),
                SessionEvent::Spooled { rows } => {
                    if self.mode != Mode::Browse {
                        self.unseen[1] += rows.len();
                    }
                    self.browse.log.push_spooled(rows);
                }
                SessionEvent::SpoolEvicted { through_segment } => self.browse.log.evict_through(through_segment),
                SessionEvent::CollectStarted { collectors } => self.browse.on_collect_started(collectors),
            }
        }
        self.handle.has_pending()
    }

    /// Browse topics instead of the profile queue (used by `--topics`).
    pub fn set_browse_topics(&mut self, topics: &str) {
        self.browse.set_topics(topics);
    }

    pub fn focus_search(&mut self) {
        match self.mode {
            Mode::Exchange => self.exchange.log.focus_search(),
            Mode::Browse => self.browse.log.focus_search(),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, shared: &Shared<'_>) {
        self.header(ui);
        let action = match self.mode {
            Mode::Exchange => self.exchange.ui(ui, &self.handle, shared, self.state.is_connected()),
            Mode::Browse => {
                self.browse.log.add_to_list = Some(self.exchange.add_to_list());
                self.browse.ui(ui, &self.handle, self.state.is_connected())
            }
        };
        match action {
            ViewAction::None => {}
            ViewAction::PickQueue(target) => {
                self.queues.open(target, self.connector.clone(), self.info.clone(), self.notify.clone());
            }
            ViewAction::AddToSendList(body) => self.exchange.add_to_send_list(body),
        }
    }

    /// Floating windows owned by this tab.
    /// Floating windows owned by this tab. Returns a collector preset the
    /// user asked to save to the configuration file.
    pub fn windows(&mut self, ctx: &egui::Context, config: &AppConfig) -> Option<CollectorConfig> {
        if let Some(filter) = self.debug_queues.take_if(|_| self.browse.running()) {
            self.queues.open(QueueTarget::BrowseQueue, self.connector.clone(), self.info.clone(), self.notify.clone());
            self.queues.count_when_loaded(filter);
        }
        let title = self.title().to_string();
        if let Some((target, queue)) = self.queues.show(ctx, &title) {
            match target {
                QueueTarget::SendDestination => self.exchange.set_destination_queue(queue),
                QueueTarget::ConsumeQueue => self.exchange.set_consume_queue(queue),
                QueueTarget::BrowseQueue => self.browse.set_queue(queue),
            }
        }
        let active = self.browse.collecting();
        match self.browse.collect_dialog.show(ctx, &title, &config.collectors, active) {
            CollectAction::Apply(cfg) => self.handle.set_collectors(vec![cfg]),
            CollectAction::Disable => self.handle.set_collectors(Vec::new()),
            CollectAction::SavePreset(cfg) => return Some(cfg),
            CollectAction::None => {}
        }
        None
    }

    /// Screenshot helper: open the collect dialog, loaded with `preset`.
    pub fn debug_collect(&mut self, preset: Option<&CollectorConfig>) {
        if let Some(p) = preset {
            self.browse.collect_dialog.load(p);
        }
        self.browse.collect_dialog.open = true;
    }

    /// Screenshot helper: queue picker with consumer counts (opened once
    /// the browse flow runs, so it is counted).
    pub fn debug_queues(&mut self, filter: &str) {
        self.debug_queues = Some(filter.to_string());
    }

    /// Screenshot helper: publish `body` with Listen reply once connected.
    pub fn debug_send(&mut self, body: &str) {
        self.exchange.debug_send(body);
    }

    /// Screenshot helper: sample send list, sent once connected.
    pub fn debug_send_list(&mut self) {
        self.exchange.debug_send_list();
    }

    /// Screenshot helper: show the queue consume confirmation.
    pub fn debug_consume(&mut self) {
        self.exchange.debug_consume();
    }

    /// Screenshot helper: search the log of the current mode.
    pub fn debug_search(&mut self, text: &str) {
        match self.mode {
            Mode::Exchange => self.exchange.log.debug_search(text),
            Mode::Browse => self.browse.log.debug_search(text),
        }
    }

    /// Screenshot helper: select the newest message of the current mode.
    pub fn debug_select(&mut self) {
        match self.mode {
            Mode::Exchange => self.exchange.log.debug_select(),
            Mode::Browse => self.browse.log.debug_select(),
        }
    }

    /// Start collection filters (used by `--collect`).
    pub fn set_collectors(&self, collectors: Vec<CollectorConfig>) {
        self.handle.set_collectors(collectors);
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let p = theme::palette(ui);
        widgets::toolbar(ui, |ui| {
            let labels: Vec<String> = [Mode::Exchange, Mode::Browse]
                .iter()
                .zip(self.unseen)
                .map(|(m, n)| if n > 0 { format!("{} ({n})", m.label()) } else { m.label().to_string() })
                .collect();
            if widgets::segmented(ui, &mut self.mode, &[(Mode::Exchange, &labels[0]), (Mode::Browse, &labels[1])]) {
                self.unseen[match self.mode {
                    Mode::Exchange => 0,
                    Mode::Browse => 1,
                }] = 0;
            }
            ui.separator();
            let status = widgets::status(ui, theme::conn_color(p, &self.state), conn_label(&self.state));
            if let ConnState::Failed(why) | ConnState::Disconnected(why) = &self.state {
                status.on_hover_text(why);
            }
            ui.label(
                RichText::new(format!("{}@{} · {}", self.info.user_name, self.info.vpn_name, self.info.host_name))
                    .color(p.text_dim),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can_reconnect = matches!(self.state, ConnState::Failed(_) | ConnState::Disconnected(_));
                if widgets::button(ui, tr!("conn.reconnect"), can_reconnect).clicked() {
                    self.reconnect();
                }
            });
        });
    }
}
