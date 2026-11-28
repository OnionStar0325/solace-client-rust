//! Background search over a [`SearchPlan`]: in-memory records are matched
//! directly, spooled ones by a sequential scan of the segment files. Hits are
//! streamed in ascending `seq` order; a new query cancels the old run.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crossbeam_channel::{unbounded, Receiver};
use eframe::egui;
use solace_core::SearchQuery;
use solace_engine::spool;

use super::store::{SearchItem, SearchPlan};

pub enum SearchMsg {
    Hits(Vec<u64>),
    Progress { done: usize },
    Done,
    Error(String),
}

pub struct SearchRun {
    cancel: Arc<AtomicBool>,
    pub rx: Receiver<SearchMsg>,
    pub total: usize,
    pub done: usize,
}

impl Drop for SearchRun {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn start(plan: SearchPlan, query: SearchQuery, ctx: egui::Context) -> SearchRun {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = unbounded();
    let total = plan.items.len();
    let stop = cancel.clone();
    let spawned = std::thread::Builder::new().name("log-search".into()).spawn(move || {
        let send = |m: SearchMsg| {
            let _ = tx.send(m);
            ctx.request_repaint();
        };
        let mut done = 0usize;
        let mut hits = Vec::new();
        let mut i = 0;
        while i < plan.items.len() {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            match &plan.items[i] {
                SearchItem::Mem(seq, r) => {
                    if query.matches(r.content.as_bytes()) {
                        hits.push(*seq);
                    }
                    i += 1;
                    done += 1;
                    if hits.len() >= 1024 || done.is_multiple_of(4096) {
                        send(SearchMsg::Hits(std::mem::take(&mut hits)));
                        send(SearchMsg::Progress { done });
                    }
                }
                SearchItem::File(_) => {
                    // Group the consecutive file targets into one sequential scan.
                    let end = plan.items[i..]
                        .iter()
                        .position(|x| matches!(x, SearchItem::Mem(..)))
                        .map_or(plan.items.len(), |p| i + p);
                    let targets: Vec<spool::ScanTarget> = plan.items[i..end]
                        .iter()
                        .filter_map(|x| match x {
                            SearchItem::File(t) => Some(*t),
                            SearchItem::Mem(..) => None,
                        })
                        .collect();
                    send(SearchMsg::Hits(std::mem::take(&mut hits)));
                    let base = done;
                    let Some(files) = plan.files.as_ref() else {
                        send(SearchMsg::Error(solace_i18n::tr!("log.spool_unavailable").into()));
                        return;
                    };
                    let result = spool::scan(files, &targets, &query, &stop, &mut |batch, scanned| {
                        send(SearchMsg::Hits(batch));
                        send(SearchMsg::Progress { done: base + scanned });
                    });
                    if let Err(e) = result {
                        send(SearchMsg::Error(solace_i18n::tr!("log.spool_search_failed", error = e)));
                        return;
                    }
                    done = base + targets.len();
                    i = end;
                }
            }
        }
        send(SearchMsg::Hits(hits));
        send(SearchMsg::Progress { done });
        send(SearchMsg::Done);
    });
    if let Err(e) = spawned {
        tracing::error!(error = %e, "cannot spawn search thread");
    }
    SearchRun { cancel, rx, total, done: 0 }
}
