//! Browse spool: received messages go straight to append-only segment files;
//! the UI keeps only a small fixed-size index entry per message plus a
//! bounded "hot" window of recent records in memory.
//!
//! # Record format (little endian)
//!
//! ```text
//! offset size field
//!  0     4    magic "SPL1"
//!  4     1    flags  (bit0 FORMATTED, bit1 HAS_MSG_ID, bit2 HAS_CORRELATION)
//!  5     1    kind   (RecordKind::code)
//!  6     2    reserved (0)
//!  8     8    msg_id
//! 16     8    time (ms since epoch, UTC)
//! 24     2    destination length
//! 26     2    correlation id length
//! 28     4    body length
//! 32     ..   destination, correlation id, body (UTF-8)
//! ```
//!
//! `FORMATTED` means JSON formatting was applied (or attempted) at ingest,
//! so readers must not format the body again.
//!
//! One browse run = one directory of segments `00000.spl`, `00001.spl`, ...
//! The directory is deleted when the last [`SpoolFiles`] handle drops, unless
//! [`SpoolFiles::set_keep`] was called (then it is moved to `kept/`).

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::{Local, TimeZone};
use solace_core::SearchQuery;

use crate::model::{Record, RecordKind};

pub const MAGIC: [u8; 4] = *b"SPL1";
pub const HEADER_LEN: usize = 32;
pub const FORMATTED: u8 = 1;
pub const HAS_MSG_ID: u8 = 2;
pub const HAS_CORRELATION: u8 = 4;

const MAX_META: usize = u16::MAX as usize;

#[derive(Debug, Clone)]
pub struct SpoolConfig {
    /// Base directory; runs live in `<base>/session/<run>/`.
    pub base_dir: PathBuf,
    pub segment_bytes: u64,
    pub max_bytes: u64,
}

impl SpoolConfig {
    pub fn from_app(cfg: &solace_core::AppConfig) -> Self {
        Self {
            base_dir: cfg.spool_dir.as_ref().map(PathBuf::from).unwrap_or_else(solace_core::paths::spool_dir),
            segment_bytes: cfg.spool_segment_mb.max(1) * 1024 * 1024,
            max_bytes: cfg.spool_max_mb.max(1) * 1024 * 1024,
        }
    }
}

/// Location of one record in the spool, kept in memory by the viewer (40 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpoolEntry {
    pub segment: u32,
    /// Offset of the record header in the segment.
    pub offset: u64,
    pub time_ms: i64,
    pub msg_id: u64,
    pub body_len: u32,
    pub dest_len: u16,
    pub corr_len: u16,
    pub flags: u8,
    pub kind: u8,
    /// Lines of the body, saturating at `u16::MAX` (stream view sizing;
    /// fits the padding, so an entry stays 40 bytes). Memory only.
    pub lines: u16,
}

/// Number of lines of `text` (1 for an empty text), saturating.
pub fn line_count(text: &str) -> u16 {
    let n = text.bytes().filter(|&b| b == b'\n').count() + 1;
    u16::try_from(n).unwrap_or(u16::MAX)
}

impl SpoolEntry {
    pub fn formatted(&self) -> bool {
        self.flags & FORMATTED != 0
    }

    pub fn msg_id(&self) -> Option<u64> {
        (self.flags & HAS_MSG_ID != 0).then_some(self.msg_id)
    }

    pub fn kind(&self) -> RecordKind {
        RecordKind::from_code(self.kind)
    }

    pub fn time(&self) -> chrono::DateTime<Local> {
        Local.timestamp_millis_opt(self.time_ms).single().unwrap_or_else(Local::now)
    }

    fn meta_len(&self) -> usize {
        self.dest_len as usize + self.corr_len as usize
    }

    /// Total bytes on disk.
    pub fn record_len(&self) -> u64 {
        (HEADER_LEN + self.meta_len() + self.body_len as usize) as u64
    }
}

/// Directory of one browse run, shared by writer and readers.
#[derive(Debug)]
pub struct SpoolFiles {
    base: PathBuf,
    dir: PathBuf,
    name: String,
    keep: AtomicBool,
    written: AtomicU64,
}

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

