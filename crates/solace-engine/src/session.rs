//! Per-connection actor used by GUI tabs.
//!
//! Threads per session:
//! * **control** – connects, then owns the queue flows (start/pause/resume/stop);
//! * **sender** – runs sends and requests, so a 5 s reply wait never blocks
//!   flow control or the UI;
//! * **processor** – exclude filter + JSON formatting of inbound messages.
//!
//! All UI-facing traffic goes through one bounded event channel. When the UI
//! falls behind, the channel fills and back-pressure reaches the broker flow
//! window instead of growing memory without limit (the .NET client appended
//! every message to an unbounded RichTextBox / list).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crossbeam_channel::{bounded, unbounded, Receiver, Sender, TrySendError};
use solace_core::{content, ConnectionInfo, ExcludeFilter};

use crate::backend::{Connection, Connector, FlowHandle};
use crate::model::*;
use crate::pipeline::{FlowSettings, FlowStats, Processor};

const RAW_CHANNEL: usize = 1_024;
const EVENT_CHANNEL: usize = 8_192;

/// Wakes the UI (e.g. `egui::Context::request_repaint`).
pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// Filled with the flow handle once the flow is bound; used for acks.
type AckSlot = OnceLock<Arc<dyn FlowHandle>>;

/// Inbound message on its way from a flow callback to the processor.
struct Raw {
    kind: FlowKind,
    msg: InboundMessage,
    ack: Arc<AckSlot>,
}

#[derive(Debug, Clone)]
pub enum SessionEvent {
    State(ConnState),
    Flow { kind: FlowKind, state: FlowState, queue: String },
    Record { target: LogTarget, record: Arc<Record> },
    SendFinished { ticket: u64, ok: bool },
}

enum Command {
    Job(Job),
    StartFlow { kind: FlowKind, queue: String },
    PauseFlow(FlowKind),
    ResumeFlow(FlowKind),
    StopFlow(FlowKind),
}

enum Job {
    Send { ticket: u64, spec: SendSpec },
    Request { ticket: u64, spec: RequestSpec },
}

pub struct SessionHandle {
    info: ConnectionInfo,
    cmd_tx: Sender<Command>,
    events: Receiver<SessionEvent>,
    settings: [Arc<FlowSettings>; 2],
    stats: [Arc<FlowStats>; 2],
    next_ticket: AtomicU64,
}

#[derive(Clone)]
struct Emitter {
    tx: Sender<SessionEvent>,
    notify: Notify,
}

impl Emitter {
    /// Blocking send (back-pressure). Returns `false` once the UI side is gone.
    fn emit(&self, ev: SessionEvent) -> bool {
        let ok = self.tx.send(ev).is_ok();
        (self.notify)();
        ok
    }

    /// Non-blocking send for callbacks that run on the broker I/O thread.
    fn emit_nowait(&self, ev: SessionEvent) {
        match self.tx.try_send(ev) {
            Ok(()) | Err(TrySendError::Disconnected(_)) => {}
            Err(TrySendError::Full(_)) => tracing::warn!("event channel full; state event dropped"),
        }
        (self.notify)();
    }

    fn record(&self, target: LogTarget, record: Record) -> bool {
        self.emit(SessionEvent::Record { target, record: Arc::new(record) })
    }
}

impl SessionHandle {
    pub fn spawn(connector: Arc<dyn Connector>, info: ConnectionInfo, notify: Notify) -> Self {
        let (cmd_tx, cmd_rx) = unbounded();
        let (evt_tx, events) = bounded(EVENT_CHANNEL);
        let settings = [Arc::new(FlowSettings::default()), Arc::new(FlowSettings::default())];
        // Consumed messages are acked (removed); never hide them by default.
        settings[FlowKind::Consume.index()].exclude.store(false, Ordering::Relaxed);
        let stats = [Arc::new(FlowStats::default()), Arc::new(FlowStats::default())];
        let emitter = Emitter { tx: evt_tx, notify };

        let ctl = Control {
            connector,
            info: info.clone(),
            emitter,
            settings: settings.clone(),
            stats: stats.clone(),
        };
        let name = format!("session-{}", info.display_name());
        if let Err(e) = std::thread::Builder::new().name(name).spawn(move || ctl.run(cmd_rx)) {
            tracing::error!(error = %e, "cannot spawn session thread");
        }

        Self { info, cmd_tx, events, settings, stats, next_ticket: AtomicU64::new(1) }
    }

