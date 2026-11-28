//! Message log: storage + virtualized list + detail pane + search.
//!
//! Used by both send/receive and browse modes, so both look and behave the
//! same. Performance notes (vs. the RichTextBox of the .NET client):
//! * storage is a [`LogStore`]: a count-capped ring in memory, or (browse) a
//!   spool file with only an index and a bounded hot window in memory;
//! * only visible rows are laid out (`ScrollArea::show_rows`);
//! * search runs on a worker thread (memory first-class, spool files by
//!   sequential scan), debounced while typing; new records are matched
//!   incrementally;
//! * the detail pane loads and formats on a worker thread and draws at most
//!   [`detail::DISPLAY_LIMIT`] bytes until "Show all" is pressed.

mod detail;
mod search;
mod store;

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, text::LayoutJob, Align, FontId, Layout, RichText, Sense, TextFormat, TextStyle, Ui};
use solace_core::SearchQuery;
use solace_engine::{Record, SpoolRow};

pub use store::LogStore;

use crate::{theme, widgets};
use detail::DetailState;
use search::{SearchMsg, SearchRun};

#[cfg(test)]
mod perf;

/// Typing pause before a (re)search starts.
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(150);

pub enum LogAction {
    None,
    /// "Use as message": copy a record body into the send editor.
    UseContent(String),
}

pub struct MessageLog {
    id: egui::Id,
    store: LogStore,
    search_text: String,
    query: SearchQuery,
    /// Hits from the search worker (all `< search_end`), ascending.
    matches: Vec<u64>,
    /// Hits of records pushed after the search started, ascending.
    live: Vec<u64>,
    search_end: u64,
    match_cursor: Option<usize>,
    only_matches: bool,
    search: Option<SearchRun>,
    search_due: Option<Instant>,
    search_error: Option<String>,
    selected: Option<u64>,
    scroll_to: Option<u64>,
    pub auto_scroll: bool,
    focus_search: bool,
    detail: DetailState,
}

impl MessageLog {
    pub fn new(id: egui::Id, store: LogStore) -> Self {
        Self {
            id,
            store,
            search_text: String::new(),
            query: SearchQuery::default(),
            matches: Vec::new(),
            live: Vec::new(),
            search_end: 0,
            match_cursor: None,
            only_matches: false,
            search: None,
            search_due: None,
            search_error: None,
            selected: None,
            scroll_to: None,
            auto_scroll: true,
            focus_search: false,
            detail: DetailState::Empty,
        }
    }

    pub fn store(&self) -> &LogStore {
        &self.store
    }

    /// Swap the storage (e.g. a new browse run with its own spool).
    pub fn replace_store(&mut self, store: LogStore) {
        self.store = store;
        self.reset_view();
        if !self.query.is_empty() {
            self.search_due = Some(Instant::now());
        }
    }

    fn reset_view(&mut self) {
        self.matches.clear();
        self.live.clear();
        self.match_cursor = None;
        self.search = None;
        self.selected = None;
        self.detail = DetailState::Empty;
    }

    pub fn push(&mut self, record: Arc<Record>) {
        let seq = self.store.push(record);
        self.after_push(seq);
    }

    pub fn push_spooled(&mut self, rows: Vec<SpoolRow>) {
        for row in rows {
            let seq = self.store.push_spooled(row);
            self.after_push(seq);
        }
    }

    fn after_push(&mut self, seq: u64) {
        if !self.query.is_empty()
            && self.search_due.is_none()
            && seq >= self.search_end
            && self.store.memory_content(seq).is_some_and(|c| self.query.matches(c.as_bytes()))
        {
            self.live.push(seq);
        }
        self.prune();
    }

    /// Spool segments were deleted (disk budget).
    pub fn evict_through(&mut self, segment: u32) {
        self.store.evict_through(segment);
        self.prune();
    }

    fn prune(&mut self) {
        let first = self.store.first_seq();
        if self.matches.first().is_some_and(|&s| s < first) {
            let n = self.matches.partition_point(|&s| s < first);
            self.matches.drain(..n);
            self.match_cursor = self.match_cursor.and_then(|c| c.checked_sub(n));
        }
        if self.live.first().is_some_and(|&s| s < first) {
            let n = self.live.partition_point(|&s| s < first);
            self.live.drain(..n);
        }
        if self.selected.is_some_and(|s| s < first) {
            self.selected = None;
            self.detail = DetailState::Empty;
        }
    }

    pub fn clear(&mut self) {
        self.store.clear();
        self.reset_view();
    }

    pub fn focus_search(&mut self) {
        self.focus_search = true;
    }