impl SpoolFiles {
    pub fn create(base: &Path, label: &str) -> io::Result<Arc<Self>> {
        let safe: String = label
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .take(40)
            .collect();
        let name = format!(
            "{}-{}-{}-{}",
            safe,
            Local::now().format("%Y%m%d-%H%M%S"),
            std::process::id(),
            RUN_SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let dir = base.join("session").join(&name);
        std::fs::create_dir_all(&dir)?;
        // Spooled message bodies: owner-only on Unix (the folder moves as a
        // whole when the spool is kept).
        solace_core::paths::restrict_dir(&dir);
        Ok(Arc::new(Self {
            base: base.to_path_buf(),
            dir,
            name,
            keep: AtomicBool::new(false),
            written: AtomicU64::new(0),
        }))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Where the run ends up when kept.
    pub fn kept_dir(&self) -> PathBuf {
        self.base.join("kept").join(&self.name)
    }

    pub fn segment_path(&self, id: u32) -> PathBuf {
        self.dir.join(format!("{id:05}.spl"))
    }

    pub fn set_keep(&self, keep: bool) {
        self.keep.store(keep, Ordering::Relaxed);
    }

    pub fn keep(&self) -> bool {
        self.keep.load(Ordering::Relaxed)
    }

    /// Bytes currently on disk for this run.
    pub fn bytes_on_disk(&self) -> u64 {
        self.written.load(Ordering::Relaxed)
    }
}

impl Drop for SpoolFiles {
    fn drop(&mut self) {
        // All writers/readers (which hold an Arc) are gone, so no handle is open.
        if self.keep() {
            let target = self.kept_dir();
            if let Some(parent) = target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::rename(&self.dir, &target) {
                Ok(()) => tracing::info!(dir = %target.display(), "spool kept"),
                Err(e) => tracing::warn!(error = %e, dir = %self.dir.display(), "cannot move kept spool"),
            }
        } else if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            tracing::warn!(error = %e, dir = %self.dir.display(), "cannot delete spool");
        }
    }
}

/// Remove run directories under `<base>/session` not modified for `older_than`
/// (left behind by crashed processes). Returns how many were removed.
pub fn cleanup_stale(base: &Path, older_than: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(base.join("session")) else { return 0 };
    let now = SystemTime::now();
    entries
        .flatten()
        .filter(|e| {
            e.metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| now.duration_since(t).unwrap_or_default() > older_than)
        })
        .filter(|e| std::fs::remove_dir_all(e.path()).is_ok())
        .count()
}

/// Appends records; rolls segments and enforces the disk budget.
pub struct SpoolWriter {
    files: Arc<SpoolFiles>,
    cfg: SpoolConfig,
    segment: u32,
    out: BufWriter<File>,
    segment_len: u64,
    /// (segment id, bytes) of segments on disk, oldest first.
    segments: VecDeque<(u32, u64)>,
}

/// Result of an append.
#[derive(Debug, Clone, Copy)]
pub struct Appended {
    pub entry: SpoolEntry,
    /// Segments with id `<=` this were deleted (disk budget); drop their entries.
    pub evicted_through: Option<u32>,
}

fn open_segment(files: &SpoolFiles, id: u32) -> io::Result<BufWriter<File>> {
    let f = OpenOptions::new().create(true).write(true).truncate(true).open(files.segment_path(id))?;
    Ok(BufWriter::with_capacity(1 << 20, f))
}

impl SpoolWriter {
    pub fn new(files: Arc<SpoolFiles>, cfg: SpoolConfig) -> io::Result<Self> {
        let out = open_segment(&files, 0)?;
        Ok(Self { files, cfg, segment: 0, out, segment_len: 0, segments: VecDeque::from([(0, 0)]) })
    }

    pub fn files(&self) -> &Arc<SpoolFiles> {
        &self.files
    }

