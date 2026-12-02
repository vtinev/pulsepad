//! Small reusable vector-studio widgets. All return `Some(new_value)` only on user change.
use crate::theme::*;
use egui::{
    epaint::StrokeKind, Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke,
    Ui, Vec2,
};

pub fn caption(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).size(9.5).color(TEXT_DIM));
}

/// Module header: dim caption plus bay/section number.
pub fn module_header(ui: &mut Ui, title: &str) {
    module_header_with(ui, title, |_| {});
}

/// Module header with extra widgets right-aligned on the title line.
pub fn module_header_with(ui: &mut Ui, title: &str, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(title.to_uppercase())
                .size(10.0)
                .color(HEADER_TEXT),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
    let r = ui.available_rect_before_wrap();
    ui.painter()
        .hline(r.x_range(), ui.cursor().top(), hairline());
    ui.add_space(3.0);
}

pub fn led(ui: &mut Ui, on: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
    let c = rect.center();
    if on {
        ui.painter().circle_filled(c, 5.0, amber_alpha(0.25));
        ui.painter().circle_filled(c, 3.0, AMBER_BRIGHT);
    } else {
        ui.painter()
            .circle_stroke(c, 3.0, Stroke::new(1.0, GRAPHITE));
    }
}

/// Flat toggle chip; amber only when on.
pub fn chip(ui: &mut Ui, text: &str, on: bool) -> egui::Response {
    let galley_color = if on { AMBER_BRIGHT } else { TEXT };
    let btn = egui::Button::new(RichText::new(text).color(galley_color))
        .fill(if on { amber_fill() } else { MODULE_B })
        .stroke(Stroke::new(1.0, if on { AMBER } else { BORDER }));
    ui.add(btn)
}

/// Compact horizontal parameter slider: label, bar, value text. Drag or click to set.
pub fn param_slider(
    ui: &mut Ui,
    label: &str,
    value: f32,
    range: (f32, f32),
    unit: &str,
    decimals: usize,
) -> Option<f32> {
    let (lo, hi) = range;
    let desired = Vec2::new(
        (ui.available_width() - 1.0).floor().clamp(60.0, 400.0),
        18.0,
    );
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click_and_drag());
    let span = (hi - lo).max(f32::EPSILON);
    let t = ((value - lo) / span).clamp(0.0, 1.0);
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), MODULE_A);
    let mut fill = rect;
    fill.set_width(rect.width() * t);
    let dragging = resp.dragged();
    p.rect_filled(
        fill,
        CornerRadius::same(2),
        if dragging {
            amber_alpha(0.22)
        } else {
            SLIDER_FILL
        },
    );
    p.rect_stroke(rect, CornerRadius::same(2), hairline(), StrokeKind::Inside);
    // Value marker: short ticks on the top and bottom edges, never through the text.
    let mark = Stroke::new(
        1.5,
        if dragging {
            AMBER
        } else if resp.hovered() {
            TEXT
        } else {
            TEXT_DIM
        },
    );
    let mx = fill.right().clamp(rect.left() + 1.0, rect.right() - 1.0);
    p.line_segment(
        [Pos2::new(mx, rect.top()), Pos2::new(mx, rect.top() + 3.0)],
        mark,
    );
    p.line_segment(
        [
            Pos2::new(mx, rect.bottom() - 3.0),
            Pos2::new(mx, rect.bottom()),
        ],
        mark,
    );
    p.text(
        rect.left_center() + Vec2::new(5.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        FontId::monospace(10.0),
        LABEL,
    );
    p.text(
        rect.right_center() - Vec2::new(5.0, 0.0),
        Align2::RIGHT_CENTER,
        format!("{value:.decimals$}{unit}"),
        FontId::monospace(10.0),
        TEXT,
    );
    if (resp.dragged() || resp.clicked()) && resp.interact_pointer_pos().is_some() {
        let x = resp
            .interact_pointer_pos()
            .map(|p| p.x)
            .unwrap_or(rect.left());
        let nt = ((x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        let nv = lo + nt * span;
        if (nv - value).abs() > f32::EPSILON {
            return Some(nv);
        }
    }
    None
}

/// Vertical 0..1 bar (trigger pull / meter) with optional hatched zone `[start, 1]`.
pub fn hbar(ui: &mut Ui, rect: Rect, level: f32, hatch_from: Option<f32>, color: Color32) {
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(1), MODULE_A);
    if let Some(h) = hatch_from {
        let x0 = rect.left() + rect.width() * h.clamp(0.0, 1.0);
        let mut x = x0;
        while x < rect.right() {
            p.line_segment(
                [
                    egui::pos2(x, rect.bottom()),
                    egui::pos2((x + 5.0).min(rect.right()), rect.top()),
                ],
                Stroke::new(1.0, GRAPHITE),
            );
            x += 5.0;
        }
    }
    let mut f = rect;
    f.set_width(rect.width() * level.clamp(0.0, 1.0));
    p.rect_filled(f, CornerRadius::same(1), color);
    p.rect_stroke(rect, CornerRadius::same(1), hairline(), StrokeKind::Inside);
}

/// Combo box returning the picked index.
pub fn pick<T: PartialEq + Copy>(
    ui: &mut Ui,
    id: &str,
    current: T,
    options: &[(T, &str)],
) -> Option<T> {
    let mut picked = None;
    let text = options
        .iter()
        .find(|(v, _)| *v == current)
        .map(|(_, n)| *n)
        .unwrap_or("-");
    egui::ComboBox::from_id_salt(id)
        .selected_text(text)
        .width(0.0)
        .show_ui(ui, |ui| {
            for (v, n) in options {
                if ui.selectable_label(*v == current, *n).clicked() && *v != current {
                    picked = Some(*v);
                }
            }
        });
    picked
}
