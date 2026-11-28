//! Performance measurement of the browse-mode message log (headless egui).
//!
//! Measures CPU cost only: egui layout + tessellation, no GPU upload/draw.
//! Spool files go to `target/perf-spool` (override: `SOLACE_PERF_DIR`).
//! Run with:
//!
//! ```text
//! cargo test --release -p solace-gui -- --ignored --nocapture --test-threads=1 perf_
//! ```

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Rect};
use solace_core::ExcludeFilter;
use solace_engine::pipeline::{FlowSettings, FlowStats, Processor};
use solace_engine::spool::{SpoolConfig, SpoolFiles, SpoolWriter};
use solace_engine::{FlowKind, InboundMessage, SpoolRow};

use super::detail::DetailState;
use super::{LogStore, MessageLog};

const SCREEN: [f32; 2] = [1600.0, 1000.0];
const FRAMES: usize = 40;
const HOT_RECORDS: usize = 5_000;
const HOT_BYTES: usize = 256 * 1024 * 1024;

/// Compact JSON payload of roughly `bytes` bytes (pretty-printing grows it).
fn payload(seq: usize, bytes: usize) -> String {
    let mut s = format!("{{\"seq\":{seq},\"type\":\"ORDER\",\"items\":[");
    let mut i = 0;
    while s.len() < bytes {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "{{\"id\":{i},\"name\":\"상품-{seq}-{i}\",\"desc\":\"Lorem ipsum dolor sit amet consectetur {i}\",\"price\":{}.{:02}}}",
            i * 7 % 1000,
            i % 100
        ));
        i += 1;
    }
    s.push_str("]}");
    s
}

fn perf_dir() -> PathBuf {
    std::env::var_os("SOLACE_PERF_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/perf-spool"))
}

fn ctx() -> egui::Context {
    let ctx = egui::Context::default();
    crate::fonts::install(&ctx, &crate::fonts::FontSettings::default());
    crate::theme::apply(&ctx, true, &crate::fonts::FontSettings::default());
    ctx
}

fn input() -> egui::RawInput {
    egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SCREEN.into())), ..Default::default() }
}

/// One frame: layout + tessellation. Returns CPU time.
fn frame(ctx: &egui::Context, log: &mut MessageLog) -> Duration {
    let started = Instant::now();
    let out = ctx.run(input(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            log.ui(ui, false);
        });
    });
    let _ = ctx.tessellate(out.shapes, out.pixels_per_point);
    started.elapsed()
}

fn frames(ctx: &egui::Context, log: &mut MessageLog, n: usize) -> (Duration, Duration) {
    for _ in 0..3 {
        frame(ctx, log);
    }
    let mut t: Vec<Duration> = (0..n).map(|_| frame(ctx, log)).collect();
    t.sort();
    (t[n / 2], t[n * 95 / 100])
}

fn ms(d: Duration) -> String {
    format!("{:.2}", d.as_secs_f64() * 1000.0)
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Memory,
    Spool,
}

struct Built {
    log: MessageLog,
    ingest: Duration,
    raw_bytes: usize,
    _files: Option<Arc<SpoolFiles>>,
}

/// Feed `n` messages through the real processor into a log (memory or spool).
fn build(mode: Mode, size: usize, n: usize, format_json: bool) -> Built {
    let processor = Processor { filter: ExcludeFilter::new(&["\"TESTID\""]).unwrap() };
    let settings = FlowSettings::default();
    settings.format_json.store(format_json, Ordering::Relaxed);
    let stats = FlowStats::default();
    let pool: Vec<String> = (0..64).map(|i| payload(i, size)).collect();
    let raw_bytes = (0..n).map(|i| pool[i % 64].len()).sum();

    let cfg = SpoolConfig { base_dir: perf_dir(), segment_bytes: 256 << 20, max_bytes: 64 << 30 };
    let (mut log, mut writer, files) = match mode {
        Mode::Memory => (MessageLog::new(egui::Id::new("perf"), LogStore::memory(n)), None, None),
        Mode::Spool => {
            let files = SpoolFiles::create(&cfg.base_dir, "perf").unwrap();
            let w = SpoolWriter::new(files.clone(), cfg).unwrap();
            let log = MessageLog::new(egui::Id::new("perf"), LogStore::spool(files.clone(), HOT_RECORDS, HOT_BYTES));
            (log, Some(w), Some(files))
        }
    };
    let started = Instant::now();
    let mut pending = Vec::new();
    for i in 0..n {
        let mut m = InboundMessage::new(pool[i % 64].clone());
        m.msg_id = Some(i as u64 + 1);
        let Some(rec) = processor.process(FlowKind::Browse, &m, &settings, &stats) else { continue };
        match writer.as_mut() {
            None => log.push(Arc::new(rec)),
            Some(w) => {
                let a = w.append(&rec).unwrap();
                pending.push(SpoolRow { entry: a.entry, record: Arc::new(rec) });
                if pending.len() == 256 {
                    w.flush().unwrap();
                    log.push_spooled(std::mem::take(&mut pending));
                }
            }
        }
    }
    if let Some(w) = writer.as_mut() {
        w.flush().unwrap();
        log.push_spooled(pending);
    }
    let ingest = started.elapsed();
    drop(writer);
    Built { log, ingest, raw_bytes, _files: files }
}

/// Process memory in MB (Windows working set / Linux RSS) for context.
fn rss_mb() -> f64 {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &format!("(Get-Process -Id {}).WorkingSet64", std::process::id())])
            .output();
        if let Ok(o) = out {
            if let Ok(v) = String::from_utf8_lossy(&o.stdout).trim().parse::<f64>() {
                return v / 1_048_576.0;
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/self/statm") {
            if let Some(pages) = s.split_whitespace().nth(1).and_then(|p| p.parse::<f64>().ok()) {
                return pages * 4096.0 / 1_048_576.0;
            }
        }
    }
    f64::NAN
}

