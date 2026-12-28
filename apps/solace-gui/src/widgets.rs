//! Reusable UI building blocks. Views compose these instead of styling
//! widgets ad hoc, which keeps the look consistent across modes.

use eframe::egui::{self, Color32, Response, RichText, Ui};

use crate::theme;
use solace_i18n::tr;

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
    keep_on_row(ui, icon_text_width(ui, text));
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

const SEGMENT_GAP: f32 = 2.0;

/// In a wrapping row, start the next row when `width` does not fit any more.
pub fn keep_on_row(ui: &mut Ui, width: f32) {
    let at_start = ui.cursor().left() <= ui.max_rect().left() + 1.0;
    if ui.layout().main_wrap() && !at_start && ui.available_size_before_wrap().x < width {
        ui.end_row();
    }
}

/// Width of a button with this text.
fn button_width(ui: &Ui, text: &str) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text = ui.fonts(|f| f.layout_no_wrap(text.to_owned(), font, Color32::WHITE).size().x);
    text + 2.0 * ui.spacing().button_padding.x
}

/// Room for a check box or combo box with this text.
pub fn icon_text_width(ui: &Ui, text: &str) -> f32 {
    button_width(ui, text) + ui.spacing().icon_width + ui.spacing().icon_spacing
}

/// Arrow keys on a focused divider (Tab reaches it): the change in points.
pub fn arrow_resize(ui: &Ui, divider: &Response, less: egui::Key, more: egui::Key) -> f32 {
    if !divider.has_focus() {
        return 0.0;
    }
    // Keep the arrows from moving the focus.
    let filter = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
    ui.memory_mut(|m| m.set_focus_lock_filter(divider.id, filter));
    let steps = ui.input(|i| i.num_presses(more) as f32 - i.num_presses(less) as f32);
    steps * RESIZE_STEP
}

const RESIZE_STEP: f32 = 10.0;

/// Lowest width of a queue / topic field.
const FIELD_MIN_W: f32 = 120.0;

/// Single-line queue / topic field for a toolbar; its right edge can be dragged
/// (or moved with the arrow keys). The chosen width is saved under `id`. The
/// field stays on its row with `after` points left for the button behind it.
pub fn resizable_field(ui: &mut Ui, id: egui::Id, enabled: bool, default_width: f32, after: f32, text: &mut String, hint: &str) -> Response {
    let margin = egui::Margin::symmetric(4, 2);
    let extra = margin.sum().x + after;
    let row = ui.max_rect().width() - extra;
    // Depends on the items before only, so a drag never moves the field.
    keep_on_row(ui, default_width.min(row) + extra);
    let max = (ui.available_size_before_wrap().x - extra).max(FIELD_MIN_W);
    let mut width = ui.data_mut(|d| d.get_persisted::<f32>(id)).unwrap_or(default_width).clamp(FIELD_MIN_W, max);

    let grip_id = id.with("grip");
    if let Some(grip) = ui.ctx().read_response(grip_id) {
        let mut wanted = width + arrow_resize(ui, &grip, egui::Key::ArrowLeft, egui::Key::ArrowRight);
        if let Some(pointer) = grip.interact_pointer_pos().filter(|_| grip.dragged()) {
            wanted += pointer.x - grip.rect.center().x;
        }
        if wanted != width {
            width = wanted.clamp(FIELD_MIN_W, max);
            ui.data_mut(|d| d.insert_persisted(id, width));
        }
    }

    let edit = egui::TextEdit::singleline(text).margin(margin).desired_width(width).hint_text(hint);
    let response = ui.add_enabled(enabled, edit);

    // The grip lies in the gap behind the field and takes no space itself.
    let x = response.rect.right() + GRIP_W / 2.0;
    let rect = egui::Rect::from_x_y_ranges(x - GRIP_W / 2.0..=x + GRIP_W / 2.0, response.rect.y_range());
    let grip = ui
        .interact(rect, grip_id, egui::Sense::drag())
        .on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal)
        .on_hover_text(tr!("common.resize_width"));
    grip.widget_info(|| egui::WidgetInfo::slider(true, f64::from(width), tr!("common.resize_width")));
    ui.painter().vline(x, rect.y_range().shrink(3.0), divider_stroke(ui, &grip));
    response
}

/// Width of the grip: the gap between two toolbar items.
const GRIP_W: f32 = theme::GAP;

/// Line of a divider: dim, brighter on hover, accent with keyboard focus.
pub fn divider_stroke(ui: &Ui, divider: &Response) -> egui::Stroke {
    let v = ui.visuals();
    if divider.has_focus() {
        egui::Stroke::new(2.0_f32, theme::palette(ui).accent)
    } else if divider.dragged() {
        v.widgets.active.fg_stroke
    } else if divider.hovered() {
        v.widgets.hovered.fg_stroke
    } else {
        egui::Stroke::new(1.0_f32, theme::palette(ui).text_dim)
    }
}

/// Segmented control: one selectable button per option.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    let width = options.iter().map(|(_, label)| button_width(ui, label) + SEGMENT_GAP).sum();
    keep_on_row(ui, width);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = SEGMENT_GAP;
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
    keep_on_row(ui, icon_text_width(ui, text));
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
