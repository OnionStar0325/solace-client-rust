//! Send / receive mode: message editor, publish or request, reply listening,
//! send list, optional queue consumer, and the exchange log.

use std::time::Duration;

use eframe::egui::{self, text::CCursor, text::CCursorRange, Event, Key, KeyboardShortcut, Modifiers, RichText};
use solace_core::{content, ConnectionInfo, History};
use solace_engine::{DestKind, Destination, FlowKind, FlowSource, FlowState, PayloadEncoding, SessionHandle};

use super::send_list::{ListAction, SendContext, SendItem, SendList};
use super::{dest_label, Shared, ViewAction};
use crate::dialogs::queue_list::QueueTarget;
use crate::message_log::{AddToList, LogAction, LogStore, MessageLog};
use crate::{theme, widgets};
use solace_i18n::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendMode {
    Publish,
    Request,
}

pub struct ExchangeView {
    id: egui::Id,
    time_key: Option<String>,
    dest_kind: DestKind,
    dest: String,
    reply_kind: DestKind,
    reply_queue: String,
    listen_reply: bool,
    send_mode: SendMode,
    persistent: bool,
    encoding: PayloadEncoding,
    editor: String,
    history: History<String>,
    pending: Option<u64>,
    send_list: SendList,
    show_list: bool,
    /// Receive source: queue (consume) or topic subscriptions.
    recv_kind: DestKind,
    consume_queue: String,
    recv_topics: String,
    consume_state: FlowState,
    /// Source of the running receive flow (queue or `topic:...`).
    active_source: String,
    pub log: MessageLog,
    /// Screenshot helper: body to publish once connected.
    debug_send: Option<String>,
    /// Screenshot helper: send the list once connected.
    debug_list: bool,
    /// Queue waiting for the user to confirm consuming (messages are removed).
    confirm_consume: Option<String>,
}

impl ExchangeView {
    pub fn new(id: egui::Id, info: &ConnectionInfo, capacity: usize) -> Self {
        Self {
            id,
            time_key: info.time_key_variable.clone(),
            dest_kind: DestKind::Queue,
            dest: info.queue_name.clone(),
            reply_kind: DestKind::Queue,
            reply_queue: info.reply_queue_name.clone(),
            listen_reply: false,
            send_mode: SendMode::Publish,
            persistent: true,
            encoding: PayloadEncoding::SdtStream,
            editor: String::new(),
            history: History::new(200),
            pending: None,
            send_list: SendList::default(),
            show_list: true,
            recv_kind: DestKind::Queue,
            consume_queue: info.reply_queue_name.clone(),
            recv_topics: String::new(),
            consume_state: FlowState::Idle,
            active_source: String::new(),
            log: MessageLog::new(id.with("log"), LogStore::memory(capacity)),
            debug_send: None,
            debug_list: false,
            confirm_consume: None,
        }
    }

    /// Take over the inputs and the send list of `other` (tab duplicate);
    /// logs, pending sends and running flows are not copied.
    pub fn copy_inputs_from(&mut self, other: &ExchangeView) {
        self.dest_kind = other.dest_kind;
        self.dest = other.dest.clone();
        self.reply_kind = other.reply_kind;
        self.reply_queue = other.reply_queue.clone();
        self.listen_reply = other.listen_reply;
        self.send_mode = other.send_mode;
        self.persistent = other.persistent;
        self.encoding = other.encoding;
        self.editor = other.editor.clone();
        self.send_list.copy_items_from(&other.send_list);
        self.show_list = other.show_list;
        self.recv_kind = other.recv_kind;
        self.consume_queue = other.consume_queue.clone();
        self.recv_topics = other.recv_topics.clone();
    }

    pub fn debug_consume(&mut self) {
        self.confirm_consume = Some(self.consume_queue.trim().to_string());
    }

    pub fn debug_send(&mut self, body: &str) {
        self.debug_send = Some(body.to_string());
    }

    /// Fill the list with samples for the profile queue and send it once
    /// connected.
    pub fn debug_send_list(&mut self) {
        for body in ["{ \"orderId\": \"ORD-${TimeKey}\", \"qty\": $[1,2,3] }", "{ \"type\": \"PING\" }", "plain text"] {
            self.add_to_send_list(body.into());
        }
        self.debug_list = true;
    }

