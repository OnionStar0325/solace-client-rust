//! Send list: messages kept with their destination and send options. A row
//! can be loaded back into the editor, and the whole list can be sent at once.
//!
//! The list lives in memory (one per tab); files are read and written only by
//! Import / Export. File formats (`.jsonl` / `.ndjson` = one item per line,
//! anything else = a JSON array) are described at [`parse_items`].

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context as _, Result};
use eframe::egui::{self, text::LayoutJob, Align, Color32, Layout, RichText, Sense, TextFormat, TextStyle};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use solace_core::content;
use solace_core::template::{self, RenderContext};
use solace_engine::{BatchHandle, DestKind, Destination, Outgoing, PayloadEncoding, ReplySpec, RequestSpec, SendSpec};

use super::dest_label;
use super::exchange::{encoding_label, SendMode};
use crate::{theme, widgets};
use solace_i18n::tr;

/// Largest file Import reads.
const MAX_IMPORT_BYTES: u64 = 256 * 1024 * 1024;
const PREVIEW_CHARS: usize = 160;

/// A message with everything needed to send it.
#[derive(Debug, Clone, PartialEq)]
pub struct SendItem {
    pub destination: Destination,
    pub mode: SendMode,
    pub persistent: bool,
    pub encoding: PayloadEncoding,
    /// Reply-to to listen on (publish only).
    pub reply: Option<Destination>,
    /// Body as typed; placeholders are filled when it is sent.
    pub body: String,
}

/// Per-tab / per-config values used when an item is sent.
#[derive(Debug, Clone)]
pub struct SendContext {
    pub time_key: Option<String>,
    pub reply_timeout: Duration,
    pub request_timeout: Duration,
}

impl SendItem {
    /// Fill the placeholders of the body and build the engine message.
    pub fn outgoing(self, ctx: &SendContext) -> Outgoing {
        let render = RenderContext::new(&[], ctx.time_key.as_deref());
        let payload = template::render(&self.body, &render, &mut rand::thread_rng());
        match self.mode {
            SendMode::Publish => Outgoing::Send(SendSpec {
                destination: self.destination,
                payload,
                encoding: self.encoding,
                persistent: self.persistent,
                reply: self.reply.map(|destination| ReplySpec { destination, timeout: ctx.reply_timeout }),
            }),
            SendMode::Request => Outgoing::Request(RequestSpec {
                destination: self.destination,
                payload,
                encoding: self.encoding,
                timeout: ctx.request_timeout,
            }),
        }
    }
}

// --------------------------------------------------------------------- list

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// Not sent since it was added or changed.
    New,
    Waiting,
    Sending,
    Sent,
    Failed,
}

#[derive(Debug, Clone)]
struct Entry {
    item: SendItem,
    preview: String,
    status: Status,
}

impl Entry {
    fn new(item: SendItem) -> Self {
        let preview = content::preview(&item.body, PREVIEW_CHARS);
        Self { item, preview, status: Status::New }
    }
}

struct Run {
    handle: BatchHandle,
    /// Entry index of each message. Entries are only appended during a run,
    /// so the indices stay valid.
    rows: Vec<usize>,
    done: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileMode {
    Import,
    Export,
}

struct FileDialog {
    mode: FileMode,
    focus: bool,
    error: Option<String>,
}

/// What the user asked for; the exchange view carries it out.
#[derive(Debug, PartialEq)]
pub enum ListAction {
    None,
    /// Put this item into the editor and the send options.
    Load(SendItem),
    /// Replace the selected item with the editor content.
    Update,
    /// Send these entries in order.
    Send(Vec<usize>),
}

#[derive(Default)]
pub struct SendList {
    entries: Vec<Entry>,
    selected: Option<usize>,
    run: Option<Run>,
    dialog: Option<FileDialog>,
    /// Path of the last import / export.
    path: String,
    /// Result of the last import / export.
    notice: Option<String>,
    scroll_to_end: bool,
}

impl SendList {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Items of `other` without their send results (tab duplicate).
    pub fn copy_items_from(&mut self, other: &SendList) {
        self.entries = other.entries.iter().map(|e| Entry { status: Status::New, ..e.clone() }).collect();
    }

