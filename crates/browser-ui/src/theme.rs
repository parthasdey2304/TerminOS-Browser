//! TerminOS Browser Design Tokens (from Stitch Design System `assets/858a886b084749939303b11e7860ffb0`).

use egui::{Color32, CornerRadius, Stroke, Visuals};

pub const BG_CANVAS: Color32 = Color32::from_rgb(6, 9, 19); // #060913
pub const BG_CHROME: Color32 = Color32::from_rgb(11, 16, 27); // #0b101b
pub const BG_SURFACE: Color32 = Color32::from_rgb(24, 27, 38); // #181b26
pub const BG_SURFACE_HIGH: Color32 = Color32::from_rgb(38, 42, 53); // #262a35
pub const BG_SURFACE_LOWEST: Color32 = Color32::from_rgb(10, 14, 24); // #0a0e18

pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(30, 41, 59); // #1e293b
pub const ACCENT_CYAN: Color32 = Color32::from_rgb(34, 211, 238); // #22d3ee
pub const ACCENT_TEAL: Color32 = Color32::from_rgb(79, 209, 197); // #4fd1c5
pub const ACCENT_VIOLET: Color32 = Color32::from_rgb(124, 58, 237); // #7c3aed
pub const ACCENT_EMERALD: Color32 = Color32::from_rgb(16, 185, 129); // #10b981
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11); // #f59e0b
pub const ACCENT_RED: Color32 = Color32::from_rgb(248, 113, 113); // #f87171

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(224, 226, 241); // #e0e2f1
pub const TEXT_MUTED: Color32 = Color32::from_rgb(187, 201, 205); // #bbc9cd
pub const TEXT_DIM: Color32 = Color32::from_rgb(133, 147, 151); // #859397

pub fn apply_terminos_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::dark();
    visuals.window_fill = BG_CHROME;
    visuals.panel_fill = BG_CANVAS;
    visuals.extreme_bg_color = BG_SURFACE_LOWEST;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.inactive.bg_fill = BG_SURFACE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_MUTED);
    visuals.widgets.hovered.bg_fill = BG_SURFACE_HIGH;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_CYAN);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.active.bg_fill = Color32::from_rgba_unmultiplied(34, 211, 238, 35);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT_CYAN);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, ACCENT_CYAN);
    visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(34, 211, 238, 55);
    visuals.selection.stroke = Stroke::new(1.0, ACCENT_CYAN);
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.window_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    ctx.set_visuals(visuals);
}
