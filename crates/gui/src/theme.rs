//! Look and feel: a dark, low-glare theme for a living-room PC, with role colours shared by the
//! room view, meters and legend.

use atmosify_core::Role;
use eframe::egui::{self, Color32, Stroke, Theme, Visuals};

pub const ACCENT: Color32 = Color32::from_rgb(0x4f, 0xc3, 0xc7);
pub const ACCENT_DIM: Color32 = Color32::from_rgb(0x1f, 0x4f, 0x52);
pub const WARN: Color32 = Color32::from_rgb(0xe8, 0xb0, 0x4a);
pub const ERROR: Color32 = Color32::from_rgb(0xe8, 0x5c, 0x5c);
pub const MODIFIED: Color32 = Color32::from_rgb(0xf0, 0xa8, 0x3c);
pub const MUTED: Color32 = Color32::from_gray(120);
pub const EAR: Color32 = Color32::from_rgb(0x8f, 0xa8, 0xc8);
pub const HEIGHT: Color32 = Color32::from_rgb(0xb6, 0x8c, 0xe0);
pub const A_COLOR: Color32 = Color32::from_rgb(0xc8, 0xc8, 0xc8);

pub fn role_color(r: Role) -> Color32 {
    match r {
        Role::Low => Color32::from_rgb(0xa0, 0x70, 0x40),
        Role::Direct => Color32::from_rgb(0x4f, 0xc3, 0xc7),
        Role::Air => Color32::from_rgb(0xf0, 0xe0, 0x80),
        Role::Ambience => Color32::from_rgb(0x70, 0xc0, 0x70),
        Role::Mirror => Color32::from_rgb(0xe0, 0x80, 0xb0),
        Role::Lfe => Color32::from_rgb(0xe0, 0x50, 0x50),
        Role::Matrix => Color32::from_rgb(0xe0, 0x98, 0x40),
        Role::Pad => Color32::from_rgb(0x9a, 0x8c, 0xf0),
        Role::Residual => Color32::from_gray(150),
    }
}

/// Colour of a layer group (stems, or the DSP-only groups).
pub fn group_color(g: &str) -> Color32 {
    match g {
        "vocals" => Color32::from_rgb(0xf2, 0x7a, 0x9a),
        "drums" => Color32::from_rgb(0xf0, 0xb4, 0x50),
        "bass" => Color32::from_rgb(0xc0, 0x80, 0x50),
        "other" => Color32::from_rgb(0x4f, 0xc3, 0xc7),
        "guitar" => Color32::from_rgb(0x80, 0xd0, 0x70),
        "piano" => Color32::from_rgb(0x9a, 0x8c, 0xf0),
        "residual" => Color32::from_gray(150),
        "direct" => role_color(Role::Direct),
        "ambience" => role_color(Role::Ambience),
        "low" => role_color(Role::Low),
        "air" => role_color(Role::Air),
        "mirror" => Color32::from_rgb(0xc0, 0x60, 0xe8),
        "lfe" => role_color(Role::Lfe),
        _ => role_color(Role::Matrix),
    }
}

pub fn role_name(r: Role) -> &'static str {
    match r {
        Role::Low => "low (pinned)",
        Role::Direct => "direct",
        Role::Air => "air > 8 kHz",
        Role::Ambience => "ambience",
        Role::Mirror => "mirror",
        Role::Lfe => "LFE",
        Role::Matrix => "matrix",
        Role::Pad => "pads (sustained)",
        Role::Residual => "residual",
    }
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_theme(Theme::Dark);
    let mut v = Visuals::dark();
    v.selection.bg_fill = ACCENT_DIM;
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v.panel_fill = Color32::from_gray(22);
    v.window_fill = Color32::from_gray(26);
    v.extreme_bg_color = Color32::from_gray(14);
    v.faint_bg_color = Color32::from_gray(30);
    v.widgets.inactive.bg_fill = Color32::from_gray(44);
    v.widgets.inactive.weak_bg_fill = Color32::from_gray(38);
    v.widgets.hovered.bg_fill = Color32::from_gray(58);
    v.widgets.active.bg_fill = ACCENT_DIM;
    v.slider_trailing_fill = true;
    ctx.set_visuals_of(Theme::Dark, v);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 5.0);
        s.spacing.slider_width = 150.0;
        s.spacing.button_padding = egui::vec2(8.0, 3.0);
    });
}

/// Colour of a section label on the timeline.
pub fn section_color(l: &atmosify_core::SectionLabel) -> Color32 {
    use atmosify_core::SectionLabel::*;
    match l {
        Intro => Color32::from_rgb(0x5a, 0x7a, 0xb0),
        Verse => Color32::from_rgb(0x3f, 0xa8, 0xa0),
        PreChorus => Color32::from_rgb(0xc8, 0xa0, 0x40),
        Chorus => Color32::from_rgb(0xd0, 0x5a, 0x9a),
        Bridge => Color32::from_rgb(0x90, 0x6c, 0xd8),
        Solo => Color32::from_rgb(0x6c, 0xb8, 0x50),
        Breakdown => Color32::from_rgb(0x58, 0x88, 0x98),
        Build => Color32::from_rgb(0xe0, 0x80, 0x38),
        Drop => Color32::from_rgb(0xe0, 0x48, 0x48),
        Outro => Color32::from_rgb(0x60, 0x6c, 0x90),
        Other(_) => Color32::from_gray(120),
    }
}
