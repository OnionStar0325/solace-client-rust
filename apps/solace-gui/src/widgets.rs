//! Reusable UI building blocks. Views compose these instead of styling
//! widgets ad hoc, which keeps the look consistent across modes.

use eframe::egui::{self, Color32, Response, RichText, Ui};

use crate::theme;

/// A toolbar strip: surface background, horizontal, wraps on narrow windows.
pub fn toolbar<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = theme::palette(ui);
    egui::Frame::new()
        .fill(p.surface)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = theme::GAP;
                add(ui)
            })
            .inner
        })
        .inner
}

/// Dim caption in front of a control.
pub fn caption(ui: &mut Ui, text: &str) -> Response {
    ui.label(RichText::new(text).color(theme::palette(ui).text_dim))
}

/// Colored dot followed by a label.
pub fn status(ui: &mut Ui, color: Color32, text: &str) -> Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(RichText::new("●").color(color));
        ui.label(RichText::new(text).color(color))
    })
    .inner
}

/// Small monospace tag such as `SENT` / `MSG`.
pub fn tag(text: &str, color: Color32) -> RichText {
    RichText::new(text).monospace().strong().color(color)
}

/// Segmented control: one selectable button per option.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (opt, label) in options {
            if ui.selectable_label(*value == *opt, *label).clicked() && *value != *opt {
                *value = *opt;
                changed = true;
            }
        }
    });
    changed
}

/// Accent-filled button for the primary action of a view.
pub fn primary(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    let p = theme::palette(ui);
    let button = egui::Button::new(RichText::new(text).strong().color(p.accent_text)).fill(p.accent);
    ui.add_enabled(enabled, button)
}

pub fn button(ui: &mut Ui, text: &str, enabled: bool) -> Response {
    ui.add_enabled(enabled, egui::Button::new(text))
}

/// Checkbox bound to an atomic flag shared with worker threads.
pub fn atomic_checkbox(ui: &mut Ui, flag: &std::sync::atomic::AtomicBool, text: &str) -> Response {
    use std::sync::atomic::Ordering;
    let mut v = flag.load(Ordering::Relaxed);
    let r = ui.checkbox(&mut v, text);
    if r.changed() {
        flag.store(v, Ordering::Relaxed);
    }
    r
}

/// Centered placeholder for empty areas.
pub fn empty_state(ui: &mut Ui, title: &str, hint: &str) {
    let p = theme::palette(ui);
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.3);
        ui.label(RichText::new(title).heading().color(p.text_dim));
        ui.label(RichText::new(hint).color(p.text_dim));
    });
}
