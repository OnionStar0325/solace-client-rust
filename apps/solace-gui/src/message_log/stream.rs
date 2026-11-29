//! Stream view: message bodies one after another, like a document.
//!
//! Each message is a header line plus the first [`COLLAPSED_LINES`] body
//! lines and a "… N more lines" toggle. Messages differ in height, so the
//! view keeps prefix sums of line counts (from the in-memory index: no
//! spool read is needed to size a message) and draws only the lines inside
//! the viewport. Bodies are shown as stored; lines are not wrapped but cut
//! at [`MAX_LINE_CHARS`] (horizontal scroll for long lines).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use eframe::egui::{self, text::LayoutJob, RichText, Sense, TextFormat, TextStyle, Ui};
use solace_i18n::tr;

use super::MessageLog;
use crate::{theme, widgets};

/// Body lines shown before "… N more lines".
pub const COLLAPSED_LINES: usize = 20;
/// Characters drawn per line; the rest is cut (marked with `…`).
pub const MAX_LINE_CHARS: usize = 1_000;
/// Lines drawn for an expanded message (copy gives the whole body).
const MAX_EXPANDED_LINES: usize = 200_000;

/// First `max_lines` lines of `text`, each cut at `max_chars` characters.
pub fn clip_lines(text: &str, max_lines: usize, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, line) in text.split('\n').take(max_lines).enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&clip_line(line, max_chars));
    }
    out
}

fn clip_line(line: &str, max_chars: usize) -> std::borrow::Cow<'_, str> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    match line.char_indices().nth(max_chars) {
        Some((cut, _)) => format!("{}…", &line[..cut]).into(),
        None => line.into(),
    }
}

/// Lines of a collapsed message: header + shown body lines + toggle line.
pub fn collapsed_lines(body_lines: u32) -> u64 {
    let body = body_lines.max(1) as usize;
    1 + body.min(COLLAPSED_LINES) as u64 + u64::from(body > COLLAPSED_LINES)
}

/// Vertical layout of the stream in lines.
#[derive(Default)]
pub struct Layout {
    store_epoch: u64,
    match_epoch: u64,
    filtered: bool,
    first: Option<u64>,
    /// `cum[i]`: lines of rows `0..=i` when collapsed.
    cum: Vec<u64>,
    /// Extra lines of expanded messages, by seq.
    extra: BTreeMap<u64, u64>,
    expanded: HashMap<u64, Arc<Vec<String>>>,
    /// Widest line drawn so far (horizontal scroll extent).
    width: f32,
}

impl Layout {
    /// Bring the layout up to date with `len` rows (`seq_at(i)` ascending).
    fn sync(
        &mut self,
        epochs: (u64, u64),
        filtered: bool,
        len: usize,
        seq_at: impl Fn(usize) -> Option<u64>,
        lines_of: impl Fn(u64) -> u32,
    ) {
        let first = if len > 0 { seq_at(0) } else { None };
        let (store_epoch, match_epoch) = epochs;
        let reset_all = store_epoch != self.store_epoch || filtered != self.filtered || (filtered && match_epoch != self.match_epoch);
        if reset_all || first != self.first || len < self.cum.len() {
            if reset_all {
                self.extra.clear();
                self.expanded.clear();
                self.width = 0.0;
            } else if let Some(f) = first {
                // Rows dropped at the front (spool eviction).
                self.extra.retain(|&s, _| s >= f);
                self.expanded.retain(|&s, _| s >= f);
            }
            self.cum.clear();
            (self.store_epoch, self.match_epoch, self.filtered, self.first) = (store_epoch, match_epoch, filtered, first);
        }
        let mut total = self.cum.last().copied().unwrap_or(0);
        for i in self.cum.len()..len {
            let Some(seq) = seq_at(i) else { break };
            total += collapsed_lines(lines_of(seq));
            self.cum.push(total);
        }
    }

    fn rows(&self) -> usize {
        self.cum.len()
    }

    /// First line of row `i` (whose seq is `seq`).
    fn top(&self, i: usize, seq: u64) -> u64 {
        let before = if i == 0 { 0 } else { self.cum[i - 1] };
        before + self.extra.range(..seq).map(|(_, e)| e).sum::<u64>()
    }

    fn total(&self) -> u64 {
        self.cum.last().copied().unwrap_or(0) + self.extra.values().sum::<u64>()
    }