    pub fn append(&mut self, rec: &Record) -> io::Result<Appended> {
        let dest = truncate_meta(&rec.destination);
        let corr = rec.correlation_id.as_deref().map(truncate_meta).unwrap_or("");
        let body = rec.content.as_bytes();
        let body_len = u32::try_from(body.len()).map_err(|_| io::Error::other("record larger than 4 GiB"))?;
        let len = (HEADER_LEN + dest.len() + corr.len() + body.len()) as u64;

        let mut evicted_through = None;
        if self.segment_len > 0 && self.segment_len + len > self.cfg.segment_bytes {
            self.roll()?;
            evicted_through = self.evict();
        }

        let mut flags = 0u8;
        if rec.formatted {
            flags |= FORMATTED;
        }
        if rec.msg_id.is_some() {
            flags |= HAS_MSG_ID;
        }
        if rec.correlation_id.is_some() {
            flags |= HAS_CORRELATION;
        }
        let entry = SpoolEntry {
            segment: self.segment,
            offset: self.segment_len,
            time_ms: rec.time.timestamp_millis(),
            msg_id: rec.msg_id.unwrap_or(0),
            body_len,
            dest_len: dest.len() as u16,
            corr_len: corr.len() as u16,
            flags,
            kind: rec.kind.code(),
            lines: line_count(&rec.content),
        };
        let mut header = [0u8; HEADER_LEN];
        header[0..4].copy_from_slice(&MAGIC);
        header[4] = flags;
        header[5] = entry.kind;
        header[8..16].copy_from_slice(&entry.msg_id.to_le_bytes());
        header[16..24].copy_from_slice(&entry.time_ms.to_le_bytes());
        header[24..26].copy_from_slice(&entry.dest_len.to_le_bytes());
        header[26..28].copy_from_slice(&entry.corr_len.to_le_bytes());
        header[28..32].copy_from_slice(&body_len.to_le_bytes());
        self.out.write_all(&header)?;
        self.out.write_all(dest.as_bytes())?;
        self.out.write_all(corr.as_bytes())?;
        self.out.write_all(body)?;

        self.segment_len += len;
        if let Some(last) = self.segments.back_mut() {
            last.1 = self.segment_len;
        }
        self.files.written.fetch_add(len, Ordering::Relaxed);
        Ok(Appended { entry, evicted_through })
    }

    /// Make appended records readable by other handles.
    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    fn roll(&mut self) -> io::Result<()> {
        self.out.flush()?;
        self.segment += 1;
        self.out = open_segment(&self.files, self.segment)?;
        self.segment_len = 0;
        self.segments.push_back((self.segment, 0));
        Ok(())
    }

    /// Delete oldest segments while over budget (never the current one).
    fn evict(&mut self) -> Option<u32> {
        let mut total: u64 = self.segments.iter().map(|s| s.1).sum();
        let mut evicted = None;
        while total > self.cfg.max_bytes && self.segments.len() > 1 {
            let (id, bytes) = self.segments.pop_front().expect("len > 1");
            if let Err(e) = std::fs::remove_file(self.files.segment_path(id)) {
                tracing::warn!(error = %e, segment = id, "cannot delete spool segment");
            }
            total -= bytes;
            self.files.written.fetch_sub(bytes, Ordering::Relaxed);
            evicted = Some(id);
        }
        evicted
    }
}