/// Run a search to completion; returns (wall time, hits).
fn search(ctx: &egui::Context, log: &mut MessageLog, q: &str) -> (Duration, usize) {
    log.search_text = q.to_string();
    log.set_query(q);
    let started = Instant::now();
    log.start_search(ctx);
    while log.search.is_some() {
        log.poll_search(ctx);
        std::thread::sleep(Duration::from_micros(200));
        assert!(started.elapsed() < Duration::from_secs(120), "search timeout");
    }
    (started.elapsed(), log.match_count())
}

/// Select `seq`, wait for the detail load, return (load wall time, steady frame median).
fn detail(ctx: &egui::Context, log: &mut MessageLog, seq: u64) -> (Duration, Duration) {
    log.selected = Some(seq);
    log.auto_scroll = false;
    let started = Instant::now();
    loop {
        frame(ctx, log);
        if matches!(log.detail, DetailState::Ready { .. }) {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "detail load timeout");
        std::thread::sleep(Duration::from_micros(200));
    }
    let load = started.elapsed();
    let (median, _) = frames(ctx, log, 20);
    (load, median)
}

const SCENARIOS: &[(usize, usize)] =
    &[(1_024, 5_000), (1_024, 50_000), (16_384, 5_000), (262_144, 1_000), (1_048_576, 200), (1_024, 1_000_000)];

#[test]
#[ignore]
fn perf_browse_log() {
    let _ = std::fs::remove_dir_all(perf_dir());
    println!("\n# browse log: memory vs spool (hot window {HOT_RECORDS} records / {} MB)", HOT_BYTES >> 20);
    println!(
        "mode | size | count | fmt | ingest us/msg | MB/s | resident MB (hot) | spool MB | list bottom ms | list top (cold) ms | \
         detail newest load ms / frame ms | detail oldest load ms / frame ms | search hit ms (hits) | search miss ms | RSS MB"
    );
    for &(size, n) in SCENARIOS {
        for mode in [Mode::Memory, Mode::Spool] {
            if mode == Mode::Memory && n > 50_000 {
                continue; // memory mode is capped by MaxRecords in practice
            }
            for fmt in [true, false] {
                if !fmt && (mode == Mode::Memory || n > 50_000) {
                    continue;
                }
                let Built { mut log, ingest, raw_bytes, _files } = build(mode, size, n, fmt);
                let ctx = ctx();
                let resident = match &log.store.files() {
                    None => log.store.summary(),
                    Some(_) => log.store.summary().split(" · ").nth(1).unwrap_or("").to_string(),
                };
                let spool_mb = _files.as_ref().map_or(0.0, |f| f.bytes_on_disk() as f64 / 1_048_576.0);
                log.auto_scroll = true;
                let (bottom, _) = frames(&ctx, &mut log, FRAMES);
                log.auto_scroll = false;
                log.scroll_to = Some(log.store.first_seq());
                frame(&ctx, &mut log);
                let (top, _) = frames(&ctx, &mut log, FRAMES);
                let last = log.store.end_seq() - 1;
                let first = log.store.first_seq();
                let (dn_load, dn_frame) = detail(&ctx, &mut log, last);
                let (do_load, do_frame) = detail(&ctx, &mut log, first);
                let hit_q = if fmt { "\"seq\": 7," } else { "\"seq\":7," };
                let (hit, hits) = search(&ctx, &mut log, hit_q);
                let (miss, _) = search(&ctx, &mut log, "zz-not-present-zz");
                println!(
                    "{} | {} KB | {n} | {} | {:.1} | {:.0} | {} | {:.0} | {} | {} | {} / {} | {} / {} | {} ({hits}) | {} | {:.0}",
                    if mode == Mode::Memory { "memory" } else { "spool" },
                    size / 1024,
                    if fmt { "on" } else { "off" },
                    ingest.as_secs_f64() * 1e6 / n as f64,
                    raw_bytes as f64 / 1_048_576.0 / ingest.as_secs_f64(),
                    resident,
                    spool_mb,
                    ms(bottom),
                    ms(top),
                    ms(dn_load),
                    ms(dn_frame),
                    ms(do_load),
                    ms(do_frame),
                    ms(hit),
                    ms(miss),
                    rss_mb()
                );
            }
        }
    }
    let _ = std::fs::remove_dir_all(perf_dir());
}

#[test]
#[ignore]
fn perf_sanity_list_paints_rows() {
    let Built { mut log, .. } = build(Mode::Spool, 1_024, 20_000, true);
    let ctx = ctx();
    log.auto_scroll = false;
    log.scroll_to = Some(log.store.first_seq());
    for _ in 0..4 {
        frame(&ctx, &mut log);
    }
    let out = ctx.run(input(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            log.ui(ui, false);
        });
    });
    let vertices: usize = ctx
        .tessellate(out.shapes, out.pixels_per_point)
        .iter()
        .map(|p| match &p.primitive {
            egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
            _ => 0,
        })
        .sum();
    println!("\nsanity: cold rows frame paints {vertices} vertices; hot = {}", log.store.hot_len());
    assert!(vertices > 2_000, "list frame paints too little: {vertices}");
    assert_eq!(log.store.hot_len(), HOT_RECORDS);
    assert!(log.store.row(log.store.first_seq()).unwrap().preview.contains("seq"));
}
