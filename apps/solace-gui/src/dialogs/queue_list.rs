//! Queue picker backed by SEMP v2 (loaded on a background thread).
//!
//! The list itself is one paged request. Consumer counts cost one SEMP
//! request per queue, so they are only fetched on demand ("Count
//! consumers"), for the queues the filter currently shows.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Local};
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

/// Where the list came from (reused for counting consumers).
struct Source {
    connector: Arc<dyn Connector>,
    info: ConnectionInfo,
    notify: Notify,
}

pub struct QueueListDialog {
    id: egui::Id,
    open: bool,
    target: QueueTarget,
    source: Option<Source>,
    loading: Option<Receiver<Result<Vec<QueueInfo>, String>>>,
    counting: Option<Receiver<Result<Vec<QueueInfo>, String>>>,
    queues: Vec<QueueInfo>,
    /// Queues whose consumers were counted (a `None` count then means failed).
    counted: HashSet<String>,
    counted_at: Option<DateTime<Local>>,
    error: Option<String>,
    filter: String,
    /// Count consumers as soon as the list arrives (screenshots).
    auto_count: bool,
}

impl QueueListDialog {
    pub fn new(id: egui::Id) -> Self {
        Self {
            id,
            open: false,
            target: QueueTarget::SendDestination,
            source: None,
            loading: None,
            counting: None,
            queues: Vec::new(),
            counted: HashSet::new(),
            counted_at: None,
            error: None,
            filter: String::new(),
            auto_count: false,
        }
    }

    /// Screenshot helper: count consumers once loaded, show names matching
    /// `filter`.
    pub fn count_when_loaded(&mut self, filter: String) {
        self.auto_count = true;
        self.filter = filter;
    }

    pub fn open(&mut self, target: QueueTarget, connector: Arc<dyn Connector>, info: ConnectionInfo, notify: Notify) {
        self.open = true;
        self.target = target;
        self.source = Some(Source { connector: connector.clone(), info: info.clone(), notify: notify.clone() });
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

    /// Count consumers / browsers of `names` on a background thread.
    fn count(&mut self, names: Vec<String>) {
        let Some(src) = &self.source else { return };
        let (connector, info, notify) = (src.connector.clone(), src.info.clone(), src.notify.clone());
        let (tx, rx) = bounded(1);
        self.counting = Some(rx);
        self.error = None;
        std::thread::spawn(move || {
            let mut queues: Vec<QueueInfo> =
                names.into_iter().map(|queue_name| QueueInfo { queue_name, ..Default::default() }).collect();
            let result = connector.count_consumers(&info, &mut queues).map(|()| queues).map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
            notify();
        });
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.loading {
            if let Ok(result) = rx.try_recv() {
                match result {
                    Ok(q) => {
                        self.queues = q;
                        self.counted.clear();
                        self.counted_at = None;
                        if std::mem::take(&mut self.auto_count) {
                            self.loading = None;
                            let names = self.queues.iter().map(|q| q.queue_name.clone()).collect();
                            self.count(names);
                            return;
                        }
                    }
                    Err(e) => self.error = Some(e),
                }
                self.loading = None;
            }
        }
        if let Some(rx) = &self.counting {
            if let Ok(result) = rx.try_recv() {
                match result {
                    Ok(counted) => self.merge_counts(counted),
                    Err(e) => self.error = Some(e),
                }
                self.counting = None;
            }
        }
    }

    fn merge_counts(&mut self, counted: Vec<QueueInfo>) {
        for c in counted {
            if let Some(q) = self.queues.iter_mut().find(|q| q.queue_name == c.queue_name) {
                q.consumers = c.consumers;
                q.browsers = c.browsers;
            }
            self.counted.insert(c.queue_name);
        }
        self.counted_at = Some(Local::now());
    }

    /// Returns the picked queue name.
    pub fn show(&mut self, ctx: &egui::Context, title: &str) -> Option<(QueueTarget, String)> {
        self.poll();
        if !self.open {
            return None;
        }

        let mut open = self.open;
        let mut picked = None;
        let mut count = None;
        egui::Window::new(tr!("queues.title", title = title))
            .id(self.id)
            .open(&mut open)
            .collapsible(false)
            .default_size([560.0, 460.0])
            .show(ctx, |ui| {
                let p = theme::palette(ui);
                let name_filter = solace_core::NameFilter::new(&self.filter);
                let rows: Vec<&QueueInfo> = self
                    .queues
                    .iter()
                    .filter(|q| name_filter.matches(&q.queue_name))
                    .collect();
                widgets::toolbar(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.filter)
                            .desired_width(theme::FIELD_W)
                            .hint_text(tr!("queues.filter_hint")),
                    )
                    .on_hover_text(tr!("queues.filter_hover"));
                    let idle = self.loading.is_none() && self.counting.is_none();
                    if widgets::button(ui, tr!("queues.count_consumers"), idle && !rows.is_empty())
                        .on_hover_text(tr!("queues.count_consumers_hover", n = rows.len()))
                        .clicked()
                    {
                        count = Some(rows.iter().map(|q| q.queue_name.clone()).collect::<Vec<_>>());
                    }
                    if !idle {
                        ui.spinner();
                    }
                });
                if let Some(e) = &self.error {
                    ui.label(RichText::new(e).color(p.err));
                }
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(tr!("queues.count", shown = rows.len(), total = self.queues.len()))
                            .small()
                            .color(p.text_dim),
                    );
                    if let Some(at) = self.counted_at {
                        ui.label(
                            RichText::new(tr!(
                                "queues.counted_at",
                                time = at.format("%H:%M:%S"),
                                n = self.counted.len()
                            ))
                            .small()
                            .color(p.text_dim),
                        );
                    }
                });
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
                        let right = match consumer_text(q, self.counted.contains(&q.queue_name)) {
                            Some(c) => format!("{c}  ·  {}  {}", q.access_type, q.permission),
                            None => format!("{}  {}", q.access_type, q.permission),
                        };
                        painter.text(egui::pos2(rect.right() - 6.0, y), egui::Align2::RIGHT_CENTER, right, mono, p.text_dim);
                        if resp.double_clicked() {
                            picked = Some((self.target, q.queue_name.clone()));
                        }
                    }
                });
            });
        if let Some(names) = count {
            self.count(names);
        }
        self.open = open && picked.is_none();
        picked
    }
}