    pub fn push(&mut self, item: SendItem) {
        self.entries.push(Entry::new(item));
        self.notice = None;
        self.scroll_to_end = true;
    }

    pub fn update_selected(&mut self, item: SendItem) {
        if self.running() {
            return;
        }
        if let Some(entry) = self.selected.and_then(|i| self.entries.get_mut(i)) {
            *entry = Entry::new(item);
        }
    }

    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    /// (sent, total) of the running batch.
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.run.as_ref().map(|r| (r.done, r.rows.len()))
    }

    /// Entries still to send, once an earlier run sent some of the list.
    pub fn unsent(&self) -> Vec<usize> {
        if !self.entries.iter().any(|e| e.status == Status::Sent) {
            return Vec::new();
        }
        (0..self.entries.len()).filter(|&i| self.entries[i].status != Status::Sent).collect()
    }

    pub fn items(&self, rows: &[usize]) -> Vec<SendItem> {
        rows.iter().map(|&i| self.entries[i].item.clone()).collect()
    }

    pub fn start(&mut self, handle: BatchHandle, rows: Vec<usize>) {
        for &i in &rows {
            self.entries[i].status = Status::Waiting;
        }
        if let Some(&first) = rows.first() {
            self.entries[first].status = Status::Sending;
        }
        self.notice = None;
        self.run = Some(Run { handle, rows, done: 0 });
    }

    pub fn on_send_finished(&mut self, ticket: u64, ok: bool) {
        let Some(run) = &mut self.run else { return };
        let Some(pos) = ticket.checked_sub(run.handle.first_ticket()).map(|p| p as usize) else { return };
        let Some(&row) = run.rows.get(pos) else { return };
        self.entries[row].status = if ok { Status::Sent } else { Status::Failed };
        if ok {
            run.done = pos + 1;
            if let Some(&next) = run.rows.get(pos + 1) {
                self.entries[next].status = Status::Sending;
            }
        }
    }

    pub fn on_batch_finished(&mut self, first_ticket: u64) {
        if self.run.as_ref().is_some_and(|r| r.handle.first_ticket() == first_ticket) {
            self.end_run();
        }
    }

    /// The run is over (or its session is gone): rows not reached are new again.
    pub fn end_run(&mut self) {
        self.run = None;
        for e in &mut self.entries {
            if matches!(e.status, Status::Waiting | Status::Sending) {
                e.status = Status::New;
            }
        }
    }

    fn remove(&mut self, index: usize) {
        self.entries.remove(index);
        self.selected = (!self.entries.is_empty()).then(|| index.min(self.entries.len() - 1));
    }

    // ----- UI

