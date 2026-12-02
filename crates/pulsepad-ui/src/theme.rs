//! Obsidian "vector studio" theme tokens and low-level paint helpers.
//!
//! Font note: JetBrains Mono is NOT embedded (no network / font file available);
//! the built-in egui monospace face is used for all technical text.
use egui::{
    epaint::StrokeKind, Color32, Context, CornerRadius, FontFamily, FontId, Frame, Margin, Painter,
    Pos2, Rect, Stroke, TextStyle, Vec2,
};

pub const DEFAULT_WINDOW: Vec2 = Vec2::new(1120.0, 700.0);
pub const MIN_WINDOW: Vec2 = Vec2::new(960.0, 600.0);
pub const GRID_SPACING: f32 = 14.0;
pub const LEFT_WING_W: f32 = 225.0;
pub const RIGHT_WING_W: f32 = 245.0;

/// `#060709` matte obsidian canvas.
pub const CANVAS: Color32 = Color32::from_rgb(0x06, 0x07, 0x09);
/// `#090a0e` module surface.
pub const MODULE_A: Color32 = Color32::from_rgb(0x09, 0x0a, 0x0e);
/// `#0d0f14` raised module surface.
pub const MODULE_B: Color32 = Color32::from_rgb(0x0d, 0x0f, 0x14);
/// `#1b1e26` 1px structural hairline.
pub const BORDER: Color32 = Color32::from_rgb(0x1b, 0x1e, 0x26);
/// `#cf924c` warm hardware amber (primary signal accent).
pub const AMBER: Color32 = Color32::from_rgb(0xcf, 0x92, 0x4c);
/// `#f0be82` bright amber (peaks).
pub const AMBER_BRIGHT: Color32 = Color32::from_rgb(0xf0, 0xbe, 0x82);
pub const TEXT: Color32 = Color32::from_rgb(0xa4, 0xa9, 0xb6);
pub const TEXT_DIM: Color32 = Color32::from_rgb(0x5d, 0x62, 0x6f);
/// Inactive graphite used for idle outlines.
/// Control labels: between `TEXT_DIM` and `TEXT`, readable on module surfaces.
pub const LABEL: Color32 = Color32::from_rgb(0x82, 0x87, 0x94);
pub const GRAPHITE: Color32 = Color32::from_rgb(0x3a, 0x3f, 0x4b);
/// Neutral label colour for module headers / brand / static readouts (never amber).
pub const HEADER_TEXT: Color32 = TEXT_DIM;
/// Idle slider fill (graphite); amber only while a value is being dragged.
pub const SLIDER_FILL: Color32 = Color32::from_rgb(0x1c, 0x1f, 0x27);
/// Neutral (non-amber) warning style for the udev banner.
pub const WARN_TEXT: Color32 = Color32::from_rgb(0xd6, 0xd9, 0xe2);
pub const DANGER: Color32 = Color32::from_rgb(0xc2, 0x4d, 0x44);

/// `rgba(255,255,255,0.075)` dot colour.
pub fn grid_dot() -> Color32 {
    Color32::from_white_alpha((0.075f32 * 255.0).round() as u8)
}

/// `rgba(207,146,76,0.14)` active fill.
pub fn amber_fill() -> Color32 {
    Color32::from_rgba_unmultiplied(0xcf, 0x92, 0x4c, (0.14f32 * 255.0).round() as u8)
}

pub fn amber_alpha(a: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(0xcf, 0x92, 0x4c, (a.clamp(0.0, 1.0) * 255.0).round() as u8)
}

pub fn hairline() -> Stroke {
    Stroke::new(1.0, BORDER)
}

/// Frame for a module surface (hairline border, no rounding beyond 2px).
pub fn module_frame(raised: bool) -> Frame {
    Frame::new()
        .fill(if raised { MODULE_B } else { MODULE_A })
        .stroke(hairline())
        .corner_radius(CornerRadius::same(2))
        .inner_margin(Margin::same(8))
}

/// Stroke-less module frame for edge-docked panels (a stroke would push the right/bottom
/// panels past the window edge; panels draw their own separator line instead).
pub fn panel_frame() -> Frame {
    module_frame(false).stroke(Stroke::NONE)
}