    pub fn info(&self) -> &ConnectionInfo {
        &self.info
    }

    fn ticket(&self) -> u64 {
        self.next_ticket.fetch_add(1, Ordering::Relaxed)
    }

    pub fn send(&self, spec: SendSpec) -> u64 {
        let ticket = self.ticket();
        let _ = self.cmd_tx.send(Command::Job(Job::Send { ticket, spec }));
        ticket
    }

    pub fn request(&self, spec: RequestSpec) -> u64 {
        let ticket = self.ticket();
        let _ = self.cmd_tx.send(Command::Job(Job::Request { ticket, spec }));
        ticket
    }

    pub fn start_flow(&self, kind: FlowKind, queue: impl Into<String>) {
        self.stats[kind.index()].reset();
        let _ = self.cmd_tx.send(Command::StartFlow { kind, queue: queue.into() });
    }

    pub fn pause_flow(&self, kind: FlowKind) {
        let _ = self.cmd_tx.send(Command::PauseFlow(kind));
    }

    pub fn resume_flow(&self, kind: FlowKind) {
        let _ = self.cmd_tx.send(Command::ResumeFlow(kind));
    }

    pub fn stop_flow(&self, kind: FlowKind) {
        let _ = self.cmd_tx.send(Command::StopFlow(kind));
    }

    pub fn settings(&self, kind: FlowKind) -> &FlowSettings {
        &self.settings[kind.index()]
    }

    pub fn stats(&self, kind: FlowKind) -> &FlowStats {
        &self.stats[kind.index()]
    }

    /// Up to `max` pending events (call once per UI frame).
    pub fn drain(&self, max: usize) -> Vec<SessionEvent> {
        self.events.try_iter().take(max).collect()
    }

    pub fn has_pending(&self) -> bool {
        !self.events.is_empty()
    }
}

struct Control {
    connector: Arc<dyn Connector>,
    info: ConnectionInfo,
    emitter: Emitter,
    settings: [Arc<FlowSettings>; 2],
    stats: [Arc<FlowStats>; 2],
}

fn target_of(kind: FlowKind) -> LogTarget {
    match kind {
        FlowKind::Browse => LogTarget::Browse,
        FlowKind::Consume => LogTarget::Exchange,
    }
}

