//! Precision CAD controller blueprint: normalized vector geometry, pure hit-testing and painting.
//!
//! All geometry lives in a normalized `0..1 x 0..1` space whose aspect is [`ASPECT`] (520:250).
//! Circle radii and polygon offsets are expressed in "height units" so shapes stay isotropic.
use crate::theme::*;
use egui::{
    epaint::StrokeKind, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Sense, Shape as EShape,
    Stroke, Ui, Vec2,
};
use pulsepad_core::{ControlId, ControllerKind, ControllerSnapshot};

pub const ASPECT: f32 = 520.0 / 250.0;

#[derive(Clone, Debug)]
pub enum Shape {
    /// Normalized centre, radius in height units.
    Circle { c: Pos2, r: f32 },
    /// Normalized corners.
    Rect { min: Pos2, max: Pos2 },
    /// Normalized closed polygon.
    Poly(Vec<Pos2>),
}

impl Shape {
    pub fn center(&self) -> Pos2 {
        match self {
            Shape::Circle { c, .. } => *c,
            Shape::Rect { min, max } => Pos2::new((min.x + max.x) * 0.5, (min.y + max.y) * 0.5),
            Shape::Poly(p) => {
                let n = p.len().max(1) as f32;
                Pos2::new(
                    p.iter().map(|q| q.x).sum::<f32>() / n,
                    p.iter().map(|q| q.y).sum::<f32>() / n,
                )
            }
        }
    }

    /// `p` is a normalized point.
    pub fn contains(&self, p: Pos2) -> bool {
        match self {
            Shape::Circle { c, r } => {
                let dx = (p.x - c.x) * ASPECT;
                let dy = p.y - c.y;
                dx * dx + dy * dy <= r * r
            }
            Shape::Rect { min, max } => {
                p.x >= min.x && p.x <= max.x && p.y >= min.y && p.y <= max.y
            }
            Shape::Poly(poly) => point_in_polygon(poly, p),
        }
    }
}

pub fn point_in_polygon(poly: &[Pos2], p: Pos2) -> bool {
    let mut inside = false;
    let mut j = poly.len().wrapping_sub(1);
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub shell: Vec<Pos2>,
    pub seams: Vec<Vec<Pos2>>,
    pub slits: Vec<[Pos2; 2]>,
    /// Touchpad polygon (normalized), if the pad has one.
    pub touchpad: Option<Vec<Pos2>>,
    /// Hit/paint order: first match wins in hit-testing.
    pub controls: Vec<(ControlId, Shape)>,
}

fn n(x: f32, y: f32) -> Pos2 {
    Pos2::new(x, y)
}

/// Offset a normalized point by `(dx, dy)` height units.
fn off(c: Pos2, dx: f32, dy: f32) -> Pos2 {
    Pos2::new(c.x + dx / ASPECT, c.y + dy)
}

fn bezier(p0: Pos2, p1: Pos2, p2: Pos2, p3: Pos2, steps: usize) -> Vec<Pos2> {
    (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let u = 1.0 - t;
            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            Pos2::new(
                w[0] * p0.x + w[1] * p1.x + w[2] * p2.x + w[3] * p3.x,
                w[0] * p0.y + w[1] * p1.y + w[2] * p2.y + w[3] * p3.y,
            )
        })
        .collect()
}

fn mirror(p: &[Pos2]) -> Vec<Pos2> {
    p.iter().rev().map(|q| Pos2::new(1.0 - q.x, q.y)).collect()
}

fn rect_c(c: Pos2, hw: f32, hh: f32) -> Shape {
    Shape::Rect {
        min: n(c.x - hw / ASPECT, c.y - hh),
        max: n(c.x + hw / ASPECT, c.y + hh),
    }
}

/// Wedge pointing in unit direction `(dx, dy)` from `c`, in height units.
fn wedge(c: Pos2, dx: f32, dy: f32) -> Shape {
    // canonical "up" wedge (x = sideways, y negative = outward)
    let canon = [
        (-0.035f32, -0.03f32),
        (0.035, -0.03),
        (0.065, -0.14),
        (-0.065, -0.14),
    ];
    let pts = canon
        .iter()
        .map(|&(x, y)| off(c, -dy * x - dx * y, dx * x - dy * y))
        .collect();
    Shape::Poly(pts)
}

