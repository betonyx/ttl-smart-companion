//! Operate-mode dark neutral visual theme and semantic color tokens (SRS 5.2).

use egui::{Color32, CornerRadius, Stroke, Visuals};

/// Primary canvas surface (`#121418`).
pub const CANVAS_BG: Color32 = Color32::from_rgb(0x12, 0x14, 0x18);
/// Secondary panel / toolbar surface (`#1A1D24`).
pub const PANEL_BG: Color32 = Color32::from_rgb(0x1A, 0x1D, 0x24);
/// Subtle elevated widget surface (`#222630`).
pub const ELEVATED_BG: Color32 = Color32::from_rgb(0x22, 0x26, 0x30);
/// Hairline border stroke (`#2A303D`).
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x2A, 0x30, 0x3D);

/// High-contrast primary text (`#F0F2F5`, >12:1 on `#121418`).
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xF0, 0xF2, 0xF5);
/// Muted secondary text (`#9AA4B2`).
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x9A, 0xA4, 0xB2);

/// Semantic accent for Gifts (`#FFD60A`).
pub const ACCENT_GIFT: Color32 = Color32::from_rgb(0xFF, 0xD6, 0x0A);
/// Semantic accent for Alerts / Critical / Recording (`#FF453A`).
pub const ACCENT_ALERT: Color32 = Color32::from_rgb(0xFF, 0x45, 0x3A);
/// Semantic accent for Healthy / VIP / Follow (`#30D158`).
pub const ACCENT_SUCCESS: Color32 = Color32::from_rgb(0x30, 0xD1, 0x58);
/// Semantic accent for Replay / Info / Primary action (`#38BDF8`).
pub const ACCENT_INFO: Color32 = Color32::from_rgb(0x38, 0xBD, 0xF8);
/// Semantic accent for Warnings / Degraded mode (`#FF9F0A`).
pub const ACCENT_WARN: Color32 = Color32::from_rgb(0xFF, 0x9F, 0x0A);
/// Semantic accent for Synthetic events (`#A78BFA`).
pub const ACCENT_SYNTHETIC: Color32 = Color32::from_rgb(0xA7, 0x8B, 0xFA);

/// Applies the restrained Operate-mode dark theme to `egui::Context`.
pub fn apply_operate_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = CANVAS_BG;
    visuals.window_fill = PANEL_BG;
    visuals.extreme_bg_color = Color32::from_rgb(0x0D, 0x0F, 0x13);
    visuals.faint_bg_color = ELEVATED_BG;

    visuals.widgets.noninteractive.bg_fill = PANEL_BG;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);

    visuals.widgets.inactive.bg_fill = ELEVATED_BG;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(4);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x2C, 0x32, 0x40);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT_INFO);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(4);

    visuals.widgets.active.bg_fill = Color32::from_rgb(0x1E, 0x3A, 0x52);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_INFO);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.active.corner_radius = CornerRadius::same(4);

    visuals.selection.bg_fill = Color32::from_rgb(0x1E, 0x3A, 0x52);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_INFO);

    ctx.set_visuals(visuals);
}

/// Pure black VR-HUD canvas background (`#000000`, SRS Section 5.2).
pub const VR_HUD_BG: Color32 = Color32::BLACK;
/// Elevated dark borderless tile surface in VR-HUD (`#0A0A0A`).
pub const VR_HUD_SURFACE: Color32 = Color32::from_rgb(0x0A, 0x0A, 0x0A);
/// High-contrast pure white text (`#FFFFFF`, 21:1 contrast on `#000000`).
pub const VR_HUD_TEXT: Color32 = Color32::WHITE;
/// High-contrast border stroke for VR-HUD hit targets (`#525866`).
pub const VR_HUD_BORDER: Color32 = Color32::from_rgb(0x52, 0x58, 0x66);

/// Minimum logical hit target size for VR laser-pointer / hand-raycast usability (`56x56 px`).
pub const VR_HUD_MIN_TARGET: f32 = 56.0;
/// Minimum spacing gap between VR-HUD controls (`12 px`).
pub const VR_HUD_GAP: f32 = 12.0;
/// Body typography size in VR-HUD Mode (`20 pt`).
pub const VR_HUD_BODY_PT: f32 = 20.0;
/// Alert banner typography size in VR-HUD Mode (`26 pt`).
pub const VR_HUD_ALERT_PT: f32 = 26.0;

/// Applies the pure-black, >=12:1 contrast VR-HUD visual theme to `egui::Context` (SRS 5.2).
pub fn apply_vr_hud_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = VR_HUD_BG;
    visuals.window_fill = VR_HUD_BG;
    visuals.extreme_bg_color = VR_HUD_BG;
    visuals.faint_bg_color = VR_HUD_SURFACE;

    visuals.widgets.noninteractive.bg_fill = VR_HUD_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.5_f32, VR_HUD_BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.5_f32, VR_HUD_TEXT);

    visuals.widgets.inactive.bg_fill = Color32::from_rgb(0x14, 0x16, 0x1A);
    visuals.widgets.inactive.bg_stroke = Stroke::new(2.0_f32, VR_HUD_BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(2.0_f32, VR_HUD_TEXT);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x1F, 0x26, 0x33);
    visuals.widgets.hovered.bg_stroke = Stroke::new(2.5_f32, ACCENT_INFO);
    visuals.widgets.hovered.fg_stroke = Stroke::new(2.0_f32, VR_HUD_TEXT);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = Color32::from_rgb(0x1E, 0x3A, 0x52);
    visuals.widgets.active.bg_stroke = Stroke::new(2.5_f32, ACCENT_GIFT);
    visuals.widgets.active.fg_stroke = Stroke::new(2.0_f32, VR_HUD_TEXT);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    ctx.set_visuals(visuals);
}
