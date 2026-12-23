//! Data types exchanged between backends, the session actor and the UI.

use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Local};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DestKind {
    #[default]
    Queue,
    Topic,
}

impl DestKind {
    pub fn label(self) -> &'static str {
        match self {
            DestKind::Queue => "Queue",
            DestKind::Topic => "Topic",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Destination {
    pub kind: DestKind,
    pub name: String,
}

impl Destination {
    pub fn queue(name: impl Into<String>) -> Self {
        Self { kind: DestKind::Queue, name: name.into() }
    }

    pub fn topic(name: impl Into<String>) -> Self {
        Self { kind: DestKind::Topic, name: name.into() }
    }
}

impl fmt::Display for Destination {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = match self.kind {
            DestKind::Queue => "queue",
            DestKind::Topic => "topic",
        };
        write!(f, "{prefix}:{}", self.name)
    }
}

/// How the payload is put on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PayloadEncoding {
    /// SDT stream with one byte array (compatible with the .NET client).
    #[default]
    SdtStream,
    /// Plain binary attachment.
    Binary,
}

impl PayloadEncoding {
    pub fn label(self) -> &'static str {
        match self {
            PayloadEncoding::SdtStream => "SDT stream",
            PayloadEncoding::Binary => "Binary",
        }
    }
}

/// Where to wait for the reply of a sent message (its reply-to).
#[derive(Debug, Clone)]
pub struct ReplySpec {
    /// Queue: a selector flow on the queue. Topic: a temporary subscription.
    pub destination: Destination,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct SendSpec {
    pub destination: Destination,
    pub payload: String,
    pub encoding: PayloadEncoding,
    pub persistent: bool,
    pub reply: Option<ReplySpec>,
}

#[derive(Debug, Clone)]
pub struct RequestSpec {
    pub destination: Destination,
    pub payload: String,
    pub encoding: PayloadEncoding,
    pub timeout: Duration,
}

/// One outgoing message: publish (optionally waiting for a reply) or request.
#[derive(Debug, Clone)]
pub enum Outgoing {
    Send(SendSpec),
    Request(RequestSpec),
}

/// Message delivered by a backend.
#[derive(Debug, Clone)]
pub struct InboundMessage {
    pub msg_id: Option<u64>,
    pub correlation_id: Option<String>,
    pub destination: Option<Destination>,
    pub reply_to: Option<Destination>,
    pub payload: String,
    pub sender_timestamp_ms: Option<i64>,
    pub received_at: DateTime<Local>,
}

impl InboundMessage {
    pub fn new(payload: String) -> Self {
        Self {
            msg_id: None,
            correlation_id: None,
            destination: None,
            reply_to: None,
            payload,
            sender_timestamp_ms: None,
            received_at: Local::now(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum SendOutcome {
    Sent,
    Replied(InboundMessage),
    NoReply,
}

/// Which queue flow of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FlowKind {
    /// Non-destructive browse (messages stay on the queue).
    Browse,
    /// Destructive consume with client ack.
    Consume,
}

impl FlowKind {
    pub fn label(self) -> &'static str {
        match self {
            FlowKind::Browse => "Browse",
            FlowKind::Consume => "Consume",
        }
    }

    pub fn index(self) -> usize {
        match self {
            FlowKind::Browse => 0,
            FlowKind::Consume => 1,
        }
    }
}

/// What a browse / receive slot reads from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowSource {
    /// A durable queue (browse or consume flow).
    Queue(String),
    /// Direct topic subscriptions (wildcards allowed). Pause unsubscribes:
    /// messages published while paused are not received.
    Topics(Vec<String>),
}

impl FlowSource {
    /// Parse a comma / whitespace separated topic list.
    pub fn topics_from(text: &str) -> Self {
        FlowSource::Topics(
            text.split(|c: char| c == ',' || c.is_whitespace())
                .filter(|t| !t.is_empty())
                .map(str::to_string)
                .collect(),
        )
    }

    pub fn is_empty(&self) -> bool {
        match self {
            FlowSource::Queue(q) => q.trim().is_empty(),
            FlowSource::Topics(t) => t.is_empty(),
        }
    }