    /// `form`: the current destination and options (`None` = no destination).
    /// `can_update`: the editor holds a message that can replace a row.
    pub fn ui(&mut self, ui: &mut egui::Ui, id: egui::Id, form: Option<&SendItem>, can_send: bool, can_update: bool) -> ListAction {
        let mut action = ListAction::None;
        let p = theme::palette(ui);
        let idle = !self.running();
        ui.horizontal_wrapped(|ui| {
            if let Some(run) = &self.run {
                if ui.button(tr!("common.stop")).clicked() {
                    run.handle.stop();
                }
                ui.spinner();
                ui.label(RichText::new(format!("{}/{}", run.done, run.rows.len())).monospace());
            } else {
                let n = self.entries.len();
                if widgets::primary(ui, &tr!("send_list.send_all", n = n), can_send && n > 0)
                    .on_hover_text(tr!("send_list.send_all_hover"))
                    .clicked()
                {
                    action = ListAction::Send((0..n).collect());
                }
                let unsent = self.unsent();
                if !unsent.is_empty()
                    && widgets::button(ui, &tr!("send_list.send_rest", n = unsent.len()), can_send)
                        .on_hover_text(tr!("send_list.send_rest_hover"))
                        .clicked()
                {
                    action = ListAction::Send(unsent);
                }
            }
            let selected = self.selected.is_some();
            if widgets::button(ui, tr!("send_list.load"), selected).on_hover_text(tr!("send_list.load_hover")).clicked() {
                if let Some(e) = self.selected.and_then(|i| self.entries.get(i)) {
                    action = ListAction::Load(e.item.clone());
                }
            }
            if widgets::button(ui, tr!("send_list.update"), selected && idle && can_update)
                .on_hover_text(tr!("send_list.update_hover"))
                .clicked()
            {
                action = ListAction::Update;
            }
            if widgets::button(ui, tr!("common.delete"), selected && idle).clicked() {
                if let Some(i) = self.selected {
                    self.remove(i);
                }
            }
            if widgets::button(ui, tr!("common.clear"), !self.entries.is_empty() && idle).clicked() {
                self.entries.clear();
                self.selected = None;
            }
            ui.separator();
            if widgets::button(ui, tr!("send_list.import"), form.is_some() && idle)
                .on_hover_text(tr!("send_list.import_hover"))
                .on_disabled_hover_text(tr!("send_list.need_destination"))
                .clicked()
            {
                self.open_dialog(FileMode::Import);
            }
            if widgets::button(ui, tr!("send_list.export"), !self.entries.is_empty()).clicked() {
                self.open_dialog(FileMode::Export);
            }
        });
        if let Some(text) = &self.notice {
            ui.add(egui::Label::new(RichText::new(text).small().color(p.ok)).truncate());
        }
        if let Some(item) = self.rows_ui(ui, id) {
            action = ListAction::Load(item);
        }
        self.dialog_ui(ui.ctx(), id, form);
        action
    }

