//! Real broker backend on top of the `solclient` crate.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use chrono::Local;
use crossbeam_channel::bounded;
use solace_core::ConnectionInfo;
use solace_semp::{QueueInfo, SempClient};
use solclient::{
    AckMode, Context, DestinationKind, Flow, FlowEvent, FlowOptions, MessageView, OutMessage, Session,
    SessionEvent, SessionOptions, SolClient,
};

use super::{Connection, Connector, FlowHandle, FlowNoticeSink, MessageSink, StateSink};
use crate::topic::{Subscription, TopicRouter};
use crate::model::{
    ConnState, DestKind, Destination, FlowKind, InboundMessage, PayloadEncoding, RequestSpec, SendOutcome,
    SendSpec,
};

pub struct SolclientConnector {
    library: Option<PathBuf>,
}

impl SolclientConnector {
    pub fn new(library: Option<PathBuf>) -> Self {
        Self { library }
    }

    fn lib(&self) -> Result<Arc<SolClient>> {
        Ok(SolClient::load(self.library.as_deref())?)
    }
}

impl Connector for SolclientConnector {
    fn describe(&self) -> String {
        match self.lib() {
            Ok(lib) => format!("solClient ({})", lib.path()),
            Err(_) => "solClient (library not loaded)".into(),
        }
    }

    fn connect(&self, info: &ConnectionInfo, on_state: StateSink) -> Result<Arc<dyn Connection>> {
        info.validate()?;
        let lib = self.lib()?;
        // One context (= one I/O thread) per connection isolates tabs from each other.
        let ctx = Context::new(&lib)?;
        let r = info.reconnect_settings();
        let opts = SessionOptions {
            // Host list: the API tries the hosts in order (connect and reconnect).
            host: info.session_host()?,
            vpn: info.vpn_name.clone(),
            user: info.user_name.clone(),
            password: info.password.clone(),
            connect_timeout_ms: r.connect_timeout_ms,
            connect_retries: r.connect_retries,
            connect_retries_per_host: r.connect_retries_per_host,
            reconnect_retries: r.reconnect_retries,
            reconnect_retry_wait_ms: r.reconnect_retry_wait_ms,
            ..SessionOptions::default()
        };
        let state = on_state.clone();
        let router = Arc::new(TopicRouter::default());
        let rx_router = router.clone();
        let on_message: Box<dyn Fn(&MessageView<'_>) + Send + Sync> = Box::new(move |view| {
            if rx_router.dispatch(&inbound(view)) == 0 {
                tracing::debug!("direct message without a matching subscription");
            }
        });
        let session = Session::create_with_messages(&ctx, &opts, move |ev| match ev {
            // Initial connect is reported by the session actor when `connect()` returns.
            SessionEvent::Up => {}
            SessionEvent::Reconnecting => state(ConnState::Reconnecting),
            SessionEvent::Reconnected => state(ConnState::Connected),
            SessionEvent::Down(why) => state(ConnState::Disconnected(why)),
            SessionEvent::ConnectFailed(why) => state(ConnState::Failed(why)),
            SessionEvent::RejectedMessage(why) => tracing::warn!(%why, "message rejected"),
            SessionEvent::Other { code, info } => tracing::debug!(code, %info, "session event"),
        }, Some(on_message))?;
        tracing::info!(user = %info.user_name, vpn = %info.vpn_name, hosts = %opts.host, "connecting");
        session.connect()?;
        Ok(Arc::new(SolclientConnection { session, router }))
    }

    fn list_queues(&self, info: &ConnectionInfo) -> Result<Vec<QueueInfo>> {
        semp_client(info)?.list_queues(&info.vpn_name)
    }

    fn count_consumers(&self, info: &ConnectionInfo, queues: &mut [QueueInfo]) -> Result<()> {
        semp_client(info)?.count_consumers(&info.vpn_name, queues);
        Ok(())
    }
}

/// SEMP client over the expanded `SEMPHostName` list.
fn semp_client(info: &ConnectionInfo) -> Result<SempClient> {
    let hosts = info.semp_hosts()?;
    anyhow::ensure!(!hosts.is_empty(), "SEMPHostName is not configured");
    Ok(SempClient::with_hosts(hosts, &info.user_name, &info.password))
}