    pub fn reset_flow(&mut self) {
        self.consume_state = FlowState::Idle;
        self.pending = None;
        self.send_list.end_run();
    }

    pub fn on_flow(&mut self, state: FlowState, queue: String) {
        if let FlowState::Failed(why) = &state {
            self.log.push(std::sync::Arc::new(solace_engine::Record::error(tr!("exchange.receive_failed", queue = queue, why = why))));
        }
        self.consume_state = state;
        self.active_source = queue;
    }

    /// Source being received from, while the receive flow runs (or is paused).
    pub fn receiving(&self) -> Option<&str> {
        matches!(self.consume_state, FlowState::Running | FlowState::Starting | FlowState::Paused)
            .then_some(self.active_source.as_str())
    }

    pub fn on_send_finished(&mut self, ticket: u64, ok: bool) {
        if self.pending == Some(ticket) {
            self.pending = None;
        }
        self.send_list.on_send_finished(ticket, ok);
    }

    pub fn on_batch_finished(&mut self, first_ticket: u64) {
        self.send_list.on_batch_finished(first_ticket);
    }

    /// (sent, total) while the send list is being sent.
    pub fn send_list_progress(&self) -> Option<(usize, usize)> {
        self.send_list.progress()
    }

    pub fn add_to_list(&self) -> AddToList {
        AddToList { count: self.send_list.len(), enabled: !self.dest.trim().is_empty() }
    }

    /// Add `body` with the current destination and options.
    pub fn add_to_send_list(&mut self, body: String) {
        if let Some(item) = self.item(body) {
            self.send_list.push(item);
        }
    }

    pub fn set_destination_queue(&mut self, queue: String) {
        self.dest_kind = DestKind::Queue;
        self.dest = queue;
    }

    pub fn set_consume_queue(&mut self, queue: String) {
        self.consume_queue = queue;
    }

    /// `body` with the entered destination and options; `None` without a
    /// destination.
    fn item(&self, body: String) -> Option<SendItem> {
        let name = self.dest.trim();
        let reply = self.reply_queue.trim();
        let listen = self.send_mode == SendMode::Publish && self.listen_reply && !reply.is_empty();
        (!name.is_empty()).then(|| SendItem {
            destination: Destination { kind: self.dest_kind, name: name.to_string() },
            mode: self.send_mode,
            persistent: self.persistent,
            encoding: self.encoding,
            reply: listen.then(|| Destination { kind: self.reply_kind, name: reply.to_string() }),
            body,
        })
    }

    /// Put a list item into the editor and the send options.
    fn load_item(&mut self, item: SendItem) {
        self.dest_kind = item.destination.kind;
        self.dest = item.destination.name;
        self.send_mode = item.mode;
        self.persistent = item.persistent;
        self.encoding = item.encoding;
        self.listen_reply = item.reply.is_some();
        if let Some(reply) = item.reply {
            self.reply_kind = reply.kind;
            self.reply_queue = reply.name;
        }
        self.editor = item.body;
    }

    fn send_context(&self, shared: &Shared<'_>) -> SendContext {
        SendContext {
            time_key: self.time_key.clone(),
            reply_timeout: Duration::from_millis(shared.config.reply_timeout_ms),
            request_timeout: Duration::from_millis(shared.config.request_timeout_ms),
        }
    }

    fn send(&mut self, handle: &SessionHandle, shared: &Shared<'_>) {
        let Some(item) = self.item(self.editor.clone()) else { return };
        self.history.push(self.editor.clone());
        self.pending = Some(handle.send_one(item.outgoing(&self.send_context(shared))));
        self.log.set_auto_scroll(true);
    }

    /// Send the given rows of the send list in order.
    fn send_rows(&mut self, handle: &SessionHandle, shared: &Shared<'_>, rows: Vec<usize>) {
        let ctx = self.send_context(shared);
        let messages = self.send_list.items(&rows).into_iter().map(move |item| item.outgoing(&ctx));
        self.send_list.start(handle.send_batch(messages), rows);
        self.log.set_auto_scroll(true);
    }

