//! Send / receive mode: message editor, publish or request, reply listening,
//! optional queue consumer, and the exchange log.

use std::time::Duration;

use eframe::egui::{self, text::CCursor, text::CCursorRange, Event, Key, KeyboardShortcut, Modifiers, RichText};
use solace_core::template::{self, RenderContext};
use solace_core::{content, ConnectionInfo, History};
use solace_engine::{
    DestKind, Destination, FlowKind, FlowSource, FlowState, PayloadEncoding, ReplySpec, RequestSpec, SendSpec, SessionHandle,
};

use super::{dest_label, Shared, ViewAction};
use crate::dialogs::queue_list::QueueTarget;
use crate::message_log::{LogAction, LogStore, MessageLog};
use crate::{theme, widgets};
use solace_i18n::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendMode {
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
            recv_kind: DestKind::Queue,
            consume_queue: info.reply_queue_name.clone(),
            recv_topics: String::new(),
            consume_state: FlowState::Idle,
            active_source: String::new(),
            log: MessageLog::new(id.with("log"), LogStore::memory(capacity)),
            debug_send: None,
            confirm_consume: None,
        }
    }

    /// Take over the inputs of `other` (tab duplicate); logs, pending sends
    /// and running flows are not copied.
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

    pub fn reset_flow(&mut self) {
        self.consume_state = FlowState::Idle;
        self.pending = None;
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

    pub fn on_send_finished(&mut self, ticket: u64) {
        if self.pending == Some(ticket) {
            self.pending = None;
        }
    }

    pub fn set_destination_queue(&mut self, queue: String) {
        self.dest_kind = DestKind::Queue;
        self.dest = queue;
    }

    pub fn set_consume_queue(&mut self, queue: String) {
        self.consume_queue = queue;
    }

    fn send(&mut self, handle: &SessionHandle, shared: &Shared<'_>) {
        let ctx = RenderContext::new(&[], self.time_key.as_deref());
        let payload = template::render(&self.editor, &ctx, &mut rand::thread_rng());
        self.history.push(self.editor.clone());
        let destination = Destination { kind: self.dest_kind, name: self.dest.trim().to_string() };
        let ticket = match self.send_mode {
            SendMode::Publish => handle.send(SendSpec {
                destination,
                payload,
                encoding: self.encoding,
                persistent: self.persistent,
                reply: (self.listen_reply && !self.reply_queue.trim().is_empty()).then(|| ReplySpec {
                    destination: Destination { kind: self.reply_kind, name: self.reply_queue.trim().to_string() },
                    timeout: Duration::from_millis(shared.config.reply_timeout_ms),
                }),
            }),
            SendMode::Request => handle.request(RequestSpec {
                destination,
                payload,
                encoding: self.encoding,
                timeout: Duration::from_millis(shared.config.request_timeout_ms),
            }),
        };
        self.pending = Some(ticket);
        self.log.set_auto_scroll(true);
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, handle: &SessionHandle, shared: &Shared<'_>, connected: bool) -> ViewAction {
        let mut action = ViewAction::None;
        let p = theme::palette(ui);
        if connected {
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
            ui.add(egui::TextEdit::singleline(&mut self.dest).desired_width(theme::FIELD_W).hint_text(tr!("exchange.destination_hint")));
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
            ui.add_enabled(reply_on, egui::TextEdit::singleline(&mut self.reply_queue).desired_width(theme::FIELD_W_SHORT).hint_text(hint))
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
                        egui::TextEdit::singleline(&mut self.consume_queue).desired_width(theme::FIELD_W_SHORT).hint_text(tr!("exchange.queue_hint")),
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
                            .desired_width(theme::FIELD_W_SHORT + 60.0)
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
            .show_inside(ui, |ui| self.editor_ui(ui, handle, shared, connected));

        egui::CentralPanel::default().frame(egui::Frame::new()).show_inside(ui, |ui| {
            if let LogAction::UseContent(text) = self.log.ui(ui, true) {
                self.editor = text;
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
        let can_send = connected && self.pending.is_none() && !self.dest.trim().is_empty() && !self.editor.is_empty();
        let mut do_send = false;

        ui.horizontal(|ui| {
            if widgets::primary(ui, tr!("exchange.send"), can_send).on_hover_text("Ctrl+Enter").clicked() {
                do_send = true;
            }
            if self.pending.is_some() {
                ui.spinner();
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
            ui.label(RichText::new(hint).small().color(p.text_dim));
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

fn encoding_label(e: PayloadEncoding) -> &'static str {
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
