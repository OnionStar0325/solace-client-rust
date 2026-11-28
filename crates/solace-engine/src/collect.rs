//! Collection filters: browsed messages whose body matches any pattern of a
//! collector are appended to a JSON Lines file or a SQLite table.
//!
//! Collectors run on the processor thread (never the UI thread), after the
//! exclude filter. Patterns are matched against the body as received; the
//! stored body is the one shown in the log, i.e. pretty-printed when the
//! "Format JSON" option is on (raw otherwise). Line breaks produced by the
//! formatter and JSON Lines row separators use the OS line ending; bodies
//! stored as received are kept byte for byte.
//! Output files are opened in append mode; SQLite tables are created when
//! missing, so data accumulates across runs.
//!
//! JSON Lines record:
//! `{"time","timeMs","msgId","destination","correlationId","collector","payload"}`
//!
//! SQLite table (default `messages`):
//! `id, received_at, received_ms, msg_id, destination, correlation_id, collector, payload`

use std::borrow::Cow;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use regex::{Regex, RegexBuilder};
use solace_core::CollectorConfig;

use crate::model::{DestKind, InboundMessage, Record};

const SQLITE_BATCH: usize = 512;
pub const DEFAULT_TABLE: &str = "messages";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectFormat {
    Jsonl,
    Sqlite,
}

impl CollectFormat {
    /// Explicit `Format`, otherwise by file extension.
    pub fn resolve(cfg: &CollectorConfig) -> Result<Self> {
        match cfg.format.as_deref().map(str::to_ascii_lowercase).as_deref() {
            Some("jsonl") | Some("json") | Some("ndjson") => Ok(CollectFormat::Jsonl),
            Some("sqlite") | Some("sqlite3") | Some("db") => Ok(CollectFormat::Sqlite),
            Some(other) => anyhow::bail!("unknown collector format `{other}` (use jsonl or sqlite)"),
            None => {
                let ext = Path::new(&cfg.output)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase);
                Ok(match ext.as_deref() {
                    Some("db" | "sqlite" | "sqlite3") => CollectFormat::Sqlite,
                    _ => CollectFormat::Jsonl,
                })
            }
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CollectFormat::Jsonl => "JSONL",
            CollectFormat::Sqlite => "SQLite",
        }
    }
}

/// Live counters, shared with the UI.
#[derive(Debug, Default)]
pub struct CollectStats {
    pub matched: AtomicU64,
    pub written: AtomicU64,
    pub errors: AtomicU64,
    pub last_error: Mutex<Option<String>>,
}

impl CollectStats {
    fn error(&self, e: &anyhow::Error) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        *self.last_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(format!("{e:#}"));
    }
}

/// What the UI shows about an active collector.
#[derive(Debug, Clone)]
pub struct CollectInfo {
    pub name: String,
    pub output: PathBuf,
    pub format: CollectFormat,
    pub stats: Arc<CollectStats>,
}

/// One stored message.
pub struct CollectRow<'a> {
    pub time: String,
    pub time_ms: i64,
    pub msg_id: Option<u64>,
    pub destination: String,
    pub correlation_id: Option<&'a str>,
    pub collector: &'a str,
    pub payload: &'a str,
}

trait Sink: Send {
    fn write(&mut self, row: &CollectRow<'_>) -> Result<usize>;
    /// Returns rows made durable by this flush.
    fn flush(&mut self) -> Result<usize>;
}

pub struct Collector {
    name: String,
    patterns: Vec<Regex>,
    sink: Box<dyn Sink>,
    info: CollectInfo,
}

impl std::fmt::Debug for Collector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Collector").field("name", &self.name).field("output", &self.info.output).finish()
    }
}

/// Body to store for `msg`: the formatted text with OS line endings when the
/// processor reformatted it, otherwise the body exactly as received.
pub fn stored_body<'a>(msg: &'a InboundMessage, record: &'a Record) -> Cow<'a, str> {
    if record.formatted && record.content != msg.payload {
        solace_core::content::to_os_newlines(&record.content)
    } else {
        Cow::Borrowed(&msg.payload)
    }
}

/// Compile and validate patterns (same flags as ExcludePatterns).
pub fn compile_patterns(patterns: &[String]) -> Result<Vec<Regex>> {
    let patterns: Vec<&String> = patterns.iter().filter(|p| !p.trim().is_empty()).collect();
    anyhow::ensure!(!patterns.is_empty(), "collector needs at least one pattern");
    patterns
        .iter()
        .map(|p| {
            RegexBuilder::new(p)
                .multi_line(true)
                .build()
                .with_context(|| format!("invalid collector pattern `{p}`"))
        })
        .collect()
}

