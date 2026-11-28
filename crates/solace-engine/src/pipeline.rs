//! Inbound message processing (exclude filter, JSON formatting) done on a
//! worker thread so the UI thread only appends ready-made records.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use solace_core::{content, ExcludeFilter};

use crate::model::{FlowKind, InboundMessage, Record, RecordKind};

/// Live-tunable options of one flow, shared with the UI via `Arc`.
#[derive(Debug)]
pub struct FlowSettings {
    pub exclude: AtomicBool,
    pub format_json: AtomicBool,
}

impl Default for FlowSettings {
    fn default() -> Self {
        Self { exclude: AtomicBool::new(true), format_json: AtomicBool::new(true) }
    }
}

/// Counters of one flow, readable from the UI without locking.
#[derive(Debug, Default)]
pub struct FlowStats {
    pub received: AtomicU64,
    pub excluded: AtomicU64,
}

impl FlowStats {
    pub fn reset(&self) {
        self.received.store(0, Ordering::Relaxed);
        self.excluded.store(0, Ordering::Relaxed);
    }
}

pub struct Processor {
    pub filter: ExcludeFilter,
}

impl Processor {
    /// `None` when the message is excluded.
    pub fn process(
        &self,
        kind: FlowKind,
        msg: &InboundMessage,
        settings: &FlowSettings,
        stats: &FlowStats,
    ) -> Option<Record> {
        stats.received.fetch_add(1, Ordering::Relaxed);
        if settings.exclude.load(Ordering::Relaxed) && self.filter.is_excluded(&msg.payload) {
            stats.excluded.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(msg_id = ?msg.msg_id, "message excluded");
            return None;
        }
        // With "Format JSON" on, format here and mark the record, so neither the
        // spool reader nor the viewer formats it again. Non-JSON bodies are
        // kept as-is but still marked (a retry in the viewer would fail too).
        let formatted = settings.format_json.load(Ordering::Relaxed);
        let body = if formatted { content::format_json_or_keep(&msg.payload) } else { msg.payload.clone() };
        let record_kind = match kind {
            FlowKind::Browse => RecordKind::Browsed,
            FlowKind::Consume => RecordKind::Received,
        };
        Some(Record::from_inbound(record_kind, msg, body, formatted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_and_formats() {
        let p = Processor { filter: ExcludeFilter::new(&["SKIP"]).unwrap() };
        let settings = FlowSettings::default();
        let stats = FlowStats::default();
        assert!(p.process(FlowKind::Browse, &InboundMessage::new("SKIP me".into()), &settings, &stats).is_none());
        let r = p.process(FlowKind::Browse, &InboundMessage::new("{\"a\":1}".into()), &settings, &stats).unwrap();
        assert!(r.content.contains("\n"));
        assert!(r.formatted);
        settings.format_json.store(false, Ordering::Relaxed);
        let r = p.process(FlowKind::Browse, &InboundMessage::new("{\"a\":1}".into()), &settings, &stats).unwrap();
        assert_eq!(r.content, "{\"a\":1}");
        assert!(!r.formatted);
        assert_eq!(stats.received.load(Ordering::Relaxed), 3);
        assert_eq!(stats.excluded.load(Ordering::Relaxed), 1);
        settings.exclude.store(false, Ordering::Relaxed);
        assert!(p.process(FlowKind::Browse, &InboundMessage::new("SKIP me".into()), &settings, &stats).is_some());
    }
}