pub fn apply(ctx: &Context) {
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::new(9.5, FontFamily::Monospace)),
            (TextStyle::Body, FontId::new(11.0, FontFamily::Monospace)),
            (TextStyle::Button, FontId::new(11.0, FontFamily::Monospace)),
            (
                TextStyle::Monospace,
                FontId::new(11.0, FontFamily::Monospace),
            ),
            (TextStyle::Heading, FontId::new(13.0, FontFamily::Monospace)),
        ]
        .into();
        let v = &mut style.visuals;
        v.dark_mode = true;
        v.panel_fill = CANVAS;
        v.window_fill = MODULE_B;
        v.window_stroke = hairline();
        v.extreme_bg_color = CANVAS;
        v.faint_bg_color = MODULE_A;
        v.override_text_color = Some(TEXT);
        v.selection.bg_fill = amber_fill();
        v.selection.stroke = Stroke::new(1.0, TEXT);
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::same(2);
            w.bg_stroke = hairline();
        }
        v.widgets.inactive.bg_fill = MODULE_B;
        v.widgets.inactive.weak_bg_fill = MODULE_B;
        v.widgets.hovered.bg_fill = Color32::from_rgb(0x15, 0x18, 0x20);
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x15, 0x18, 0x20);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, TEXT_DIM);
        v.widgets.active.bg_fill = amber_fill();
        v.widgets.active.weak_bg_fill = amber_fill();
        v.widgets.active.bg_stroke = Stroke::new(1.0, AMBER_BRIGHT);
        style.spacing.item_spacing = Vec2::new(6.0, 4.0);
        style.spacing.button_padding = Vec2::new(6.0, 2.0);
    });
}

/// Grid dot positions inside `rect`, anchored at `rect.min` with `spacing` pitch.
pub fn grid_points(rect: Rect, spacing: f32) -> Vec<Pos2> {
    let mut pts = Vec::new();
    if spacing <= 0.0 {
        return pts;
    }
    let cols = (rect.width() / spacing).ceil() as i32;
    let rows = (rect.height() / spacing).ceil() as i32;
    for r in 0..rows.max(0) {
        for c in 0..cols.max(0) {
            pts.push(Pos2::new(
                rect.min.x + (c as f32 + 0.5) * spacing,
                rect.min.y + (r as f32 + 0.5) * spacing,
            ));
        }
    }
    pts
}

/// Radial micro-dot engineering grid (1px radius dots every `spacing` px).
pub fn paint_dotted_grid(painter: &Painter, rect: Rect, spacing: f32) {
    let clip = painter.clip_rect().intersect(rect);
    let dot = grid_dot();
    for p in grid_points(rect, spacing) {
        if clip.contains(p) {
            painter.circle_filled(p, 1.0, dot);
        }
    }
}

pub fn paint_border(painter: &Painter, rect: Rect) {
    painter.rect_stroke(rect, CornerRadius::same(2), hairline(), StrokeKind::Inside);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_tokens_are_exact() {
        assert_eq!(CANVAS, Color32::from_rgb(6, 7, 9));
        assert_eq!(AMBER, Color32::from_rgb(0xcf, 0x92, 0x4c));
        assert_eq!(AMBER_BRIGHT, Color32::from_rgb(0xf0, 0xbe, 0x82));
        assert_eq!(BORDER, Color32::from_rgb(0x1b, 0x1e, 0x26));
        assert_eq!(DEFAULT_WINDOW, Vec2::new(1120.0, 700.0));
        assert_eq!(MIN_WINDOW, Vec2::new(960.0, 600.0));
    }

    #[test]
    fn amber_is_reserved_for_live_state() {
        for neutral in [
            HEADER_TEXT,
            SLIDER_FILL,
            WARN_TEXT,
            TEXT,
            TEXT_DIM,
            GRAPHITE,
        ] {
            assert_ne!(neutral, AMBER);
            assert_ne!(neutral, AMBER_BRIGHT);
        }
        let ctx = Context::default();
        apply(&ctx);
        let v = ctx.global_style().visuals.clone();
        assert_ne!(v.widgets.hovered.bg_stroke.color, AMBER);
        assert_ne!(v.widgets.hovered.bg_stroke.color, AMBER_BRIGHT);
        assert_ne!(v.widgets.inactive.bg_stroke.color, AMBER);
        assert_ne!(v.selection.stroke.color, AMBER);
        assert_ne!(v.selection.stroke.color, AMBER_BRIGHT);
    }

    #[test]
    fn grid_pitch_is_14px() {
        let pts = grid_points(
            Rect::from_min_size(Pos2::ZERO, Vec2::new(28.0, 14.0)),
            GRID_SPACING,
        );
        assert_eq!(pts.len(), 2);
        assert_eq!(pts[1].x - pts[0].x, 14.0);
    }
}
