//! Per-connection actor used by GUI tabs.
//!
//! Threads per session:
//! * **control** – connects, then owns the queue flows (start/pause/resume/stop);
//! * **sender** – runs sends and requests, so a 5 s reply wait never blocks
//!   flow control or the UI;
//! * **processor** – exclude filter + JSON formatting of inbound messages;
//!   with a spool configured, browse records are appended to spool files and
//!   only index rows (plus the record for the in-memory hot window) are sent
//!   to the UI in batches.
//!
//! All UI-facing traffic goes through one bounded event channel. When the UI
//! falls behind, the channel fills and back-pressure reaches the broker flow
//! window instead of growing memory without limit (the .NET client appended
//! every message to an unbounded RichTextBox / list).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded, Receiver, Sender, TrySendError};
use solace_core::{content, CollectorConfig, ConnectionInfo, ExcludeFilter};
use solace_i18n::tr;

use crate::backend::{Connection, Connector, FlowHandle};
use crate::model::*;
use crate::pipeline::{FlowSettings, FlowStats, Processor};
use crate::collect::{CollectInfo, Collector};
use crate::spool::{SpoolConfig, SpoolEntry, SpoolFiles, SpoolWriter};

const RAW_CHANNEL: usize = 1_024;
const EVENT_CHANNEL: usize = 8_192;
/// Spool rows are flushed to disk and published at this size or age.
const SPOOL_BATCH: usize = 256;
const SPOOL_FLUSH: Duration = Duration::from_millis(100);

/// Wakes the UI (e.g. `egui::Context::request_repaint`).
pub type Notify = Arc<dyn Fn() + Send + Sync>;

/// Filled with the flow handle once the flow is bound; used for "processed"
/// notifications (consumer ack / browser window refill).
///
/// Weak on purpose: the flow's own message callback holds this slot, so a
/// strong reference would form a cycle and the flow would never be unbound.
type AckSlot = OnceLock<Weak<dyn FlowHandle>>;

/// Inbound message on its way from a flow callback to the processor.
struct Raw {
    kind: FlowKind,
    msg: InboundMessage,
    ack: Arc<AckSlot>,
}

enum RawMsg {
    Msg(Raw),
    /// Replace the browse spool writer (new browse run); `None` = memory only.
    Spool(Option<SpoolWriter>),
    /// Replace the browse collectors (empty = collecting off).
    Collect(Vec<Collector>),
}

/// One spooled browse record: its file location plus the record itself for
/// the viewer's in-memory hot window.
#[derive(Debug, Clone)]
pub struct SpoolRow {
    pub entry: SpoolEntry,
    pub record: Arc<Record>,
}

#[derive(Debug, Clone)]
pub enum SessionEvent {
    State(ConnState),
    Flow { kind: FlowKind, state: FlowState, queue: String },
    Record { target: LogTarget, record: Arc<Record> },
    SendFinished { ticket: u64, ok: bool },
    /// A batch ended: all sent, stopped at the first failure, or stopped by
    /// its [`BatchHandle`]. Follows the last `SendFinished` of the batch.
    BatchFinished { first_ticket: u64 },
    /// A browse run started writing to this spool; following `Spooled` rows belong to it.
    SpoolStarted { files: Arc<SpoolFiles> },
    /// Batch of browse records already flushed to the spool (readable).
    Spooled { rows: Vec<SpoolRow> },
    /// Segments with id `<=` this were deleted (disk budget).
    SpoolEvicted { through_segment: u32 },
    /// Browse collectors now active (empty = collecting off).
    CollectStarted { collectors: Vec<CollectInfo> },
}

/// Optional session features.
#[derive(Debug, Clone, Default)]
pub struct SessionConfig {
    /// Spool browse records to disk; `None` keeps them in memory only.
    pub spool: Option<SpoolConfig>,
}

enum Command {
    Job(Job),
    StartFlow { kind: FlowKind, source: FlowSource },
    PauseFlow(FlowKind),
    ResumeFlow(FlowKind),
    StopFlow(FlowKind),
    SetCollectors(Vec<CollectorConfig>),
}