struct SolclientConnection {
    session: Session,
    router: Arc<TopicRouter>,
}

fn dest_kind(kind: DestKind) -> DestinationKind {
    match kind {
        DestKind::Queue => DestinationKind::Queue,
        DestKind::Topic => DestinationKind::Topic,
    }
}

fn to_destination((kind, name): (DestinationKind, String)) -> Destination {
    match kind {
        DestinationKind::Queue | DestinationKind::TempQueue => Destination::queue(name),
        DestinationKind::Topic | DestinationKind::TempTopic => Destination::topic(name),
    }
}

fn inbound(view: &MessageView<'_>) -> InboundMessage {
    InboundMessage {
        msg_id: view.msg_id(),
        correlation_id: view.correlation_id(),
        destination: view.destination().map(to_destination),
        reply_to: view.reply_to().map(to_destination),
        payload: view.payload().into_text(),
        sender_timestamp_ms: view.sender_timestamp_ms(),
        received_at: Local::now(),
    }
}

impl SolclientConnection {
    fn build(&self, dest: &Destination, payload: &str, encoding: PayloadEncoding, persistent: bool) -> Result<OutMessage> {
        anyhow::ensure!(!dest.name.trim().is_empty(), "destination is empty");
        let mut msg = OutMessage::new(self.session.library())?;
        msg.set_destination(dest_kind(dest.kind), &dest.name)?;
        msg.set_persistent(persistent)?;
        match encoding {
            PayloadEncoding::SdtStream => msg.set_stream_bytes(payload.as_bytes())?,
            PayloadEncoding::Binary => msg.set_binary(payload.as_bytes())?,
        }
        Ok(msg)
    }
}

impl Connection for SolclientConnection {
    fn subscribe(&self, topic: &str, sink: MessageSink) -> Result<Subscription> {
        self.subscribe_inner(topic, sink)
    }

    fn send(&self, spec: &SendSpec) -> Result<SendOutcome> {
        let mut msg = self.build(&spec.destination, &spec.payload, spec.encoding, spec.persistent)?;
        let Some(reply) = spec.reply.as_ref().filter(|r| !r.destination.name.trim().is_empty()) else {
            self.session.send(&msg)?;
            return Ok(SendOutcome::Sent);
        };

        // Reply listening: bind a selector flow on the reply queue (or
        // subscribe to the reply topic) *before* sending, so a fast reply
        // cannot be missed. All of this runs on the session's sender thread;
        // the UI never blocks.
        let correlation = uuid::Uuid::new_v4().to_string();
        msg.set_correlation_id(&correlation)?;
        msg.set_reply_to(dest_kind(reply.destination.kind), &reply.destination.name)?;
        let (tx, rx) = bounded::<InboundMessage>(1);
        if reply.destination.kind == DestKind::Topic {
            let wanted = correlation.clone();
            let sub = self.subscribe_inner(
                &reply.destination.name,
                Arc::new(move |m: InboundMessage| {
                    if m.correlation_id.as_deref() == Some(wanted.as_str()) {
                        let _ = tx.try_send(m);
                    }
                }),
            )?;
            self.session.send(&msg)?;
            let outcome = match rx.recv_timeout(reply.timeout) {
                Ok(m) => SendOutcome::Replied(m),
                Err(_) => SendOutcome::NoReply,
            };
            drop(sub);
            return Ok(outcome);
        }
        let reply_queue = &reply.destination.name;
        let mut opts = FlowOptions::consume(reply_queue);
        opts.selector = Some(format!("JMSCorrelationID = '{correlation}'"));
        opts.window_size = 1;
        // The callback fully handles the (single) reply, so ack right away.
        opts.ack = AckMode::ClientAfterCallback;
        let flow = self
            .session
            .create_flow(
                &opts,
                move |view| {
                    let _ = tx.try_send(inbound(view));
                },
                |ev| tracing::debug!(?ev, "reply flow event"),
            )
            .with_context(|| format!("cannot bind reply queue {reply_queue}"))?;
        self.session.send(&msg)?;
        let outcome = match rx.recv_timeout(reply.timeout) {
            Ok(m) => SendOutcome::Replied(m),
            Err(_) => SendOutcome::NoReply,
        };
        drop(flow);
        Ok(outcome)
    }

