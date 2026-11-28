//! Message log: bounded ring buffer + virtualized list + detail pane + search.
//!
//! Used by both send/receive and browse modes, so both look and behave the
//! same. Performance notes (vs. the RichTextBox of the .NET client):
//! * capacity-bounded `VecDeque`, oldest records dropped;
//! * only visible rows are laid out (`ScrollArea::show_rows`);
//! * search runs on a lower-cased key prepared off the UI thread and is
//!   incremental for new records; full rescans happen only when the query changes.

use std::collections::VecDeque;
use std::sync::Arc;

use eframe::egui::{self, text::LayoutJob, Align, FontId, Layout, RichText, Sense, TextFormat, TextStyle, Ui};
use solace_core::SearchQuery;
use solace_engine::Record;

use crate::{theme, widgets};

pub enum LogAction {
    None,
    /// "Use as message": copy a record body into the send editor.
    UseContent(String),
}

pub struct MessageLog {
    id: egui::Id,
    records: VecDeque<Arc<Record>>,
    first_seq: u64,
    capacity: usize,
    dropped: u64,
    search_text: String,
    query: SearchQuery,
    matches: VecDeque<u64>,
    match_cursor: Option<usize>,
    only_matches: bool,
    selected: Option<u64>,
    scroll_to: Option<u64>,
    pub auto_scroll: bool,
    focus_search: bool,
}

impl MessageLog {
    pub fn new(id: egui::Id, capacity: usize) -> Self {
        Self {
            id,
            records: VecDeque::with_capacity(capacity.min(4096)),
            first_seq: 0,
            capacity: capacity.max(1),
            dropped: 0,
            search_text: String::new(),
            query: SearchQuery::default(),
            matches: VecDeque::new(),
            match_cursor: None,
            only_matches: false,
            selected: None,
            scroll_to: None,
            auto_scroll: true,
            focus_search: false,
        }
    }

    pub fn push(&mut self, record: Arc<Record>) {
        let seq = self.first_seq + self.records.len() as u64;
        if !self.query.is_empty() && self.query.matches_lowercase(&record.search_key) {
            self.matches.push_back(seq);
        }
        self.records.push_back(record);
        if self.records.len() > self.capacity {
            self.records.pop_front();
            self.first_seq += 1;
            self.dropped += 1;
            while self.matches.front().is_some_and(|&s| s < self.first_seq) {
                self.matches.pop_front();
                self.match_cursor = self.match_cursor.and_then(|c| c.checked_sub(1));
            }
            if self.selected.is_some_and(|s| s < self.first_seq) {
                self.selected = None;
            }
        }
    }

    pub fn clear(&mut self) {
        self.first_seq += self.records.len() as u64;
        self.records.clear();
        self.matches.clear();
        self.match_cursor = None;
        self.selected = None;
        self.dropped = 0;
    }

    pub fn focus_search(&mut self) {
        self.focus_search = true;
    }

    fn get(&self, seq: u64) -> Option<&Arc<Record>> {
        seq.checked_sub(self.first_seq).and_then(|i| self.records.get(i as usize))
    }

    fn set_query(&mut self, text: &str) {
        self.query = SearchQuery::new(text);
        self.matches.clear();
        self.match_cursor = None;
        if self.query.is_empty() {
            return;
        }
        let first = self.first_seq;
        self.matches.extend(
            self.records
                .iter()
                .enumerate()
                .filter(|(_, r)| self.query.matches_lowercase(&r.search_key))
                .map(|(i, _)| first + i as u64),
        );
        if !self.matches.is_empty() {
            self.goto_match(0);
        }
    }

    fn goto_match(&mut self, cursor: usize) {
        if let Some(&seq) = self.matches.get(cursor) {
            self.match_cursor = Some(cursor);
            self.selected = Some(seq);
            self.scroll_to = Some(seq);
            self.auto_scroll = false;
        }
    }