enum Job {
    One { ticket: u64, message: Outgoing },
    /// Messages in order with consecutive tickets; ends at the first failure.
    Batch { first_ticket: u64, messages: Box<dyn Iterator<Item = Outgoing> + Send>, stop: Arc<AtomicBool> },
}

/// A running [`SessionHandle::send_batch`]. Dropping it stops the batch.
#[derive(Debug)]
pub struct BatchHandle {
    first_ticket: u64,
    stop: Arc<AtomicBool>,
}

impl BatchHandle {
    /// Ticket of the first message; message `i` has `first_ticket + i`.
    pub fn first_ticket(&self) -> u64 {
        self.first_ticket
    }

    /// Stop after the message being sent now.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for BatchHandle {
    fn drop(&mut self) {
        self.stop();
    }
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
        Self::spawn_with(connector, info, notify, SessionConfig::default())
    }

    pub fn spawn_with(connector: Arc<dyn Connector>, info: ConnectionInfo, notify: Notify, config: SessionConfig) -> Self {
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
            config,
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

    pub fn send(&self, spec: SendSpec) -> u64 {
        self.send_one(Outgoing::Send(spec))
    }

    pub fn request(&self, spec: RequestSpec) -> u64 {
        self.send_one(Outgoing::Request(spec))
    }

    pub fn send_one(&self, message: Outgoing) -> u64 {
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        let _ = self.cmd_tx.send(Command::Job(Job::One { ticket, message }));
        ticket
    }

    /// Send `messages` one after the other and stop at the first failure (a
    /// missing reply counts as one). The iterator runs on the sender thread,
    /// so each message is built right before it is sent.
    pub fn send_batch<I>(&self, messages: I) -> BatchHandle
    where
        I: ExactSizeIterator<Item = Outgoing> + Send + 'static,
    {
        let first_ticket = self.next_ticket.fetch_add(messages.len() as u64, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        let job = Job::Batch { first_ticket, messages: Box::new(messages), stop: stop.clone() };
        let _ = self.cmd_tx.send(Command::Job(job));
        BatchHandle { first_ticket, stop }
    }

    pub fn start_flow(&self, kind: FlowKind, queue: impl Into<String>) {
        self.start_source(kind, FlowSource::Queue(queue.into()));
    }

    /// Start a browse / receive slot from a queue or from topic subscriptions.
    pub fn start_source(&self, kind: FlowKind, source: FlowSource) {
        self.stats[kind.index()].reset();
        let _ = self.cmd_tx.send(Command::StartFlow { kind, source });
    }

    /// Set the browse collection filters; applies immediately, also to a
    /// running browse. An empty list turns collecting off.
    pub fn set_collectors(&self, collectors: Vec<CollectorConfig>) {
        let _ = self.cmd_tx.send(Command::SetCollectors(collectors));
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
    config: SessionConfig,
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
        let mut flows: [Option<(String, Active)>; 2] = [None, None];

        for cmd in cmd_rx.iter() {
            match cmd {
                Command::Job(job) => {
                    let _ = job_tx.send(job);
                }
                Command::StartFlow { kind, source } => {
                    flows[kind.index()] = None;
                    let queue = source.label();
                    em.emit(SessionEvent::Flow { kind, state: FlowState::Starting, queue: queue.clone() });
                    if kind == FlowKind::Browse {
                        // New browse run: new spool (the previous one is deleted once
                        // the processor and the viewer drop it).
                        let writer = self.new_spool_writer(&queue);
                        if let Some(w) = &writer {
                            em.emit(SessionEvent::SpoolStarted { files: w.files().clone() });
                        }
                        let _ = raw_tx.send(RawMsg::Spool(writer));
                    }
                    if let FlowSource::Topics(topics) = &source {
                        let active = Active::Topics { topics: topics.clone(), subs: Vec::new() };
                        match active.subscribe_all(conn.as_ref(), kind, &raw_tx) {
                            Ok(active) => {
                                flows[kind.index()] = Some((queue.clone(), active));
                                em.emit(SessionEvent::Flow { kind, state: FlowState::Running, queue });
                            }
                            Err(e) => {
                                em.emit(SessionEvent::Flow { kind, state: FlowState::Failed(format!("{e:#}")), queue });
                            }
                        }
                        continue;
                    }
                    let FlowSource::Queue(queue_name) = &source else { continue };
                    let tx = raw_tx.clone();
                    let notice_em = em.clone();
                    let q = queue.clone();
                    let slot: Arc<AckSlot> = Arc::new(OnceLock::new());
                    let msg_slot = slot.clone();
                    let result = conn.open_flow(
                        kind,
                        queue_name,
                        Arc::new(move |m| {
                            let _ = tx.send(RawMsg::Msg(Raw { kind, msg: m, ack: msg_slot.clone() }));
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
                        let _ = slot.set(Arc::downgrade(&handle));
                        handle.resume()?;
                        Ok(handle)
                    });
                    match result {
                        Ok(handle) => {
                            flows[kind.index()] = Some((queue.clone(), Active::Queue(handle)));
                            em.emit(SessionEvent::Flow { kind, state: FlowState::Running, queue });
                        }
                        Err(e) => {
                            em.emit(SessionEvent::Flow { kind, state: FlowState::Failed(format!("{e:#}")), queue });
                        }
                    }
                }
                Command::PauseFlow(kind) | Command::ResumeFlow(kind) => {
                    let pause = matches!(cmd, Command::PauseFlow(_));
                    if let Some((queue, active)) = flows[kind.index()].take() {
                        let (res, state, active) = match active {
                            Active::Queue(flow) => {
                                let res = if pause { flow.pause() } else { flow.resume() };
                                (res, if pause { FlowState::Paused } else { FlowState::Running }, Active::Queue(flow))
                            }
                            Active::Topics { topics, .. } if pause => {
                                // Direct messages cannot be held by the broker: unsubscribe.
                                (Ok(()), FlowState::Paused, Active::Topics { topics, subs: Vec::new() })
                            }
                            topics @ Active::Topics { .. } => match topics.subscribe_all(conn.as_ref(), kind, &raw_tx) {
                                Ok(active) => (Ok(()), FlowState::Running, active),
                                Err(e) => (Err(e), FlowState::Running, Active::Topics { topics: Vec::new(), subs: Vec::new() }),
                            },
                        };
                        flows[kind.index()] = Some((queue.clone(), active));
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
                Command::SetCollectors(specs) => {
                    let mut collectors = Vec::new();
                    for spec in &specs {
                        match Collector::open(spec) {
                            Ok(c) => collectors.push(c),
                            Err(e) => {
                                em.record(LogTarget::Browse, Record::error(tr!("engine.collector_failed", name = spec.name, error = format!("{e:#}"))));
                            }
                        }
                    }
                    let infos = collectors.iter().map(|c| c.info().clone()).collect();
                    em.emit(SessionEvent::CollectStarted { collectors: infos });
                    let _ = raw_tx.send(RawMsg::Collect(collectors));
                }
            }
        }
        // Handle dropped: unbind flows before the connection goes away.
        drop(flows);
        tracing::info!(alias = %self.info.alias, "session closed");
    }

    fn reject_all(em: &Emitter, cmd_rx: Receiver<Command>, why: &str) {
        for cmd in cmd_rx.iter() {
            let (ticket, batch) = match cmd {
                Command::Job(Job::One { ticket, .. }) => (ticket, false),
                Command::Job(Job::Batch { first_ticket, .. }) => (first_ticket, true),
                Command::StartFlow { kind, source } => {
                    let queue = source.label();
                    em.emit(SessionEvent::Flow { kind, state: FlowState::Failed("not connected".into()), queue });
                    continue;
                }
                _ => continue,
            };
            em.record(LogTarget::Exchange, Record::error(tr!("engine.not_connected", why = why)));
            em.emit(SessionEvent::SendFinished { ticket, ok: false });
            if batch {
                em.emit(SessionEvent::BatchFinished { first_ticket: ticket });
            }
        }
    }

    fn new_spool_writer(&self, queue: &str) -> Option<SpoolWriter> {
        let cfg = self.config.spool.clone()?;
        let label = format!("{}-{queue}", self.info.display_name());
        match SpoolFiles::create(&cfg.base_dir, &label).and_then(|files| SpoolWriter::new(files, cfg)) {
            Ok(w) => Some(w),
            Err(e) => {
                self.emitter.record(LogTarget::Browse, Record::error(tr!("engine.spool_disabled", error = e)));
                None
            }
        }
    }

    fn spawn_processor(&self) -> Sender<RawMsg> {
        let (raw_tx, raw_rx) = bounded::<RawMsg>(RAW_CHANNEL);
        let (filter, errors) = ExcludeFilter::lenient(self.info.exclude_patterns());
        for e in errors {
            self.emitter.record(LogTarget::Browse, Record::error(e));
        }
        let worker = ProcessorWorker {
            processor: Processor { filter },
            em: self.emitter.clone(),
            settings: self.settings.clone(),
            stats: self.stats.clone(),
            spool: None,
            pending: Vec::new(),
            first_pending: None,
            collectors: Vec::new(),
        };
        let spawned = std::thread::Builder::new().name("session-processor".into()).spawn(move || worker.run(raw_rx));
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
            // (body, formatted flag)
            let fmt = |s: &str| {
                if settings.format_json.load(Ordering::Relaxed) {
                    (content::format_json_or_keep(s), true)
                } else {
                    (s.to_owned(), false)
                }
            };
            // Sends one message and logs the result; `false` = failed.
            let deliver = |message: Outgoing| -> bool {
                let (destination, payload) = match &message {
                    Outgoing::Send(s) => (&s.destination, &s.payload),
                    Outgoing::Request(r) => (&r.destination, &r.payload),
                };
                em.record(LogTarget::Exchange, Record::new(RecordKind::Sent, destination.to_string(), payload.clone()));
                let (record, ok) = match message {
                    Outgoing::Send(spec) => match conn.send(&spec) {
                        Ok(SendOutcome::Sent) => (Record::info(tr!("engine.done")), true),
                        Ok(SendOutcome::Replied(m)) => {
                            let (body, formatted) = fmt(&m.payload);
                            (Record::from_inbound(RecordKind::Reply, &m, body, formatted), true)
                        }
                        Ok(SendOutcome::NoReply) => {
                            let ms = spec.reply.as_ref().map_or(Duration::ZERO, |r| r.timeout).as_millis();
                            (Record::error(tr!("engine.no_reply", ms = ms)), false)
                        }
                        Err(e) => (Record::error(tr!("engine.send_failed", error = format!("{e:#}"))), false),
                    },
                    Outgoing::Request(spec) => match conn.request(&spec) {
                        Ok(m) => {
                            let (body, formatted) = fmt(&m.payload);
                            (Record::from_inbound(RecordKind::Reply, &m, body, formatted), true)
                        }
                        Err(e) => (Record::error(tr!("engine.request_failed", error = format!("{e:#}"))), false),
                    },
                };
                em.record(LogTarget::Exchange, record);
                ok
            };
            for job in rx.iter() {
                let alive = match job {
                    Job::One { ticket, message } => {
                        let ok = deliver(message);
                        em.emit(SessionEvent::SendFinished { ticket, ok })
                    }
                    Job::Batch { first_ticket, messages, stop } => {
                        for (ticket, message) in (first_ticket..).zip(messages) {
                            if stop.load(Ordering::Relaxed) {
                                break;
                            }
                            let ok = deliver(message);
                            if !em.emit(SessionEvent::SendFinished { ticket, ok }) || !ok {
                                break;
                            }
                        }
                        em.emit(SessionEvent::BatchFinished { first_ticket })
                    }
                };
                if !alive {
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

/// A running browse / receive slot.
enum Active {
    Queue(Arc<dyn FlowHandle>),
    /// `subs` is empty while paused; it is only held (dropping unsubscribes).
    Topics {
        topics: Vec<String>,
        #[allow(dead_code)]
        subs: Vec<crate::topic::Subscription>,
    },
}

impl Active {
    /// (Re)subscribe every topic; messages go to the processor like flow messages.
    fn subscribe_all(self, conn: &dyn Connection, kind: FlowKind, raw_tx: &Sender<RawMsg>) -> anyhow::Result<Active> {
        let Active::Topics { topics, .. } = self else { return Ok(self) };
        anyhow::ensure!(!topics.is_empty(), "no topic given");
        let mut subs = Vec::with_capacity(topics.len());
        for topic in &topics {
            let tx = raw_tx.clone();
            // Direct messages need no acknowledgement: the slot stays empty.
            let slot: Arc<AckSlot> = Arc::new(OnceLock::new());
            subs.push(conn.subscribe(
                topic,
                Arc::new(move |m| {
                    let _ = tx.send(RawMsg::Msg(Raw { kind, msg: m, ack: slot.clone() }));
                }),
            )?);
        }
        Ok(Active::Topics { topics, subs })
    }
}

/// State of the processor thread.
struct ProcessorWorker {
    processor: Processor,
    em: Emitter,
    settings: [Arc<FlowSettings>; 2],
    stats: [Arc<FlowStats>; 2],
    spool: Option<SpoolWriter>,
    pending: Vec<SpoolRow>,
    first_pending: Option<Instant>,
    /// Browse collection filters (applied after exclude, on the raw body).
    collectors: Vec<Collector>,
}

impl ProcessorWorker {
    fn run(mut self, rx: Receiver<RawMsg>) {
        loop {
            let msg = match rx.recv_timeout(SPOOL_FLUSH) {
                Ok(m) => m,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if !self.flush() {
                        break;
                    }
                    continue;
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            };
            match msg {
                RawMsg::Spool(writer) => {
                    if !self.flush() {
                        break;
                    }
                    self.spool = writer;
                }
                RawMsg::Collect(collectors) => {
                    // Dropping the old collectors flushes them.
                    self.collectors = collectors;
                }
                RawMsg::Msg(raw) => {
                    if !self.handle(raw) {
                        // UI gone: leave unacked messages to be redelivered.
                        break;
                    }
                }
            }
            if self.first_pending.is_some_and(|t| t.elapsed() >= SPOOL_FLUSH) && !self.flush() {
                break;
            }
        }
        self.flush();
    }

    /// Returns `false` once the UI side is gone.
    fn handle(&mut self, Raw { kind, msg, ack }: Raw) -> bool {
        let i = kind.index();
        if let Some(record) = self.processor.process(kind, &msg, &self.settings[i], &self.stats[i]) {
            if kind == FlowKind::Browse {
                // Store what the log shows: formatted when Format JSON is on.
                let body = crate::collect::stored_body(&msg, &record);
                for c in &mut self.collectors {
                    c.offer(&msg, &body);
                }
            }
            let spooled = kind == FlowKind::Browse && self.spool_record(record.clone());
            if !spooled && !self.em.record(target_of(kind), record) {
                return false;
            }
        }
        // Report "processed" only after the record reached the UI or the spool
        // (or was excluded on purpose): consumers ack, browsers refill their window.
        if let (Some(flow), Some(id)) = (ack.get().and_then(Weak::upgrade), msg.msg_id) {
            if let Err(e) = flow.processed(id) {
                tracing::warn!(error = %e, msg_id = id, ?kind, "processed notification failed");
            }
        }
        true
    }

    /// Append to the spool; `false` when there is no spool (caller falls back
    /// to an in-memory record).
    fn spool_record(&mut self, record: Record) -> bool {
        let Some(writer) = self.spool.as_mut() else { return false };
        match writer.append(&record) {
            Ok(appended) => {
                if let Some(through) = appended.evicted_through {
                    // Publish rows of the evicted segments first, then the eviction.
                    self.flush();
                    self.em.emit(SessionEvent::SpoolEvicted { through_segment: through });
                }
                self.pending.push(SpoolRow { entry: appended.entry, record: Arc::new(record) });
                self.first_pending.get_or_insert_with(Instant::now);
                if self.pending.len() >= SPOOL_BATCH {
                    self.flush();
                }
                true
            }
            Err(e) => {
                tracing::error!(error = %e, "spool write failed; falling back to memory");
                self.flush();
                self.spool = None;
                self.em.record(LogTarget::Browse, Record::error(tr!("engine.spool_write_failed", error = e)));
                false
            }
        }
    }

    /// Flush collectors and the spool file, then publish pending rows.
    /// `false` once the UI is gone.
    fn flush(&mut self) -> bool {
        for c in &mut self.collectors {
            c.flush();
        }
        self.first_pending = None;
        if self.pending.is_empty() {
            return true;
        }
        if let Some(w) = self.spool.as_mut() {
            if let Err(e) = w.flush() {
                tracing::error!(error = %e, "spool flush failed");
            }
        }
        self.em.emit(SessionEvent::Spooled { rows: std::mem::take(&mut self.pending) })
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
            // Keep the whole drained batch: events after the hit are returned too.
            let batch = handle.drain(1000);
            let hit = batch.iter().any(&pred);
            seen.extend(batch);
            if hit {
                return seen;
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
            reply: Some(ReplySpec { destination: Destination::queue("REPLY/DEV/QUEUE"), timeout: Duration::from_secs(1) }),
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

    #[test]
    fn browse_spools_to_disk_and_cleans_up() {
        let base = std::env::temp_dir().join(format!("session-spool-{}", std::process::id()));
        let info = ConnectionInfo { alias: "t".into(), ..Default::default() };
        let cfg = SessionConfig {
            spool: Some(SpoolConfig { base_dir: base.clone(), segment_bytes: 1 << 20, max_bytes: 1 << 30 }),
        };
        let h = SessionHandle::spawn_with(Arc::new(MockConnector::isolated()), info, Arc::new(|| {}), cfg);
        wait_for(&h, |e| matches!(e, SessionEvent::State(ConnState::Connected)));
        h.start_flow(FlowKind::Browse, "DEV/QUEUE");
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut files, mut rows) = (None, Vec::new());
        while rows.is_empty() && Instant::now() < deadline {
            for ev in h.drain(1000) {
                match ev {
                    SessionEvent::SpoolStarted { files: f } => files = Some(f),
                    SessionEvent::Spooled { rows: r } => rows.extend(r),
                    SessionEvent::Record { target: LogTarget::Browse, .. } => panic!("browse record bypassed the spool"),
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let files = files.expect("SpoolStarted");
        // 3 seeded messages, no exclude patterns configured.
        assert_eq!(rows.len(), 3);
        let mut reader = crate::spool::SpoolReader::new(files.clone());
        for row in &rows {
            let back = reader.read(&row.entry).unwrap();
            assert_eq!(back.content, row.record.content);
            assert_eq!(back.formatted, row.record.formatted);
            assert!(back.formatted, "format_json is on by default");
        }
        let dir = files.dir().to_path_buf();
        assert!(dir.exists());
        drop((reader, rows, files, h));
        let deadline = Instant::now() + Duration::from_secs(5);
        while dir.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!dir.exists(), "spool directory must be deleted after the session ends");
        let _ = std::fs::remove_dir_all(base);
    }

    fn queue_message(queue: &str, payload: &str) -> Outgoing {
        Outgoing::Send(SendSpec {
            destination: Destination::queue(queue),
            payload: payload.into(),
            encoding: PayloadEncoding::SdtStream,
            persistent: true,
            reply: None,
        })
    }

    /// (ticket offset, ok) of every finished message of the batch.
    fn batch_results(h: &SessionHandle, batch: &BatchHandle) -> Vec<(u64, bool)> {
        let first = batch.first_ticket();
        wait_for(h, |e| matches!(e, SessionEvent::BatchFinished { first_ticket } if *first_ticket == first))
            .iter()
            .filter_map(|e| match e {
                SessionEvent::SendFinished { ticket, ok } => Some((ticket - first, *ok)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn batch_sends_in_order_and_stops_at_the_first_failure() {
        let info = ConnectionInfo { alias: "t".into(), ..Default::default() };
        let h = SessionHandle::spawn(Arc::new(MockConnector::isolated()), info, Arc::new(|| {}));
        wait_for(&h, |e| matches!(e, SessionEvent::State(ConnState::Connected)));

        let all: Vec<_> = (0..20).map(|i| queue_message("DEV/QUEUE", &i.to_string())).collect();
        let batch = h.send_batch(all.into_iter());
        assert_eq!(batch_results(&h, &batch), (0..20).map(|i| (i, true)).collect::<Vec<_>>());

        // The mock rejects an empty destination.
        let bad = vec![queue_message("DEV/QUEUE", "a"), queue_message("", "b"), queue_message("DEV/QUEUE", "c")];
        let batch = h.send_batch(bad.into_iter());
        assert_eq!(batch_results(&h, &batch), [(0, true), (1, false)], "the third message is not sent");

        // Tickets of a batch are not reused.
        let next = h.send_one(queue_message("DEV/QUEUE", "d"));
        assert_eq!(next, batch.first_ticket() + 3);
        wait_for(&h, |e| matches!(e, SessionEvent::SendFinished { ticket, ok: true } if *ticket == next));
    }

    #[test]
    fn stopped_batch_ends_after_the_current_message() {
        let info = ConnectionInfo { alias: "t".into(), ..Default::default() };
        let h = SessionHandle::spawn(Arc::new(MockConnector::isolated()), info, Arc::new(|| {}));
        wait_for(&h, |e| matches!(e, SessionEvent::State(ConnState::Connected)));
        let slow = (0..1_000).map(|_| {
            std::thread::sleep(Duration::from_millis(5));
            queue_message("DEV/QUEUE", "x")
        });
        let batch = h.send_batch(slow);
        wait_for(&h, |e| matches!(e, SessionEvent::SendFinished { .. }));
        batch.stop();
        assert!(batch_results(&h, &batch).len() < 900, "stopped early");
    }

    /// Send to a topic; returns every event seen until the send finished.
    fn send_topic(h: &SessionHandle, topic: &str, payload: &str) -> Vec<SessionEvent> {
        let t = h.send(SendSpec {
            destination: Destination::topic(topic),
            payload: payload.into(),
            encoding: PayloadEncoding::SdtStream,
            persistent: false,
            reply: None,
        });
        wait_for(h, |e| matches!(e, SessionEvent::SendFinished { ticket, .. } if *ticket == t))
    }

    fn received(events: &[SessionEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                SessionEvent::Record { target: LogTarget::Exchange, record } if record.kind == RecordKind::Received => {
                    Some(record.content.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn topic_receive_pause_resume() {
        let info = ConnectionInfo { alias: "t".into(), ..Default::default() };
        let h = SessionHandle::spawn(Arc::new(MockConnector::isolated()), info, Arc::new(|| {}));
        wait_for(&h, |e| matches!(e, SessionEvent::State(ConnState::Connected)));
        h.start_source(FlowKind::Consume, FlowSource::topics_from("a/>, b/*"));
        wait_for(&h, |e| matches!(e, SessionEvent::Flow { state: FlowState::Running, queue, .. } if queue == "topic:a/>, b/*"));

        let mut seen = Vec::new();
        seen.extend(send_topic(&h, "a/1/2", "one"));
        seen.extend(send_topic(&h, "c/1", "not mine"));
        seen.extend(send_topic(&h, "b/x", "two"));
        h.pause_flow(FlowKind::Consume);
        seen.extend(wait_for(&h, |e| matches!(e, SessionEvent::Flow { state: FlowState::Paused, .. })));
        seen.extend(send_topic(&h, "a/9", "while paused"));
        h.resume_flow(FlowKind::Consume);
        seen.extend(wait_for(&h, |e| matches!(e, SessionEvent::Flow { state: FlowState::Running, .. })));
        seen.extend(send_topic(&h, "a/10", "after resume"));
        std::thread::sleep(Duration::from_millis(100));
        seen.extend(h.drain(1000));
        assert_eq!(received(&seen), vec!["one", "two", "after resume"]);
    }

    #[test]
    fn browse_topic_goes_through_spool() {
        let base = std::env::temp_dir().join(format!("session-topic-spool-{}", std::process::id()));
        let info = ConnectionInfo { alias: "t".into(), ..Default::default() };
        let cfg = SessionConfig {
            spool: Some(SpoolConfig { base_dir: base.clone(), segment_bytes: 1 << 20, max_bytes: 1 << 30 }),
        };
        let h = SessionHandle::spawn_with(Arc::new(MockConnector::isolated()), info, Arc::new(|| {}), cfg);
        wait_for(&h, |e| matches!(e, SessionEvent::State(ConnState::Connected)));
        h.start_source(FlowKind::Browse, FlowSource::Topics(vec!["mon/>".into()]));
        wait_for(&h, |e| matches!(e, SessionEvent::Flow { state: FlowState::Running, .. }));
        for i in 0..5 {
            let t = h.send(SendSpec {
                destination: Destination::topic(format!("mon/{i}")),
                payload: format!("{{\"i\":{i}}}"),
                encoding: PayloadEncoding::SdtStream,
                persistent: false,
                reply: None,
            });
            let _ = t;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut rows = 0;
        while rows < 5 && Instant::now() < deadline {
            for ev in h.drain(1000) {
                if let SessionEvent::Spooled { rows: r } = ev {
                    assert!(r.iter().all(|x| x.record.destination.starts_with("mon/")));
                    rows += r.len();
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(rows, 5);
        drop(h);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn browse_collectors_store_matches_only() {
        let dir = std::env::temp_dir().join(format!("session-collect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let info = ConnectionInfo { alias: "t".into(), ..Default::default() };
        let h = SessionHandle::spawn(Arc::new(MockConnector::isolated()), info, Arc::new(|| {}));
        wait_for(&h, |e| matches!(e, SessionEvent::State(ConnState::Connected)));
        let jsonl = dir.join("hits.jsonl");
        let db = dir.join("hits.db");
        h.set_collectors(vec![
            CollectorConfig { name: "j".into(), patterns: vec!["ITEM".into()], output: jsonl.display().to_string(), ..Default::default() },
            CollectorConfig { name: "s".into(), patterns: vec!["한글".into()], output: db.display().to_string(), ..Default::default() },
            CollectorConfig { name: "bad".into(), patterns: vec!["(".into()], output: dir.join("x.jsonl").display().to_string(), ..Default::default() },
        ]);
        let seen = wait_for(&h, |e| matches!(e, SessionEvent::CollectStarted { .. }));
        let started = seen.iter().find_map(|e| match e {
            SessionEvent::CollectStarted { collectors } => Some(collectors.clone()),
            _ => None,
        });
        assert_eq!(started.unwrap().len(), 2, "invalid collector rejected, others active");
        assert!(seen.iter().any(|e| matches!(e, SessionEvent::Record { record, .. } if record.content.contains("Collector `bad`"))));

        // Seeded DEV/QUEUE: {"ITEM":"apple",...}, {"TESTID":...}, "plain text message with 한글 content".
        h.start_flow(FlowKind::Browse, "DEV/QUEUE");
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut browsed = 0;
        while browsed < 3 && Instant::now() < deadline {
            browsed += h.drain(1000).iter().filter(|e| matches!(e, SessionEvent::Record { target: LogTarget::Browse, record } if record.kind == RecordKind::Browsed)).count();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(browsed, 3);
        h.set_collectors(Vec::new()); // turn off: flushes and closes the files
        wait_for(&h, |e| matches!(e, SessionEvent::CollectStarted { collectors } if collectors.is_empty()));
        std::thread::sleep(Duration::from_millis(100));
        let lines = std::fs::read_to_string(&jsonl).unwrap();
        assert_eq!(lines.lines().count(), 1, "{lines}");
        assert!(lines.contains("apple"));
        // Format JSON is on by default: the stored body is the formatted one.
        let stored: serde_json::Value = serde_json::from_str(lines.lines().next().unwrap()).unwrap();
        assert!(stored["payload"].as_str().unwrap().contains("\n  \"ITEM\": \"apple\""), "{stored}");
        let conn = rusqlite::Connection::open(&db).unwrap();
        let payload: String = conn.query_row("SELECT payload FROM messages", [], |r| r.get(0)).unwrap();
        assert!(payload.contains("한글"));
        drop((conn, h));
        let _ = std::fs::remove_dir_all(dir);
    }
}