impl Collector {
    pub fn open(cfg: &CollectorConfig) -> Result<Self> {
        let name = if cfg.name.trim().is_empty() { "collector".to_string() } else { cfg.name.trim().to_string() };
        let patterns = compile_patterns(&cfg.patterns)?;
        anyhow::ensure!(!cfg.output.trim().is_empty(), "collector `{name}`: output path is empty");
        let output = PathBuf::from(cfg.output.trim());
        if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let format = CollectFormat::resolve(cfg)?;
        let sink: Box<dyn Sink> = match format {
            CollectFormat::Jsonl => Box::new(JsonlSink::open(&output)?),
            CollectFormat::Sqlite => Box::new(SqliteSink::open(&output, cfg.table.as_deref().unwrap_or(DEFAULT_TABLE))?),
        };
        let info = CollectInfo { name: name.clone(), output, format, stats: Arc::new(CollectStats::default()) };
        Ok(Self { name, patterns, sink, info })
    }

    pub fn info(&self) -> &CollectInfo {
        &self.info
    }

    pub fn matches(&self, body: &str) -> bool {
        self.patterns.iter().any(|r| r.is_match(body))
    }

    /// Store `msg` if its received body matches; `body` is what gets written
    /// (the formatted body when Format JSON is on). Returns `true` when it matched.
    pub fn offer(&mut self, msg: &InboundMessage, body: &str) -> bool {
        if !self.matches(&msg.payload) {
            return false;
        }
        self.info.stats.matched.fetch_add(1, Ordering::Relaxed);
        let destination = msg
            .destination
            .as_ref()
            .map(|d| {
                let kind = if d.kind == DestKind::Topic { "topic" } else { "queue" };
                format!("{kind}:{}", d.name)
            })
            .unwrap_or_default();
        let row = CollectRow {
            time: msg.received_at.to_rfc3339(),
            time_ms: msg.received_at.timestamp_millis(),
            msg_id: msg.msg_id,
            destination,
            correlation_id: msg.correlation_id.as_deref(),
            collector: &self.name,
            payload: body,
        };
        match self.sink.write(&row) {
            Ok(n) => {
                self.info.stats.written.fetch_add(n as u64, Ordering::Relaxed);
            }
            Err(e) => {
                tracing::warn!(collector = %self.name, error = %e, "collector write failed");
                self.info.stats.error(&e);
            }
        }
        true
    }

    pub fn flush(&mut self) {
        match self.sink.flush() {
            Ok(n) => {
                self.info.stats.written.fetch_add(n as u64, Ordering::Relaxed);
            }
            Err(e) => {
                tracing::warn!(collector = %self.name, error = %e, "collector flush failed");
                self.info.stats.error(&e);
            }
        }
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        self.flush();
    }
}

// ------------------------------------------------------------------ JSONL

struct JsonlSink {
    out: BufWriter<File>,
}

impl JsonlSink {
    fn open(path: &Path) -> Result<Self> {
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        Ok(Self { out: BufWriter::with_capacity(256 * 1024, f) })
    }
}

impl Sink for JsonlSink {
    fn write(&mut self, row: &CollectRow<'_>) -> Result<usize> {
        let value = serde_json::json!({
            "time": row.time,
            "timeMs": row.time_ms,
            "msgId": row.msg_id,
            "destination": row.destination,
            "correlationId": row.correlation_id,
            "collector": row.collector,
            "payload": row.payload,
        });
        serde_json::to_writer(&mut self.out, &value)?;
        self.out.write_all(solace_core::content::LINE_ENDING.as_bytes())?;
        Ok(1)
    }

    fn flush(&mut self) -> Result<usize> {
        self.out.flush()?;
        Ok(0)
    }
}

// ------------------------------------------------------------------ SQLite

struct PendingRow {
    time: String,
    time_ms: i64,
    msg_id: Option<i64>,
    destination: String,
    correlation_id: Option<String>,
    collector: String,
    payload: String,
}

struct SqliteSink {
    conn: rusqlite::Connection,
    insert: String,
    pending: Vec<PendingRow>,
}

fn valid_table(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl SqliteSink {
    fn open(path: &Path, table: &str) -> Result<Self> {
        anyhow::ensure!(valid_table(table), "invalid SQLite table name `{table}` (letters, digits, _)");
        let conn = rusqlite::Connection::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // WAL lets other tools read the database while collecting.
        let _: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        conn.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {table} (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                received_at TEXT NOT NULL,
                received_ms INTEGER NOT NULL,
                msg_id INTEGER,
                destination TEXT,
                correlation_id TEXT,
                collector TEXT NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS {table}_received_ms ON {table}(received_ms);"
        ))
        .with_context(|| format!("cannot create table {table} in {}", path.display()))?;
        let insert = format!(
            "INSERT INTO {table} (received_at, received_ms, msg_id, destination, correlation_id, collector, payload) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)"
        );
        Ok(Self { conn, insert, pending: Vec::new() })
    }
}

