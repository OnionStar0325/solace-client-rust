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
//!   [`detail::DISPLAY_LIMIT`] bytes until "Show all" is pressed;
//! * optional stream view (browse): bodies inline, see [`stream`].

mod detail;
mod search;
mod store;
mod stream;

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, text::LayoutJob, Align, FontId, Layout, RichText, Sense, TextFormat, TextStyle, Ui};
use solace_core::SearchQuery;
use solace_engine::{Record, RecordKind, SpoolRow};

pub use store::LogStore;

use crate::{theme, widgets};
use solace_i18n::tr;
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
    /// "Add to send list": body of a record, as stored.
    AddToList(String),
}

/// State of the "Add to send list" button.
#[derive(Debug, Clone, Copy)]
pub struct AddToList {
    /// Items on the list (shown on the button).
    pub count: usize,
    /// `false`: no send destination entered.
    pub enabled: bool,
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
    /// Offers "Add to send list" for messages; set before each [`Self::ui`].
    pub add_to_list: Option<AddToList>,
    focus_search: bool,
    detail: DetailState,
    /// Last list scroll position: (offset, max offset).
    last_scroll: Option<(f32, f32)>,
    /// Jump to the newest row on the next frame (Auto scroll just enabled).
    follow_now: bool,
    /// Row count / newest seq the list was last scrolled for.
    followed: (usize, u64),
    /// The List / Stream switch is offered (browse).
    stream_enabled: bool,
    /// Stream view shown instead of list + detail pane.
    stream_view: bool,
    stream_loaded: bool,
    layout: stream::Layout,
    /// Bumped when the records / the match set are replaced (stream layout).
    store_epoch: u64,
    match_epoch: u64,
    debug_select: bool,
    debug_goto: bool,
}

