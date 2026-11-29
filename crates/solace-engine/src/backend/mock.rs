//! In-process fake broker: lets the GUI/CLI run (and be tested) without a
//! Solace broker or `libsolclient`. Enabled with `--mock`.
//!
//! Seeded queues: `DEV/QUEUE`, `REPLY/DEV/QUEUE` and `DEMO/TICKER` (one new
//! message per second). Sends with "listen reply" and requests are echoed.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::Duration;

use anyhow::Result;
use chrono::Local;
use solace_core::ConnectionInfo;
use solace_semp::QueueInfo;

use super::{Connection, Connector, FlowHandle, FlowNoticeSink, MessageSink, StateSink};
use crate::topic::{Subscription, TopicRouter};
use crate::model::{DestKind, Destination, FlowKind, InboundMessage, RequestSpec, SendOutcome, SendSpec};

const QUEUE_CAPACITY: usize = 1_000;
const TICKER_QUEUE: &str = "DEMO/TICKER";

#[derive(Clone)]
struct Stored {
    id: u64,
    payload: String,
    correlation_id: Option<String>,
}

struct SubState {
    paused: bool,
    pending: VecDeque<InboundMessage>,
}

struct Subscriber {
    id: u64,
    queue: String,
    kind: FlowKind,
    sink: MessageSink,
    state: Mutex<SubState>,
}

impl Subscriber {
    fn deliver(&self, msg: InboundMessage) {
        {
            let mut st = self.state.lock().unwrap();
            if st.paused {
                st.pending.push_back(msg);
                return;
            }
        }
        (self.sink)(msg);
    }
}

struct Broker {
    topics: TopicRouter,
    queues: Mutex<BTreeMap<String, VecDeque<Stored>>>,
    subs: Mutex<Vec<Arc<Subscriber>>>,
    next_id: AtomicU64,
    ticker: Once,
}

impl Broker {
    fn seeded() -> Arc<Self> {
        let b = Arc::new(Broker {
            topics: TopicRouter::default(),
            queues: Mutex::default(),
            subs: Mutex::default(),
            next_id: AtomicU64::new(0),
            ticker: Once::new(),
        });
        for q in ["DEV/QUEUE", "REPLY/DEV/QUEUE", TICKER_QUEUE] {
            b.queues.lock().unwrap().insert(q.into(), VecDeque::new());
        }
        for (i, text) in [
            r#"{"ITEM":"apple","QTY":3}"#,
            r#"{"TESTID":"excluded by the default ExcludePatterns"}"#,
            "plain text message with 한글 content",
        ]
        .iter()
        .enumerate()
        {
            b.publish("DEV/QUEUE", text.to_string(), Some(format!("seed-{i}")));
        }
        b
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn to_inbound(queue: &str, s: &Stored) -> InboundMessage {
        InboundMessage {
            msg_id: Some(s.id),
            correlation_id: s.correlation_id.clone(),
            destination: Some(Destination::queue(queue)),
            reply_to: None,
            payload: s.payload.clone(),
            sender_timestamp_ms: None,
            received_at: Local::now(),
        }
    }

    fn publish(&self, queue: &str, payload: String, correlation_id: Option<String>) {
        let stored = Stored { id: self.next_id(), payload, correlation_id };
        let subs: Vec<Arc<Subscriber>> =
            self.subs.lock().unwrap().iter().filter(|s| s.queue == queue).cloned().collect();
        let consumer = subs.iter().find(|s| s.kind == FlowKind::Consume);
        // Like a broker: the message stays spooled until a consumer acks it.
        {
            let mut queues = self.queues.lock().unwrap();
            let q = queues.entry(queue.to_string()).or_default();
            if q.len() >= QUEUE_CAPACITY {
                q.pop_front();
            }
            q.push_back(stored.clone());
        }
        for s in subs.iter().filter(|s| s.kind == FlowKind::Browse) {
            s.deliver(Self::to_inbound(queue, &stored));
        }
        if let Some(c) = consumer {
            c.deliver(Self::to_inbound(queue, &stored));
        }
    }

    fn start_ticker(self: &Arc<Self>) {
        let broker = self.clone();
        self.ticker.call_once(move || {
            std::thread::Builder::new()
                .name("mock-ticker".into())
                .spawn(move || {
                    let mut seq = 0u64;
                    let mut price = 100.0f64;
                    loop {
                        std::thread::sleep(Duration::from_secs(1));
                        seq += 1;
                        let nanos = Local::now().timestamp_subsec_nanos() as f64;
                        price = (price + (nanos % 2001.0) / 1000.0 - 1.0).max(1.0);
                        let payload = format!(
                            r#"{{"seq":{seq},"time":"{}","symbol":"DEMO","price":{price:.2}}}"#,
                            Local::now().format("%H:%M:%S%.3f")
                        );
                        broker.publish(TICKER_QUEUE, payload, None);
                    }
                })
                .ok();
        });
    }
}

#[derive(Clone)]
pub struct MockConnector {
    broker: Arc<Broker>,
}

static SHARED: OnceLock<Arc<Broker>> = OnceLock::new();

impl MockConnector {
    /// Process-wide broker, so several tabs see each other's messages.
    pub fn shared() -> Self {
        Self { broker: SHARED.get_or_init(Broker::seeded).clone() }
    }

