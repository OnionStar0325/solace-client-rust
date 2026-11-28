//! Queue picker backed by SEMP v2 (loaded on a background thread).

use std::sync::Arc;

use crossbeam_channel::{bounded, Receiver};
use eframe::egui::{self, RichText, Sense, TextStyle};
use solace_core::ConnectionInfo;
use solace_engine::{Connector, Notify, QueueInfo};

use crate::{theme, widgets};
use solace_i18n::tr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueTarget {
    SendDestination,
    ConsumeQueue,
    BrowseQueue,
}

pub struct QueueListDialog {
    id: egui::Id,
    open: bool,
    target: QueueTarget,
    loading: Option<Receiver<Result<Vec<QueueInfo>, String>>>,
    queues: Vec<QueueInfo>,
    error: Option<String>,
    filter: String,
}

impl QueueListDialog {
    pub fn new(id: egui::Id) -> Self {
        Self {
            id,
            open: false,
            target: QueueTarget::SendDestination,
            loading: None,
            queues: Vec::new(),
            error: None,
            filter: String::new(),
        }
    }

    pub fn open(&mut self, target: QueueTarget, connector: Arc<dyn Connector>, info: ConnectionInfo, notify: Notify) {
        self.open = true;
        self.target = target;
        if self.loading.is_some() {
            return;
        }
        let (tx, rx) = bounded(1);
        self.loading = Some(rx);
        self.error = None;
        std::thread::spawn(move || {
            let result = connector.list_queues(&info).map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
            notify();
        });
    }

    /// Returns the picked queue name.
    pub fn show(&mut self, ctx: &egui::Context, title: &str) -> Option<(QueueTarget, String)> {
        if let Some(rx) = &self.loading {
            if let Ok(result) = rx.try_recv() {
                match result {
                    Ok(q) => self.queues = q,
                    Err(e) => self.error = Some(e),
                }
                self.loading = None;
            }
        }
        if !self.open {
            return None;
        }

        let mut open = self.open;
        let mut picked = None;
        egui::Window::new(tr!("queues.title", title = title))
            .id(self.id)
            .open(&mut open)
            .collapsible(false)
            .default_size([520.0, 460.0])
            .show(ctx, |ui| {
                let p = theme::palette(ui);
                widgets::toolbar(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .desired_width(theme::FIELD_W)
                            .hint_text(tr!("queues.filter_hint")),
                    );
                    if self.loading.is_some() {
                        ui.spinner();
                    }
                });
                if let Some(e) = &self.error {
                    ui.label(RichText::new(e).color(p.err));
                }
                let needle = self.filter.trim().to_lowercase();
                let rows: Vec<&QueueInfo> = self
                    .queues
                    .iter()
                    .filter(|q| q.queue_name.to_lowercase().contains(&needle))
                    .collect();
                ui.label(RichText::new(tr!("queues.count", shown = rows.len(), total = self.queues.len())).small().color(p.text_dim));
                let row_h = ui.text_style_height(&TextStyle::Monospace) + 6.0;
                egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, row_h, rows.len(), |ui, range| {
                    for q in &rows[range] {
                        let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), row_h), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(rect, 2.0, p.surface);
                        }
                        let mono = TextStyle::Monospace.resolve(ui.style());
                        let y = rect.center().y;
                        let painter = ui.painter().with_clip_rect(rect);
                        painter.text(egui::pos2(rect.left() + 6.0, y), egui::Align2::LEFT_CENTER, &q.queue_name, mono.clone(), p.text);
                        let right = format!("{}  {}", q.access_type, q.permission);
                        painter.text(egui::pos2(rect.right() - 6.0, y), egui::Align2::RIGHT_CENTER, right, mono, p.text_dim);
                        if resp.double_clicked() {
                            picked = Some((self.target, q.queue_name.clone()));
                        }
                    }
                });
            });
        self.open = open && picked.is_none();
        picked
    }
}
