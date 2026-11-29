//! Storage behind a message log.
//!
//! * memory mode: records in a count-capped ring (send/receive log, or browse
//!   when spooling is off);
//! * spool mode: every browse record is on disk; memory keeps a 40-byte index
//!   entry per record plus a "hot" window of the newest records, capped by
//!   count and bytes. Older rows are read back from the spool on demand.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use chrono::{DateTime, Local};
use solace_engine::spool::{ScanTarget, SpoolEntry, SpoolFiles, SpoolReader};
use solace_engine::{Record, RecordKind, SpoolRow, PREVIEW_CHARS};

const PREVIEW_READ: usize = 1024;
const PREVIEW_CACHE: usize = 8_192;
/// Bytes read from the spool for a stream view snippet.
const SNIPPET_READ: usize = 32 * 1024;
const SNIPPET_CACHE: usize = 2_048;

enum Item {
    Mem(Arc<Record>),
    Spooled { entry: SpoolEntry, hot: Option<Arc<Record>> },
}

/// What a list row needs.
pub struct Row {
    pub kind: RecordKind,
    pub time: DateTime<Local>,
    pub msg_id: Option<u64>,
    pub destination: String,
    pub preview: String,
}

/// Where the full content of a record comes from.
#[derive(Clone)]
pub enum Source {
    Mem(Arc<Record>),
    File(SpoolEntry, Arc<SpoolFiles>),
}

/// One unit of work for the search worker, in ascending `seq` order.
pub enum SearchItem {
    Mem(u64, Arc<Record>),
    File(ScanTarget),
}

pub struct SearchPlan {
    pub items: Vec<SearchItem>,
    pub files: Option<Arc<SpoolFiles>>,
    /// Records pushed from this seq on are matched incrementally.
    pub end_seq: u64,
}

struct SpoolSide {
    files: Arc<SpoolFiles>,
    reader: SpoolReader,
    hot: VecDeque<u64>,
    hot_bytes: usize,
    hot_max_records: usize,
    hot_max_bytes: usize,
    previews: HashMap<u64, (String, String)>,
    snippets: HashMap<u64, Arc<str>>,
}

pub struct LogStore {
    items: VecDeque<Item>,
    first_seq: u64,
    capacity: usize,
    dropped: u64,
    spool: Option<SpoolSide>,
}

impl LogStore {
    pub fn memory(capacity: usize) -> Self {
        Self { items: VecDeque::new(), first_seq: 0, capacity: capacity.max(1), dropped: 0, spool: None }
    }

    pub fn spool(files: Arc<SpoolFiles>, hot_max_records: usize, hot_max_bytes: usize) -> Self {
        let mut s = Self::memory(usize::MAX);
        s.spool = Some(SpoolSide {
            reader: SpoolReader::new(files.clone()),
            files,
            hot: VecDeque::new(),
            hot_bytes: 0,
            hot_max_records: hot_max_records.max(1),
            hot_max_bytes: hot_max_bytes.max(1),
            previews: HashMap::new(),
            snippets: HashMap::new(),
        });
        s
    }

    pub fn files(&self) -> Option<&Arc<SpoolFiles>> {
        self.spool.as_ref().map(|s| &s.files)
    }

    pub fn first_seq(&self) -> u64 {
        self.first_seq
    }