fn face_cluster(c: Pos2, d: f32, r: f32) -> Vec<(ControlId, Shape)> {
    vec![
        (
            ControlId::Cross,
            Shape::Circle {
                c: off(c, 0.0, d),
                r,
            },
        ),
        (
            ControlId::Circle,
            Shape::Circle {
                c: off(c, d, 0.0),
                r,
            },
        ),
        (
            ControlId::Square,
            Shape::Circle {
                c: off(c, -d, 0.0),
                r,
            },
        ),
        (
            ControlId::Triangle,
            Shape::Circle {
                c: off(c, 0.0, -d),
                r,
            },
        ),
    ]
}

fn dpad(c: Pos2) -> Vec<(ControlId, Shape)> {
    vec![
        (ControlId::DpadUp, wedge(c, 0.0, -1.0)),
        (ControlId::DpadDown, wedge(c, 0.0, 1.0)),
        (ControlId::DpadLeft, wedge(c, -1.0, 0.0)),
        (ControlId::DpadRight, wedge(c, 1.0, 0.0)),
    ]
}

fn sticks(l: Pos2, r: Pos2) -> Vec<(ControlId, Shape)> {
    vec![
        (ControlId::LeftStickX, Shape::Circle { c: l, r: 0.11 }),
        (ControlId::RightStickX, Shape::Circle { c: r, r: 0.11 }),
    ]
}

fn shoulders(
    l_x: (f32, f32),
    r_x: (f32, f32),
    l1_y: (f32, f32),
    l2_y: (f32, f32),
) -> Vec<(ControlId, Shape)> {
    let m = |x: (f32, f32), y: (f32, f32)| Shape::Rect {
        min: n(x.0, y.0),
        max: n(x.1, y.1),
    };
    vec![
        (ControlId::L1, m(l_x, l1_y)),
        (ControlId::R1, m(r_x, l1_y)),
        (ControlId::L2, m(l_x, l2_y)),
        (ControlId::R2, m(r_x, l2_y)),
    ]
}

fn dualsense_layout(ds4: bool) -> Layout {
    let left = [
        bezier(n(0.5, 0.10), n(0.30, 0.085), n(0.2, 0.09), n(0.15, 0.13), 8),
        bezier(
            n(0.15, 0.13),
            n(0.06, 0.2),
            n(0.04, 0.45),
            n(0.07, 0.75),
            10,
        ),
        bezier(n(0.07, 0.75), n(0.09, 0.95), n(0.2, 0.98), n(0.25, 0.88), 8),
        bezier(n(0.25, 0.88), n(0.3, 0.80), n(0.4, 0.78), n(0.5, 0.80), 8),
    ]
    .concat();
    let mut shell = left.clone();
    shell.extend(mirror(&left));
    let seam_top = bezier(
        n(0.17, 0.17),
        n(0.35, 0.135),
        n(0.65, 0.135),
        n(0.83, 0.17),
        16,
    );
    let seam_l = bezier(n(0.17, 0.17), n(0.11, 0.4), n(0.12, 0.6), n(0.14, 0.8), 10);
    let seam_r: Vec<Pos2> = seam_l.iter().map(|p| n(1.0 - p.x, p.y)).collect();
    let tp = if ds4 {
        vec![n(0.40, 0.12), n(0.60, 0.12), n(0.585, 0.40), n(0.415, 0.40)]
    } else {
        vec![n(0.405, 0.13), n(0.595, 0.13), n(0.58, 0.37), n(0.42, 0.37)]
    };
    let face_c = n(388.0 / 520.0, 0.348);
    let mut controls = vec![];
    controls.extend(face_cluster(face_c, 0.12, 0.055));
    controls.extend(dpad(n(1.0 - 388.0 / 520.0, 0.348)));
    controls.extend(sticks(n(0.37, 0.70), n(0.63, 0.70)));
    let ps = Shape::Circle {
        c: n(0.5, 0.56),
        r: 0.03,
    };
    controls.push((ControlId::Ps, ps));
    if !ds4 {
        controls.push((
            ControlId::Mute,
            Shape::Circle {
                c: n(0.5, 0.66),
                r: 0.022,
            },
        ));
    }
    controls.push((ControlId::Create, rect_c(n(0.345, 0.19), 0.09, 0.03)));
    controls.push((ControlId::Options, rect_c(n(0.655, 0.19), 0.09, 0.03)));
    controls.push((ControlId::Touch1X, Shape::Poly(tp.clone())));
    controls.extend(shoulders(
        (0.17, 0.31),
        (0.69, 0.83),
        (0.055, 0.115),
        (0.0, 0.05),
    ));
    Layout {
        shell,
        seams: vec![seam_top, seam_l, seam_r],
        slits: if ds4 {
            vec![[n(0.5, 0.085), n(0.5, 0.11)]]
        } else {
            vec![
                [n(0.395, 0.14), n(0.395, 0.36)],
                [n(0.605, 0.14), n(0.605, 0.36)],
            ]
        },
        touchpad: Some(tp),
        controls,
    }
}