impl Sink for SqliteSink {
    fn write(&mut self, row: &CollectRow<'_>) -> Result<usize> {
        self.pending.push(PendingRow {
            time: row.time.clone(),
            time_ms: row.time_ms,
            msg_id: row.msg_id.map(|v| v as i64),
            destination: row.destination.clone(),
            correlation_id: row.correlation_id.map(str::to_string),
            collector: row.collector.to_string(),
            payload: row.payload.to_string(),
        });
        if self.pending.len() >= SQLITE_BATCH {
            return self.flush();
        }
        Ok(0)
    }

    /// One transaction per batch.
    fn flush(&mut self) -> Result<usize> {
        if self.pending.is_empty() {
            return Ok(0);
        }
        let rows = std::mem::take(&mut self.pending);
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(&self.insert)?;
            for r in &rows {
                stmt.execute(rusqlite::params![
                    r.time,
                    r.time_ms,
                    r.msg_id,
                    r.destination,
                    r.correlation_id,
                    r.collector,
                    r.payload
                ])?;
            }
        }
        tx.commit()?;
        // Copy the committed pages from the WAL into the main file, so the
        // .db file alone is complete (e.g. copied while collecting).
        // PASSIVE never blocks readers or writers of other tools.
        checkpoint(&self.conn, "PASSIVE");
        Ok(rows.len())
    }
}