/// Shared List / Stream choice (persisted with the egui memory).
pub fn stream_key() -> egui::Id {
    egui::Id::new("message-log-stream-view")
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
            add_to_list: None,
            focus_search: false,
            detail: DetailState::Empty,
            last_scroll: None,
            follow_now: true,
            followed: (0, 0),
            stream_enabled: false,
            stream_view: false,
            stream_loaded: false,
            layout: stream::Layout::default(),
            store_epoch: 0,
            match_epoch: 0,
            debug_select: false,
            debug_goto: false,
        }
    }

    /// Offer the List / Stream switch (browse logs).
    pub fn enable_stream(&mut self) {
        self.stream_enabled = true;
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
        self.store_epoch += 1;
        self.match_epoch += 1;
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

    /// Screenshot helper: type `text` into the search field.
    pub fn debug_search(&mut self, text: &str) {
        self.search_text = text.to_string();
        self.set_query(text);
        self.debug_goto = true;
    }

    /// Screenshot helper: keep the newest message selected.
    pub fn debug_select(&mut self) {
        self.debug_select = true;
    }

    /// Turning Auto scroll on jumps to the newest row on the next frame.
    pub fn set_auto_scroll(&mut self, on: bool) {
        self.follow_now |= on && !self.auto_scroll;
        self.auto_scroll = on;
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
        self.match_epoch += 1;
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
        if self.debug_goto && self.match_count() > 0 && self.search_due.is_none() {
            self.debug_goto = false;
            self.goto_match(0);
        }
        if self.debug_select && !self.store.is_empty() {
            // Follows the newest message (screenshots only).
            self.selected = Some(self.store.end_seq() - 1);
        }
        if self.stream_enabled && !self.stream_loaded {
            self.stream_view = ui.data_mut(|d| d.get_persisted::<bool>(stream_key())).unwrap_or(false);
            self.stream_loaded = true;
        }
        self.search_bar(ui);
        if self.stream_enabled && self.stream_view {
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(theme::palette(ui).bg))
                .show_inside(ui, |ui| self.stream(ui));
            return LogAction::None;
        }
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
                        .hint_text(tr!("log.search_hint")),
                )
                .on_hover_text(tr!("log.search_hover"));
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
            if widgets::button(ui, "◀", n > 0).on_hover_text(tr!("log.previous")).clicked() {
                self.step_match(false);
            }
            if widgets::button(ui, "▶", n > 0).on_hover_text(tr!("log.next")).clicked() {
                self.step_match(true);
            }
            ui.checkbox(&mut self.only_matches, tr!("log.matches_only"));
            ui.separator();
            if self.stream_enabled {
                let mut stream = self.stream_view;
                if widgets::segmented(ui, &mut stream, &[(false, tr!("log.view_list")), (true, tr!("log.view_stream"))]) {
                    self.stream_view = stream;
                    ui.data_mut(|d| d.insert_persisted(stream_key(), stream));
                    // Keep the selected message in view across the switch.
                    self.scroll_to = self.selected;
                    self.follow_now = self.selected.is_none();
                }
                ui.separator();
            }
            let mut auto = self.auto_scroll;
            if ui.checkbox(&mut auto, tr!("log.auto_scroll")).on_hover_text(tr!("log.auto_scroll_hover")).changed() {
                self.set_auto_scroll(auto);
            }
            if widgets::button(ui, tr!("common.clear"), !self.store.is_empty()).clicked() {
                self.clear();
            }
            ui.label(RichText::new(self.store.summary()).small().color(p.text_dim)).on_hover_text(tr!("log.summary_hover"));
        });
    }

    fn list(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui);
        let mono = TextStyle::Monospace.resolve(ui.style());
        let row_h = ui.text_style_height(&TextStyle::Monospace) + 6.0;
        let filtered = self.only_matches && !self.query.is_empty();
        let total = if filtered { self.match_count() } else { self.store.len() };
        if total == 0 {
            widgets::empty_state(ui, tr!("log.empty_title"), if filtered { tr!("log.empty_no_match") } else { tr!("log.empty_hint") });
            return;
        }

        let mut area = egui::ScrollArea::vertical()
            .id_salt(self.id.with("list"))
            .auto_shrink([false, false])
            .stick_to_bottom(self.auto_scroll);
        // Auto scroll is driven here, not only by egui's stick_to_bottom: that
        // flag is cleared by any wheel/drag/programmatic scroll and only comes
        // back when the offset is exactly at the end, so the checkbox could
        // stay checked while nothing followed (and re-checking did nothing).
        let spacing = ui.spacing().item_spacing.y;
        let grew = (total, self.store.end_seq()) != self.followed;
        let force_bottom = self.auto_scroll && self.scroll_to.is_none() && (self.follow_now || grew);
        if force_bottom {
            // Clamped to the real end by the scroll area.
            area = area.vertical_scroll_offset(total as f32 * (row_h + spacing));
        }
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
        let output = area.show_rows(ui, row_h, total, |ui, range| {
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
        let max_offset = (output.content_size.y - output.inner_rect.height()).max(0.0);
        let offset = output.state.offset.y;
        self.last_scroll = Some((offset, max_offset));
        self.follow_now = false;
        self.followed = (total, self.store.end_seq());
        // The user scrolled away from the newest row: reflect it in the checkbox.
        if self.auto_scroll && !force_bottom && max_offset - offset > row_h {
            self.auto_scroll = false;
        }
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
                    ui.label(RichText::new(tr!("log.select_hint")).color(p.text_dim));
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
        ui.horizontal(|ui| {
            // Buttons first: the labels wrap in the width that is left.
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button(tr!("common.copy")).on_hover_text(tr!("log.copy_hover")).clicked() {
                    ui.ctx().copy_text(loaded.text.clone());
                }
                if allow_use && ui.button(tr!("log.use_as_message")).clicked() {
                    action = LogAction::UseContent(loaded.text.clone());
                }
                let is_message = !matches!(rec.kind, RecordKind::Info | RecordKind::Error);
                if let Some(add) = self.add_to_list.filter(|_| is_message) {
                    if widgets::button(ui, &tr!("send_list.add_count", n = add.count), add.enabled)
                        .on_hover_text(tr!("send_list.add_log_hover"))
                        .on_disabled_hover_text(tr!("send_list.need_destination"))
                        .clicked()
                    {
                        action = LogAction::AddToList(rec.content.clone());
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center).with_main_wrap(true), |ui| {
                    ui.label(widgets::tag(rec.kind.label(), theme::record_color(p, rec.kind)));
                    ui.label(RichText::new(rec.time.format("%Y-%m-%d %H:%M:%S%.3f").to_string()).monospace());
                    if let Some(id) = rec.msg_id {
                        widgets::caption(ui, tr!("log.msg_id"));
                        ui.label(RichText::new(id.to_string()).monospace());
                    }
                    if let Some(c) = &rec.correlation_id {
                        widgets::caption(ui, tr!("log.correlation"));
                        ui.label(RichText::new(c).monospace());
                    }
                    if !rec.destination.is_empty() {
                        widgets::caption(ui, tr!("log.destination"));
                        ui.label(RichText::new(&rec.destination).monospace());
                    }
                    ui.add(egui::Label::new(RichText::new(tr!("log.bytes", n = rec.size)).color(p.text_dim)).extend());
                    if loaded.formatted_now {
                        widgets::caption(ui, tr!("log.formatted_for_view"));
                    }
                });
            });
        });
        let shown = if *show_all { loaded.text.as_str() } else { detail::display_prefix(&loaded.text, detail::DISPLAY_LIMIT) };
        if shown.len() < loaded.text.len() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(tr!(
                        "log.showing_first",
                        kb = shown.len() / 1024,
                        mb = format!("{:.1}", loaded.text.len() as f64 / 1_048_576.0)
                    ))
                    .small()
                    .color(p.warn),
                );
                if ui.small_button(tr!("log.show_all")).clicked() {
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

#[cfg(test)]
mod scroll_tests {
    use super::*;
    use eframe::egui::{Pos2, Rect};

    fn rec(i: usize) -> Arc<Record> {
        Arc::new(Record::new(solace_engine::RecordKind::Browsed, "Q".into(), format!("message {i}")))
    }

    fn frame(ctx: &egui::Context, log: &mut MessageLog, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1200.0, 900.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                log.ui(ui, false);
            });
        });
    }

    fn at_bottom(log: &MessageLog) -> bool {
        let (offset, max) = log.last_scroll.expect("list drawn");
        max - offset < 1.0
    }

    fn wheel_up() -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(egui::pos2(400.0, 200.0)),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, 600.0),
                modifiers: egui::Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn auto_scroll_follows_new_rows() {
        let ctx = egui::Context::default();
        let mut log = MessageLog::new(egui::Id::new("t"), LogStore::memory(100_000));
        for i in 0..20 {
            log.push(rec(i));
        }
        frame(&ctx, &mut log, vec![]);
        for i in 20..500 {
            log.push(rec(i));
        }
        for _ in 0..3 {
            frame(&ctx, &mut log, vec![]);
        }
        assert!(log.auto_scroll && at_bottom(&log), "follows while untouched: {:?}", log.last_scroll);

        // The user scrolls up with the wheel.
        for _ in 0..3 {
            frame(&ctx, &mut log, wheel_up());
        }
        // Let egui's smooth-scroll animation of the wheel input finish.
        for _ in 0..120 {
            frame(&ctx, &mut log, vec![]);
        }
        assert!(!at_bottom(&log), "wheel moved the view up");
        assert!(!log.auto_scroll, "a manual scroll up turns Auto scroll off (checkbox shows the real state)");
        for i in 500..600 {
            log.push(rec(i));
        }
        frame(&ctx, &mut log, vec![]);
        assert!(!at_bottom(&log), "view stays where the user put it");

        // Turning Auto scroll back on jumps to the newest row and follows again.
        log.set_auto_scroll(true);
        frame(&ctx, &mut log, vec![]);
        frame(&ctx, &mut log, vec![]);
        assert!(at_bottom(&log), "re-enabling jumps to the bottom: {:?}", log.last_scroll);
        for i in 600..900 {
            log.push(rec(i));
            if i % 50 == 0 {
                frame(&ctx, &mut log, vec![]);
            }
        }
        frame(&ctx, &mut log, vec![]);
        frame(&ctx, &mut log, vec![]);
        assert!(log.auto_scroll && at_bottom(&log), "keeps following: {:?}", log.last_scroll);
    }

    #[test]
    fn auto_scroll_after_search_jump_and_store_swap() {
        let ctx = egui::Context::default();
        let mut log = MessageLog::new(egui::Id::new("t2"), LogStore::memory(100_000));
        for i in 0..400 {
            log.push(rec(i));
        }
        frame(&ctx, &mut log, vec![]);
        // A search jump scrolls to the match and turns following off.
        log.scroll_to = Some(log.store.first_seq() + 10);
        log.auto_scroll = false;
        frame(&ctx, &mut log, vec![]);
        assert!(!at_bottom(&log));
        // New run in the same view (e.g. browse restarted with a new spool store).
        log.replace_store(LogStore::memory(100_000));
        log.set_auto_scroll(true);
        for i in 0..300 {
            log.push(rec(i));
        }
        frame(&ctx, &mut log, vec![]);
        frame(&ctx, &mut log, vec![]);
        assert!(at_bottom(&log), "{:?}", log.last_scroll);
    }
}