/// Offset-stick pad (Xbox / Switch Pro): left stick upper-left, d-pad lower-left, right stick lower-right.
fn offset_stick_layout(pro: bool) -> Layout {
    let top = if pro { 0.12 } else { 0.10 };
    let left = [
        bezier(
            n(0.5, top),
            n(0.35, top - 0.02),
            n(0.22, top),
            n(0.16, top + 0.05),
            8,
        ),
        bezier(
            n(0.16, top + 0.05),
            n(0.06, 0.2),
            n(0.04, 0.5),
            n(0.07, 0.75),
            10,
        ),
        bezier(
            n(0.07, 0.75),
            n(0.09, 0.97),
            n(0.22, 0.98),
            n(0.28, 0.85),
            8,
        ),
        bezier(n(0.28, 0.85), n(0.33, 0.76), n(0.42, 0.74), n(0.5, 0.76), 8),
    ]
    .concat();
    let mut shell = left.clone();
    shell.extend(mirror(&left));
    let face_c = n(0.74, 0.34);
    let mut controls = vec![];
    controls.extend(face_cluster(face_c, 0.12, 0.055));
    controls.extend(dpad(n(0.38, 0.64)));
    controls.extend(sticks(n(0.26, 0.34), n(0.62, 0.64)));
    controls.push((
        ControlId::Ps,
        Shape::Circle {
            c: n(0.5, 0.2),
            r: 0.04,
        },
    ));
    controls.push((
        ControlId::Create,
        Shape::Circle {
            c: n(0.43, 0.36),
            r: 0.025,
        },
    ));
    controls.push((
        ControlId::Options,
        Shape::Circle {
            c: n(0.57, 0.36),
            r: 0.025,
        },
    ));
    controls.extend(shoulders(
        (0.15, 0.30),
        (0.70, 0.85),
        (0.05, 0.11),
        (0.0, 0.04),
    ));
    Layout {
        shell,
        seams: vec![bezier(
            n(0.2, 0.15),
            n(0.4, 0.12),
            n(0.6, 0.12),
            n(0.8, 0.15),
            12,
        )],
        slits: vec![],
        touchpad: None,
        controls,
    }
}

pub fn layout(kind: ControllerKind) -> Layout {
    match kind {
        ControllerKind::DualSense | ControllerKind::DualSenseEdge => dualsense_layout(false),
        ControllerKind::DualShock4 => dualsense_layout(true),
        ControllerKind::Xbox | ControllerKind::Generic => offset_stick_layout(false),
        ControllerKind::SwitchPro => offset_stick_layout(true),
    }
}

/// Largest rect of aspect [`ASPECT`] centred in `avail`.
pub fn fit_rect(avail: Rect) -> Rect {
    let (w, h) = (avail.width().max(1.0), avail.height().max(1.0));
    let (fw, fh) = if w / h > ASPECT {
        (h * ASPECT, h)
    } else {
        (w, w / ASPECT)
    };
    Rect::from_center_size(avail.center(), Vec2::new(fw, fh))
}

fn to_px(r: Rect, p: Pos2) -> Pos2 {
    Pos2::new(r.min.x + p.x * r.width(), r.min.y + p.y * r.height())
}

/// Pure hit-test: which physical control (if any) lies under `pos` when the blueprint is fitted into `rect`.
pub fn hit_test_control(kind: ControllerKind, rect: Rect, pos: Pos2) -> Option<ControlId> {
    let r = fit_rect(rect);
    if !r.contains(pos) {
        return None;
    }
    let p = Pos2::new(
        (pos.x - r.min.x) / r.width(),
        (pos.y - r.min.y) / r.height(),
    );
    layout(kind)
        .controls
        .into_iter()
        .find(|(_, s)| s.contains(p))
        .map(|(id, _)| id)
}