    fn request(&self, spec: &RequestSpec) -> Result<InboundMessage> {
        let msg = self.build(&spec.destination, &spec.payload, spec.encoding, false)?;
        let timeout = u32::try_from(spec.timeout.as_millis()).unwrap_or(u32::MAX);
        let reply = self.session.send_request(&msg, timeout).map_err(|e| {
            if e.is_timeout() {
                anyhow::anyhow!("no reply from {} within {timeout} ms", spec.destination)
            } else {
                anyhow::Error::new(e)
            }
        })?;
        Ok(inbound(&reply.view()))
    }

    fn open_flow(
        &self,
        kind: FlowKind,
        queue: &str,
        sink: MessageSink,
        notices: FlowNoticeSink,
    ) -> Result<Box<dyn FlowHandle>> {
        anyhow::ensure!(!queue.trim().is_empty(), "queue name is empty");
        let mut opts = match kind {
            FlowKind::Browse => FlowOptions::browse(queue),
            FlowKind::Consume => FlowOptions::consume(queue),
        };
        opts.start = false;
        let flow = self.session.create_flow(
            &opts,
            move |view| sink(inbound(view)),
            move |ev| match ev {
                FlowEvent::Down(why) | FlowEvent::BindFailed(why) => notices(Err(why)),
                // Not fatal: the API rebinds the flow when the session reconnects
                // (a session that gives up is reported as Disconnected).
                FlowEvent::SessionDown => notices(Ok("session down; the flow rebinds on reconnect".into())),
                other => notices(Ok(format!("{other:?}"))),
            },
        )?;
        Ok(Box::new(SolclientFlow {
            flow,
            browse: kind == FlowKind::Browse,
            paused: AtomicBool::new(true),
            since_start: AtomicU32::new(0),
        }))
    }
}

/// Browser window refill threshold (window is 255).
const BROWSE_REFILL: u32 = 128;

impl SolclientConnection {
    fn subscribe_inner(&self, topic: &str, sink: MessageSink) -> Result<Subscription> {
        anyhow::ensure!(!topic.trim().is_empty(), "topic is empty");
        let (id, first) = self.router.add(topic, sink);
        if first {
            if let Err(e) = self.session.subscribe(topic) {
                self.router.remove(id);
                return Err(anyhow::Error::new(e).context(format!("cannot subscribe to {topic}")));
            }
        }
        let router = self.router.clone();
        let session = self.session.clone();
        Ok(Subscription::new(topic, move || {
            if let Some((pattern, true)) = router.remove(id) {
                if let Err(e) = session.unsubscribe(&pattern) {
                    tracing::warn!(error = %e, topic = %pattern, "unsubscribe failed");
                }
            }
        }))
    }
}

struct SolclientFlow {
    flow: Flow,
    browse: bool,
    /// Set by `pause`; a paused browser is not refilled.
    paused: AtomicBool,
    /// Browsed messages processed since the window was last (re)opened.
    since_start: AtomicU32,
}

impl FlowHandle for SolclientFlow {
    fn pause(&self) -> Result<()> {
        self.paused.store(true, Ordering::SeqCst);
        Ok(self.flow.stop()?)
    }

    fn resume(&self) -> Result<()> {
        self.paused.store(false, Ordering::SeqCst);
        self.since_start.store(0, Ordering::SeqCst);
        Ok(self.flow.start()?)
    }

    fn processed(&self, msg_id: u64) -> Result<()> {
        if !self.browse {
            return Ok(self.flow.ack(msg_id)?);
        }
        // Browser: acking would delete the message. Re-open the window instead.
        let n = self.since_start.fetch_add(1, Ordering::SeqCst) + 1;
        if n >= BROWSE_REFILL && !self.paused.load(Ordering::SeqCst) {
            self.since_start.store(0, Ordering::SeqCst);
            self.flow.start()?;
        }
        Ok(())
    }
}