impl Control {
    fn run(self, cmd_rx: Receiver<Command>) {
        let em = self.emitter.clone();
        em.emit(SessionEvent::State(ConnState::Connecting));

        let state_em = em.clone();
        let conn = match self
            .connector
            .connect(&self.info, Arc::new(move |s| state_em.emit_nowait(SessionEvent::State(s))))
        {
            Ok(conn) => {
                em.emit(SessionEvent::State(ConnState::Connected));
                conn
            }
            Err(e) => {
                let why = format!("{e:#}");
                tracing::error!(alias = %self.info.alias, error = %why, "connect failed");
                em.emit(SessionEvent::State(ConnState::Failed(why.clone())));
                Self::reject_all(&em, cmd_rx, &why);
                return;
            }
        };

        let raw_tx = self.spawn_processor();
        let job_tx = self.spawn_sender(conn.clone());
        let mut flows: [Option<(String, Arc<dyn FlowHandle>)>; 2] = [None, None];

        for cmd in cmd_rx.iter() {
            match cmd {
                Command::Job(job) => {
                    let _ = job_tx.send(job);
                }
                Command::StartFlow { kind, queue } => {
                    flows[kind.index()] = None;
                    em.emit(SessionEvent::Flow { kind, state: FlowState::Starting, queue: queue.clone() });
                    let tx = raw_tx.clone();
                    let notice_em = em.clone();
                    let q = queue.clone();
                    let slot: Arc<AckSlot> = Arc::new(OnceLock::new());
                    let msg_slot = slot.clone();
                    let result = conn.open_flow(
                        kind,
                        &queue,
                        Arc::new(move |m| {
                            let _ = tx.send(Raw { kind, msg: m, ack: msg_slot.clone() });
                        }),
                        Arc::new(move |n| match n {
                            Ok(text) => tracing::debug!(%text, "flow notice"),
                            Err(why) => notice_em.emit_nowait(SessionEvent::Flow {
                                kind,
                                state: FlowState::Failed(why),
                                queue: q.clone(),
                            }),
                        }),
                    );
                    // Flows open stopped: publish the handle for acks, then start.
                    let result = result.and_then(|handle| {
                        let handle: Arc<dyn FlowHandle> = Arc::from(handle);
                        let _ = slot.set(handle.clone());
                        handle.resume()?;
                        Ok(handle)
                    });
                    match result {
                        Ok(handle) => {
                            flows[kind.index()] = Some((queue.clone(), handle));
                            em.emit(SessionEvent::Flow { kind, state: FlowState::Running, queue });
                        }
                        Err(e) => {
                            em.emit(SessionEvent::Flow { kind, state: FlowState::Failed(format!("{e:#}")), queue });
                        }
                    }
                }
                Command::PauseFlow(kind) | Command::ResumeFlow(kind) => {
                    let pause = matches!(cmd, Command::PauseFlow(_));
                    if let Some((queue, flow)) = &flows[kind.index()] {
                        let (res, state) = if pause {
                            (flow.pause(), FlowState::Paused)
                        } else {
                            (flow.resume(), FlowState::Running)
                        };
                        let state = match res {
                            Ok(()) => state,
                            Err(e) => FlowState::Failed(format!("{e:#}")),
                        };
                        em.emit(SessionEvent::Flow { kind, state, queue: queue.clone() });
                    }
                }
                Command::StopFlow(kind) => {
                    if let Some((queue, _flow)) = flows[kind.index()].take() {
                        em.emit(SessionEvent::Flow { kind, state: FlowState::Idle, queue });
                    }
                }
            }
        }
        // Handle dropped: unbind flows before the connection goes away.
        drop(flows);
        tracing::info!(alias = %self.info.alias, "session closed");
    }

    fn reject_all(em: &Emitter, cmd_rx: Receiver<Command>, why: &str) {
        for cmd in cmd_rx.iter() {
            let ticket = match cmd {
                Command::Job(Job::Send { ticket, .. }) | Command::Job(Job::Request { ticket, .. }) => ticket,
                Command::StartFlow { kind, queue } => {
                    em.emit(SessionEvent::Flow { kind, state: FlowState::Failed("not connected".into()), queue });
                    continue;
                }
                _ => continue,
            };
            em.record(LogTarget::Exchange, Record::error(format!("Not connected: {why}")));
            em.emit(SessionEvent::SendFinished { ticket, ok: false });
        }
    }