    /// Fresh isolated broker (tests).
    pub fn isolated() -> Self {
        Self { broker: Broker::seeded() }
    }
}

impl Connector for MockConnector {
    fn describe(&self) -> String {
        "mock broker (in-process)".into()
    }

    fn connect(&self, _info: &ConnectionInfo, _on_state: StateSink) -> Result<Arc<dyn Connection>> {
        self.broker.start_ticker();
        Ok(Arc::new(MockConnection { broker: self.broker.clone() }))
    }

    fn list_queues(&self, _info: &ConnectionInfo) -> Result<Vec<QueueInfo>> {
        Ok(self
            .broker
            .queues
            .lock()
            .unwrap()
            .keys()
            .map(|q| QueueInfo {
                queue_name: q.clone(),
                access_type: "exclusive".into(),
                permission: "consume".into(),
                ..Default::default()
            })
            .collect())
    }

    fn count_consumers(&self, _info: &ConnectionInfo, queues: &mut [QueueInfo]) -> Result<()> {
        let known = self.broker.queues.lock().unwrap().keys().cloned().collect::<Vec<_>>();
        let subs = self.broker.subs.lock().unwrap();
        for q in queues.iter_mut().filter(|q| known.contains(&q.queue_name)) {
            let count = |kind| subs.iter().filter(|s| s.queue == q.queue_name && s.kind == kind).count() as u32;
            q.consumers = Some(count(FlowKind::Consume));
            q.browsers = Some(count(FlowKind::Browse));
        }
        Ok(())
    }
}

struct MockConnection {
    broker: Arc<Broker>,
}

fn echo(dest: &Destination, payload: &str, correlation_id: Option<String>) -> InboundMessage {
    let mut m = InboundMessage::new(format!(
        r#"{{"reply":"OK","from":"{}","echo":{}}}"#,
        dest.name,
        serde_json_string(payload)
    ));
    m.correlation_id = correlation_id;
    m.destination = Some(dest.clone());
    m
}

fn serde_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

impl Connection for MockConnection {
    fn send(&self, spec: &SendSpec) -> Result<SendOutcome> {
        anyhow::ensure!(!spec.destination.name.trim().is_empty(), "destination is empty");
        let correlation = spec.reply.as_ref().map(|_| uuid::Uuid::new_v4().to_string());
        match spec.destination.kind {
            DestKind::Queue => self.broker.publish(&spec.destination.name, spec.payload.clone(), correlation.clone()),
            DestKind::Topic => {
                let mut m = InboundMessage::new(spec.payload.clone());
                m.msg_id = Some(self.broker.next_id());
                m.correlation_id = correlation.clone();
                m.destination = Some(spec.destination.clone());
                m.reply_to = spec.reply.as_ref().map(|r| r.destination.clone());
                self.broker.topics.dispatch(&m);
            }
        }
        match &spec.reply {
            Some(reply) if !reply.destination.name.is_empty() => {
                std::thread::sleep(Duration::from_millis(30).min(reply.timeout));
                let mut m = echo(&spec.destination, &spec.payload, correlation);
                m.destination = Some(reply.destination.clone());
                Ok(SendOutcome::Replied(m))
            }
            _ => Ok(SendOutcome::Sent),
        }
    }