    // ----- matches: `matches` followed by `live` form one ascending list

    fn match_count(&self) -> usize {
        self.matches.len() + self.live.len()
    }

    fn match_at(&self, i: usize) -> Option<u64> {
        if i < self.matches.len() {
            Some(self.matches[i])
        } else {
            self.live.get(i - self.matches.len()).copied()
        }
    }

    fn is_match(&self, seq: u64) -> bool {
        self.matches.binary_search(&seq).is_ok() || self.live.binary_search(&seq).is_ok()
    }

    fn match_index(&self, seq: u64) -> Option<usize> {
        match self.matches.binary_search(&seq) {
            Ok(i) => Some(i),
            Err(_) => self.live.binary_search(&seq).ok().map(|i| i + self.matches.len()),
        }
    }

    fn set_query(&mut self, text: &str) {
        self.query = SearchQuery::new(text);
        self.reset_matches();
        self.search_due = (!self.query.is_empty()).then(|| Instant::now() + SEARCH_DEBOUNCE);
    }

    fn reset_matches(&mut self) {
        self.matches.clear();
        self.live.clear();
        self.match_cursor = None;
        self.search = None;
        self.search_error = None;
    }

    fn start_search(&mut self, ctx: &egui::Context) {
        self.search_due = None;
        self.reset_matches();
        let plan = self.store.search_plan();
        self.search_end = plan.end_seq;
        self.search = Some(search::start(plan, self.query.clone(), ctx.clone()));
    }

    fn poll_search(&mut self, ctx: &egui::Context) {
        if self.search_due.is_some_and(|t| Instant::now() >= t) {
            self.start_search(ctx);
        } else if let Some(due) = self.search_due {
            ctx.request_repaint_after(due.saturating_duration_since(Instant::now()));
        }
        let Some(run) = self.search.as_mut() else { return };
        let mut finished = false;
        let mut new_hits = false;
        for msg in run.rx.try_iter() {
            match msg {
                SearchMsg::Hits(h) => {
                    new_hits |= !h.is_empty();
                    let first = self.store.first_seq();
                    self.matches.extend(h.into_iter().filter(|&s| s >= first));
                }
                SearchMsg::Progress { done, .. } => run.done = done,
                SearchMsg::Done => finished = true,
                SearchMsg::Error(e) => {
                    self.search_error = Some(e);
                    finished = true;
                }
            }
        }
        if finished {
            self.search = None;
        }
        if new_hits && self.match_cursor.is_none() {
            self.goto_match(0);
        }
    }

    fn goto_match(&mut self, cursor: usize) {
        if let Some(seq) = self.match_at(cursor) {
            self.match_cursor = Some(cursor);
            self.selected = Some(seq);
            self.scroll_to = Some(seq);
            self.auto_scroll = false;
        }
    }

    fn step_match(&mut self, forward: bool) {
        let n = self.match_count();
        if n == 0 {
            return;
        }
        let next = match self.match_cursor {
            None => 0,
            Some(c) if forward => (c + 1) % n,
            Some(c) => (c + n - 1) % n,
        };
        self.goto_match(next);
    }