    /// Row containing `line`.
    fn row_at(&self, line: u64, seq_at: impl Fn(usize) -> Option<u64>) -> usize {
        let (mut lo, mut hi) = (0, self.rows());
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            match seq_at(mid) {
                Some(seq) if self.top(mid, seq) <= line => lo = mid,
                _ => hi = mid,
            }
        }
        lo
    }

    fn expand(&mut self, seq: u64, body: &str, body_lines: u32) {
        let lines: Vec<String> =
            body.split('\n').take(MAX_EXPANDED_LINES).map(|l| clip_line(l, MAX_LINE_CHARS).into_owned()).collect();
        let total = 1 + lines.len() as u64 + 1;
        self.extra.insert(seq, total.saturating_sub(collapsed_lines(body_lines)));
        self.expanded.insert(seq, Arc::new(lines));
    }

    fn collapse(&mut self, seq: u64) {
        self.extra.remove(&seq);
        self.expanded.remove(&seq);
    }
}

enum Action {
    Select(u64),
    Copy(u64),
    Expand(u64),
    Collapse(u64),
}

fn match_at(matches: &[u64], live: &[u64], i: usize) -> Option<u64> {
    if i < matches.len() {
        Some(matches[i])
    } else {
        live.get(i - matches.len()).copied()
    }
}

impl MessageLog {
    /// Draw the stream view into `ui` (replaces list + detail pane).
    pub(super) fn stream(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui);
        let mono = TextStyle::Monospace.resolve(ui.style());
        let line_h = ui.text_style_height(&TextStyle::Monospace) + 4.0;
        let filtered = self.only_matches && !self.query.is_empty();
        let len = if filtered { self.match_count() } else { self.store.len() };
        if len == 0 {
            widgets::empty_state(
                ui,
                tr!("log.empty_title"),
                if filtered { tr!("log.empty_no_match") } else { tr!("log.empty_hint") },
            );
            return;
        }
        let first_seq = self.store.first_seq();
        let (matches, live) = (&self.matches, &self.live);
        let seq_at = |i: usize| if filtered { match_at(matches, live, i) } else { Some(first_seq + i as u64) };
        let store = &self.store;
        self.layout.sync((self.store_epoch, self.match_epoch), filtered, len, seq_at, |s| store.line_count(s));
        let len = self.layout.rows();

        let total_h = self.layout.total() as f32 * line_h;
        let mut area = egui::ScrollArea::both()
            .id_salt(self.id.with("stream"))
            .auto_shrink([false, false])
            .stick_to_bottom(self.auto_scroll);
        let grew = (len, self.store.end_seq()) != self.followed;
        let force_bottom = self.auto_scroll && self.scroll_to.is_none() && (self.follow_now || grew);
        if force_bottom {
            area = area.vertical_scroll_offset(total_h);
        }
        if let Some(seq) = self.scroll_to.take() {
            let row = if filtered { self.match_index(seq) } else { seq.checked_sub(first_seq).map(|r| r as usize) };
            if let Some(row) = row.filter(|&r| r < len) {
                let y = self.layout.top(row, seq) as f32 * line_h;
                area = area.vertical_scroll_offset((y - ui.available_height() / 3.0).max(0.0));
            }
        }