    fn request(&self, spec: &RequestSpec) -> Result<InboundMessage> {
        anyhow::ensure!(!spec.destination.name.trim().is_empty(), "destination is empty");
        std::thread::sleep(Duration::from_millis(20));
        Ok(echo(&spec.destination, &spec.payload, Some(uuid::Uuid::new_v4().to_string())))
    }

    fn open_flow(
        &self,
        kind: FlowKind,
        queue: &str,
        sink: MessageSink,
        _notices: FlowNoticeSink,
    ) -> Result<Box<dyn FlowHandle>> {
        anyhow::ensure!(!queue.trim().is_empty(), "queue name is empty");
        anyhow::ensure!(
            self.broker.queues.lock().unwrap().contains_key(queue),
            "Unknown Queue: {queue}"
        );
        let sub = Arc::new(Subscriber {
            id: self.broker.next_id(),
            queue: queue.to_string(),
            kind,
            sink,
            // Returned stopped (trait contract); `resume` delivers the backlog.
            state: Mutex::new(SubState { paused: true, pending: VecDeque::new() }),
        });
        // Backlog first, then live messages.
        let backlog: Vec<Stored> =
            self.broker.queues.lock().unwrap().get(queue).map(|q| q.iter().cloned().collect()).unwrap_or_default();
        self.broker.subs.lock().unwrap().push(sub.clone());
        for s in &backlog {
            sub.deliver(Broker::to_inbound(queue, s));
        }
        Ok(Box::new(MockFlow { broker: self.broker.clone(), sub }))
    }

    fn subscribe(&self, topic: &str, sink: MessageSink) -> Result<Subscription> {
        anyhow::ensure!(!topic.trim().is_empty(), "topic is empty");
        let (id, _) = self.broker.topics.add(topic, sink);
        let broker = self.broker.clone();
        Ok(Subscription::new(topic, move || {
            broker.topics.remove(id);
        }))
    }
}

struct MockFlow {
    broker: Arc<Broker>,
    sub: Arc<Subscriber>,
}

impl FlowHandle for MockFlow {
    fn pause(&self) -> Result<()> {
        self.sub.state.lock().unwrap().paused = true;
        Ok(())
    }

    fn resume(&self) -> Result<()> {
        let pending: Vec<InboundMessage> = {
            let mut st = self.sub.state.lock().unwrap();
            st.paused = false;
            st.pending.drain(..).collect()
        };
        for m in pending {
            (self.sub.sink)(m);
        }
        Ok(())
    }

