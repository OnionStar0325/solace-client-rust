//! Detail pane loader: reads the full record (memory or spool) and formats
//! JSON on a worker thread, but only for records not formatted at ingest.

use std::sync::Arc;

use crossbeam_channel::{bounded, Receiver};
use eframe::egui;
use solace_engine::spool::SpoolReader;
use solace_engine::Record;

use super::store::Source;

/// Characters drawn in the detail pane before "Show all" is needed.
pub const DISPLAY_LIMIT: usize = 256 * 1024;

pub struct Loaded {
    pub record: Record,
    /// Text to show/copy: stored content, or its pretty form when formatted now.
    pub text: String,
    /// JSON formatting was done by the viewer (record was not formatted at ingest).
    pub formatted_now: bool,
}

pub enum DetailState {
    Empty,
    Loading { seq: u64, rx: Receiver<Result<Loaded, String>> },
    Ready { seq: u64, loaded: Arc<Loaded>, show_all: bool },
    Failed { seq: u64, error: String },
}

impl DetailState {
    pub fn seq(&self) -> Option<u64> {
        match self {
            DetailState::Empty => None,
            DetailState::Loading { seq, .. } | DetailState::Ready { seq, .. } | DetailState::Failed { seq, .. } => Some(*seq),
        }
    }

    pub fn load(seq: u64, source: Source, ctx: egui::Context) -> Self {
        let (tx, rx) = bounded(1);
        std::thread::spawn(move || {
            let result = load(source);
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        DetailState::Loading { seq, rx }
    }

    /// Move a finished load to `Ready` / `Failed`.
    pub fn poll(&mut self) {
        if let DetailState::Loading { seq, rx } = self {
            if let Ok(result) = rx.try_recv() {
                let seq = *seq;
                *self = match result {
                    Ok(loaded) => DetailState::Ready { seq, loaded: Arc::new(loaded), show_all: false },
                    Err(error) => DetailState::Failed { seq, error },
                };
            }
        }
    }
}

pub fn load(source: Source) -> Result<Loaded, String> {
    let record = match source {
        Source::Mem(r) => (*r).clone(),
        Source::File(entry, files) => SpoolReader::new(files).read(&entry).map_err(|e| solace_i18n::tr!("log.spool_read_failed", error = e))?,
    };
    let pretty = (!record.formatted).then(|| solace_core::content::pretty_json(&record.content)).flatten();
    let formatted_now = pretty.is_some();
    let text = pretty.unwrap_or_else(|| record.content.clone());
    Ok(Loaded { record, text, formatted_now })
}

/// Longest prefix of `text` within `limit` bytes, cut at a char boundary.
pub fn display_prefix(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_only_unformatted_records() {
        let mut r = Record::new(solace_engine::RecordKind::Browsed, String::new(), "{\"a\":1}".into());
        let l = load(Source::Mem(Arc::new(r.clone()))).unwrap();
        assert!(l.formatted_now && l.text.contains('\n'));
        r.formatted = true;
        let l = load(Source::Mem(Arc::new(r))).unwrap();
        assert!(!l.formatted_now);
        assert_eq!(l.text, "{\"a\":1}");
    }

    #[test]
    fn prefix_respects_char_boundary() {
        assert_eq!(display_prefix("한글abc", 4), "한");
        assert_eq!(display_prefix("abc", 10), "abc");
    }
}