    /// Draw search bar, list and detail pane into `ui`.
    pub fn ui(&mut self, ui: &mut Ui, allow_use: bool) -> LogAction {
        self.poll_search(ui.ctx());
        self.search_bar(ui);
        let mut action = LogAction::None;
        egui::TopBottomPanel::bottom(self.id.with("detail"))
            .resizable(true)
            .default_height((ui.available_height() * 0.45).max(120.0))
            .min_height(80.0)
            .frame(egui::Frame::new().fill(theme::palette(ui).panel).inner_margin(egui::Margin::same(6)))
            .show_inside(ui, |ui| action = self.detail_ui(ui, allow_use));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::palette(ui).bg))
            .show_inside(ui, |ui| self.list(ui));
        action
    }

    fn search_bar(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui);
        widgets::toolbar(ui, |ui| {
            let search_id = self.id.with("search");
            let resp = ui
                .add(
                    egui::TextEdit::singleline(&mut self.search_text)
                        .id(search_id)
                        .desired_width(theme::FIELD_W)
                        .hint_text("Search"),
                )
                .on_hover_text("ASCII case-insensitive. Enter = next match, Shift+Enter = previous, Ctrl+F = focus");
            if std::mem::take(&mut self.focus_search) {
                resp.request_focus();
            }
            if resp.changed() {
                let text = self.search_text.clone();
                self.set_query(&text);
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                if self.search_due.is_some() {
                    self.start_search(ui.ctx());
                }
                let back = ui.input(|i| i.modifiers.shift);
                self.step_match(!back);
                resp.request_focus();
            }
            let n = self.match_count();
            let indicator = match (self.match_cursor, n) {
                (_, 0) => "0/0".to_string(),
                (Some(c), n) => format!("{}/{n}", c + 1),
                (None, n) => format!("-/{n}"),
            };
            ui.label(RichText::new(indicator).monospace().color(p.text_dim));
            if let Some(run) = &self.search {
                ui.spinner();
                let pct = if run.total == 0 { 100.0 } else { run.done as f64 * 100.0 / run.total as f64 };
                ui.label(RichText::new(format!("{pct:.0}%")).small().color(p.text_dim));
            }
            if let Some(e) = &self.search_error {
                ui.label(RichText::new(e).small().color(p.err));
            }
            if widgets::button(ui, "◀", n > 0).on_hover_text("Previous match").clicked() {
                self.step_match(false);
            }
            if widgets::button(ui, "▶", n > 0).on_hover_text("Next match").clicked() {
                self.step_match(true);
            }
            ui.checkbox(&mut self.only_matches, "Matches only");
            ui.separator();
            ui.checkbox(&mut self.auto_scroll, "Auto scroll");
            if widgets::button(ui, "Clear", !self.store.is_empty()).clicked() {
                self.clear();
            }
            ui.label(RichText::new(self.store.summary()).small().color(p.text_dim)).on_hover_text(
                "Memory log: records kept / capacity (MaxRecords). Spool log: all records are on disk, \
                 the newest stay in memory (MaxRecords / HotMaxMB).",
            );
        });
    }

    fn list(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui);
        let mono = TextStyle::Monospace.resolve(ui.style());
        let row_h = ui.text_style_height(&TextStyle::Monospace) + 6.0;
        let filtered = self.only_matches && !self.query.is_empty();
        let total = if filtered { self.match_count() } else { self.store.len() };
        if total == 0 {
            widgets::empty_state(ui, "No messages", if filtered { "No record matches the search." } else { "Messages appear here." });
            return;
        }

        let mut area = egui::ScrollArea::vertical()
            .id_salt(self.id.with("list"))
            .auto_shrink([false, false])
            .stick_to_bottom(self.auto_scroll);
        if let Some(seq) = self.scroll_to.take() {
            let row = if filtered {
                self.match_index(seq)
            } else {
                seq.checked_sub(self.store.first_seq()).map(|r| r as usize)
            };
            if let Some(row) = row {
                let spacing = ui.spacing().item_spacing.y;
                let offset = (row as f32 * (row_h + spacing) - ui.available_height() / 2.0).max(0.0);
                area = area.vertical_scroll_offset(offset);
            }
        }

        let mut clicked = None;
        area.show_rows(ui, row_h, total, |ui, range| {
            let width = ui.available_width();
            for row in range {
                let seq = if filtered {
                    match self.match_at(row) {
                        Some(s) => s,
                        None => continue,
                    }
                } else {
                    self.store.first_seq() + row as u64
                };
                let Some(data) = self.store.row(seq) else { continue };
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, row_h), Sense::click());
                let selected = self.selected == Some(seq);
                let bg = if selected {
                    Some(p.accent.gamma_multiply(0.30))
                } else if resp.hovered() {
                    Some(p.surface)
                } else if !self.query.is_empty() && self.is_match(seq) {
                    Some(p.highlight.gamma_multiply(0.5))
                } else {
                    None
                };
                if let Some(bg) = bg {
                    ui.painter().rect_filled(rect, 2.0, bg);
                }
                let job = row_job(&data, &mono, p);
                let galley = ui.fonts(|f| f.layout_job(job));
                let pos = egui::pos2(rect.left() + 6.0, rect.center().y - galley.size().y / 2.0);
                ui.painter().with_clip_rect(rect).galley(pos, galley, p.text);
                if resp.clicked() {
                    clicked = Some(seq);
                }
            }
        });
        if let Some(seq) = clicked {
            self.selected = Some(seq);
            self.auto_scroll = false;
            if let Some(i) = self.match_index(seq) {
                self.match_cursor = Some(i);
            }
        }
    }

    fn detail_ui(&mut self, ui: &mut Ui, allow_use: bool) -> LogAction {
        let p = theme::palette(ui);
        // (Re)load when the selection changes.
        if self.selected != self.detail.seq() {
            self.detail = match self.selected.and_then(|s| self.store.source(s).map(|src| (s, src))) {
                Some((seq, src)) => DetailState::load(seq, src, ui.ctx().clone()),
                None => DetailState::Empty,
            };
        }
        self.detail.poll();
        let (loaded, show_all) = match &mut self.detail {
            DetailState::Empty => {
                ui.centered_and_justified(|ui| {
                    ui.label(RichText::new("Select a message to see its content").color(p.text_dim));
                });
                return LogAction::None;
            }
            DetailState::Loading { .. } => {
                ui.centered_and_justified(|ui| {
                    ui.spinner();
                });
                return LogAction::None;
            }
            DetailState::Failed { error, .. } => {
                ui.label(RichText::new(error.as_str()).color(p.err));
                return LogAction::None;
            }
            DetailState::Ready { loaded, show_all, .. } => (loaded.clone(), show_all),
        };
        let rec = &loaded.record;
        let mut action = LogAction::None;
        ui.horizontal_wrapped(|ui| {
            ui.label(widgets::tag(rec.kind.label(), theme::record_color(p, rec.kind)));
            ui.label(RichText::new(rec.time.format("%Y-%m-%d %H:%M:%S%.3f").to_string()).monospace());
            if let Some(id) = rec.msg_id {
                widgets::caption(ui, "Msg ID");
                ui.label(RichText::new(id.to_string()).monospace());
            }
            if let Some(c) = &rec.correlation_id {
                widgets::caption(ui, "Correlation");
                ui.label(RichText::new(c).monospace());
            }
            if !rec.destination.is_empty() {
                widgets::caption(ui, "Destination");
                ui.label(RichText::new(&rec.destination).monospace());
            }
            widgets::caption(ui, &format!("{} bytes", rec.size));
            if loaded.formatted_now {
                widgets::caption(ui, "· formatted for view");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Copy").on_hover_text("Copies the full content").clicked() {
                    ui.ctx().copy_text(loaded.text.clone());
                }
                if allow_use && ui.button("Use as message").clicked() {
                    action = LogAction::UseContent(loaded.text.clone());
                }
            });
        });
        let shown = if *show_all { loaded.text.as_str() } else { detail::display_prefix(&loaded.text, detail::DISPLAY_LIMIT) };
        if shown.len() < loaded.text.len() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Showing first {} KB of {:.1} MB.",
                        shown.len() / 1024,
                        loaded.text.len() as f64 / 1_048_576.0
                    ))
                    .small()
                    .color(p.warn),
                );
                if ui.small_button("Show all").clicked() {
                    *show_all = true;
                }
            });
        }
        ui.separator();

        let query = self.query.clone();
        let mut layouter = move |ui: &Ui, text: &str, wrap: f32| {
            let mut job = highlight_job(text, &query, ui, p);
            job.wrap.max_width = wrap;
            ui.fonts(|f| f.layout_job(job))
        };
        egui::ScrollArea::both()
            .id_salt(self.id.with("detail-scroll"))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut text = shown;
                ui.add(
                    egui::TextEdit::multiline(&mut text)
                        .code_editor()
                        .desired_width(f32::INFINITY)
                        .layouter(&mut layouter),
                );
            });
        action
    }
}

