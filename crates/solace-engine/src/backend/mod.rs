//! Broker access abstraction.

mod mock;
mod solclient;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use solace_core::ConnectionInfo;
use solace_semp::QueueInfo;

use crate::model::{ConnState, FlowKind, InboundMessage, RequestSpec, SendOutcome, SendSpec};
use crate::topic::Subscription;

pub use mock::MockConnector;
pub use solclient::SolclientConnector;

/// Called for every message a flow delivers (runs on a backend thread).
pub type MessageSink = Arc<dyn Fn(InboundMessage) + Send + Sync>;
/// Connection / flow state notifications.
pub type StateSink = Arc<dyn Fn(ConnState) + Send + Sync>;
/// Flow notices (`Err` = flow failure text).
pub type FlowNoticeSink = Arc<dyn Fn(std::result::Result<String, String>) + Send + Sync>;

/// A bound queue flow. Dropping it unbinds the flow.
///
/// [`Connection::open_flow`] returns the flow **stopped**: the caller wires
/// up acknowledgement first, then calls [`FlowHandle::resume`].
pub trait FlowHandle: Send + Sync {
    fn pause(&self) -> Result<()>;
    fn resume(&self) -> Result<()>;
    /// Report a message as fully processed (shown, written or excluded).
    ///
    /// * consumer: acknowledges it, i.e. removes it from the queue; unacked
    ///   messages are redelivered, never lost;
    /// * browser: never removes anything, but re-opens the flow window
    ///   (browser windows shrink with every delivered message and the broker
    ///   stops after one window otherwise).
    fn processed(&self, msg_id: u64) -> Result<()>;
}

/// An established broker session. Thread-safe: sends may run on one thread
/// while flows are managed on another.
pub trait Connection: Send + Sync {
    fn send(&self, spec: &SendSpec) -> Result<SendOutcome>;
    fn request(&self, spec: &RequestSpec) -> Result<InboundMessage>;
    fn open_flow(
        &self,
        kind: FlowKind,
        queue: &str,
        sink: MessageSink,
        notices: FlowNoticeSink,
    ) -> Result<Box<dyn FlowHandle>>;
    /// Subscribe to a topic (wildcards `*`, `>`); direct messages that match
    /// go to `sink`. Dropping the returned value unsubscribes.
    fn subscribe(&self, topic: &str, sink: MessageSink) -> Result<Subscription>;
}

/// Factory of connections plus management-plane queries.
pub trait Connector: Send + Sync {
    /// Human-readable backend description (status bar).
    fn describe(&self) -> String;
    fn connect(&self, info: &ConnectionInfo, on_state: StateSink) -> Result<Arc<dyn Connection>>;
    /// Queue names, access type and permission (no consumer counts).
    fn list_queues(&self, info: &ConnectionInfo) -> Result<Vec<QueueInfo>>;
    /// Fill in consumer / browser counts of `queues` (one management
    /// request per queue on a real broker: call on demand only).
    fn count_consumers(&self, info: &ConnectionInfo, queues: &mut [QueueInfo]) -> Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BackendKind {
    /// Real broker through `libsolclient` (loaded at runtime).
    #[default]
    Solclient,
    /// In-process fake broker for demos and tests.
    Mock,
}

pub fn create_connector(kind: BackendKind, library: Option<PathBuf>) -> Arc<dyn Connector> {
    match kind {
        BackendKind::Solclient => Arc::new(SolclientConnector::new(library)),
        BackendKind::Mock => Arc::new(MockConnector::shared()),
    }
}