    /// Rows; returns the item of a double-clicked row.
    fn rows_ui(&mut self, ui: &mut egui::Ui, id: egui::Id) -> Option<SendItem> {
        let p = theme::palette(ui);
        if self.entries.is_empty() {
            widgets::empty_state(ui, tr!("send_list.empty_title"), tr!("send_list.empty_hint"));
            return None;
        }
        let mono = TextStyle::Monospace.resolve(ui.style());
        let row_h = ui.text_style_height(&TextStyle::Monospace) + 6.0;
        let mut area = egui::ScrollArea::vertical().id_salt(id.with("rows")).auto_shrink([false, false]);
        if std::mem::take(&mut self.scroll_to_end) {
            // Clamped to the real end by the scroll area.
            area = area.vertical_scroll_offset(self.entries.len() as f32 * (row_h + ui.spacing().item_spacing.y));
        }
        let mut loaded = None;
        area.show_rows(ui, row_h, self.entries.len(), |ui, range| {
            let width = ui.available_width();
            for i in range {
                let entry = &self.entries[i];
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, row_h), Sense::click());
                let bg = if self.selected == Some(i) {
                    Some(p.accent.gamma_multiply(0.30))
                } else {
                    resp.hovered().then_some(p.surface)
                };
                if let Some(bg) = bg {
                    ui.painter().rect_filled(rect, 2.0, bg);
                }
                let (mark, color) = status_mark(entry.status, p);
                let fmt = |color: Color32| TextFormat { font_id: mono.clone(), color, ..Default::default() };
                let mut job = LayoutJob::default();
                job.append(mark, 0.0, fmt(color));
                job.append(&(i + 1).to_string(), 8.0, fmt(p.text_dim));
                job.append(&entry.item.destination.to_string(), 8.0, fmt(p.text_dim));
                job.append(&entry.preview, 10.0, fmt(p.text));
                job.wrap.max_rows = 1;
                let galley = ui.fonts(|f| f.layout_job(job));
                let pos = egui::pos2(rect.left() + 6.0, rect.center().y - galley.size().y / 2.0);
                ui.painter().with_clip_rect(rect.intersect(ui.clip_rect())).galley(pos, galley, p.text);
                if resp.clicked() {
                    self.selected = Some(i);
                }
                if resp.double_clicked() {
                    loaded = Some(entry.item.clone());
                }
                resp.on_hover_ui(|ui| {
                    ui.label(describe(&entry.item));
                    ui.label(RichText::new(status_label(entry.status)).color(color));
                });
            }
        });
        loaded
    }

    // ----- import / export

    fn open_dialog(&mut self, mode: FileMode) {
        self.dialog = Some(FileDialog { mode, focus: true, error: None });
    }

    fn dialog_ui(&mut self, ctx: &egui::Context, id: egui::Id, form: Option<&SendItem>) {
        let Some(dialog) = &mut self.dialog else { return };
        if let Some(path) = ctx.input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone())) {
            self.path = path.display().to_string();
            dialog.error = None;
        }
        let import = dialog.mode == FileMode::Import;
        let mut decision = None;
        let modal = egui::Modal::new(id.with("file")).show(ctx, |ui| {
            let p = theme::palette(ui);
            ui.set_width(560.0);
            ui.heading(if import { tr!("send_list.import_title") } else { tr!("send_list.export_title") });
            ui.add_space(6.0);
            ui.label(RichText::new(if import { tr!("send_list.import_note") } else { tr!("send_list.export_note") }).small().color(p.text_dim));
            ui.add_space(4.0);
            let hint = if cfg!(windows) { "D:\\data\\messages.jsonl" } else { "/home/me/messages.jsonl" };
            let edit = ui.add(egui::TextEdit::singleline(&mut self.path).desired_width(f32::INFINITY).hint_text(hint));
            if std::mem::take(&mut dialog.focus) {
                edit.request_focus();
            }
            if edit.changed() {
                dialog.error = None;
            }
            let path = clean_path(&self.path);
            let overwrite = !import && path.is_file();
            if overwrite {
                ui.label(RichText::new(tr!("send_list.exists")).small().color(p.warn));
            }
            if let Some(e) = &dialog.error {
                ui.label(RichText::new(e).color(p.err));
            }
            ui.separator();
            ui.horizontal(|ui| {
                let label = match (import, overwrite) {
                    (true, _) => tr!("send_list.import_ok"),
                    (false, false) => tr!("send_list.export_ok"),
                    (false, true) => tr!("send_list.overwrite"),
                };
                let ready = !path.as_os_str().is_empty();
                // Enter never overwrites: that takes the button.
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && ready && !overwrite;
                if widgets::primary(ui, label, ready).clicked() || enter {
                    decision = Some(true);
                }
                if ui.button(tr!("common.cancel")).clicked() {
                    decision = Some(false);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(tr!("send_list.drop_hint")).small().color(p.text_dim));
                });
            });
        });
        if modal.should_close() && decision.is_none() {
            decision = Some(false);
        }
        match decision {
            Some(true) => match if import { self.import(form) } else { self.export() } {
                Ok(text) => {
                    self.notice = Some(text);
                    self.dialog = None;
                }
                Err(e) => {
                    if let Some(d) = &mut self.dialog {
                        d.error = Some(format!("{e:#}"));
                    }
                }
            },
            Some(false) => self.dialog = None,
            None => {}
        }
    }

    /// Append the messages of the file; nothing is added when any is invalid.
    fn import(&mut self, form: Option<&SendItem>) -> Result<String> {
        let form = form.context(tr!("send_list.need_destination"))?;
        let path = clean_path(&self.path);
        let size = std::fs::metadata(&path).with_context(|| path.display().to_string())?.len();
        ensure!(size <= MAX_IMPORT_BYTES, tr!("send_list.too_large", mb = MAX_IMPORT_BYTES / 1_048_576));
        let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        let items = parse_items(&text, form)?;
        ensure!(!items.is_empty(), tr!("send_list.file_empty"));
        let n = items.len();
        self.entries.extend(items.into_iter().map(Entry::new));
        self.scroll_to_end = true;
        Ok(tr!("send_list.imported", n = n))
    }

    fn export(&self) -> Result<String> {
        let path = clean_path(&self.path);
        let text = format_items(self.entries.iter().map(|e| &e.item), is_jsonl(&path))?;
        std::fs::write(&path, content::to_os_newlines(&text).as_bytes()).with_context(|| path.display().to_string())?;
        Ok(tr!("send_list.exported", n = self.entries.len(), path = path.display()))
    }
}

