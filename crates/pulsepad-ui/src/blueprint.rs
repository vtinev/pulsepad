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
use std::sync::OnceLock;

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
    /// Inner faceplate (DualSense / DualShock 4 only; empty for other controllers).
    pub faceplate: Vec<Pos2>,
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

/// Wedge pointing in unit direction `(dx, dy)` from `c`, in height units.
fn wedge(c: Pos2, dx: f32, dy: f32) -> Shape {
    // canonical "up" wedge (x = sideways, y negative = outward); |x| + 0.02 <= |y| keeps
    // the four wedges apart.
    let canon = [
        (-0.022f32, -0.045f32),
        (0.022, -0.045),
        (0.06, -0.14),
        (-0.06, -0.14),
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

/// Tilted pill as a 4-point polygon `[top-left, top-right, bottom-right, bottom-left]`;
/// `deg` > 0 leans the top towards +x. Sizes in height units.
fn pill(c: Pos2, half_len: f32, half_w: f32, deg: f32) -> Vec<Pos2> {
    let a = deg.to_radians();
    let (ux, uy) = (a.sin(), -a.cos()); // long axis, pointing up
    let (wx, wy) = (a.cos(), a.sin()); // across
    let at = |l: f32, w: f32| off(c, ux * l + wx * w, uy * l + wy * w);
    vec![
        at(half_len, -half_w),
        at(half_len, half_w),
        at(-half_len, half_w),
        at(-half_len, -half_w),
    ]
}

/// Polygon with every corner rounded by `rad` height units (`steps` points per corner).
fn rounded(corners: &[Pos2], rad: f32, steps: usize) -> Vec<Pos2> {
    let h = |p: Pos2| Vec2::new(p.x * ASPECT, p.y);
    let back = |v: Vec2| n(v.x / ASPECT, v.y);
    let k = corners.len();
    let mut out = Vec::new();
    for i in 0..k {
        let (prev, cur, next) = (
            h(corners[(i + k - 1) % k]),
            h(corners[i]),
            h(corners[(i + 1) % k]),
        );
        let a = cur + (prev - cur).normalized() * rad;
        let b = cur + (next - cur).normalized() * rad;
        for j in 0..=steps {
            let t = j as f32 / steps as f32;
            let u = 1.0 - t;
            out.push(back(a * (u * u) + cur * (2.0 * u * t) + b * (t * t)));
        }
    }
    out
}

fn dualsense_layout(ds4: bool) -> Layout {
    // Left half, from the top centre around the left grip to the bottom centre.
    let left = [
        bezier(n(0.5, 0.10), n(0.30, 0.085), n(0.2, 0.09), n(0.15, 0.13), 8),
        bezier(
            n(0.15, 0.13),
            n(0.06, 0.2),
            n(0.035, 0.45),
            n(0.07, 0.75),
            10,
        ),
        bezier(
            n(0.07, 0.75),
            n(0.08, 0.93),
            n(0.17, 1.0),
            n(0.23, 0.93),
            10,
        ),
        bezier(
            n(0.23, 0.93),
            n(0.27, 0.86),
            n(0.38, 0.83),
            n(0.5, 0.845),
            8,
        ),
    ]
    .concat();
    let mut shell = left.clone();
    shell.extend(mirror(&left));
    // Inner faceplate: dips under the touchpad, wraps up under the shoulders.
    let face_left = [
        vec![n(0.5, 0.405)],
        bezier(
            n(0.42, 0.405),
            n(0.37, 0.405),
            n(0.33, 0.16),
            n(0.16, 0.165),
            10,
        ),
        bezier(
            n(0.16, 0.165),
            n(0.10, 0.30),
            n(0.10, 0.62),
            n(0.17, 0.78),
            10,
        ),
        bezier(
            n(0.17, 0.78),
            n(0.21, 0.86),
            n(0.33, 0.80),
            n(0.5, 0.815),
            10,
        ),
    ]
    .concat();
    let mut faceplate = face_left.clone();
    faceplate.extend(mirror(&face_left));
    let tp_corners = if ds4 {
        [n(0.40, 0.12), n(0.60, 0.12), n(0.585, 0.40), n(0.415, 0.40)]
    } else {
        [n(0.405, 0.13), n(0.595, 0.13), n(0.58, 0.37), n(0.42, 0.37)]
    };
    let tp = rounded(&tp_corners, 0.025, 4);
    let face_c = n(388.0 / 520.0, 0.348);
    let mut controls = vec![];
    controls.extend(face_cluster(face_c, 0.12, 0.055));
    controls.extend(dpad(n(1.0 - 388.0 / 520.0, 0.348)));
    controls.extend(sticks(n(0.37, 0.68), n(0.63, 0.68)));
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
    // Create / Options lean outwards like the touchpad sides.
    let create = pill(n(0.345, 0.19), 0.045, 0.016, -20.0);
    let options = vec![
        n(1.0 - create[1].x, create[1].y),
        n(1.0 - create[0].x, create[0].y),
        n(1.0 - create[3].x, create[3].y),
        n(1.0 - create[2].x, create[2].y),
    ];
    controls.push((ControlId::Create, Shape::Poly(create)));
    controls.push((ControlId::Options, Shape::Poly(options)));
    controls.push((ControlId::Touch1X, Shape::Poly(tp.clone())));
    controls.extend(shoulders(
        (0.17, 0.31),
        (0.69, 0.83),
        (0.055, 0.115),
        (0.0, 0.05),
    ));
    let slit = |x0: f32, x1: f32| [n(x0, tp_corners[0].y + 0.03), n(x1, tp_corners[3].y - 0.03)];
    Layout {
        shell,
        faceplate,
        seams: vec![],
        slits: if ds4 {
            vec![[n(0.47, 0.095), n(0.53, 0.095)]]
        } else {
            vec![slit(0.393, 0.408), slit(0.607, 0.592)]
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
        faceplate: vec![],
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

/// A layout with its fill triangles, built once per controller kind.
struct Cached {
    layout: Layout,
    shell_tris: Vec<[u32; 3]>,
    face_tris: Vec<[u32; 3]>,
}

fn cached(kind: ControllerKind) -> &'static Cached {
    static CACHE: [OnceLock<Cached>; 4] = [const { OnceLock::new() }; 4];
    let slot = match kind {
        ControllerKind::DualSense | ControllerKind::DualSenseEdge => 0,
        ControllerKind::DualShock4 => 1,
        ControllerKind::Xbox | ControllerKind::Generic => 2,
        ControllerKind::SwitchPro => 3,
    };
    CACHE[slot].get_or_init(|| {
        let layout = layout(kind);
        Cached {
            shell_tris: triangulate(&layout.shell),
            face_tris: triangulate(&layout.faceplate),
            layout,
        }
    })
}

fn cross(a: Pos2, b: Pos2, c: Pos2) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

/// Ear-clipping triangulation of a simple polygon (either winding). Consecutive repeated
/// points and collinear vertices are skipped; fewer than 3 points gives an empty list. Input
/// that is not a simple polygon stops early instead of looping.
pub fn triangulate(poly: &[Pos2]) -> Vec<[u32; 3]> {
    let same = |a: Pos2, b: Pos2| (a.x - b.x).abs() < 1e-7 && (a.y - b.y).abs() < 1e-7;
    let mut idx: Vec<usize> = Vec::with_capacity(poly.len());
    for (i, p) in poly.iter().enumerate() {
        if idx.last().is_none_or(|&j| !same(poly[j], *p)) {
            idx.push(i);
        }
    }
    while idx.len() > 1 && same(poly[idx[0]], poly[*idx.last().unwrap()]) {
        idx.pop();
    }
    let mut out = Vec::new();
    if idx.len() < 3 {
        return out;
    }
    let mut area2 = 0.0;
    for k in 0..idx.len() {
        let (a, b) = (poly[idx[k]], poly[idx[(k + 1) % idx.len()]]);
        area2 += a.x * b.y - b.x * a.y;
    }
    let sign = if area2 >= 0.0 { 1.0 } else { -1.0 };
    while idx.len() > 3 {
        let m = idx.len();
        let mut clipped = false;
        for i in 0..m {
            let (ia, ib, ic) = (idx[(i + m - 1) % m], idx[i], idx[(i + 1) % m]);
            let (a, b, c) = (poly[ia], poly[ib], poly[ic]);
            let turn = cross(a, b, c) * sign;
            if turn.abs() < 1e-12 {
                idx.remove(i); // collinear: no area to lose
                clipped = true;
                break;
            }
            if turn < 0.0 {
                continue; // reflex
            }
            let blocked = idx.iter().any(|&j| {
                let p = poly[j];
                if same(p, a) || same(p, b) || same(p, c) {
                    return false;
                }
                let (d0, d1, d2) = (cross(a, b, p), cross(b, c, p), cross(c, a, p));
                let s = sign;
                d0 * s >= 0.0 && d1 * s >= 0.0 && d2 * s >= 0.0
            });
            if blocked {
                continue;
            }
            out.push([ia as u32, ib as u32, ic as u32]);
            idx.remove(i);
            clipped = true;
            break;
        }
        if !clipped {
            break; // not a simple polygon
        }
    }
    if idx.len() == 3 && cross(poly[idx[0]], poly[idx[1]], poly[idx[2]]).abs() >= 1e-12 {
        out.push([idx[0] as u32, idx[1] as u32, idx[2] as u32]);
    }
    out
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
    cached(kind)
        .layout
        .controls
        .iter()
        .find(|(_, s)| s.contains(p))
        .map(|(id, _)| *id)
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

/// Fill a cached triangulation of `pts` (normalized) in one mesh.
fn fill_tris(ui: &Ui, r: Rect, pts: &[Pos2], tris: &[[u32; 3]], col: Color32) {
    if tris.is_empty() {
        return;
    }
    let mut mesh = egui::Mesh::default();
    for &p in pts {
        mesh.colored_vertex(to_px(r, p), col);
    }
    for t in tris {
        mesh.add_triangle(t[0], t[1], t[2]);
    }
    ui.painter().add(EShape::mesh(mesh));
}

/// Pixel-space capsule around a 4-point pill `[tl, tr, br, bl]`: round ends of the short edges.
fn capsule(v: &[Pos2]) -> Vec<Pos2> {
    let top = v[0] + (v[1] - v[0]) * 0.5;
    let bot = v[3] + (v[2] - v[3]) * 0.5;
    let half_w = (v[1] - v[0]).length() * 0.5;
    let axis = (top - bot).normalized();
    let across = Vec2::new(-axis.y, axis.x);
    let mut out = Vec::with_capacity(20);
    let len = (top - bot).length();
    let straight = (len * 0.5 - half_w).max(0.0);
    let mid = bot + (top - bot) * 0.5;
    for (end, dir) in [
        (mid + axis * straight, axis),
        (mid - axis * straight, -axis),
    ] {
        for i in 0..=8 {
            let a = std::f32::consts::PI * (i as f32 / 8.0);
            let side = if dir == axis { across } else { -across };
            out.push(end + side * (a.cos() * half_w) + dir * (a.sin() * half_w));
        }
    }
    out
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
    let cache = cached(kind);
    let lay = &cache.layout;
    let live = snap.connected;
    let outline = Stroke::new(1.2, GRAPHITE);
    fill_tris(ui, r, &lay.shell, &cache.shell_tris, MODULE_A);
    fill_tris(ui, r, &lay.faceplate, &cache.face_tris, MODULE_B);
    poly_line(ui, r, &lay.shell, outline, true);
    if !lay.faceplate.is_empty() {
        poly_line(ui, r, &lay.faceplate, Stroke::new(1.0, BORDER), true);
    }
    for s in &lay.seams {
        poly_line(ui, r, s, Stroke::new(1.0, BORDER), false);
    }
    if let Some(tp) = &lay.touchpad {
        poly_line(ui, r, tp, Stroke::new(1.0, TEXT_DIM), true);
    }
    for sl in &lay.slits {
        ui.painter().line_segment(
            [to_px(r, sl[0]), to_px(r, sl[1])],
            Stroke::new(2.0, GRAPHITE),
        );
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
            Stroke::new(1.5, TEXT)
        } else {
            outline
        };
        let fill = if active {
            amber_alpha(0.14 + 0.45 * lvl)
        } else {
            MODULE_A
        };
        match shape {
            Shape::Circle { c, r: rad } => {
                let (cp, rp) = (to_px(r, *c), rad * px_h);
                if matches!(id, ControlId::LeftStickX | ControlId::RightStickX) {
                    let (vx, vy) = if *id == ControlId::LeftStickX {
                        (snap.lx, snap.ly)
                    } else {
                        (snap.rx, snap.ry)
                    };
                    // Well, knurled cap rim, concave centre.
                    ui.painter().circle(cp, rp, CANVAS, stroke);
                    let cap = if active { fill } else { MODULE_B };
                    ui.painter()
                        .circle(cp, rp * 0.8, cap, Stroke::new(1.0, GRAPHITE));
                    for i in 0..28 {
                        let a = i as f32 / 28.0 * std::f32::consts::TAU;
                        let d = Vec2::new(a.cos(), a.sin());
                        ui.painter().line_segment(
                            [cp + d * rp * 0.66, cp + d * rp * 0.78],
                            Stroke::new(1.0, BORDER),
                        );
                    }
                    ui.painter()
                        .circle_stroke(cp, rp * 0.5, Stroke::new(1.0, BORDER));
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
                    ui.painter().circle(cp, rp, fill, stroke);
                    glyph(
                        ui,
                        *id,
                        cp,
                        rp,
                        if active { AMBER_BRIGHT } else { TEXT_DIM },
                    );
                    if matches!(id, ControlId::Ps | ControlId::Mute) {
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
            }
            Shape::Poly(pts) => {
                if *id == ControlId::Touch1X {
                    // touchpad: draw live finger crosshairs below
                    if sel {
                        poly_line(ui, r, pts, Stroke::new(1.5, TEXT), true);
                    }
                } else if pts.len() == 4 && matches!(id, ControlId::Create | ControlId::Options) {
                    let v: Vec<Pos2> = pts.iter().map(|&p| to_px(r, p)).collect();
                    ui.painter()
                        .add(EShape::convex_polygon(capsule(&v), fill, stroke));
                    // Label outside, below the pill.
                    let below = Pos2::new((v[2].x + v[3].x) * 0.5, (v[2].y + v[3].y) * 0.5 + 8.0);
                    let t = if *id == ControlId::Create {
                        "CREATE"
                    } else {
                        "OPTIONS"
                    };
                    ui.painter().text(
                        below,
                        Align2::CENTER_CENTER,
                        t,
                        FontId::monospace(7.5),
                        if active { AMBER_BRIGHT } else { TEXT_DIM },
                    );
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
        let (minx, maxx) = tp
            .iter()
            .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.x), b.max(p.x)));
        let (miny, maxy) = tp
            .iter()
            .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.y), b.max(p.y)));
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

    fn poly_area(p: &[Pos2]) -> f32 {
        let mut a = 0.0;
        for i in 0..p.len() {
            let (u, v) = (p[i], p[(i + 1) % p.len()]);
            a += u.x * v.y - v.x * u.y;
        }
        (a * 0.5).abs()
    }

    fn tri_area(p: &[Pos2], tris: &[[u32; 3]]) -> f32 {
        tris.iter()
            .map(|t| poly_area(&[p[t[0] as usize], p[t[1] as usize], p[t[2] as usize]]))
            .sum()
    }

    #[test]
    fn triangulate_covers_concave_polygons() {
        let l = [
            n(0.0, 0.0),
            n(2.0, 0.0),
            n(2.0, 1.0),
            n(1.0, 1.0),
            n(1.0, 3.0),
            n(0.0, 3.0),
        ];
        let tris = triangulate(&l);
        assert_eq!(tris.len(), 4);
        assert!((tri_area(&l, &tris) - poly_area(&l)).abs() < 0.01 * poly_area(&l));
        // Clockwise order too.
        let rev: Vec<Pos2> = l.iter().rev().copied().collect();
        assert!((tri_area(&rev, &triangulate(&rev)) - poly_area(&rev)).abs() < 0.01 * 4.0);
        for kind in [ControllerKind::DualSense, ControllerKind::Xbox] {
            let lay = layout(kind);
            let shell = &lay.shell;
            let (got, want) = (tri_area(shell, &triangulate(shell)), poly_area(shell));
            assert!(
                (got - want).abs() < 0.01 * want,
                "{kind:?} shell {got} vs {want}"
            );
        }
        let face = layout(ControllerKind::DualSense).faceplate;
        let got = tri_area(&face, &triangulate(&face));
        assert!((got - poly_area(&face)).abs() < 0.01 * poly_area(&face));
    }

    #[test]
    fn triangulate_handles_degenerate_input() {
        assert!(triangulate(&[]).is_empty());
        assert!(triangulate(&[n(0.0, 0.0), n(1.0, 0.0)]).is_empty());
        // Repeated points (consecutive and not) and a bow-tie must return, not spin.
        let rep = [
            n(0.0, 0.0),
            n(0.0, 0.0),
            n(1.0, 0.0),
            n(1.0, 1.0),
            n(1.0, 1.0),
            n(0.0, 1.0),
            n(0.0, 0.0),
        ];
        assert!((tri_area(&rep, &triangulate(&rep)) - 1.0).abs() < 0.01);
        let bow = [
            n(0.0, 0.0),
            n(1.0, 1.0),
            n(1.0, 0.0),
            n(0.0, 1.0),
            n(0.5, 0.5),
        ];
        let _ = triangulate(&bow);
        let line = [n(0.0, 0.0), n(1.0, 0.0), n(2.0, 0.0)];
        assert!(tri_area(&line, &triangulate(&line)) < 1e-6);
    }

    fn shape_of(lay: &Layout, id: ControlId) -> &Shape {
        &lay.controls.iter().find(|(i, _)| *i == id).unwrap().1
    }

    #[test]
    fn dualsense_is_mirrored() {
        let lay = layout(ControllerKind::DualSense);
        let mean = |ids: &[ControlId]| {
            let cs: Vec<Pos2> = ids.iter().map(|i| shape_of(&lay, *i).center()).collect();
            n(
                cs.iter().map(|c| c.x).sum::<f32>() / cs.len() as f32,
                cs.iter().map(|c| c.y).sum::<f32>() / cs.len() as f32,
            )
        };
        use ControlId::*;
        let pairs: [(&[ControlId], &[ControlId]); 6] = [
            (&[L1], &[R1]),
            (&[L2], &[R2]),
            (&[Create], &[Options]),
            (&[LeftStickX], &[RightStickX]),
            (
                &[DpadUp, DpadDown, DpadLeft, DpadRight],
                &[Cross, Circle, Square, Triangle],
            ),
            (&[Ps], &[Ps]),
        ];
        for (a, b) in pairs {
            let (ca, cb) = (mean(a), mean(b));
            assert!(
                (ca.x - (1.0 - cb.x)).abs() < 0.005 && (ca.y - cb.y).abs() < 0.005,
                "{a:?} {ca:?} vs {b:?} {cb:?}"
            );
        }
        let shell = &lay.shell;
        for p in shell {
            let m = n(1.0 - p.x, p.y);
            let d = shell
                .iter()
                .map(|q| (q.x - m.x).hypot(q.y - m.y))
                .fold(f32::MAX, f32::min);
            assert!(d < 0.005, "shell point {p:?} has no mirror");
        }
    }

    #[test]
    fn controls_do_not_overlap_and_sit_inside_the_shell() {
        use ControlId::*;
        for kind in [ControllerKind::DualSense, ControllerKind::DualShock4] {
            let lay = layout(kind);
            for gy in 0..250 {
                for gx in 0..520 {
                    let p = n((gx as f32 + 0.5) / 520.0, (gy as f32 + 0.5) / 250.0);
                    let hits: Vec<ControlId> = lay
                        .controls
                        .iter()
                        .filter(|(_, s)| s.contains(p))
                        .map(|(i, _)| *i)
                        .collect();
                    assert!(hits.len() <= 1, "{kind:?} overlap at {p:?}: {hits:?}");
                    if let Some(id) = hits.first() {
                        if !matches!(id, L1 | R1 | L2 | R2) {
                            assert!(
                                point_in_polygon(&lay.shell, p),
                                "{kind:?} {id:?} leaves the shell at {p:?}"
                            );
                        }
                    }
                    if point_in_polygon(&lay.faceplate, p) {
                        assert!(
                            point_in_polygon(&lay.shell, p),
                            "{kind:?} faceplate leaves the shell at {p:?}"
                        );
                    }
                }
            }
        }
        assert!(!layout(ControllerKind::DualSense).faceplate.is_empty());
        assert!(layout(ControllerKind::Xbox).faceplate.is_empty());
    }

    #[test]
    fn create_and_options_are_tilted_pills() {
        let lay = layout(ControllerKind::DualSense);
        let tilt = |id| {
            let Shape::Poly(p) = shape_of(&lay, id) else {
                panic!("{id:?} is not a polygon");
            };
            assert_eq!(p.len(), 4, "{id:?}");
            // Long axis: from the middle of the bottom edge to the middle of the top edge.
            let top = n((p[0].x + p[1].x) * 0.5, (p[0].y + p[1].y) * 0.5);
            let bot = n((p[2].x + p[3].x) * 0.5, (p[2].y + p[3].y) * 0.5);
            let (dx, dy) = ((top.x - bot.x) * ASPECT, bot.y - top.y);
            assert!(dy > 0.0, "{id:?} long axis must point up");
            dx.atan2(dy).to_degrees()
        };
        let (c, o) = (tilt(ControlId::Create), tilt(ControlId::Options));
        assert!((15.0..=25.0).contains(&c.abs()), "create {c}");
        assert!((15.0..=25.0).contains(&o.abs()), "options {o}");
        assert!(c * o < 0.0, "opposite directions: {c} {o}");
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