fn row_job(row: &store::Row, mono: &FontId, p: &theme::Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    let fmt = |color| TextFormat { font_id: mono.clone(), color, ..Default::default() };
    job.append(&row.time.format("%H:%M:%S%.3f").to_string(), 0.0, fmt(p.text_dim));
    job.append(&format!("{:<5}", row.kind.label()), 10.0, fmt(theme::record_color(p, row.kind)));
    if let Some(id) = row.msg_id {
        job.append(&format!("#{id}"), 10.0, fmt(p.text_dim));
    }
    if !row.destination.is_empty() {
        job.append(&row.destination, 10.0, fmt(p.text_dim));
    }
    job.append(&row.preview, 12.0, fmt(p.text));
    job.wrap.max_rows = 1;
    job
}

/// Monospace job with matches of `query` highlighted.
fn highlight_job(text: &str, query: &SearchQuery, ui: &Ui, p: &theme::Palette) -> LayoutJob {
    let font = TextStyle::Monospace.resolve(ui.style());
    let normal = TextFormat { font_id: font.clone(), color: p.text, ..Default::default() };
    let marked = TextFormat { font_id: font, color: p.text, background: p.highlight, ..Default::default() };
    let mut job = LayoutJob::default();
    let mut last = 0;
    for r in query.find_ranges(text) {
        job.append(&text[last..r.start], 0.0, normal.clone());
        job.append(&text[r.clone()], 0.0, marked.clone());
        last = r.end;
    }
    job.append(&text[last..], 0.0, normal);
    job
}