    fn spawn_processor(&self) -> Sender<Raw> {
        let (raw_tx, raw_rx) = bounded::<Raw>(RAW_CHANNEL);
        let (filter, errors) = ExcludeFilter::lenient(self.info.exclude_patterns());
        for e in errors {
            self.emitter.record(LogTarget::Browse, Record::error(e));
        }
        let processor = Processor { filter };
        let em = self.emitter.clone();
        let settings = self.settings.clone();
        let stats = self.stats.clone();
        let spawned = std::thread::Builder::new().name("session-processor".into()).spawn(move || {
            for Raw { kind, msg, ack } in raw_rx.iter() {
                let i = kind.index();
                if let Some(record) = processor.process(kind, &msg, &settings[i], &stats[i]) {
                    if !em.record(target_of(kind), record) {
                        // UI gone: leave the message unacked so it is redelivered.
                        break;
                    }
                }
                // Ack only after the record reached the UI (or was excluded on purpose).
                if kind == FlowKind::Consume {
                    if let (Some(flow), Some(id)) = (ack.get(), msg.msg_id) {
                        if let Err(e) = flow.ack(id) {
                            tracing::warn!(error = %e, msg_id = id, "ack failed");
                        }
                    }
                }
            }
        });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "cannot spawn processor thread");
        }
        raw_tx
    }

    fn spawn_sender(&self, conn: Arc<dyn Connection>) -> Sender<Job> {
        let (tx, rx) = unbounded::<Job>();
        let em = self.emitter.clone();
        let settings = self.settings[FlowKind::Consume.index()].clone();
        let spawned = std::thread::Builder::new().name("session-sender".into()).spawn(move || {
            let fmt = |s: &str| {
                if settings.format_json.load(Ordering::Relaxed) {
                    content::format_json_or_keep(s)
                } else {
                    s.to_owned()
                }
            };
            for job in rx.iter() {
                let (ticket, ok) = match job {
                    Job::Send { ticket, spec } => {
                        em.record(LogTarget::Exchange, Record::new(RecordKind::Sent, spec.destination.to_string(), spec.payload.clone()));
                        let ok = match conn.send(&spec) {
                            Ok(SendOutcome::Sent) => em.record(LogTarget::Exchange, Record::info("Done.")),
                            Ok(SendOutcome::Replied(m)) => {
                                let body = fmt(&m.payload);
                                em.record(LogTarget::Exchange, Record::from_inbound(RecordKind::Reply, &m, body))
                            }
                            Ok(SendOutcome::NoReply) => {
                                let ms = spec.reply.as_ref().map_or(Duration::ZERO, |r| r.timeout).as_millis();
                                em.record(LogTarget::Exchange, Record::error(format!("No Reply (waited {ms} ms)")))
                            }
                            Err(e) => {
                                em.record(LogTarget::Exchange, Record::error(format!("Send failed: {e:#}")));
                                em.emit(SessionEvent::SendFinished { ticket, ok: false });
                                continue;
                            }
                        };
                        (ticket, ok)
                    }
                    Job::Request { ticket, spec } => {
                        em.record(LogTarget::Exchange, Record::new(RecordKind::Sent, spec.destination.to_string(), spec.payload.clone()));
                        match conn.request(&spec) {
                            Ok(m) => {
                                let body = fmt(&m.payload);
                                em.record(LogTarget::Exchange, Record::from_inbound(RecordKind::Reply, &m, body));
                                (ticket, true)
                            }
                            Err(e) => {
                                em.record(
                                    LogTarget::Exchange,
                                    Record::error(format!("Request failed or no reply received: {e:#}")),
                                );
                                (ticket, false)
                            }
                        }
                    }
                };
                if !em.emit(SessionEvent::SendFinished { ticket, ok }) {
                    break;
                }
            }
        });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "cannot spawn sender thread");
        }
        tx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::MockConnector;
    use std::time::Instant;

    fn wait_for(handle: &SessionHandle, pred: impl Fn(&SessionEvent) -> bool) -> Vec<SessionEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        while Instant::now() < deadline {
            for ev in handle.drain(1000) {
                let hit = pred(&ev);
                seen.push(ev);
                if hit {
                    return seen;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("event not observed; saw {seen:?}");
    }

    #[test]
    fn send_with_reply_and_browse_through_actor() {
        let mut info = ConnectionInfo { alias: "t".into(), ..Default::default() };
        info.exclude_patterns = Some(vec!["TESTID".into()]);
        let h = SessionHandle::spawn(Arc::new(MockConnector::isolated()), info, Arc::new(|| {}));
        wait_for(&h, |e| matches!(e, SessionEvent::State(ConnState::Connected)));

        let ticket = h.send(SendSpec {
            destination: Destination::queue("DEV/QUEUE"),
            payload: "{\"a\":1}".into(),
            encoding: PayloadEncoding::SdtStream,
            persistent: true,
            reply: Some(ReplySpec { queue: "REPLY/DEV/QUEUE".into(), timeout: Duration::from_secs(1) }),
        });
        let seen = wait_for(&h, |e| matches!(e, SessionEvent::SendFinished { ticket: t, ok: true } if *t == ticket));
        assert!(seen.iter().any(|e| matches!(e, SessionEvent::Record { record, .. } if record.kind == RecordKind::Reply)));

        h.start_flow(FlowKind::Browse, "DEV/QUEUE");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut browsed = 0;
        while browsed < 3 && Instant::now() < deadline {
            browsed += h
                .drain(1000)
                .iter()
                .filter(|e| matches!(e, SessionEvent::Record { target: LogTarget::Browse, .. }))
                .count();
            std::thread::sleep(Duration::from_millis(5));
        }
        // 3 seeded + 1 sent, minus the excluded TESTID message.
        assert_eq!(browsed, 3);
        assert_eq!(h.stats(FlowKind::Browse).excluded.load(Ordering::Relaxed), 1);
    }
}