/// Activity `0..1` of a control in a snapshot (drives highlight / callouts).
pub fn control_level(s: &ControllerSnapshot, id: ControlId) -> f32 {
    use ControlId::*;
    match id {
        LeftStickX | LeftStickY | L3 => {
            s.lx.abs()
                .max(s.ly.abs())
                .max(if s.button(L3) { 1.0 } else { 0.0 })
        }
        RightStickX | RightStickY | R3 => {
            s.rx.abs()
                .max(s.ry.abs())
                .max(if s.button(R3) { 1.0 } else { 0.0 })
        }
        L2 => s.l2,
        R2 => s.r2,
        Touch1X | Touch1Y => f32::from(s.touch[0].active),
        Touch2X | Touch2Y => f32::from(s.touch[1].active),
        GyroPitch => s.imu.pitch.abs(),
        GyroRoll => s.imu.roll.abs(),
        GyroYaw => s.imu.yaw.abs(),
        Shake => s.imu.shake,
        other => f32::from(s.button(other)),
    }
    .clamp(0.0, 1.0)
}

pub fn control_name(id: ControlId) -> &'static str {
    use ControlId::*;
    match id {
        Cross => "CROSS",
        Circle => "CIRCLE",
        Square => "SQUARE",
        Triangle => "TRIANGLE",
        DpadUp => "D-UP",
        DpadDown => "D-DOWN",
        DpadLeft => "D-LEFT",
        DpadRight => "D-RIGHT",
        L1 => "L1",
        R1 => "R1",
        L3 => "L3",
        R3 => "R3",
        Create => "CREATE",
        Options => "OPTIONS",
        Ps => "PS",
        Mute => "MUTE",
        TouchClick => "TOUCH CLICK",
        Touch1X | Touch1Y => "TOUCH 1",
        Touch2X | Touch2Y => "TOUCH 2",
        LeftStickX | LeftStickY => "L-STICK",
        RightStickX | RightStickY => "R-STICK",
        L2 => "L2",
        R2 => "R2",
        GyroPitch => "PITCH",
        GyroRoll => "ROLL",
        GyroYaw => "YAW",
        Shake => "SHAKE",
    }
}

fn poly_line(ui: &Ui, r: Rect, pts: &[Pos2], stroke: Stroke, closed: bool) {
    let mut v: Vec<Pos2> = pts.iter().map(|&p| to_px(r, p)).collect();
    if closed {
        if let Some(f) = v.first().copied() {
            v.push(f);
        }
    }
    ui.painter().add(EShape::line(v, stroke));
}

fn glyph(ui: &Ui, id: ControlId, c: Pos2, rad: f32, col: Color32) {
    let s = Stroke::new(1.2, col);
    let k = rad * 0.45;
    let p = ui.painter();
    match id {
        ControlId::Cross => {
            p.line_segment([c + Vec2::new(-k, -k), c + Vec2::new(k, k)], s);
            p.line_segment([c + Vec2::new(-k, k), c + Vec2::new(k, -k)], s);
        }
        ControlId::Circle => {
            p.circle_stroke(c, k, s);
        }
        ControlId::Square => {
            p.rect_stroke(
                Rect::from_center_size(c, Vec2::splat(k * 2.0)),
                CornerRadius::ZERO,
                s,
                StrokeKind::Middle,
            );
        }
        ControlId::Triangle => {
            let t = [
                c + Vec2::new(0.0, -k),
                c + Vec2::new(k, k * 0.8),
                c + Vec2::new(-k, k * 0.8),
                c + Vec2::new(0.0, -k),
            ];
            p.add(EShape::line(t.to_vec(), s));
        }
        _ => {}
    }
}

