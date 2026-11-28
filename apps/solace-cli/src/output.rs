//! Printing of received messages.

use std::io::Write;

use solace_engine::{InboundMessage, Record};

use crate::args::OutputFormat;

pub fn print_record(out: &mut impl Write, format: OutputFormat, msg: &InboundMessage, record: &Record) -> std::io::Result<()> {
    match format {
        OutputFormat::Text => {
            let id = msg.msg_id.map(|i| i.to_string()).unwrap_or_default();
            writeln!(out, "[{}] Message ID[{}]", record.time.format("%Y%m%d %H:%M:%S%.3f"), id)?;
            writeln!(out, "{}", record.content)?;
            writeln!(out)
        }
        OutputFormat::Jsonl => {
            let value = serde_json::json!({
                "time": record.time.to_rfc3339(),
                "msgId": msg.msg_id,
                "correlationId": msg.correlation_id,
                "destination": msg.destination.as_ref().map(|d| d.to_string()),
                "payload": msg.payload,
            });
            writeln!(out, "{value}")
        }
    }
}
