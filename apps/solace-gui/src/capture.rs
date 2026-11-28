//! Self-screenshot for docs and visual checks.
//!
//! `SOLACE_GUI_SCREENSHOT=out.bmp` (optionally `SOLACE_GUI_SCREENSHOT_AFTER=3`
//! seconds) renders, saves the window as a BMP through egui's own viewport
//! screenshot and quits. OS screen capture tools often grab only a blank
//! frame from GPU swap chains, so this path is the reliable one.

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use eframe::egui::{self, ColorImage};

pub struct Capture {
    path: PathBuf,
    at: Instant,
    requested: bool,
}

impl Capture {
    pub fn from_env() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("SOLACE_GUI_SCREENSHOT")?);
        let secs = std::env::var("SOLACE_GUI_SCREENSHOT_AFTER").ok().and_then(|s| s.parse().ok()).unwrap_or(3);
        Some(Self { path, at: Instant::now() + Duration::from_secs(secs), requested: false })
    }

    pub fn tick(&mut self, ctx: &egui::Context) {
        let image = ctx.input(|i| {
            i.raw.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            match write_bmp(&self.path, &image) {
                Ok(()) => tracing::info!(path = %self.path.display(), "screenshot saved"),
                Err(e) => tracing::error!(error = %e, "screenshot failed"),
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if !self.requested && Instant::now() >= self.at {
            self.requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

/// 24-bit uncompressed BMP (no extra dependency).
fn write_bmp(path: &std::path::Path, img: &ColorImage) -> std::io::Result<()> {
    let [w, h] = img.size;
    let row = (w * 3).div_ceil(4) * 4;
    let data_len = row * h;
    let mut out = Vec::with_capacity(54 + data_len);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for y in (0..h).rev() {
        let start = out.len();
        for x in 0..w {
            let c = img.pixels[y * w + x];
            out.extend_from_slice(&[c.b(), c.g(), c.r()]);
        }
        out.resize(start + row, 0);
    }
    std::fs::File::create(path)?.write_all(&out)
}