        let mut actions = Vec::new();
        let query = self.query.clone();
        let selected = self.selected;
        let output = area.show_viewport(ui, |ui, vp| {
            let width = (self.layout.width + 24.0).max(ui.available_width());
            ui.set_min_size(egui::vec2(width, total_h));
            let origin = ui.max_rect().min;
            let first_line = (vp.min.y / line_h).floor().max(0.0) as u64;
            let last_line = (vp.max.y / line_h).ceil() as u64;
            let (matches, live) = (&self.matches, &self.live);
            let seq_at = |i: usize| if filtered { match_at(matches, live, i) } else { Some(first_seq + i as u64) };
            let mut widest = self.layout.width;
            let mut i = self.layout.row_at(first_line, seq_at);
            while i < len {
                let Some(seq) = seq_at(i) else { break };
                let top = self.layout.top(i, seq);
                if top > last_line {
                    break;
                }
                let y_of = |line: u64| origin.y + line as f32 * line_h;
                // Header, kept in view horizontally.
                if top + 1 > first_line {
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(origin.x + vp.min.x, y_of(top)),
                        egui::vec2(vp.width(), line_h),
                    );
                    let fill = if selected == Some(seq) { p.accent.gamma_multiply(0.30) } else { p.surface };
                    ui.painter().rect_filled(rect, 0.0, fill);
                    let resp = ui.interact(rect, self.id.with(("stream-row", seq)), Sense::click());
                    if resp.clicked() {
                        actions.push(Action::Select(seq));
                    }
                    if let Some(row) = self.store.row(seq) {
                        let job = header_job(&row, self.store.body_size(seq), &mono, p);
                        let galley = ui.fonts(|f| f.layout_job(job));
                        let pos = egui::pos2(rect.left() + 6.0, rect.center().y - galley.size().y / 2.0);
                        ui.painter().with_clip_rect(rect.intersect(ui.clip_rect())).galley(pos, galley, p.text);
                    }
                    let copy = egui::Rect::from_min_size(
                        egui::pos2(rect.right() - 76.0, rect.top() + 1.0),
                        egui::vec2(70.0, line_h - 2.0),
                    );
                    if ui
                        .put(copy, egui::Button::new(RichText::new(tr!("common.copy")).small()))
                        .on_hover_text(tr!("log.copy_hover"))
                        .clicked()
                    {
                        actions.push(Action::Copy(seq));
                    }
                }
                // Body.
                let body_lines = self.store.line_count(seq).max(1) as usize;
                let expanded = self.layout.expanded.get(&seq).cloned();
                let snippet;
                let lines: Vec<&str> = match &expanded {
                    Some(all) => all.iter().map(String::as_str).collect(),
                    None => {
                        snippet = self.store.snippet(seq, COLLAPSED_LINES, MAX_LINE_CHARS).unwrap_or_default();
                        snippet.split('\n').collect()
                    }
                };
                let shown = if expanded.is_some() { lines.len() } else { body_lines.min(COLLAPSED_LINES) };
                for (j, line_no) in (top + 1..top + 1 + shown as u64).enumerate() {
                    if line_no + 1 < first_line {
                        continue;
                    }
                    if line_no > last_line {
                        break;
                    }
                    let text = lines.get(j).copied().unwrap_or("");
                    if text.is_empty() {
                        continue;
                    }
                    let mut job = super::highlight_job(text, &query, ui, p);
                    job.wrap.max_rows = 1;
                    let galley = ui.fonts(|f| f.layout_job(job));
                    widest = widest.max(galley.size().x + 16.0);
                    ui.painter().galley(egui::pos2(origin.x + 16.0, y_of(line_no) + 2.0), galley, p.text);
                }
                // "… N more lines" / collapse.
                if body_lines > COLLAPSED_LINES || expanded.is_some() {
                    let line_no = top + 1 + shown as u64;
                    if line_no + 1 >= first_line && line_no <= last_line {
                        let label = if expanded.is_some() {
                            tr!("log.collapse").to_string()
                        } else {
                            let more = body_lines - COLLAPSED_LINES;
                            let more = if body_lines >= u16::MAX as usize { format!("{more}+") } else { more.to_string() };
                            tr!("log.more_lines", n = more)
                        };
                        let rect = egui::Rect::from_min_size(
                            egui::pos2(origin.x + vp.min.x + 12.0, y_of(line_no)),
                            egui::vec2(260.0, line_h),
                        );
                        let link = egui::Button::new(RichText::new(label).small().color(p.accent)).frame(false);
                        if ui.put(rect, link).clicked() {
                            actions.push(if expanded.is_some() { Action::Collapse(seq) } else { Action::Expand(seq) });
                        }
                    }
                }
                i += 1;
            }
            self.layout.width = widest;
        });

        let max_offset = (output.content_size.y - output.inner_rect.height()).max(0.0);
        let offset = output.state.offset.y;
        self.last_scroll = Some((offset, max_offset));
        self.follow_now = false;
        self.followed = (len, self.store.end_seq());
        if self.auto_scroll && !force_bottom && max_offset - offset > line_h {
            self.auto_scroll = false;
        }
        for action in actions {
            match action {
                Action::Select(seq) => {
                    self.selected = Some(seq);
                    self.auto_scroll = false;
                    if let Some(i) = self.match_index(seq) {
                        self.match_cursor = Some(i);
                    }
                }
                Action::Copy(seq) => {
                    if let Some(text) = self.store.full_text(seq) {
                        ui.ctx().copy_text(text);
                    }
                }
                Action::Expand(seq) => {
                    if let Some(text) = self.store.full_text(seq) {
                        let lines = self.store.line_count(seq);
                        self.layout.expand(seq, &text, lines);
                        self.auto_scroll = false;
                    }
                }
                Action::Collapse(seq) => self.layout.collapse(seq),
            }
        }
    }
}