    fn send_list_ui(&mut self, ui: &mut egui::Ui, handle: &SessionHandle, shared: &Shared<'_>, connected: bool) {
        let form = self.item(String::new());
        let can_send = connected && self.pending.is_none();
        let can_update = form.is_some() && !self.editor.is_empty();
        match self.send_list.ui(ui, self.id.with("send-list"), form.as_ref(), can_send, can_update) {
            ListAction::None => {}
            ListAction::Load(item) => self.load_item(item),
            ListAction::Update => {
                if let Some(item) = self.item(self.editor.clone()) {
                    self.send_list.update_selected(item);
                }
            }
            ListAction::Send(rows) => self.send_rows(handle, shared, rows),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, handle: &SessionHandle, shared: &Shared<'_>, connected: bool) -> ViewAction {
        let mut action = ViewAction::None;
        let p = theme::palette(ui);
        if connected {
            if std::mem::take(&mut self.debug_list) {
                self.send_rows(handle, shared, (0..self.send_list.len()).collect());
            }
            if let Some(body) = self.debug_send.take() {
                self.dest_kind = DestKind::Topic;
                self.dest = "demo/orders/kr".into();
                self.send_mode = SendMode::Publish;
                self.listen_reply = true;
                self.reply_kind = DestKind::Queue;
                self.editor = body.clone();
                self.send(handle, shared);
                self.editor = body;
            }
        }

        widgets::toolbar(ui, |ui| {
            widgets::segmented(ui, &mut self.dest_kind, &[(DestKind::Queue, dest_label(DestKind::Queue)), (DestKind::Topic, dest_label(DestKind::Topic))]);
            ui.add(egui::TextEdit::singleline(&mut self.dest).desired_width(theme::QUEUE_W).hint_text(tr!("exchange.destination_hint")));
            if ui.button("…").on_hover_text(tr!("common.pick_queue")).clicked() {
                action = ViewAction::PickQueue(QueueTarget::SendDestination);
            }
            ui.separator();
            widgets::segmented(ui, &mut self.send_mode, &[(SendMode::Publish, tr!("exchange.publish")), (SendMode::Request, tr!("exchange.request"))]);
            ui.add_enabled(self.send_mode == SendMode::Publish, egui::Checkbox::new(&mut self.persistent, tr!("exchange.persistent")));
            egui::ComboBox::from_id_salt(self.id.with("encoding"))
                .selected_text(encoding_label(self.encoding))
                .show_ui(ui, |ui| {
                    for e in [PayloadEncoding::SdtStream, PayloadEncoding::Binary] {
                        ui.selectable_value(&mut self.encoding, e, encoding_label(e));
                    }
                });
        });
        widgets::toolbar(ui, |ui| {
            let publish = self.send_mode == SendMode::Publish;
            ui.add_enabled(publish, egui::Checkbox::new(&mut self.listen_reply, tr!("exchange.listen_reply")));
            let reply_on = publish && self.listen_reply;
            ui.add_enabled_ui(reply_on, |ui| {
                widgets::segmented(ui, &mut self.reply_kind, &[(DestKind::Queue, dest_label(DestKind::Queue)), (DestKind::Topic, dest_label(DestKind::Topic))]);
            });
            let hint = if self.reply_kind == DestKind::Queue { tr!("exchange.reply_queue_hint") } else { tr!("exchange.reply_topic_hint") };
            ui.add_enabled(reply_on, egui::TextEdit::singleline(&mut self.reply_queue).desired_width(theme::QUEUE_W_SHORT).hint_text(hint))
                .on_hover_text(tr!("exchange.reply_hover"));
            ui.separator();
            let running = matches!(self.consume_state, FlowState::Running | FlowState::Starting | FlowState::Paused);
            widgets::caption(ui, tr!("exchange.receive"));
            ui.add_enabled_ui(!running, |ui| {
                widgets::segmented(ui, &mut self.recv_kind, &[(DestKind::Queue, dest_label(DestKind::Queue)), (DestKind::Topic, dest_label(DestKind::Topic))]);
            });
            let source = match self.recv_kind {
                DestKind::Queue => {
                    ui.add_enabled(
                        !running,
                        egui::TextEdit::singleline(&mut self.consume_queue).desired_width(theme::QUEUE_W_SHORT).hint_text(tr!("exchange.queue_hint")),
                    );
                    if ui.add_enabled(!running, egui::Button::new("…")).on_hover_text(tr!("common.pick_queue")).clicked() {
                        action = ViewAction::PickQueue(QueueTarget::ConsumeQueue);
                    }
                    FlowSource::Queue(self.consume_queue.trim().to_string())
                }
                DestKind::Topic => {
                    ui.add_enabled(
                        !running,
                        egui::TextEdit::singleline(&mut self.recv_topics)
                            .desired_width(theme::QUEUE_W_SHORT)
                            .hint_text(tr!("exchange.topics_hint")),
                    )
                    .on_hover_text(tr!("exchange.topics_hover"));
                    FlowSource::topics_from(&self.recv_topics)
                }
            };
            if running {
                if ui.button(tr!("common.stop")).clicked() {
                    handle.stop_flow(FlowKind::Consume);
                }
            } else if widgets::button(ui, tr!("common.start"), connected && !source.is_empty())
                .on_hover_text(match self.recv_kind {
                    DestKind::Queue => tr!("exchange.start_queue_hover"),
                    DestKind::Topic => tr!("exchange.start_topic_hover"),
                })
                .clicked()
            {
                self.start_receive(handle, source);
            }
            widgets::status(ui, theme::flow_color(p, &self.consume_state), flow_label(&self.consume_state));
        });

        self.confirm_consume_ui(ui.ctx(), handle, connected);

        egui::TopBottomPanel::top(self.id.with("editor-panel"))
            .resizable(true)
            .default_height((ui.available_height() * 0.35).clamp(140.0, 320.0))
            .min_height(120.0)
            .frame(egui::Frame::new().fill(p.panel).inner_margin(egui::Margin::same(6)))
            .show_inside(ui, |ui| {
                if self.show_list {
                    let width = ui.available_width();
                    egui::SidePanel::right(self.id.with("send-list-panel"))
                        .resizable(true)
                        .default_width(width * 0.42)
                        .width_range(240.0..=(width * 0.7).max(240.0))
                        .frame(egui::Frame::new().inner_margin(egui::Margin { left: 8, ..Default::default() }))
                        .show_inside(ui, |ui| self.send_list_ui(ui, handle, shared, connected));
                }
                // The gap keeps the editor off the divider; touching it, the
                // editor would take the drag that resizes the list.
                let gap = if self.show_list { 8 } else { 0 };
                egui::CentralPanel::default()
                    .frame(egui::Frame::new().inner_margin(egui::Margin { right: gap, ..Default::default() }))
                    .show_inside(ui, |ui| self.editor_ui(ui, handle, shared, connected));
            });

        egui::CentralPanel::default().frame(egui::Frame::new()).show_inside(ui, |ui| {
            self.log.add_to_list = Some(self.add_to_list());
            match self.log.ui(ui, true) {
                LogAction::None => {}
                LogAction::UseContent(text) => self.editor = text,
                LogAction::AddToList(body) => self.add_to_send_list(body),
            }
        });
        action
    }

    /// "Messages are removed from the queue" confirmation; consuming starts
    /// only on OK.
    fn confirm_consume_ui(&mut self, ctx: &egui::Context, handle: &SessionHandle, connected: bool) {
        let Some(queue) = self.confirm_consume.clone() else { return };
        let mut decision = None;
        let modal = egui::Modal::new(self.id.with("confirm-consume")).show(ctx, |ui| {
            let p = theme::palette(ui);
            ui.set_width(440.0);
            ui.heading(tr!("exchange.consume_confirm_title"));
            ui.add_space(6.0);
            ui.label(RichText::new(tr!("exchange.consume_confirm_text", queue = queue)).color(p.warn));
            ui.add_space(4.0);
            ui.label(RichText::new(tr!("exchange.consume_confirm_note")).small().color(p.text_dim));
            ui.separator();
            ui.horizontal(|ui| {
                if widgets::primary(ui, tr!("common.ok"), connected).clicked() {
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
        if let Some(ok) = decision {
            self.finish_consume_confirm(ok, handle);
        }
    }

    /// Start button: topics subscribe at once; a queue is consumed (messages
    /// removed) only after the user confirms.
    fn start_receive(&mut self, handle: &SessionHandle, source: FlowSource) {
        match source {
            FlowSource::Queue(queue) => self.confirm_consume = Some(queue),
            topics => handle.start_source(FlowKind::Consume, topics),
        }
    }

    fn finish_consume_confirm(&mut self, ok: bool, handle: &SessionHandle) {
        if let Some(queue) = self.confirm_consume.take() {
            if ok {
                handle.start_source(FlowKind::Consume, FlowSource::Queue(queue));
            }
        }
    }

    fn editor_ui(&mut self, ui: &mut egui::Ui, handle: &SessionHandle, shared: &Shared<'_>, connected: bool) {
        let p = theme::palette(ui);
        let editor_id = self.id.with("editor");
        let has_message = !self.dest.trim().is_empty() && !self.editor.is_empty();
        let can_send = connected && self.pending.is_none() && !self.send_list.running() && has_message;
        let mut do_send = false;

        ui.horizontal_wrapped(|ui| {
            if widgets::primary(ui, tr!("exchange.send"), can_send).on_hover_text("Ctrl+Enter").clicked() {
                do_send = true;
            }
            if self.pending.is_some() {
                ui.spinner();
            }
            if widgets::button(ui, tr!("send_list.add"), has_message)
                .on_hover_text(tr!("send_list.add_hover"))
                .on_disabled_hover_text(tr!("send_list.need_destination"))
                .clicked()
            {
                self.add_to_send_list(self.editor.clone());
            }
            if widgets::button(ui, tr!("common.format_json"), !self.editor.is_empty()).clicked() {
                if let Some(pretty) = content::pretty_json(&self.editor) {
                    self.editor = pretty;
                }
            }
            if widgets::button(ui, tr!("exchange.remove_escapes"), !self.editor.is_empty()).clicked() {
                self.editor = content::remove_escapes(&self.editor);
            }
            if widgets::button(ui, tr!("common.clear"), !self.editor.is_empty()).clicked() {
                self.editor.clear();
            }
            ui.toggle_value(&mut self.show_list, tr!("send_list.title", n = self.send_list.len()));
            ui.separator();
            let mut hint = tr!("exchange.history", n = self.history.len());
            if !shared.aliases.is_empty() {
                hint.push_str(" · ");
                hint.push_str(&tr!("exchange.aliases", n = shared.aliases.items().len()));
            }
            if let Some(tk) = self.time_key.as_deref().filter(|t| !t.is_empty()) {
                hint.push_str(" · ");
                hint.push_str(&tr!("exchange.time_key", key = tk));
            }
            // Moves to the next row as a whole instead of breaking inside.
            ui.add(egui::Label::new(RichText::new(hint).small().color(p.text_dim)).extend());
        });

        let focused = ui.memory(|m| m.has_focus(editor_id));
        if focused {
            let (up, down, send) = ui.input_mut(|i| {
                (
                    i.consume_key(Modifiers::ALT, Key::ArrowUp),
                    i.consume_key(Modifiers::ALT, Key::ArrowDown),
                    i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::Enter)),
                )
            });
            if up {
                if let Some(t) = self.history.older() {
                    self.editor = t.clone();
                }
            }
            if down {
                if let Some(t) = self.history.newer() {
                    self.editor = t.clone();
                }
            }
            do_send |= send && can_send;
        }
        let alias_trigger = focused
            && !shared.aliases.is_empty()
            && ui.input(|i| {
                i.events.iter().any(|e| match e {
                    Event::Text(t) => t == " ",
                    Event::Key { key: Key::Enter, pressed: true, .. } => true,
                    _ => false,
                })
            });

        egui::ScrollArea::vertical().id_salt(self.id.with("editor-scroll")).auto_shrink([false, false]).show(ui, |ui| {
            let output = egui::TextEdit::multiline(&mut self.editor)
                .id(editor_id)
                .code_editor()
                .desired_width(f32::INFINITY)
                .desired_rows(10)
                .hint_text(tr!("exchange.editor_hint"))
                .show(ui);
            if alias_trigger && output.response.changed() {
                if let Some(range) = output.cursor_range {
                    let cursor = range.primary.ccursor.index;
                    if let Some((text, new_cursor)) = shared.aliases.expand_at(&self.editor, cursor) {
                        self.editor = text;
                        let mut state = output.state;
                        state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(new_cursor))));
                        state.store(ui.ctx(), editor_id);
                    }
                }
            }
        });

        if do_send {
            self.send(handle, shared);
        }
    }
}

pub fn flow_label(state: &FlowState) -> &'static str {
    match state {
        FlowState::Idle => tr!("flow.idle"),
        FlowState::Starting => tr!("flow.starting"),
        FlowState::Running => tr!("flow.running"),
        FlowState::Paused => tr!("flow.paused"),
        FlowState::Failed(_) => tr!("flow.failed"),
    }
}