/// Windows "Copy as path" puts quotes around the path.
fn clean_path(text: &str) -> PathBuf {
    PathBuf::from(text.trim().trim_matches('"'))
}

fn is_jsonl(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jsonl") || e.eq_ignore_ascii_case("ndjson"))
}

fn status_mark(status: Status, p: &theme::Palette) -> (&'static str, Color32) {
    match status {
        Status::New => ("·", p.text_dim),
        Status::Waiting => ("…", p.text_dim),
        Status::Sending => ("▶", p.warn),
        Status::Sent => ("✔", p.ok),
        Status::Failed => ("✖", p.err),
    }
}

fn status_label(status: Status) -> &'static str {
    match status {
        Status::New => tr!("send_list.status_new"),
        Status::Waiting => tr!("send_list.status_waiting"),
        Status::Sending => tr!("send_list.status_sending"),
        Status::Sent => tr!("send_list.status_sent"),
        Status::Failed => tr!("send_list.status_failed"),
    }
}

/// Destination and options of an item, for the row tooltip.
fn describe(item: &SendItem) -> String {
    let mut parts = vec![format!("{} {}", dest_label(item.destination.kind), item.destination.name)];
    match item.mode {
        SendMode::Publish => {
            parts.push(tr!("exchange.publish").into());
            if item.persistent {
                parts.push(tr!("exchange.persistent").into());
            }
        }
        SendMode::Request => parts.push(tr!("exchange.request").into()),
    }
    parts.push(encoding_label(item.encoding).into());
    if let Some(r) = &item.reply {
        parts.push(format!("{}: {} {}", tr!("exchange.listen_reply"), dest_label(r.kind), r.name));
    }
    parts.join(" · ")
}

// --------------------------------------------------------------------- file

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FileItem {
    destination: FileDest,
    #[serde(default)]
    mode: FileSendMode,
    #[serde(default = "yes")]
    persistent: bool,
    #[serde(default)]
    encoding: FileEncoding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply: Option<FileDest>,
    body: String,
}

