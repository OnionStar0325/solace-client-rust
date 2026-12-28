//! Design tokens. Every view takes colors and sizes from here, so all tabs
//! and modes look the same; nothing else hard-codes a color.

use eframe::egui::{self, Color32, FontFamily, FontId, TextStyle, Visuals};
use solace_engine::{ConnState, FlowState, RecordKind};

pub const ROW_PAD: f32 = 6.0;
pub const GAP: f32 = 8.0;
pub const FIELD_W: f32 = 260.0;
pub const FIELD_W_SHORT: f32 = 160.0;
/// Queue / topic fields of the toolbars.
pub const QUEUE_W: f32 = 520.0;
pub const QUEUE_W_SHORT: f32 = 320.0;
/// Room for the "…" button behind such a field.
pub const PICK_W: f32 = 48.0;
pub const LIST_HEADER_W: f32 = 340.0;

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub surface: Color32,
    pub border: Color32,
    pub control: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub err: Color32,
    pub sent: Color32,
    pub reply: Color32,
    pub recv: Color32,
    pub browse: Color32,
    pub highlight: Color32,
}

pub const DARK: Palette = Palette {
    bg: Color32::from_rgb(0x15, 0x17, 0x1c),
    panel: Color32::from_rgb(0x1c, 0x1f, 0x26),
    surface: Color32::from_rgb(0x24, 0x28, 0x31),
    border: Color32::from_rgb(0x34, 0x39, 0x45),
    control: Color32::from_rgb(0x30, 0x35, 0x41),
    text: Color32::from_rgb(0xe3, 0xe6, 0xec),
    text_dim: Color32::from_rgb(0x8c, 0x93, 0xa3),
    accent: Color32::from_rgb(0x00, 0xc8, 0x95),
    accent_text: Color32::from_rgb(0x0b, 0x1a, 0x15),
    ok: Color32::from_rgb(0x3d, 0xd6, 0x8c),
    warn: Color32::from_rgb(0xf2, 0xb8, 0x4b),
    err: Color32::from_rgb(0xff, 0x6b, 0x6b),
    sent: Color32::from_rgb(0x6c, 0xa8, 0xff),
    reply: Color32::from_rgb(0x3d, 0xd6, 0x8c),
    recv: Color32::from_rgb(0xc3, 0x93, 0xff),
    browse: Color32::from_rgb(0x4f, 0xd1, 0xd9),
    highlight: Color32::from_rgba_premultiplied(0x80, 0x6a, 0x00, 0x80),
};

pub const LIGHT: Palette = Palette {
    bg: Color32::from_rgb(0xff, 0xff, 0xff),
    panel: Color32::from_rgb(0xf4, 0xf6, 0xf9),
    surface: Color32::from_rgb(0xe9, 0xed, 0xf2),
    border: Color32::from_rgb(0xcf, 0xd5, 0xde),
    control: Color32::from_rgb(0xdc, 0xe1, 0xe9),
    text: Color32::from_rgb(0x1d, 0x23, 0x2c),
    text_dim: Color32::from_rgb(0x5f, 0x68, 0x78),
    accent: Color32::from_rgb(0x00, 0x8f, 0x6b),
    accent_text: Color32::WHITE,
    ok: Color32::from_rgb(0x1a, 0x8f, 0x55),
    warn: Color32::from_rgb(0xb7, 0x79, 0x00),
    err: Color32::from_rgb(0xd0, 0x31, 0x31),
    sent: Color32::from_rgb(0x1f, 0x63, 0xd1),
    reply: Color32::from_rgb(0x1a, 0x8f, 0x55),
    recv: Color32::from_rgb(0x7b, 0x3f, 0xc9),
    browse: Color32::from_rgb(0x00, 0x7f, 0x8a),
    highlight: Color32::from_rgba_premultiplied(0xff, 0xd8, 0x4d, 0xa0),
};

pub fn palette(ui: &egui::Ui) -> &'static Palette {
    palette_for(ui.visuals().dark_mode)
}

pub fn palette_for(dark: bool) -> &'static Palette {
    if dark {
        &DARK
    } else {
        &LIGHT
    }
}

/// Colors for `dark` / light, text sizes from the font settings.
pub fn apply(ctx: &egui::Context, dark: bool, fonts: &crate::fonts::FontSettings) {
    let p = palette_for(dark);
    let mut style = (*ctx.style()).clone();
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = p.panel;
    v.window_fill = p.panel;
    v.extreme_bg_color = p.bg;
    v.faint_bg_color = p.surface;
    v.override_text_color = Some(p.text);
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = p.accent.gamma_multiply(0.35);
    v.selection.stroke.color = p.text;
    v.widgets.noninteractive.bg_stroke.color = p.border;
    v.widgets.inactive.weak_bg_fill = p.control;
    v.widgets.inactive.bg_fill = p.control;
    style.visuals = v;

    style.spacing.item_spacing = egui::vec2(GAP, ROW_PAD);
    style.spacing.button_padding = egui::vec2(10.0, 4.0);
    style.spacing.interact_size.y = 24.0;
    // Heading / small keep their ratio to the body size (18 / 14 / 11.5 by default).
    let ui = fonts.ui_size;
    style.text_styles = [
        (TextStyle::Heading, FontId::new(ui * 18.0 / 14.0, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(ui, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(ui, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(ui * 11.5 / 14.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(fonts.mono_size, FontFamily::Monospace)),
    ]
    .into();
    // Pin the theme to the app's choice instead of following the OS
    // (egui's default `System`), and give both theme slots the same style:
    // `set_style` alone only fills the active slot, so an OS theme reported
    // after the first frame switched egui to the other slot's default colors
    // under our panel fills (mixed dark / light on first start).
    ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
    let style = std::sync::Arc::new(style);
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style);
}

pub fn record_color(p: &Palette, kind: RecordKind) -> Color32 {
    match kind {
        RecordKind::Sent => p.sent,
        RecordKind::Reply => p.reply,
        RecordKind::Received => p.recv,
        RecordKind::Browsed => p.browse,
        RecordKind::Info => p.text_dim,
        RecordKind::Error => p.err,
    }
}

pub fn conn_color(p: &Palette, state: &ConnState) -> Color32 {
    match state {
        ConnState::Connected => p.ok,
        ConnState::Connecting | ConnState::Reconnecting => p.warn,
        ConnState::Disconnected(_) | ConnState::Failed(_) => p.err,
    }
}

pub fn flow_color(p: &Palette, state: &FlowState) -> Color32 {
    match state {
        FlowState::Running => p.ok,
        FlowState::Starting | FlowState::Paused => p.warn,
        FlowState::Failed(_) => p.err,
        FlowState::Idle => p.text_dim,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The OS theme arrives with the first frames' input; it must not
    /// replace the app's colors (first start showed dark panels with
    /// light widgets when the OS theme differed).
    #[test]
    fn os_theme_does_not_override_the_app_theme() {
        let fonts = crate::fonts::FontSettings::default();
        for dark in [true, false] {
            for os in [egui::Theme::Dark, egui::Theme::Light] {
                let ctx = egui::Context::default();
                apply(&ctx, dark, &fonts);
                let input = egui::RawInput { system_theme: Some(os), ..Default::default() };
                let _ = ctx.run(input, |_| {});
                let v = ctx.style().visuals.clone();
                assert_eq!(v.dark_mode, dark, "app dark={dark}, OS {os:?}");
                assert_eq!(v.panel_fill, palette_for(dark).panel, "app dark={dark}, OS {os:?}");
            }
        }
    }
}