pub fn encoding_label(e: PayloadEncoding) -> &'static str {
    match e {
        PayloadEncoding::SdtStream => tr!("encoding.sdt_stream"),
        PayloadEncoding::Binary => tr!("encoding.binary"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solace_engine::{ConnState, SessionEvent};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn wait(handle: &SessionHandle, secs: u64, pred: impl Fn(&SessionEvent) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            if handle.drain(1_000).iter().any(&pred) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn consume_running(e: &SessionEvent) -> bool {
        matches!(e, SessionEvent::Flow { kind: FlowKind::Consume, state: FlowState::Running, .. })
    }

    /// Items keep their own destination; a failure leaves the rest unsent.
    #[test]
    fn send_list_loads_and_sends_with_its_own_options() {
        let info = ConnectionInfo { alias: "M".into(), host_name: "mock".into(), queue_name: "DEV/QUEUE".into(), ..Default::default() };
        let handle = SessionHandle::spawn(Arc::new(solace_engine::backend::MockConnector::isolated()), info.clone(), Arc::new(|| {}));
        assert!(wait(&handle, 5, |e| matches!(e, SessionEvent::State(ConnState::Connected))));
        let (config, aliases) = (solace_core::AppConfig::default(), solace_core::AliasList::default());
        let shared = Shared { config: &config, aliases: &aliases };
        let mut view = ExchangeView::new(egui::Id::new("list"), &info, 100);

        view.add_to_send_list("first".into());
        view.dest_kind = DestKind::Topic;
        view.dest = "a/b".into();
        view.listen_reply = true;
        view.reply_queue = "REPLY/DEV/QUEUE".into();
        view.persistent = false;
        view.add_to_send_list("second".into());
        view.dest.clear();
        view.add_to_send_list("no destination".into());
        assert_eq!(view.send_list.len(), 2);

        let items = view.send_list.items(&[0, 1]);
        view.load_item(items[0].clone());
        assert_eq!((view.dest_kind, view.dest.as_str(), view.editor.as_str()), (DestKind::Queue, "DEV/QUEUE", "first"));
        assert!(view.persistent && !view.listen_reply);
        view.load_item(items[1].clone());
        assert_eq!(view.item(view.editor.clone()).as_ref(), Some(&items[1]), "load restores every option");

        let mut sent = Vec::new();
        let mut run = |view: &mut ExchangeView, rows: Vec<usize>| {
            view.send_rows(&handle, &shared, rows);
            let deadline = Instant::now() + Duration::from_secs(5);
            while view.send_list_progress().is_some() && Instant::now() < deadline {
                for ev in handle.drain(100) {
                    match ev {
                        SessionEvent::SendFinished { ticket, ok } => view.on_send_finished(ticket, ok),
                        SessionEvent::BatchFinished { first_ticket } => view.on_batch_finished(first_ticket),
                        SessionEvent::Record { record, .. } if record.kind == solace_engine::RecordKind::Sent => {
                            sent.push((record.destination.clone(), record.content.clone()));
                        }
                        _ => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(view.send_list_progress().is_none(), "run finished");
        };
        run(&mut view, vec![0, 1]);
        assert!(view.send_list.unsent().is_empty(), "everything was sent");

        // The mock rejects an empty destination: the fourth row is not sent.
        let mut bad = items[0].clone();
        bad.destination.name.clear();
        view.send_list.push(bad);
        view.send_list.push(items[0].clone());
        run(&mut view, vec![0, 1, 2, 3]);
        assert_eq!(view.send_list.unsent(), [2, 3]);
        assert_eq!(sent.len(), 5, "2 rows, then 3 of 4: {sent:?}");
        assert_eq!(sent[1], ("topic:a/b".to_string(), "second".to_string()));

        // The panel renders.
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                view.ui(ui, &handle, &shared, true);
            });
        });
        assert_eq!(view.send_list.len(), 4);
    }

    /// Real broker, same variables as `solace-engine/tests/broker.rs` (skipped
    /// without them): placeholders in both send modes, a mixed send list, and
    /// Browse > add to list > send again.
    #[test]
    fn send_list_and_placeholders_on_a_real_broker() {
        let var = |k: &str| std::env::var(k).ok();
        let (Some(host), Some(topic)) = (var("SOLACE_IT_HOST"), var("SOLACE_IT_REQUEST_TOPIC")) else {
            eprintln!("SOLACE_IT_HOST / SOLACE_IT_REQUEST_TOPIC not set; skipped");
            return;
        };
        let info = ConnectionInfo {
            alias: "it".into(),
            host_name: host,
            vpn_name: var("SOLACE_IT_VPN").unwrap_or_else(|| "default".into()),
            user_name: var("SOLACE_IT_USER").unwrap_or_else(|| "admin".into()),
            password: var("SOLACE_IT_PASSWORD").unwrap_or_else(|| "admin".into()),
            queue_name: var("SOLACE_IT_QUEUE").unwrap_or_else(|| "IT/QUEUE".into()),
            time_key_variable: Some("TimeKey".into()),
            ..Default::default()
        };
        let connector = solace_engine::create_connector(solace_engine::BackendKind::Solclient, None);
        let handle = SessionHandle::spawn(connector, info.clone(), Arc::new(|| {}));
        assert!(wait(&handle, 10, |e| matches!(e, SessionEvent::State(ConnState::Connected))), "connected");
        let (config, aliases) = (solace_core::AppConfig::default(), solace_core::AliasList::default());
        let shared = Shared { config: &config, aliases: &aliases };
        let mut view = ExchangeView::new(egui::Id::new("it"), &info, 100);
        // Runs until the view is idle; returns (kind, content) of the records.
        let settle = |view: &mut ExchangeView| {
            let mut records = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(20);
            while (view.pending.is_some() || view.send_list_progress().is_some()) && Instant::now() < deadline {
                for ev in handle.drain(100) {
                    match ev {
                        SessionEvent::SendFinished { ticket, ok } => view.on_send_finished(ticket, ok),
                        SessionEvent::BatchFinished { first_ticket } => view.on_batch_finished(first_ticket),
                        SessionEvent::Record { record, .. } => records.push((record.kind, record.content.clone())),
                        _ => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(view.pending.is_none() && view.send_list_progress().is_none(), "finished");
            records
        };
        let replies = |records: &[(solace_engine::RecordKind, String)]| -> Vec<String> {
            records.iter().filter(|(k, _)| *k == solace_engine::RecordKind::Reply).map(|(_, c)| c.clone()).collect()
        };
        let filled = |text: &str| text.contains("id-7-2") && !text.contains("${") && !text.contains("$[");

        // Editor, request mode: the replier echoes the body it received.
        let body = "id-$[7]-${TimeKey}";
        view.dest_kind = DestKind::Topic;
        view.dest = topic;
        view.send_mode = SendMode::Request;
        view.editor = body.into();
        view.send(&handle, &shared);
        let got = replies(&settle(&mut view));
        assert!(got.len() == 1 && filled(&got[0]), "request: {got:?}");
        view.add_to_send_list(body.into());

        // Publish with Listen reply on a topic.
        view.send_mode = SendMode::Publish;
        view.persistent = false;
        view.listen_reply = true;
        view.reply_kind = DestKind::Topic;
        view.reply_queue = "it/reply/gui".into();
        view.add_to_send_list(body.into());

        // Plain publish to the queue.
        view.listen_reply = false;
        view.persistent = true;
        view.dest_kind = DestKind::Queue;
        view.dest = info.queue_name.clone();
        view.add_to_send_list(body.into());

        view.send_rows(&handle, &shared, vec![0, 1, 2]);
        let got = replies(&settle(&mut view));
        assert!(got.len() == 2 && got.iter().all(|r| filled(r)), "list replies: {got:?}");
        assert!(view.send_list.unsent().is_empty());

        // The queue holds one message; browse it, add it to the list, resend.
        let read_queue = |kind: FlowKind, n: usize| -> Vec<String> {
            handle.start_flow(kind, info.queue_name.clone());
            let mut bodies = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            while bodies.len() < n && Instant::now() < deadline {
                for ev in handle.drain(100) {
                    if let SessionEvent::Record { record, .. } = ev {
                        if matches!(record.kind, solace_engine::RecordKind::Browsed | solace_engine::RecordKind::Received) {
                            bodies.push(record.content.clone());
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            handle.stop_flow(kind);
            bodies
        };
        let browsed = read_queue(FlowKind::Browse, 1);
        assert!(browsed.len() == 1 && filled(&browsed[0]), "queue: {browsed:?}");
        view.add_to_send_list(browsed[0].clone());
        view.send_rows(&handle, &shared, vec![3]);
        settle(&mut view);
        assert_eq!(read_queue(FlowKind::Consume, 2), [browsed[0].clone(), browsed[0].clone()], "original and resent copy");
        // Let the acks reach the broker before the session closes.
        std::thread::sleep(Duration::from_secs(1));
    }

    /// The send list and the editor area follow a drag of their dividers.
    #[test]
    fn editor_and_send_list_can_be_resized() {
        let info = ConnectionInfo { alias: "M".into(), host_name: "mock".into(), queue_name: "DEV/QUEUE".into(), ..Default::default() };
        let handle = SessionHandle::spawn(Arc::new(solace_engine::backend::MockConnector::isolated()), info.clone(), Arc::new(|| {}));
        let (config, aliases) = (solace_core::AppConfig::default(), solace_core::AliasList::default());
        let shared = Shared { config: &config, aliases: &aliases };
        let id = egui::Id::new("resize");
        let mut view = ExchangeView::new(id, &info, 100);
        view.add_to_send_list("a long message ".repeat(30));
        let ctx = egui::Context::default();
        let mut frame = |events: Vec<Event>| {
            let screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 820.0)));
            let _ = ctx.run(egui::RawInput { screen_rect, events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    view.ui(ui, &handle, &shared, true);
                });
            });
        };
        let rect = |name: &str| egui::containers::panel::PanelState::load(&ctx, id.with(name)).unwrap().rect;
        let mut drag = |from: egui::Pos2, to: egui::Pos2| {
            let button = |pos, pressed| Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            frame(vec![]);
            frame(vec![Event::PointerMoved(from)]);
            frame(vec![button(from, true)]);
            frame(vec![Event::PointerMoved(to)]);
            frame(vec![button(to, false)]);
            frame(vec![]);
        };
        drag(egui::Pos2::ZERO, egui::Pos2::ZERO); // first layout

        for (x, width) in [(500.0, 766.0), (900.0, 366.0), (1275.0, 240.0)] {
            let list = rect("send-list-panel");
            drag(list.left_center(), egui::pos2(x, list.center().y));
            let got = rect("send-list-panel").width();
            assert!((got - width).abs() < 10.0, "divider at {x}: list width {got}, expected {width}");
        }
        for y in [600.0, 300.0] {
            let area = rect("editor-panel");
            drag(egui::pos2(300.0, area.bottom()), egui::pos2(300.0, y));
            let got = rect("editor-panel").bottom();
            assert!((got - y).abs() < 10.0, "divider at {y}: editor area ends at {got}");
        }
    }

    /// Start on a queue only asks; Cancel starts nothing, OK starts consuming.
    #[test]
    fn queue_receive_needs_confirmation() {
        let info = ConnectionInfo { alias: "M".into(), host_name: "mock".into(), vpn_name: "v".into(), user_name: "u".into(), ..Default::default() };
        let handle = SessionHandle::spawn(Arc::new(solace_engine::backend::MockConnector::isolated()), info.clone(), Arc::new(|| {}));
        assert!(wait(&handle, 5, |e| matches!(e, SessionEvent::State(ConnState::Connected))));
        let mut view = ExchangeView::new(egui::Id::new("x"), &info, 100);

        view.start_receive(&handle, FlowSource::Queue("DEV/QUEUE".into()));
        assert_eq!(view.confirm_consume.as_deref(), Some("DEV/QUEUE"), "asks first");
        // The dialog renders.
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| view.confirm_consume_ui(ctx, &handle, true));
        assert!(view.confirm_consume.is_some(), "still waiting for the user");
        assert!(!wait(&handle, 1, consume_running), "nothing consumed before OK");

        view.finish_consume_confirm(false, &handle);
        assert!(view.confirm_consume.is_none());
        assert!(!wait(&handle, 1, consume_running), "Cancel does not consume");

        view.start_receive(&handle, FlowSource::Queue("DEV/QUEUE".into()));
        view.finish_consume_confirm(true, &handle);
        assert!(wait(&handle, 5, consume_running), "OK starts consuming");

        // Topics do not remove anything: no confirmation.
        let mut topic_view = ExchangeView::new(egui::Id::new("y"), &info, 100);
        topic_view.start_receive(&handle, FlowSource::topics_from("a/>"));
        assert!(topic_view.confirm_consume.is_none());
    }
}