    /// Display text, e.g. `DEV/QUEUE` or `topic:a/>, b/*`.
    pub fn label(&self) -> String {
        match self {
            FlowSource::Queue(q) => q.clone(),
            FlowSource::Topics(t) => format!("topic:{}", t.join(", ")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlowState {
    Idle,
    Starting,
    Running,
    Paused,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnState {
    Connecting,
    Connected,
    Reconnecting,
    Disconnected(String),
    Failed(String),
}

impl ConnState {
    pub fn is_connected(&self) -> bool {
        matches!(self, ConnState::Connected)
    }

    pub fn label(&self) -> &str {
        match self {
            ConnState::Connecting => "Connecting",
            ConnState::Connected => "Connected",
            ConnState::Reconnecting => "Reconnecting",
            ConnState::Disconnected(_) => "Disconnected",
            ConnState::Failed(_) => "Failed",
        }
    }
}

/// Which message log a record belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogTarget {
    /// Send/receive mode log (sent, replies, consumed).
    Exchange,
    /// Browse mode log.
    Browse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordKind {
    Sent,
    Reply,
    Received,
    Browsed,
    Info,
    Error,
}

impl RecordKind {
    pub fn label(self) -> &'static str {
        match self {
            RecordKind::Sent => "SENT",
            RecordKind::Reply => "REPLY",
            RecordKind::Received => "RECV",
            RecordKind::Browsed => "MSG",
            RecordKind::Info => "INFO",
            RecordKind::Error => "ERROR",
        }
    }

    /// Stable on-disk code (spool files).
    pub fn code(self) -> u8 {
        match self {
            RecordKind::Sent => 1,
            RecordKind::Reply => 2,
            RecordKind::Received => 3,
            RecordKind::Browsed => 4,
            RecordKind::Info => 5,
            RecordKind::Error => 6,
        }
    }

    pub fn from_code(code: u8) -> Self {
        match code {
            1 => RecordKind::Sent,
            2 => RecordKind::Reply,
            3 => RecordKind::Received,
            5 => RecordKind::Info,
            6 => RecordKind::Error,
            _ => RecordKind::Browsed,
        }
    }
}

/// Log entry. Built off the UI thread; the preview is computed once at ingest.
#[derive(Debug, Clone)]
pub struct Record {
    pub kind: RecordKind,
    pub time: DateTime<Local>,
    pub msg_id: Option<u64>,
    pub correlation_id: Option<String>,
    pub destination: String,
    pub content: String,
    pub preview: String,
    /// `true` when JSON formatting was already applied (or attempted) at
    /// ingest, so the viewer must not format again.
    pub formatted: bool,
    /// Size of the original payload in bytes.
    pub size: usize,
}

pub const PREVIEW_CHARS: usize = 160;

impl Record {
    pub fn new(kind: RecordKind, destination: String, content: String) -> Self {
        let preview = solace_core::content::preview(&content, PREVIEW_CHARS);
        Self {
            kind,
            time: Local::now(),
            msg_id: None,
            correlation_id: None,
            destination,
            size: content.len(),
            content,
            preview,
            formatted: false,
        }
    }

    pub fn info(text: impl Into<String>) -> Self {
        Self::new(RecordKind::Info, String::new(), text.into())
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self::new(RecordKind::Error, String::new(), text.into())
    }

    /// Build from an inbound message; `content` is the (possibly formatted) body.
    pub fn from_inbound(kind: RecordKind, msg: &InboundMessage, content: String, formatted: bool) -> Self {
        let mut r = Self::new(
            kind,
            msg.destination.as_ref().map(|d| d.name.clone()).unwrap_or_default(),
            content,
        );
        r.time = msg.received_at;
        r.msg_id = msg.msg_id;
        r.correlation_id = msg.correlation_id.clone();
        r.size = msg.payload.len();
        r.formatted = formatted;
        r
    }

    /// Approximate heap footprint (for memory budgets).
    pub fn heap_bytes(&self) -> usize {
        self.content.len()
            + self.preview.len()
            + self.destination.len()
            + self.correlation_id.as_ref().map_or(0, String::len)
            + std::mem::size_of::<Self>()
    }
}