/// Paint the blueprint into the fitted portion of `avail`; returns the control clicked this frame.
pub fn paint_blueprint(
    ui: &mut Ui,
    avail: Rect,
    kind: ControllerKind,
    snap: &ControllerSnapshot,
    selected: Option<ControlId>,
) -> Option<ControlId> {
    let r = fit_rect(avail);
    let resp = ui.interact(r, ui.id().with("blueprint"), Sense::click());
    let lay = layout(kind);
    let live = snap.connected;
    let outline = Stroke::new(1.2, GRAPHITE);
    poly_line(ui, r, &lay.shell, outline, true);
    for s in &lay.seams {
        poly_line(ui, r, s, Stroke::new(1.0, BORDER), false);
    }
    if let Some(tp) = &lay.touchpad {
        poly_line(ui, r, tp, Stroke::new(1.0, TEXT_DIM), true);
    }
    for sl in &lay.slits {
        ui.painter()
            .line_segment([to_px(r, sl[0]), to_px(r, sl[1])], Stroke::new(2.0, BORDER));
    }
    let px_h = r.height();
    let mut callouts: Vec<(ControlId, Pos2, f32)> = Vec::new();
    for (id, shape) in &lay.controls {
        let lvl = if live { control_level(snap, *id) } else { 0.0 };
        let active = lvl > 0.02;
        let sel = selected == Some(*id)
            || matches!(
                (selected, id),
                (Some(ControlId::LeftStickY), ControlId::LeftStickX)
                    | (Some(ControlId::RightStickY), ControlId::RightStickX)
                    | (Some(ControlId::Touch1Y), ControlId::Touch1X)
            );
        let stroke = if active {
            Stroke::new(1.5, AMBER_BRIGHT)
        } else if sel {
            Stroke::new(1.5, AMBER)
        } else {
            outline
        };
        let fill = if active {
            amber_alpha(0.14 + 0.45 * lvl)
        } else {
            Color32::TRANSPARENT
        };
        match shape {
            Shape::Circle { c, r: rad } => {
                let (cp, rp) = (to_px(r, *c), rad * px_h);
                ui.painter().circle(cp, rp, fill, stroke);
                if matches!(id, ControlId::LeftStickX | ControlId::RightStickX) {
                    let (vx, vy) = if *id == ControlId::LeftStickX {
                        (snap.lx, snap.ly)
                    } else {
                        (snap.rx, snap.ry)
                    };
                    ui.painter()
                        .circle_stroke(cp, rp * 0.6, Stroke::new(1.0, BORDER));
                    for i in 0..16 {
                        let a = i as f32 / 16.0 * std::f32::consts::TAU;
                        let d = Vec2::new(a.cos(), a.sin());
                        ui.painter().line_segment(
                            [cp + d * rp * 0.88, cp + d * rp],
                            Stroke::new(1.0, BORDER),
                        );
                    }
                    if live {
                        let tip = cp
                            + Vec2::new(vx, vy).clamp(Vec2::splat(-1.0), Vec2::splat(1.0))
                                * rp
                                * 0.7;
                        let col = if active { AMBER_BRIGHT } else { GRAPHITE };
                        ui.painter().line_segment([cp, tip], Stroke::new(1.5, col));
                        ui.painter().circle_filled(tip, 3.0, col);
                    }
                } else {
                    glyph(
                        ui,
                        *id,
                        cp,
                        rp,
                        if active { AMBER_BRIGHT } else { TEXT_DIM },
                    );
                    if matches!(
                        id,
                        ControlId::Ps | ControlId::Mute | ControlId::Create | ControlId::Options
                    ) {
                        let t = match id {
                            ControlId::Ps => "PS",
                            ControlId::Mute => "M",
                            _ => "",
                        };
                        ui.painter().text(
                            cp,
                            Align2::CENTER_CENTER,
                            t,
                            FontId::monospace(8.0),
                            TEXT_DIM,
                        );
                    }
                }
            }
            Shape::Rect { min, max } => {
                let rect = Rect::from_min_max(to_px(r, *min), to_px(r, *max));
                ui.painter().rect(
                    rect,
                    CornerRadius::same(2),
                    Color32::TRANSPARENT,
                    stroke,
                    StrokeKind::Middle,
                );
                if matches!(id, ControlId::L2 | ControlId::R2) {
                    let mut f = rect;
                    f.min.y = rect.max.y - rect.height() * lvl;
                    ui.painter().rect_filled(
                        f,
                        CornerRadius::same(2),
                        amber_alpha(0.14 + 0.45 * lvl),
                    );
                } else if active {
                    ui.painter().rect_filled(rect, CornerRadius::same(2), fill);
                }
                if matches!(id, ControlId::Create | ControlId::Options) {
                    let t = if *id == ControlId::Create {
                        "CREATE"
                    } else {
                        "OPT"
                    };
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        t,
                        FontId::monospace(7.5),
                        TEXT_DIM,
                    );
                }
            }
            Shape::Poly(pts) => {
                if *id == ControlId::Touch1X {
                    // touchpad: draw live finger crosshairs below
                    if sel {
                        poly_line(ui, r, pts, Stroke::new(1.5, AMBER), true);
                    }
                } else {
                    let v: Vec<Pos2> = pts.iter().map(|&p| to_px(r, p)).collect();
                    ui.painter().add(EShape::convex_polygon(v, fill, stroke));
                }
            }
        }
        if active && !matches!(id, ControlId::Touch1X) {
            callouts.push((*id, shape.center(), lvl));
        }
    }
    if let (Some(tp), true) = (&lay.touchpad, live) {
        let (minx, maxx) = (tp[0].x.min(tp[3].x), tp[1].x.max(tp[2].x));
        let (miny, maxy) = (tp[0].y, tp[2].y);
        for (i, t) in snap.touch.iter().enumerate() {
            if !t.active {
                continue;
            }
            let c = to_px(
                r,
                Pos2::new(
                    minx + t.x.clamp(0.0, 1.0) * (maxx - minx),
                    miny + t.y.clamp(0.0, 1.0) * (maxy - miny),
                ),
            );
            let s = Stroke::new(1.0, AMBER_BRIGHT);
            ui.painter()
                .line_segment([c - Vec2::new(9.0, 0.0), c + Vec2::new(9.0, 0.0)], s);
            ui.painter()
                .line_segment([c - Vec2::new(0.0, 9.0), c + Vec2::new(0.0, 9.0)], s);
            ui.painter().circle_stroke(c, 4.0, s);
            ui.painter().text(
                c + Vec2::new(8.0, -10.0),
                Align2::LEFT_CENTER,
                format!("{}", i + 1),
                FontId::monospace(8.0),
                AMBER,
            );
        }
        if callouts.len() < 8 && snap.touch.iter().any(|t| t.active) {
            callouts.push((ControlId::Touch1X, Pos2::new(0.5, 0.24), 1.0));
        }
    }
    // Leader-line callouts into the left / right margins.
    let (mut ln, mut rn) = (0, 0);
    for (id, c, lvl) in callouts {
        let left = c.x < 0.5;
        let slot = if left { &mut ln } else { &mut rn };
        let y = 0.12 + 0.11 * *slot as f32;
        *slot += 1;
        let anchor = to_px(r, c);
        let edge = Pos2::new(
            if left { r.min.x + 2.0 } else { r.max.x - 2.0 },
            r.min.y + y * r.height(),
        );
        let elbow = Pos2::new(anchor.x + if left { -14.0 } else { 14.0 }, edge.y);
        let s = Stroke::new(1.0, amber_alpha(0.7));
        ui.painter().add(EShape::line(vec![anchor, elbow, edge], s));
        ui.painter().text(
            edge + Vec2::new(if left { 2.0 } else { -2.0 }, -7.0),
            if left {
                Align2::LEFT_CENTER
            } else {
                Align2::RIGHT_CENTER
            },
            format!("{} {:>3.0}%", control_name(id), lvl * 100.0),
            FontId::monospace(9.0),
            AMBER_BRIGHT,
        );
    }
    if resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            return hit_test_control(kind, avail, p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: fn() -> Rect = || Rect::from_min_size(Pos2::ZERO, Vec2::new(520.0, 250.0));
    fn hit(kind: ControllerKind, x: f32, y: f32) -> Option<ControlId> {
        hit_test_control(kind, RECT(), Pos2::new(x, y))
    }
    fn center_px(kind: ControllerKind, id: ControlId) -> Pos2 {
        let c = layout(kind)
            .controls
            .iter()
            .find(|(i, _)| *i == id)
            .unwrap()
            .1
            .center();
        to_px(fit_rect(RECT()), c)
    }

    #[test]
    fn dualsense_blueprint_hit_test_selects_touchpad_and_face_buttons() {
        let rect = Rect::from_min_size(Pos2::new(0.0, 0.0), Vec2::new(520.0, 250.0));
        assert_eq!(
            hit_test_control(ControllerKind::DualSense, rect, Pos2::new(260.0, 68.0)),
            Some(ControlId::Touch1X)
        );
        assert_eq!(
            hit_test_control(ControllerKind::DualSense, rect, Pos2::new(388.0, 117.0)),
            Some(ControlId::Cross)
        );
    }

    #[test]
    fn every_control_centre_hits_itself_on_every_layout() {
        for kind in [
            ControllerKind::DualSense,
            ControllerKind::DualSenseEdge,
            ControllerKind::DualShock4,
            ControllerKind::Xbox,
            ControllerKind::SwitchPro,
            ControllerKind::Generic,
        ] {
            for (id, shape) in layout(kind).controls {
                let c = to_px(fit_rect(RECT()), shape.center());
                let got = hit_test_control(kind, RECT(), c);
                assert_eq!(got, Some(id), "{kind:?} {id:?} centre {c:?}");
            }
        }
    }

    #[test]
    fn dualsense_face_buttons_dpad_sticks_and_shoulders() {
        let k = ControllerKind::DualSense;
        assert_eq!(hit(k, 388.0, 57.0), Some(ControlId::Triangle));
        assert_eq!(hit(k, 388.0 + 30.0, 87.0), Some(ControlId::Circle));
        assert_eq!(hit(k, 388.0 - 30.0, 87.0), Some(ControlId::Square));
        let d = center_px(k, ControlId::DpadUp);
        assert_eq!(hit(k, d.x, d.y), Some(ControlId::DpadUp));
        assert_eq!(hit(k, 132.0, 87.0 + 18.0), Some(ControlId::DpadDown));
        assert_eq!(hit(k, 132.0 - 18.0, 87.0), Some(ControlId::DpadLeft));
        assert_eq!(hit(k, 132.0 + 18.0, 87.0), Some(ControlId::DpadRight));
        assert_eq!(
            hit(k, 0.37 * 520.0, 0.70 * 250.0),
            Some(ControlId::LeftStickX)
        );
        assert_eq!(
            hit(k, 0.63 * 520.0, 0.70 * 250.0),
            Some(ControlId::RightStickX)
        );
        assert_eq!(hit(k, 0.24 * 520.0, 0.085 * 250.0), Some(ControlId::L1));
        assert_eq!(hit(k, 0.24 * 520.0, 0.025 * 250.0), Some(ControlId::L2));
        assert_eq!(hit(k, 0.76 * 520.0, 0.085 * 250.0), Some(ControlId::R1));
        assert_eq!(hit(k, 0.76 * 520.0, 0.025 * 250.0), Some(ControlId::R2));
        assert_eq!(hit(k, 0.5 * 520.0, 0.56 * 250.0), Some(ControlId::Ps));
        assert_eq!(hit(k, 0.5 * 520.0, 0.66 * 250.0), Some(ControlId::Mute));
    }

    #[test]
    fn misses_return_none() {
        let k = ControllerKind::DualSense;
        assert_eq!(hit(k, 2.0, 248.0), None);
        assert_eq!(hit(k, 600.0, 100.0), None);
        assert_eq!(hit(k, -5.0, -5.0), None);
    }

    #[test]
    fn xbox_has_no_touchpad_or_mute_and_offset_sticks() {
        let k = ControllerKind::Xbox;
        assert!(layout(k).touchpad.is_none());
        assert!(layout(k)
            .controls
            .iter()
            .all(|(i, _)| *i != ControlId::Mute && *i != ControlId::Touch1X));
        assert_eq!(
            hit(k, 0.26 * 520.0, 0.34 * 250.0),
            Some(ControlId::LeftStickX)
        );
        assert_eq!(
            hit(k, 0.62 * 520.0, 0.64 * 250.0),
            Some(ControlId::RightStickX)
        );
    }

    #[test]
    fn hit_test_honours_aspect_fit_in_wider_rect() {
        // 1040x250 rect: blueprint fitted & centred (520 wide, offset 260).
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(1040.0, 250.0));
        let got = hit_test_control(
            ControllerKind::DualSense,
            rect,
            Pos2::new(260.0 + 388.0, 117.0),
        );
        assert_eq!(got, Some(ControlId::Cross));
        assert_eq!(
            hit_test_control(ControllerKind::DualSense, rect, Pos2::new(10.0, 117.0)),
            None
        );
    }

    #[test]
    fn control_level_reads_snapshot() {
        let mut s = ControllerSnapshot::default();
        s.set_button(ControlId::Cross, true);
        s.lx = -0.5;
        s.l2 = 0.25;
        s.touch[0].active = true;
        assert_eq!(control_level(&s, ControlId::Cross), 1.0);
        assert_eq!(control_level(&s, ControlId::Circle), 0.0);
        assert_eq!(control_level(&s, ControlId::LeftStickX), 0.5);
        assert_eq!(control_level(&s, ControlId::L2), 0.25);
        assert_eq!(control_level(&s, ControlId::Touch1X), 1.0);
        assert_eq!(control_level(&s, ControlId::Touch2X), 0.0);
    }
}