/// "consumers N" (+ browsers when bound), "consumers ?" when counting
/// failed, nothing when not counted.
fn consumer_text(q: &QueueInfo, counted: bool) -> Option<String> {
    match (q.consumers, q.browsers) {
        (Some(c), Some(b)) if b > 0 => Some(tr!("queues.consumers_browsers", consumers = c, browsers = b)),
        (Some(c), _) => Some(tr!("queues.consumers", n = c)),
        (None, _) if counted => Some(tr!("queues.consumers_unknown").to_string()),
        (None, _) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use solace_engine::backend::MockConnector;

    /// The list arrives without counts; "Count consumers" fills them in for
    /// the requested queues only.
    #[test]
    fn counts_only_on_demand() {
        let connector: Arc<dyn Connector> = Arc::new(MockConnector::isolated());
        let mut d = QueueListDialog::new(egui::Id::new("q"));
        d.open(QueueTarget::BrowseQueue, connector, ConnectionInfo::default(), Arc::new(|| {}));
        let wait = |d: &mut QueueListDialog| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while (d.loading.is_some() || d.counting.is_some()) && std::time::Instant::now() < deadline {
                d.poll();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        wait(&mut d);
        assert!(d.queues.len() >= 3);
        assert!(d.queues.iter().all(|q| q.consumers.is_none()), "no counts without asking");
        assert!(consumer_text(&d.queues[0], false).is_none());

        d.count(vec!["DEV/QUEUE".into()]);
        wait(&mut d);
        let dev = d.queues.iter().find(|q| q.queue_name == "DEV/QUEUE").unwrap();
        assert_eq!((dev.consumers, dev.browsers), (Some(0), Some(0)));
        assert!(d.queues.iter().filter(|q| q.queue_name != "DEV/QUEUE").all(|q| q.consumers.is_none()));
        assert_eq!(d.counted.len(), 1);
        assert!(d.counted_at.is_some());
        let failed = QueueInfo { queue_name: "X".into(), ..Default::default() };
        assert!(consumer_text(&failed, true).is_some_and(|t| t.contains('?')));
    }
}