fn truncate_meta(s: &str) -> &str {
    if s.len() <= MAX_META {
        return s;
    }
    let mut end = MAX_META;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Random-access reader with one open handle per segment.
pub struct SpoolReader {
    files: Arc<SpoolFiles>,
    handles: HashMap<u32, File>,
    buf: Vec<u8>,
}

impl SpoolReader {
    pub fn new(files: Arc<SpoolFiles>) -> Self {
        Self { files, handles: HashMap::new(), buf: Vec::new() }
    }

    pub fn files(&self) -> &Arc<SpoolFiles> {
        &self.files
    }

    fn read_into(&mut self, e: &SpoolEntry, len: usize) -> io::Result<()> {
        if !self.handles.contains_key(&e.segment) {
            let f = File::open(self.files.segment_path(e.segment))?;
            self.handles.insert(e.segment, f);
        }
        let f = self.handles.get_mut(&e.segment).expect("inserted above");
        self.buf.resize(len, 0);
        f.seek(SeekFrom::Start(e.offset + HEADER_LEN as u64))?;
        f.read_exact(&mut self.buf)
    }

    /// Destination and the first `max_body` bytes of the body (row previews).
    pub fn read_head(&mut self, e: &SpoolEntry, max_body: usize) -> io::Result<(String, String)> {
        let body = (e.body_len as usize).min(max_body);
        self.read_into(e, e.meta_len() + body)?;
        let dest = String::from_utf8_lossy(&self.buf[..e.dest_len as usize]).into_owned();
        let body = String::from_utf8_lossy(&self.buf[e.meta_len()..]).into_owned();
        Ok((dest, body))
    }

    /// Full record.
    pub fn read(&mut self, e: &SpoolEntry) -> io::Result<Record> {
        self.read_into(e, e.meta_len() + e.body_len as usize)?;
        let d = e.dest_len as usize;
        let c = d + e.corr_len as usize;
        let mut r = Record::new(
            e.kind(),
            String::from_utf8_lossy(&self.buf[..d]).into_owned(),
            String::from_utf8_lossy(&self.buf[c..]).into_owned(),
        );
        if e.flags & HAS_CORRELATION != 0 {
            r.correlation_id = Some(String::from_utf8_lossy(&self.buf[d..c]).into_owned());
        }
        r.time = e.time();
        r.msg_id = e.msg_id();
        r.formatted = e.formatted();
        Ok(r)
    }

    /// Close handles of deleted segments.
    pub fn forget_through(&mut self, segment: u32) {
        self.handles.retain(|id, _| *id > segment);
    }
}

/// A record to test during a file scan; must be sorted by (segment, offset).
#[derive(Debug, Clone, Copy)]
pub struct ScanTarget {
    pub seq: u64,
    pub segment: u32,
    pub offset: u64,
}

/// Search the bodies of `targets` sequentially, segment by segment, reporting
/// matching `seq`s in batches. Stops early when `cancel` is set.
pub fn scan(
    files: &SpoolFiles,
    targets: &[ScanTarget],
    query: &SearchQuery,
    cancel: &AtomicBool,
    on_hits: &mut dyn FnMut(Vec<u64>, usize),
) -> io::Result<()> {
    const BATCH: usize = 1024;
    let mut hits = Vec::new();
    let mut body = Vec::new();
    let mut done = 0usize;
    let mut i = 0;
    while i < targets.len() {
        let segment = targets[i].segment;
        let end = targets[i..].iter().position(|t| t.segment != segment).map_or(targets.len(), |p| i + p);
        let file = match File::open(files.segment_path(segment)) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Evicted while scanning.
                done += end - i;
                i = end;
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut rd = BufReader::with_capacity(8 << 20, file);
        let mut pos = 0u64;
        for t in &targets[i..end] {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            if t.offset != pos {
                rd.seek_relative(t.offset as i64 - pos as i64)?;
            }
            let mut header = [0u8; HEADER_LEN];
            rd.read_exact(&mut header)?;
            if header[0..4] != MAGIC {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "bad spool record magic"));
            }
            let meta = u16::from_le_bytes([header[24], header[25]]) as i64 + u16::from_le_bytes([header[26], header[27]]) as i64;
            let len = u32::from_le_bytes([header[28], header[29], header[30], header[31]]) as usize;
            rd.seek_relative(meta)?;
            body.resize(len, 0);
            rd.read_exact(&mut body)?;
            pos = t.offset + HEADER_LEN as u64 + meta as u64 + len as u64;
            if query.matches(&body) {
                hits.push(t.seq);
            }
            done += 1;
            if hits.len() >= BATCH {
                on_hits(std::mem::take(&mut hits), done);
            }
        }
        i = end;
        on_hits(std::mem::take(&mut hits), done);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(i: usize, size: usize, formatted: bool) -> Record {
        let mut r = Record::new(RecordKind::Browsed, "Q/1".into(), format!("{{\"i\":{i},\"pad\":\"{}\"}}", "x".repeat(size)));
        r.msg_id = Some(i as u64);
        r.formatted = formatted;
        r
    }

    fn cfg(dir: &Path, seg: u64, max: u64) -> SpoolConfig {
        SpoolConfig { base_dir: dir.to_path_buf(), segment_bytes: seg, max_bytes: max }
    }

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("spool-test-{}-{}", std::process::id(), RUN_SEQ.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn roundtrip_read_and_flags() {
        let base = tmp();
        let files = SpoolFiles::create(&base, "t").unwrap();
        let mut w = SpoolWriter::new(files.clone(), cfg(&base, 1 << 20, 1 << 30)).unwrap();
        let mut r0 = rec(1, 10, true);
        r0.correlation_id = Some("c-1".into());
        let a = w.append(&r0).unwrap();
        let b = w.append(&rec(2, 10, false)).unwrap();
        w.flush().unwrap();
        let mut rd = SpoolReader::new(files.clone());
        let back = rd.read(&a.entry).unwrap();
        assert_eq!(back.content, r0.content);
        assert_eq!(back.correlation_id.as_deref(), Some("c-1"));
        assert!(back.formatted && a.entry.formatted());
        assert!(!rd.read(&b.entry).unwrap().formatted);
        assert_eq!(std::mem::size_of::<SpoolEntry>(), 40, "index entry size");
        assert_eq!(a.entry.lines, 1);
        let multi = w.append(&Record::new(RecordKind::Browsed, "Q".into(), "{\n  \"a\": 1\n}".into())).unwrap();
        assert_eq!(multi.entry.lines, 3);
        assert_eq!(line_count(&"\n".repeat(70_000)), u16::MAX);
        let (dest, head) = rd.read_head(&b.entry, 5).unwrap();
        assert_eq!((dest.as_str(), head.as_str()), ("Q/1", "{\"i\":"));
        let dir = files.dir().to_path_buf();
        drop((w, rd, files));
        assert!(!dir.exists(), "spool must be deleted when not kept");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn segments_roll_evict_and_keep() {
        let base = tmp();
        let files = SpoolFiles::create(&base, "t").unwrap();
        // ~1 KB records, 4 KB segments, 8 KB budget.
        let mut w = SpoolWriter::new(files.clone(), cfg(&base, 4096, 8192)).unwrap();
        let mut evicted = None;
        let mut entries = Vec::new();
        for i in 0..40 {
            let a = w.append(&rec(i, 1000, false)).unwrap();
            evicted = a.evicted_through.or(evicted);
            entries.push(a.entry);
        }
        w.flush().unwrap();
        let ev = evicted.expect("budget must evict");
        assert!(!files.segment_path(0).exists());
        assert!(files.bytes_on_disk() <= 8192 + 4096);
        // Entries of surviving segments are still readable.
        let mut rd = SpoolReader::new(files.clone());
        for e in entries.iter().filter(|e| e.segment > ev) {
            rd.read(e).unwrap();
        }
        files.set_keep(true);
        let kept = files.kept_dir();
        drop((w, rd, files));
        assert!(kept.exists());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn scan_finds_case_insensitive_hits() {
        let base = tmp();
        let files = SpoolFiles::create(&base, "t").unwrap();
        let mut w = SpoolWriter::new(files.clone(), cfg(&base, 2048, 1 << 30)).unwrap();
        let mut targets = Vec::new();
        for i in 0..100u64 {
            let mut r = rec(i as usize, 200, false);
            if i % 10 == 3 {
                r.content.push_str(" NeedLe 한글");
            }
            let a = w.append(&r).unwrap();
            // Skip some records to exercise seeking over gaps.
            if i % 7 != 0 {
                targets.push(ScanTarget { seq: i, segment: a.entry.segment, offset: a.entry.offset });
            }
        }
        w.flush().unwrap();
        let mut found = Vec::new();
        let mut last_done = 0;
        scan(&files, &targets, &SearchQuery::new("needle 한글"), &AtomicBool::new(false), &mut |h, done| {
            found.extend(h);
            last_done = done;
        })
        .unwrap();
        let expected: Vec<u64> = (0..100).filter(|i| i % 10 == 3 && i % 7 != 0).collect();
        assert_eq!(found, expected);
        assert_eq!(last_done, targets.len());
        drop((w, files));
        let _ = std::fs::remove_dir_all(base);
    }
}