    fn processed(&self, msg_id: u64) -> Result<()> {
        if self.sub.kind == FlowKind::Consume {
            if let Some(q) = self.broker.queues.lock().unwrap().get_mut(&self.sub.queue) {
                q.retain(|m| m.id != msg_id);
            }
        }
        Ok(())
    }
}

impl Drop for MockFlow {
    fn drop(&mut self) {
        let id = self.sub.id;
        self.broker.subs.lock().unwrap().retain(|s| s.id != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PayloadEncoding;

    fn info() -> ConnectionInfo {
        ConnectionInfo::default()
    }

    #[test]
    fn browse_sees_backlog_and_live_messages() {
        let connector = MockConnector::isolated();
        let conn = connector.connect(&info(), Arc::new(|_| {})).unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let flow = conn
            .open_flow(FlowKind::Browse, "DEV/QUEUE", Arc::new(move |m| tx.send(m).unwrap()), Arc::new(|_| {}))
            .unwrap();
        assert_eq!(rx.try_iter().count(), 0, "flows open stopped");
        flow.resume().unwrap();
        assert_eq!(rx.try_iter().count(), 3);
        flow.pause().unwrap();
        conn.send(&SendSpec {
            destination: Destination::queue("DEV/QUEUE"),
            payload: "x".into(),
            encoding: PayloadEncoding::SdtStream,
            persistent: true,
            reply: None,
        })
        .unwrap();
        assert_eq!(rx.try_iter().count(), 0, "paused flow must hold messages");
        flow.resume().unwrap();
        assert_eq!(rx.try_iter().next().unwrap().payload, "x");
    }

    #[test]
    fn consume_removes_only_acked_messages() {
        let connector = MockConnector::isolated();
        let conn = connector.connect(&info(), Arc::new(|_| {})).unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let flow = conn
            .open_flow(FlowKind::Consume, "DEV/QUEUE", Arc::new(move |m| tx.send(m).unwrap()), Arc::new(|_| {}))
            .unwrap();
        flow.resume().unwrap();
        let got: Vec<InboundMessage> = rx.try_iter().collect();
        assert_eq!(got.len(), 3);
        flow.processed(got[0].msg_id.unwrap()).unwrap();
        assert_eq!(connector.broker.queues.lock().unwrap()["DEV/QUEUE"].len(), 2, "unacked stay spooled");
    }

    #[test]
    fn topic_subscription_receives_matching_messages() {
        let conn = MockConnector::isolated().connect(&info(), Arc::new(|_| {})).unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let sub = conn.subscribe("it/orders/>", Arc::new(move |m| tx.send(m).unwrap())).unwrap();
        for t in ["it/orders/1", "it/other/1", "it/orders/a/b"] {
            conn.send(&SendSpec {
                destination: Destination::topic(t),
                payload: t.into(),
                encoding: PayloadEncoding::SdtStream,
                persistent: false,
                reply: None,
            })
            .unwrap();
        }
        let got: Vec<String> = rx.try_iter().map(|m| m.payload).collect();
        assert_eq!(got, vec!["it/orders/1", "it/orders/a/b"]);
        drop(sub);
        conn.send(&SendSpec {
            destination: Destination::topic("it/orders/2"),
            payload: "late".into(),
            encoding: PayloadEncoding::SdtStream,
            persistent: false,
            reply: None,
        })
        .unwrap();
        assert_eq!(rx.try_iter().count(), 0, "unsubscribed on drop");
    }

    #[test]
    fn unknown_queue_fails() {
        let conn = MockConnector::isolated().connect(&info(), Arc::new(|_| {})).unwrap();
        assert!(conn.open_flow(FlowKind::Browse, "NOPE", Arc::new(|_| {}), Arc::new(|_| {})).is_err());
    }

    /// The queue list reports the open flows: consumers and browsers apart.
    #[test]
    fn queue_list_counts_bound_flows() {
        let connector = MockConnector::isolated();
        let conn = connector.connect(&info(), Arc::new(|_| {})).unwrap();
        let counts = |connector: &MockConnector| {
            let mut q = connector.list_queues(&info()).unwrap();
            assert!(q.iter().all(|q| q.consumers.is_none()), "listing does not count");
            connector.count_consumers(&info(), &mut q).unwrap();
            let dev = q.iter().find(|q| q.queue_name == "DEV/QUEUE").unwrap();
            (dev.consumers, dev.browsers)
        };
        assert_eq!(counts(&connector), (Some(0), Some(0)));
        let c1 = conn.open_flow(FlowKind::Consume, "DEV/QUEUE", Arc::new(|_| {}), Arc::new(|_| {})).unwrap();
        let c2 = conn.open_flow(FlowKind::Consume, "DEV/QUEUE", Arc::new(|_| {}), Arc::new(|_| {})).unwrap();
        let b1 = conn.open_flow(FlowKind::Browse, "DEV/QUEUE", Arc::new(|_| {}), Arc::new(|_| {})).unwrap();
        assert_eq!(counts(&connector), (Some(2), Some(1)));
        drop((c1, b1));
        assert_eq!(counts(&connector), (Some(1), Some(0)), "closed flows unbind");
        drop(c2);
    }
}