/// Run `PRAGMA wal_checkpoint(mode)`; a busy database only delays it.
fn checkpoint(conn: &rusqlite::Connection, mode: &str) {
    let result: rusqlite::Result<(i64, i64, i64)> =
        conn.query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
    match result {
        Ok((busy, log, done)) if busy != 0 || done < log => {
            tracing::debug!(mode, busy, log, done, "WAL checkpoint incomplete (database in use)");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(mode, error = %e, "WAL checkpoint failed"),
    }
}

impl Drop for SqliteSink {
    /// Collecting stopped: write the WAL into the main file and empty it.
    fn drop(&mut self) {
        if let Err(e) = Sink::flush(self) {
            tracing::warn!(error = %e, "final collector flush failed");
        }
        checkpoint(&self.conn, "TRUNCATE");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Destination;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("collect-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(name);
        let _ = std::fs::remove_file(&p);
        p
    }

    fn msg(i: u64, body: &str) -> InboundMessage {
        let mut m = InboundMessage::new(body.into());
        m.msg_id = Some(i);
        m.destination = Some(Destination::queue("Q/1"));
        m
    }

    fn cfg(output: &Path, patterns: &[&str]) -> CollectorConfig {
        CollectorConfig {
            name: "orders".into(),
            patterns: patterns.iter().map(|s| s.to_string()).collect(),
            output: output.display().to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn format_resolution() {
        let mut c = CollectorConfig { output: "a/b.db".into(), ..Default::default() };
        assert_eq!(CollectFormat::resolve(&c).unwrap(), CollectFormat::Sqlite);
        c.output = "a/b.jsonl".into();
        assert_eq!(CollectFormat::resolve(&c).unwrap(), CollectFormat::Jsonl);
        c.format = Some("SQLITE3".into());
        assert_eq!(CollectFormat::resolve(&c).unwrap(), CollectFormat::Sqlite);
        c.format = Some("xml".into());
        assert!(CollectFormat::resolve(&c).is_err());
    }

    #[test]
    fn invalid_config_is_rejected() {
        assert!(Collector::open(&cfg(&tmp("x.jsonl"), &[])).is_err(), "no pattern");
        assert!(Collector::open(&cfg(&tmp("x.jsonl"), &["("])).is_err(), "bad regex");
        let mut c = cfg(&tmp("x.db"), &["a"]);
        c.table = Some("bad name;".into());
        assert!(Collector::open(&c).is_err(), "bad table");
    }

    #[test]
    fn jsonl_appends_only_matches() {
        let path = tmp("orders.jsonl");
        for run in 0..2 {
            let mut c = Collector::open(&cfg(&path, &["\"type\":\\s*\"ORDER\"", "^URGENT"])).unwrap();
            let m = msg(1, r#"{"type": "ORDER","n":1}"#);
            assert!(c.offer(&m, &m.payload));
            let m = msg(2, r#"{"type":"QUOTE"}"#);
            assert!(!c.offer(&m, &m.payload));
            let m = msg(3, "note\nURGENT 한글");
            assert!(c.offer(&m, &m.payload));
            assert_eq!(c.info().stats.matched.load(Ordering::Relaxed), 2, "run {run}");
        }
        let lines: Vec<serde_json::Value> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 4, "append across runs");
        assert_eq!(lines[0]["msgId"], 1);
        assert_eq!(lines[0]["destination"], "queue:Q/1");
        assert_eq!(lines[0]["collector"], "orders");
        assert_eq!(lines[1]["payload"], "note\nURGENT 한글");
    }

    #[test]
    fn matches_received_body_but_stores_the_given_body() {
        let path = tmp("formatted.jsonl");
        // Pattern written for the compact form: must still match.
        let mut c = Collector::open(&cfg(&path, &[r#""type":"ORDER""#])).unwrap();
        let m = msg(1, r#"{"type":"ORDER","n":1}"#);
        let pretty = solace_core::content::format_json_or_keep(&m.payload);
        assert!(c.offer(&m, &pretty));
        drop(c);
        let line: serde_json::Value = serde_json::from_str(std::fs::read_to_string(&path).unwrap().lines().next().unwrap()).unwrap();
        assert_eq!(line["payload"], pretty.as_str());
        assert!(line["payload"].as_str().unwrap().contains("\n  \"type\": \"ORDER\""));
    }

    #[test]
    fn jsonl_rows_and_formatted_bodies_use_os_line_endings() {
        let path = tmp("eol.jsonl");
        let mut c = Collector::open(&cfg(&path, &["ORDER"])).unwrap();
        // Reformatted body: OS newlines. Raw body with \n: kept as received.
        let m1 = msg(1, r#"{"type":"ORDER"}"#);
        let mut r1 = Record::new(crate::model::RecordKind::Browsed, String::new(), solace_core::content::format_json_or_keep(&m1.payload));
        r1.formatted = true;
        c.offer(&m1, &stored_body(&m1, &r1));
        let m2 = msg(2, "ORDER\nraw line");
        let mut r2 = Record::new(crate::model::RecordKind::Browsed, String::new(), m2.payload.clone());
        r2.formatted = true; // formatting attempted, body not JSON: unchanged
        c.offer(&m2, &stored_body(&m2, &r2));
        drop(c);
        let text = std::fs::read_to_string(&path).unwrap();
        let eol = solace_core::content::LINE_ENDING;
        let rows: Vec<&str> = text.split(eol).filter(|l| !l.is_empty()).collect();
        assert_eq!(rows.len(), 2, "rows separated by the OS line ending: {text:?}");
        assert!(text.ends_with(eol));
        let p1: serde_json::Value = serde_json::from_str(rows[0]).unwrap();
        assert_eq!(p1["payload"], format!("{{{eol}  \"type\": \"ORDER\"{eol}}}"));
        let p2: serde_json::Value = serde_json::from_str(rows[1]).unwrap();
        assert_eq!(p2["payload"], "ORDER\nraw line", "raw body byte for byte");
    }

    /// The main .db file is complete after each flush (WAL checkpointed),
    /// even while the collector keeps the database open.
    #[test]
    fn sqlite_main_file_is_complete_while_collecting() {
        let path = tmp("wal.db");
        let copy = tmp("wal-copy.db");
        let mut col = Collector::open(&cfg(&path, &["x"])).unwrap();
        for i in 0..1200u64 {
            let m = msg(i, "x");
            col.offer(&m, &m.payload);
        }
        col.flush();
        // Copy only the main file (no -wal / -shm) while still open.
        std::fs::copy(&path, &copy).unwrap();
        let n: i64 = rusqlite::Connection::open(&copy)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1200, "main file alone has every flushed row");
        drop(col);
        let wal = path.with_extension("db-wal");
        assert!(std::fs::metadata(&wal).map(|m| m.len() == 0).unwrap_or(true), "WAL emptied or removed on stop");
    }

    #[test]
    fn sqlite_creates_table_batches_and_appends() {
        let path = tmp("orders.db");
        let mut c = cfg(&path, &["ORDER"]);
        c.table = Some("orders".into());
        for _ in 0..2 {
            let mut col = Collector::open(&c).unwrap();
            for i in 0..1000u64 {
                let m = msg(i, if i % 2 == 0 { "ORDER 주문" } else { "other" });
                col.offer(&m, &m.payload);
            }
            drop(col); // flushes the last batch
        }
        let conn = rusqlite::Connection::open(&path).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM orders", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1000, "500 matches x 2 runs");
        let (dest, payload, id): (String, String, i64) = conn
            .query_row("SELECT destination, payload, msg_id FROM orders ORDER BY id LIMIT 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!((dest.as_str(), payload.as_str(), id), ("queue:Q/1", "ORDER 주문", 0));
    }
}