fn yes() -> bool {
    true
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileDest {
    #[serde(rename = "type")]
    kind: FileDestKind,
    name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum FileDestKind {
    Queue,
    Topic,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
enum FileSendMode {
    #[default]
    Publish,
    Request,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
enum FileEncoding {
    #[default]
    SdtStream,
    Binary,
}

/// Line of a collector JSONL file (see `solace_engine::collect`).
#[derive(Deserialize)]
struct CollectedRow {
    #[serde(rename = "collector")]
    _collector: String,
    payload: String,
}

impl From<&Destination> for FileDest {
    fn from(d: &Destination) -> Self {
        let kind = match d.kind {
            DestKind::Queue => FileDestKind::Queue,
            DestKind::Topic => FileDestKind::Topic,
        };
        Self { kind, name: d.name.clone() }
    }
}

impl From<FileDest> for Destination {
    fn from(d: FileDest) -> Self {
        let kind = match d.kind {
            FileDestKind::Queue => DestKind::Queue,
            FileDestKind::Topic => DestKind::Topic,
        };
        Self { kind, name: d.name.trim().to_string() }
    }
}

impl From<&SendItem> for FileItem {
    fn from(i: &SendItem) -> Self {
        Self {
            destination: (&i.destination).into(),
            mode: match i.mode {
                SendMode::Publish => FileSendMode::Publish,
                SendMode::Request => FileSendMode::Request,
            },
            persistent: i.persistent,
            encoding: match i.encoding {
                PayloadEncoding::SdtStream => FileEncoding::SdtStream,
                PayloadEncoding::Binary => FileEncoding::Binary,
            },
            reply: i.reply.as_ref().map(Into::into),
            body: i.body.clone(),
        }
    }
}

impl From<FileItem> for SendItem {
    fn from(f: FileItem) -> Self {
        Self {
            destination: f.destination.into(),
            mode: match f.mode {
                FileSendMode::Publish => SendMode::Publish,
                FileSendMode::Request => SendMode::Request,
            },
            persistent: f.persistent,
            encoding: match f.encoding {
                FileEncoding::SdtStream => PayloadEncoding::SdtStream,
                FileEncoding::Binary => PayloadEncoding::Binary,
            },
            reply: f.reply.map(Destination::from).filter(|r| !r.name.is_empty()),
            body: f.body,
        }
    }
}

fn format_items<'a>(items: impl Iterator<Item = &'a SendItem>, jsonl: bool) -> Result<String> {
    let items = items.map(FileItem::from);
    if !jsonl {
        return Ok(serde_json::to_string_pretty(&items.collect::<Vec<_>>())? + "\n");
    }
    let mut out = String::new();
    for item in items {
        out.push_str(&serde_json::to_string(&item)?);
        out.push('\n');
    }
    Ok(out)
}

/// Read a JSON array, a single JSON value, or JSON Lines. Each element is
/// * an exported item: kept with its own destination and options;
/// * a collector row: its payload is the body;
/// * a string: its text is the body;
/// * any other JSON: the JSON text, as written, is the body.
///
/// All but the first take destination and options from `form`.
fn parse_items(text: &str, form: &SendItem) -> Result<Vec<SendItem>> {
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.starts_with('[') {
        if let Ok(values) = serde_json::from_str::<Vec<&RawValue>>(text) {
            return values
                .iter()
                .enumerate()
                .map(|(i, v)| parse_item(v.get(), form).with_context(|| tr!("send_list.bad_item", n = i + 1)))
                .collect();
        }
    }
    if serde_json::from_str::<&RawValue>(text).is_ok() {
        return Ok(vec![parse_item(text, form)?]);
    }
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(i, line)| parse_item(line.trim(), form).with_context(|| tr!("send_list.bad_line", n = i + 1)))
        .collect()
}

fn parse_item(json: &str, form: &SendItem) -> Result<SendItem> {
    serde_json::from_str::<&RawValue>(json)?;
    if let Ok(item) = serde_json::from_str::<FileItem>(json) {
        let item = SendItem::from(item);
        if item.destination.name.is_empty() {
            bail!(tr!("send_list.no_destination"));
        }
        return Ok(item);
    }
    let body = if let Ok(row) = serde_json::from_str::<CollectedRow>(json) {
        row.payload
    } else {
        serde_json::from_str::<String>(json).unwrap_or_else(|_| json.to_string())
    };
    Ok(SendItem { body, ..form.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, body: &str) -> SendItem {
        SendItem {
            destination: Destination::queue(name),
            mode: SendMode::Publish,
            persistent: true,
            encoding: PayloadEncoding::SdtStream,
            reply: None,
            body: body.into(),
        }
    }

    #[test]
    fn exported_items_read_back_unchanged() {
        let mut topic = item("a/b", "line 1\n\"한글\" ${TimeKey}");
        topic.destination = Destination::topic("a/b");
        topic.persistent = false;
        topic.encoding = PayloadEncoding::Binary;
        topic.reply = Some(Destination::queue("REPLY/Q"));
        let mut request = item("Q/2", "");
        request.mode = SendMode::Request;
        let items = vec![item("Q/1", "{\n  \"a\": 1\n}"), topic, request];
        let form = item("FORM", "");
        for jsonl in [false, true] {
            let text = format_items(items.iter(), jsonl).unwrap();
            assert_eq!(parse_items(&text, &form).unwrap(), items, "jsonl={jsonl}");
            let windows = format!("\u{feff}{}", text.replace('\n', "\r\n"));
            assert_eq!(parse_items(&windows, &form).unwrap(), items, "jsonl={jsonl}, BOM + CRLF");
        }
    }

    #[test]
    fn plain_messages_take_the_form_options() {
        let form = item("FORM", "ignored");
        let bodies = |text: &str| -> Vec<String> {
            let items = parse_items(text, &form).unwrap();
            assert!(items.iter().all(|i| i.destination == form.destination));
            items.into_iter().map(|i| i.body).collect()
        };
        // Numbers and spacing stay as written.
        let object = r#"{"price": 1.10, "id":12345678901234567890123}"#;
        assert_eq!(bodies(&format!("[{object}, \"text\", 7]")), [object, "text", "7"]);
        assert_eq!(bodies("{\"a\":1}\n\n{\"a\":2}\r\n"), ["{\"a\":1}", "{\"a\":2}"]);
        assert_eq!(bodies("{\n \"a\": 1\n}"), ["{\n \"a\": 1\n}"], "one object over several lines");
        assert_eq!(bodies("[1,2]\n[3,4]"), ["[1,2]", "[3,4]"], "lines that are arrays");
        let collected = r#"{"time":"t","timeMs":1,"msgId":3,"destination":"queue:Q","correlationId":null,"collector":"c","payload":"body"}"#;
        assert_eq!(bodies(collected), ["body"]);
        assert!(bodies("").is_empty());
    }

    #[test]
    fn bad_files_are_rejected() {
        let form = item("FORM", "");
        let e = format!("{:#}", parse_items("{\"a\":1}\nnot json\n", &form).unwrap_err());
        assert!(e.contains('2'), "names the line: {e}");
        assert!(parse_items(r#"[{"destination":{"type":"queue","name":" "},"body":"x"}]"#, &form).is_err(), "no destination");
    }

    #[test]
    fn import_and_export_files() {
        let path = std::env::temp_dir().join(format!("send-list-{}.json", std::process::id()));
        let mut list = SendList { path: format!("\"{}\"", path.display()), ..Default::default() };
        list.push(item("Q/1", "a"));
        list.push(item("Q/2", "b"));
        list.export().unwrap();
        list.import(Some(&item("FORM", ""))).unwrap();
        assert_eq!(list.items(&[0, 1]), list.items(&[2, 3]), "appended");
        std::fs::write(&path, "[1, oops").unwrap();
        assert!(list.import(Some(&item("FORM", ""))).is_err());
        assert_eq!(list.len(), 4, "a bad file adds nothing");
        let _ = std::fs::remove_file(path);
    }

    /// Enter imports; Enter does not overwrite an existing export file.
    #[test]
    fn dialogs_run_from_the_keyboard() {
        let path = std::env::temp_dir().join(format!("send-list-dialog-{}.jsonl", std::process::id()));
        std::fs::write(&path, "{\"a\":1}
{\"a\":2}
").unwrap();
        let mut list = SendList { path: path.display().to_string(), ..Default::default() };
        let ctx = egui::Context::default();
        let form = item("FORM", "");
        let frame = |list: &mut SendList, enter: bool| {
            let key = egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0))),
                events: enter.then_some(key).into_iter().collect(),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    list.ui(ui, egui::Id::new("list"), Some(&form), true, true);
                });
            });
        };
        for (mode, closes) in [(FileMode::Import, true), (FileMode::Export, false)] {
            list.open_dialog(mode);
            frame(&mut list, false);
            frame(&mut list, false);
            frame(&mut list, true);
            assert_eq!(list.dialog.is_none(), closes, "{mode:?}");
        }
        assert_eq!(list.len(), 2);
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("{\"a\":1}"), "file not replaced");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn placeholders_are_filled_on_send() {
        let ctx = SendContext {
            time_key: Some("TimeKey".into()),
            reply_timeout: Duration::from_secs(1),
            request_timeout: Duration::from_secs(2),
        };
        let Outgoing::Send(spec) = item("Q", "$[7]-${TimeKey}").outgoing(&ctx) else { panic!("publish") };
        assert!(spec.payload.starts_with("7-2") && !spec.payload.contains('$'), "{}", spec.payload);
        let mut request = item("Q", "$[7]-${TimeKey}");
        request.mode = SendMode::Request;
        let Outgoing::Request(spec) = request.outgoing(&ctx) else { panic!("request") };
        assert_eq!(spec.timeout, Duration::from_secs(2));
        assert!(spec.payload.starts_with("7-2") && !spec.payload.contains('$'), "{}", spec.payload);
    }

    #[test]
    fn removing_keeps_a_valid_selection() {
        let mut list = SendList::default();
        list.push(item("Q", "a"));
        list.push(item("Q", "b"));
        list.selected = Some(1);
        list.remove(1);
        assert_eq!(list.selected, Some(0));
        list.remove(0);
        assert_eq!(list.selected, None);
    }
}