/// Header line: time, kind, msg id, destination, size.
fn header_job(row: &super::store::Row, size: usize, mono: &egui::FontId, p: &theme::Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    let fmt = |color| TextFormat { font_id: mono.clone(), color, ..Default::default() };
    job.append(&row.time.format("%Y-%m-%d %H:%M:%S%.3f").to_string(), 0.0, fmt(p.text_dim));
    job.append(row.kind.label(), 10.0, fmt(theme::record_color(p, row.kind)));
    if let Some(id) = row.msg_id {
        job.append(&format!("#{id}"), 10.0, fmt(p.text_dim));
    }
    if !row.destination.is_empty() {
        job.append(&row.destination, 10.0, fmt(p.text_dim));
    }
    job.append(&tr!("log.bytes", n = size), 10.0, fmt(p.text_dim));
    job.wrap.max_rows = 1;
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::message_log::LogStore;
    use eframe::egui::{Pos2, Rect};
    use solace_engine::spool::{SpoolConfig, SpoolFiles, SpoolWriter};
    use solace_engine::{Record, RecordKind, SpoolRow};

    /// Formatted JSON body of `n` lines.
    fn body(i: usize, n: usize) -> String {
        let mut s = format!("{{\n  \"seq\": {i},");
        for k in 0..n.saturating_sub(4) {
            s.push_str(&format!("\n  \"item{k}\": \"상품-{i}-{k}\","));
        }
        s.push_str("\n  \"end\": true\n}");
        s
    }

    fn frame(ctx: &egui::Context, log: &mut MessageLog) -> std::time::Duration {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 900.0))),
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                log.ui(ui, false);
            });
        });
        started.elapsed()
    }

    fn stream_log(store: LogStore) -> MessageLog {
        let mut log = MessageLog::new(egui::Id::new("stream-test"), store);
        log.enable_stream();
        log.stream_loaded = true;
        log.stream_view = true;
        log
    }

    /// Memory log: follows the newest message, expands and collapses.
    #[test]
    fn stream_view_follows_and_expands() {
        let ctx = egui::Context::default();
        let mut log = stream_log(LogStore::memory(10_000));
        for i in 0..500 {
            let lines = if i % 10 == 0 { 120 } else { 8 };
            log.push(Arc::new(Record::new(RecordKind::Browsed, "IT/QUEUE".into(), body(i, lines))));
        }
        for _ in 0..3 {
            frame(&ctx, &mut log);
        }
        let (offset, max) = log.last_scroll.unwrap();
        assert!(max > 0.0 && max - offset < 1.0, "at the newest message: {offset} / {max}");
        // 450 short (1 + 8) + 50 long (1 + 20 + 1) messages.
        assert_eq!(log.layout.total(), 450 * 9 + 50 * 22);

        let long = log.store.first_seq() + 490;
        let text = log.store.full_text(long).unwrap();
        log.layout.expand(long, &text, log.store.line_count(long));
        assert_eq!(log.layout.total(), 450 * 9 + 50 * 22 + (122 - 22));
        log.scroll_to = Some(long);
        frame(&ctx, &mut log);
        log.layout.collapse(long);
        frame(&ctx, &mut log);
        assert_eq!(log.layout.total(), 450 * 9 + 50 * 22);

        // Matches only: the layout covers the matching messages.
        log.only_matches = true;
        log.set_query("\"seq\": 49");
        log.start_search(&ctx);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while log.search.is_some() && std::time::Instant::now() < deadline {
            log.poll_search(&ctx);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        frame(&ctx, &mut log);
        // "seq": 49 and "seq": 490..499 -> 11 messages.
        assert_eq!(log.layout.rows(), 11);
    }

    /// Spool log: sizes come from the index, cold rows are read on demand,
    /// and a frame stays cheap with many messages.
    #[test]
    fn stream_view_over_spool() {
        let base = std::env::temp_dir().join(format!("stream-spool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let files = SpoolFiles::create(&base, "stream").unwrap();
        let mut w = SpoolWriter::new(
            files.clone(),
            SpoolConfig { base_dir: base.clone(), segment_bytes: 64 << 20, max_bytes: 1 << 30 },
        )
        .unwrap();
        // Hot window of 100 records: almost everything is cold.
        let mut log = stream_log(LogStore::spool(files, 100, 1 << 20));
        let n = 20_000;
        for i in 0..n {
            let mut r = Record::new(RecordKind::Browsed, "IT/QUEUE".into(), body(i, if i % 10 == 0 { 400 } else { 12 }));
            r.formatted = true;
            let a = w.append(&r).unwrap();
            log.push_spooled(vec![SpoolRow { entry: a.entry, record: Arc::new(r) }]);
        }
        w.flush().unwrap();
        let ctx = egui::Context::default();
        frame(&ctx, &mut log);
        let newest = frame(&ctx, &mut log);
        assert_eq!(log.layout.total(), (n as u64 / 10) * 22 + (n as u64 - n as u64 / 10) * 13);

        // Jump to the oldest (cold) messages: snippets come from the spool.
        log.set_auto_scroll(false);
        log.scroll_to = Some(log.store.first_seq() + 5);
        let cold = frame(&ctx, &mut log);
        let again = frame(&ctx, &mut log);
        let snippet = log.store.snippet(log.store.first_seq() + 5, COLLAPSED_LINES, MAX_LINE_CHARS).unwrap();
        assert!(snippet.contains("\"seq\": 5,") && snippet.lines().count() == 12, "{snippet}");
        let old = log.store.first_seq() + 10;
        let text = log.store.full_text(old).unwrap();
        assert_eq!(text.lines().count(), 400);
        eprintln!("stream frames: newest {newest:?}, cold first {cold:?}, cold cached {again:?}");
        assert!(cold < std::time::Duration::from_secs(2), "cold frame {cold:?}");
        drop((log, w));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn clips_lines_and_characters() {
        let text = "a\r\nbb\nccc\n";
        assert_eq!(clip_lines(text, 2, 10), "a\nbb");
        assert_eq!(clip_lines("한글abc", 1, 2), "한글…");
        assert_eq!(clip_lines("", 5, 5), "");
    }

    #[test]
    fn collapsed_sizes() {
        assert_eq!(collapsed_lines(1), 2, "header + 1 line");
        assert_eq!(collapsed_lines(20), 21);
        assert_eq!(collapsed_lines(21), 22, "+ toggle line");
        assert_eq!(collapsed_lines(60_000), 22);
    }

    /// Prefix sums, expansion and row lookup.
    #[test]
    fn layout_positions_rows() {
        let lines = [1u32, 30, 5, 100];
        let mut l = Layout::default();
        let seq_at = |i: usize| (i < lines.len()).then_some(10 + i as u64);
        l.sync((0, 0), false, 4, seq_at, |s| lines[(s - 10) as usize]);
        // Row heights: 2, 22, 6, 22.
        assert_eq!((l.top(0, 10), l.top(1, 11), l.top(2, 12), l.top(3, 13)), (0, 2, 24, 30));
        assert_eq!(l.total(), 52);
        assert_eq!(l.row_at(0, seq_at), 0);
        assert_eq!(l.row_at(23, seq_at), 1);
        assert_eq!(l.row_at(24, seq_at), 2);
        assert_eq!(l.row_at(1000, seq_at), 3);

        // Expanding row 1 (30 lines): 1 + 30 + 1 = 32 lines instead of 22.
        let body = vec!["x"; 30].join("\n");
        l.expand(11, &body, 30);
        assert_eq!(l.top(2, 12), 34);
        assert_eq!(l.total(), 62);
        assert_eq!(l.row_at(33, seq_at), 1);
        l.collapse(11);
        assert_eq!(l.total(), 52);

        // Appending keeps the prefix; dropping the front rebuilds.
        let lines2 = [1u32, 30, 5, 100, 3];
        let seq_at2 = |i: usize| (i < lines2.len()).then_some(10 + i as u64);
        l.sync((0, 0), false, 5, seq_at2, |s| lines2[(s - 10) as usize]);
        assert_eq!(l.total(), 56);
        l.expand(13, &vec!["y"; 100].join("\n"), 100);
        let seq_at3 = |i: usize| (i < 3).then_some(12 + i as u64);
        l.sync((0, 0), false, 3, seq_at3, |s| lines2[(s - 10) as usize]);
        assert_eq!(l.top(0, 12), 0, "front rows dropped");
        assert!(l.expanded.contains_key(&13), "expansions of kept rows survive");
        // A new store forgets expansions.
        l.sync((1, 0), false, 3, seq_at3, |s| lines2[(s - 10) as usize]);
        assert!(l.expanded.is_empty());
    }
}