    pub fn end_seq(&self) -> u64 {
        self.first_seq + self.items.len() as u64
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn item(&self, seq: u64) -> Option<&Item> {
        seq.checked_sub(self.first_seq).and_then(|i| self.items.get(i as usize))
    }

    /// In-memory record (notes, memory mode). Returns its seq.
    pub fn push(&mut self, record: Arc<Record>) -> u64 {
        let seq = self.end_seq();
        self.items.push_back(Item::Mem(record));
        if self.spool.is_none() && self.items.len() > self.capacity {
            self.pop_front();
            self.dropped += 1;
        }
        seq
    }

    /// Spooled record; the record joins the hot window. Returns its seq.
    pub fn push_spooled(&mut self, row: SpoolRow) -> u64 {
        let seq = self.end_seq();
        let Some(sp) = self.spool.as_mut() else {
            // No spool attached (should not happen): keep it in memory.
            return self.push(row.record);
        };
        sp.hot.push_back(seq);
        sp.hot_bytes += row.record.heap_bytes();
        self.items.push_back(Item::Spooled { entry: row.entry, hot: Some(row.record) });
        self.trim_hot();
        seq
    }

    fn trim_hot(&mut self) {
        let Some(sp) = self.spool.as_mut() else { return };
        while sp.hot.len() > sp.hot_max_records || (sp.hot_bytes > sp.hot_max_bytes && sp.hot.len() > 1) {
            let seq = sp.hot.pop_front().expect("non-empty");
            if let Some(Item::Spooled { hot, .. }) =
                seq.checked_sub(self.first_seq).and_then(|i| self.items.get_mut(i as usize))
            {
                if let Some(r) = hot.take() {
                    sp.hot_bytes -= r.heap_bytes();
                }
            }
        }
    }

    fn pop_front(&mut self) {
        if let Some(item) = self.items.pop_front() {
            if let (Some(sp), Item::Spooled { hot: Some(r), .. }) = (self.spool.as_mut(), &item) {
                sp.hot_bytes -= r.heap_bytes();
                if sp.hot.front() == Some(&self.first_seq) {
                    sp.hot.pop_front();
                }
            }
            if let Some(sp) = self.spool.as_mut() {
                sp.previews.remove(&self.first_seq);
                sp.snippets.remove(&self.first_seq);
            }
            self.first_seq += 1;
        }
    }

    /// Drop records of deleted spool segments (and notes before them).
    pub fn evict_through(&mut self, segment: u32) -> u64 {
        let mut last_spooled = None;
        for (i, item) in self.items.iter().enumerate() {
            match item {
                Item::Spooled { entry, .. } if entry.segment <= segment => last_spooled = Some(i),
                Item::Spooled { .. } => break,
                Item::Mem(_) => {}
            }
        }
        let n = last_spooled.map_or(0, |i| i + 1);
        for _ in 0..n {
            self.pop_front();
        }
        self.dropped += n as u64;
        if let Some(sp) = self.spool.as_mut() {
            sp.reader.forget_through(segment);
        }
        n as u64
    }

    pub fn clear(&mut self) {
        while !self.items.is_empty() {
            self.pop_front();
        }
        if let Some(sp) = self.spool.as_mut() {
            sp.hot.clear();
            sp.hot_bytes = 0;
            sp.previews.clear();
            sp.snippets.clear();
        }
        self.dropped = 0;
    }

    /// Record body bytes if the record is in memory (incremental search).
    pub fn memory_content(&self, seq: u64) -> Option<&str> {
        match self.item(seq)? {
            Item::Mem(r) | Item::Spooled { hot: Some(r), .. } => Some(&r.content),
            Item::Spooled { hot: None, .. } => None,
        }
    }

    pub fn row(&mut self, seq: u64) -> Option<Row> {
        let idx = seq.checked_sub(self.first_seq)? as usize;
        let record_row = |r: &Record| Row {
            kind: r.kind,
            time: r.time,
            msg_id: r.msg_id,
            destination: r.destination.clone(),
            preview: r.preview.clone(),
        };
        match self.items.get(idx)? {
            Item::Mem(r) | Item::Spooled { hot: Some(r), .. } => Some(record_row(r)),
            Item::Spooled { entry, hot: None } => {
                let entry = *entry;
                let sp = self.spool.as_mut()?;
                if !sp.previews.contains_key(&seq) {
                    if sp.previews.len() >= PREVIEW_CACHE {
                        sp.previews.clear();
                    }
                    let (dest, head) = sp
                        .reader
                        .read_head(&entry, PREVIEW_READ)
                        .unwrap_or_else(|e| (String::new(), format!("<spool read error: {e}>")));
                    sp.previews.insert(seq, (dest, solace_core::content::preview(&head, PREVIEW_CHARS)));
                }
                let (dest, preview) = &sp.previews[&seq];
                Some(Row {
                    kind: entry.kind(),
                    time: entry.time(),
                    msg_id: entry.msg_id(),
                    destination: dest.clone(),
                    preview: preview.clone(),
                })
            }
        }
    }

    /// Body lines of a record (stream view sizing), without reading the spool.
    pub fn line_count(&self, seq: u64) -> u32 {
        match self.item(seq) {
            Some(Item::Mem(r)) => u32::from(solace_engine::spool::line_count(&r.content)),
            Some(Item::Spooled { entry, .. }) => u32::from(entry.lines),
            None => 1,
        }
    }

    /// Body size in bytes as stored.
    pub fn body_size(&self, seq: u64) -> usize {
        match self.item(seq) {
            Some(Item::Mem(r)) => r.content.len(),
            Some(Item::Spooled { entry, .. }) => entry.body_len as usize,
            None => 0,
        }
    }

    /// First `max_lines` lines of the body, each cut at `max_chars`
    /// characters (stream view). Cold records read only a bounded head.
    pub fn snippet(&mut self, seq: u64, max_lines: usize, max_chars: usize) -> Option<Arc<str>> {
        let text: Arc<str> = match self.item(seq)? {
            Item::Mem(r) | Item::Spooled { hot: Some(r), .. } => {
                super::stream::clip_lines(&r.content, max_lines, max_chars).into()
            }
            Item::Spooled { entry, hot: None } => {
                let entry = *entry;
                let sp = self.spool.as_mut()?;
                if let Some(s) = sp.snippets.get(&seq) {
                    return Some(s.clone());
                }
                if sp.snippets.len() >= SNIPPET_CACHE {
                    sp.snippets.clear();
                }
                let head = match sp.reader.read_head(&entry, SNIPPET_READ) {
                    Ok((_, head)) => super::stream::clip_lines(&head, max_lines, max_chars),
                    Err(e) => format!("<spool read error: {e}>"),
                };
                let s: Arc<str> = head.into();
                sp.snippets.insert(seq, s.clone());
                return Some(s);
            }
        };
        Some(text)
    }

    /// Full body text (copy / expand in the stream view).
    pub fn full_text(&mut self, seq: u64) -> Option<String> {
        match self.item(seq)? {
            Item::Mem(r) | Item::Spooled { hot: Some(r), .. } => Some(r.content.clone()),
            Item::Spooled { entry, hot: None } => {
                let entry = *entry;
                let sp = self.spool.as_mut()?;
                Some(sp.reader.read(&entry).map(|r| r.content).unwrap_or_else(|e| format!("<spool read error: {e}>")))
            }
        }
    }

    pub fn source(&self, seq: u64) -> Option<Source> {
        match self.item(seq)? {
            Item::Mem(r) | Item::Spooled { hot: Some(r), .. } => Some(Source::Mem(r.clone())),
            Item::Spooled { entry, hot: None } => Some(Source::File(*entry, self.spool.as_ref()?.files.clone())),
        }
    }

    pub fn search_plan(&self) -> SearchPlan {
        let items = self
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let seq = self.first_seq + i as u64;
                match item {
                    Item::Mem(r) | Item::Spooled { hot: Some(r), .. } => SearchItem::Mem(seq, r.clone()),
                    Item::Spooled { entry, hot: None } => {
                        SearchItem::File(ScanTarget { seq, segment: entry.segment, offset: entry.offset })
                    }
                }
            })
            .collect();
        SearchPlan { items, files: self.files().cloned(), end_seq: self.end_seq() }
    }

    /// Status text for the search bar.
    pub fn summary(&self) -> String {
        match &self.spool {
            None => {
                let mut s = format!("{} / {}", self.items.len(), self.capacity);
                if self.dropped > 0 {
                    s.push_str("  ");
                    s.push_str(&solace_i18n::tr!("log.dropped", n = self.dropped));
                }
                s
            }
            Some(sp) => {
                let mut s = solace_i18n::tr!(
                    "log.spool_summary",
                    n = self.items.len(),
                    hot = sp.hot.len(),
                    hot_mb = format!("{:.0}", sp.hot_bytes as f64 / 1_048_576.0),
                    spool_mb = format!("{:.1}", sp.files.bytes_on_disk() as f64 / 1_048_576.0)
                );
                if self.dropped > 0 {
                    s.push_str("  ");
                    s.push_str(&solace_i18n::tr!("log.evicted", n = self.dropped));
                }
                s
            }
        }
    }

    #[cfg(test)]
    pub fn hot_len(&self) -> usize {
        self.spool.as_ref().map_or(0, |s| s.hot.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solace_engine::spool::{SpoolConfig, SpoolWriter};
    use std::path::PathBuf;

    fn rec(i: usize, pad: usize) -> Record {
        let mut r = Record::new(RecordKind::Browsed, "Q/T".into(), format!("{{\"i\":{i},\"pad\":\"{}\"}}", "x".repeat(pad)));
        r.msg_id = Some(i as u64);
        r
    }

    fn base(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("store-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Write `n` records to a spool and feed them to a spool store.
    fn spool_store(tag: &str, n: usize, pad: usize, seg: u64, max: u64, hot_records: usize, hot_bytes: usize) -> (LogStore, Vec<Option<u32>>, PathBuf) {
        let b = base(tag);
        let files = SpoolFiles::create(&b, tag).unwrap();
        let mut w = SpoolWriter::new(files.clone(), SpoolConfig { base_dir: b.clone(), segment_bytes: seg, max_bytes: max }).unwrap();
        let mut store = LogStore::spool(files, hot_records, hot_bytes);
        let mut evictions = Vec::new();
        for i in 0..n {
            let r = rec(i, pad);
            let a = w.append(&r).unwrap();
            w.flush().unwrap();
            if let Some(seg) = a.evicted_through {
                store.evict_through(seg);
            }
            evictions.push(a.evicted_through);
            store.push_spooled(SpoolRow { entry: a.entry, record: Arc::new(r) });
        }
        (store, evictions, b)
    }

    #[test]
    fn memory_store_caps_by_count() {
        let mut s = LogStore::memory(3);
        for i in 0..5 {
            s.push(Arc::new(rec(i, 1)));
        }
        assert_eq!((s.first_seq(), s.end_seq(), s.len()), (2, 5, 3));
        assert!(s.summary().contains("2 dropped"));
        assert!(s.row(1).is_none());
        assert_eq!(s.row(2).unwrap().msg_id, Some(2));
    }

    #[test]
    fn hot_window_trims_by_count_and_cold_rows_come_from_file() {
        let (mut s, _, b) = spool_store("hot", 50, 100, 1 << 20, 1 << 30, 10, usize::MAX);
        assert_eq!(s.len(), 50);
        assert_eq!(s.hot_len(), 10);
        // Cold row: read back from the spool.
        assert!(s.memory_content(0).is_none());
        let cold = s.row(0).unwrap();
        assert_eq!((cold.msg_id, cold.destination.as_str()), (Some(0), "Q/T"));
        assert!(cold.preview.starts_with("{\"i\":0,"), "{}", cold.preview);
        assert!(matches!(s.source(0), Some(Source::File(..))));
        // Hot row: in memory.
        assert!(s.memory_content(49).is_some());
        assert!(matches!(s.source(49), Some(Source::Mem(_))));
        // Search plan: cold rows as file targets, hot rows in memory, ascending.
        let plan = s.search_plan();
        assert_eq!(plan.items.iter().filter(|x| matches!(x, SearchItem::File(_))).count(), 40);
        assert_eq!(plan.end_seq, 50);
        drop(s);
        let _ = std::fs::remove_dir_all(b);
    }

    #[test]
    fn hot_window_trims_by_bytes() {
        let (s, _, b) = spool_store("bytes", 20, 10_000, 1 << 20, 1 << 30, 1_000, 50_000);
        assert!(s.hot_len() <= 5, "hot = {}", s.hot_len());
        assert!(s.hot_len() >= 1);
        drop(s);
        let _ = std::fs::remove_dir_all(b);
    }

    #[test]
    fn eviction_drops_rows_of_deleted_segments() {
        // ~1 KB records, 4 KB segments, 8 KB budget: older segments are deleted.
        let (mut s, ev, b) = spool_store("evict", 60, 1_000, 4_096, 8_192, 5, usize::MAX);
        let last = ev.iter().flatten().max().copied().expect("evictions happened");
        assert!(s.first_seq() > 0, "front rows must be dropped");
        assert!(s.summary().contains("evicted"));
        // Every remaining row is readable (no row points into a deleted segment).
        for seq in s.first_seq()..s.end_seq() {
            let row = s.row(seq).unwrap();
            assert!(!row.preview.contains("read error"), "seq {seq} (evicted through {last})");
        }
        drop(s);
        let _ = std::fs::remove_dir_all(b);
    }

    #[test]
    fn notes_mix_with_spooled_rows() {
        let (mut s, _, b) = spool_store("notes", 3, 10, 1 << 20, 1 << 30, 10, usize::MAX);
        let seq = s.push(Arc::new(Record::info("Connected")));
        assert_eq!(seq, 3);
        assert_eq!(s.row(3).unwrap().preview, "Connected");
        s.clear();
        assert!(s.is_empty());
        assert_eq!(s.first_seq(), 4);
        drop(s);
        let _ = std::fs::remove_dir_all(b);
    }
}