    fn step_match(&mut self, forward: bool) {
        let n = self.matches.len();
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
        self.search_bar(ui);
        let mut action = LogAction::None;
        egui::TopBottomPanel::bottom(self.id.with("detail"))
            .resizable(true)
            .default_height((ui.available_height() * 0.45).max(120.0))
            .min_height(80.0)
            .frame(egui::Frame::new().fill(theme::palette(ui).panel).inner_margin(egui::Margin::same(6)))
            .show_inside(ui, |ui| action = self.detail(ui, allow_use));
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::palette(ui).bg))
            .show_inside(ui, |ui| self.list(ui));
        action
    }

    fn search_bar(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui);
        widgets::toolbar(ui, |ui| {
            let search_id = self.id.with("search");
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.search_text)
                    .id(search_id)
                    .desired_width(theme::FIELD_W)
                    .hint_text("Search"),
            )
            .on_hover_text("Case-insensitive. Enter = next match, Shift+Enter = previous, Ctrl+F = focus");
            if std::mem::take(&mut self.focus_search) {
                resp.request_focus();
            }
            if resp.changed() {
                let text = self.search_text.clone();
                self.set_query(&text);
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let back = ui.input(|i| i.modifiers.shift);
                self.step_match(!back);
                resp.request_focus();
            }
            let indicator = match (self.match_cursor, self.matches.len()) {
                (_, 0) => "0/0".to_string(),
                (Some(c), n) => format!("{}/{n}", c + 1),
                (None, n) => format!("-/{n}"),
            };
            ui.label(RichText::new(indicator).monospace().color(p.text_dim));
            if widgets::button(ui, "◀", !self.matches.is_empty()).on_hover_text("Previous match").clicked() {
                self.step_match(false);
            }
            if widgets::button(ui, "▶", !self.matches.is_empty()).on_hover_text("Next match").clicked() {
                self.step_match(true);
            }
            ui.checkbox(&mut self.only_matches, "Matches only");
            ui.separator();
            ui.checkbox(&mut self.auto_scroll, "Auto scroll");
            if widgets::button(ui, "Clear", !self.records.is_empty()).clicked() {
                self.clear();
            }
            let mut info = format!("{} / {}", self.records.len(), self.capacity);
            if self.dropped > 0 {
                info.push_str(&format!("  ({} dropped)", self.dropped));
            }
            ui.label(RichText::new(info).small().color(p.text_dim))
                .on_hover_text("records kept / capacity (MaxRecords in connectioninfo.json)");
        });
    }

    fn list(&mut self, ui: &mut Ui) {
        let p = theme::palette(ui);
        let mono = TextStyle::Monospace.resolve(ui.style());
        let row_h = ui.text_style_height(&TextStyle::Monospace) + 6.0;
        let filtered = self.only_matches && !self.query.is_empty();
        let total = if filtered { self.matches.len() } else { self.records.len() };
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
                self.matches.iter().position(|&s| s == seq)
            } else {
                seq.checked_sub(self.first_seq).map(|r| r as usize)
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
                let seq = if filtered { self.matches[row] } else { self.first_seq + row as u64 };
                let Some(rec) = self.get(seq) else { continue };
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, row_h), Sense::click());
                let selected = self.selected == Some(seq);
                let is_match = !self.query.is_empty() && self.query.matches_lowercase(&rec.search_key);
                let bg = if selected {
                    Some(p.accent.gamma_multiply(0.30))
                } else if resp.hovered() {
                    Some(p.surface)
                } else if is_match {
                    Some(p.highlight.gamma_multiply(0.5))
                } else {
                    None
                };
                if let Some(bg) = bg {
                    ui.painter().rect_filled(rect, 2.0, bg);
                }
                let job = row_job(rec, &mono, p);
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
        }
    }

    fn detail(&mut self, ui: &mut Ui, allow_use: bool) -> LogAction {
        let p = theme::palette(ui);
        let Some(rec) = self.selected.and_then(|s| self.get(s)).cloned() else {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Select a message to see its content").color(p.text_dim));
            });
            return LogAction::None;
        };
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
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(rec.content.clone());
                }
                if allow_use && ui.button("Use as message").clicked() {
                    action = LogAction::UseContent(rec.content.clone());
                }
            });
        });
        ui.separator();

        let needle = self.query.clone();
        let mut layouter = move |ui: &Ui, text: &str, wrap: f32| {
            let mut job = highlight_job(text, &needle, ui, p);
            job.wrap.max_width = wrap;
            ui.fonts(|f| f.layout_job(job))
        };
        egui::ScrollArea::both()
            .id_salt(self.id.with("detail-scroll"))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut text = rec.content.as_str();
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

fn row_job(rec: &Record, mono: &FontId, p: &theme::Palette) -> LayoutJob {
    let mut job = LayoutJob::default();
    let fmt = |color| TextFormat { font_id: mono.clone(), color, ..Default::default() };
    job.append(&rec.time.format("%H:%M:%S%.3f").to_string(), 0.0, fmt(p.text_dim));
    job.append(&format!("{:<5}", rec.kind.label()), 10.0, fmt(theme::record_color(p, rec.kind)));
    if let Some(id) = rec.msg_id {
        job.append(&format!("#{id}"), 10.0, fmt(p.text_dim));
    }
    if !rec.destination.is_empty() {
        job.append(&rec.destination, 10.0, fmt(p.text_dim));
    }
    job.append(&rec.preview, 12.0, fmt(p.text));
    job.wrap.max_rows = 1;
    job
}

/// Monospace job with case-insensitive matches of `query` highlighted.
fn highlight_job(text: &str, query: &SearchQuery, ui: &Ui, p: &theme::Palette) -> LayoutJob {
    let font = TextStyle::Monospace.resolve(ui.style());
    let normal = TextFormat { font_id: font.clone(), color: p.text, ..Default::default() };
    let marked = TextFormat { font_id: font, color: p.text, background: p.highlight, ..Default::default() };
    let mut job = LayoutJob::default();
    let lower = text.to_lowercase();
    // Byte offsets only line up when lower-casing keeps lengths (true for ASCII/Hangul).
    if query.is_empty() || lower.len() != text.len() {
        job.append(text, 0.0, normal);
        return job;
    }
    let needle = query.needle();
    let mut last = 0;
    for (start, m) in lower.match_indices(needle) {
        if !text.is_char_boundary(start) || !text.is_char_boundary(start + m.len()) {
            continue;
        }
        job.append(&text[last..start], 0.0, normal.clone());
        job.append(&text[start..start + m.len()], 0.0, marked.clone());
        last = start + m.len();
    }
    job.append(&text[last..], 0.0, normal);
    job
}
