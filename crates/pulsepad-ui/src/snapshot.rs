//! Headless screenshots for checking the look without a display (test-only).
//!
//! `cargo test -p pulsepad-ui --no-default-features snapshot -- --ignored` renders the full UI
//! into PNGs under `$PULSEPAD_SNAPSHOT_DIR` (default `target/snapshots`). egui's triangles are
//! rasterized in software: close to, but not identical with, the GPU output.
use crate::{PulsePadUi, UiViewState};
use egui::{epaint::Primitive, Color32, ColorImage, Context, RawInput, Rect, TextureId, Vec2};
use pulsepad_core::{ControlId, ControllerKind, TouchPoint};
use std::collections::HashMap;

struct Canvas {
    w: usize,
    h: usize,
    px: Vec<[f32; 4]>,
}

impl Canvas {
    fn blend(&mut self, x: usize, y: usize, c: [f32; 4]) {
        let d = &mut self.px[y * self.w + x];
        for i in 0..4 {
            d[i] = c[i] + d[i] * (1.0 - c[3]);
        }
    }
}

fn rgba(c: Color32) -> [f32; 4] {
    c.to_array().map(|v| v as f32 / 255.0)
}

fn sample(tex: &ColorImage, u: f32, v: f32) -> [f32; 4] {
    let x = ((u * tex.size[0] as f32) as usize).min(tex.size[0] - 1);
    let y = ((v * tex.size[1] as f32) as usize).min(tex.size[1] - 1);
    rgba(tex.pixels[y * tex.size[0] + x])
}

fn render(size: Vec2, ppp: f32, st: &UiViewState) -> Canvas {
    let ctx = Context::default();
    ctx.set_pixels_per_point(ppp);
    let (_tx, rx) = rtrb::RingBuffer::<f32>::new(64);
    let mut ui = PulsePadUi::new(true, rx);
    let mut actions = Vec::new();
    let mut textures: HashMap<TextureId, ColorImage> = HashMap::new();
    let mut last = None;
    for _ in 0..4 {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        #[allow(deprecated)]
        let out = ctx.run(raw, |c| ui.show(c, st, &mut actions));
        for (id, delta) in &out.textures_delta.set {
            let egui::ImageData::Color(img) = &delta.image;
            match delta.pos {
                None => {
                    textures.insert(*id, (**img).clone());
                }
                Some([x0, y0]) => {
                    let t = textures.get_mut(id).expect("patch before set");
                    for y in 0..img.size[1] {
                        for x in 0..img.size[0] {
                            t.pixels[(y0 + y) * t.size[0] + x0 + x] =
                                img.pixels[y * img.size[0] + x];
                        }
                    }
                }
            }
        }
        last = Some(out);
    }
    let out = last.unwrap();
    let prims = ctx.tessellate(out.shapes, ppp);
    let (w, h) = ((size.x * ppp) as usize, (size.y * ppp) as usize);
    let mut cv = Canvas {
        w,
        h,
        px: vec![[0.0, 0.0, 0.0, 1.0]; w * h],
    };
    for p in prims {
        let Primitive::Mesh(m) = p.primitive else {
            continue;
        };
        let Some(tex) = textures.get(&m.texture_id) else {
            continue;
        };
        let clip = p.clip_rect;
        let cx0 = (clip.min.x * ppp).max(0.0);
        let cy0 = (clip.min.y * ppp).max(0.0);
        let cx1 = ((clip.max.x * ppp).ceil().max(0.0) as usize).min(w);
        let cy1 = ((clip.max.y * ppp).ceil().max(0.0) as usize).min(h);
        for tri in m.indices.chunks_exact(3) {
            let v = [0, 1, 2].map(|k| m.vertices[tri[k] as usize]);
            let pp = v.map(|q| (q.pos.x * ppp, q.pos.y * ppp));
            let area = (pp[1].0 - pp[0].0) * (pp[2].1 - pp[0].1)
                - (pp[2].0 - pp[0].0) * (pp[1].1 - pp[0].1);
            if area.abs() < 1e-9 {
                continue;
            }
            let fold = |f: fn(f32, f32) -> f32, init: f32, g: fn(&(f32, f32)) -> f32| {
                pp.iter().map(g).fold(init, f)
            };
            let minx = fold(f32::min, f32::MAX, |q| q.0).floor().max(cx0) as usize;
            let maxx = (fold(f32::max, f32::MIN, |q| q.0).ceil().max(0.0) as usize).min(cx1);
            let miny = fold(f32::min, f32::MAX, |q| q.1).floor().max(cy0) as usize;
            let maxy = (fold(f32::max, f32::MIN, |q| q.1).ceil().max(0.0) as usize).min(cy1);
            let cols = v.map(|q| rgba(q.color));
            for y in miny..maxy {
                for x in minx..maxx {
                    let (sx, sy) = (x as f32 + 0.5, y as f32 + 0.5);
                    let e = |a: (f32, f32), b: (f32, f32)| {
                        (b.0 - a.0) * (sy - a.1) - (sx - a.0) * (b.1 - a.1)
                    };
                    let w0 = e(pp[1], pp[2]) / area;
                    let w1 = e(pp[2], pp[0]) / area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    let u = w0 * v[0].uv.x + w1 * v[1].uv.x + w2 * v[2].uv.x;
                    let vv = w0 * v[0].uv.y + w1 * v[1].uv.y + w2 * v[2].uv.y;
                    let t = sample(tex, u, vv);
                    let mut c = [0.0; 4];
                    for i in 0..4 {
                        c[i] = (w0 * cols[0][i] + w1 * cols[1][i] + w2 * cols[2][i]) * t[i];
                    }
                    cv.blend(x, y, c);
                }
            }
        }
    }
    cv
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}

/// Minimal PNG (RGB, stored/uncompressed deflate).
fn png(cv: &Canvas) -> Vec<u8> {
    let mut raw = Vec::with_capacity(cv.h * (cv.w * 3 + 1));
    for y in 0..cv.h {
        raw.push(0);
        for x in 0..cv.w {
            let p = cv.px[y * cv.w + x];
            raw.extend((0..3).map(|i| (p[i].clamp(0.0, 1.0) * 255.0).round() as u8));
        }
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let len = b.len() as u16;
        z.extend(len.to_le_bytes());
        z.extend((!len).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend(((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend(crc32(&body).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend((cv.w as u32).to_be_bytes());
    ihdr.extend((cv.h as u32).to_be_bytes());
    ihdr.extend([8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

fn live_state(kind: ControllerKind) -> UiViewState {
    let mut st = UiViewState::default();
    st.snapshot.kind = kind;
    st.snapshot.connected = true;
    st.snapshot.lx = 0.5;
    st.snapshot.ly = -0.3;
    st.snapshot.l2 = 0.6;
    st.snapshot.touch[0] = TouchPoint {
        active: true,
        x: 0.3,
        y: 0.5,
    };
    st.snapshot.set_button(ControlId::Cross, true);
    st.snapshot.set_button(ControlId::DpadLeft, true);
    st.preset_names = vec!["01 · Obsidian Reese + Foley".into()];
    // Preset 01's mapping, so the drawing shows its control labels.
    {
        use pulsepad_core::{ModSlot, ModSource as S, ModTarget as T};
        st.preset.name = "01 · Obsidian Reese + Foley".into();
        st.preset.octave_shift = true;
        let list = [
            (S::L2, T::FilterCutoff),
            (S::R2, T::Volume),
            (S::R2, T::FilterCutoff),
            (S::GyroPitch, T::FilterCutoff),
            (S::GyroRoll, T::Pan),
            (S::Shake, T::Stutter),
            (S::RightStickX, T::Pitch),
            (S::RightStickY, T::Vibrato),
            (S::LeftStickX, T::DelayWet),
            (S::LeftStickY, T::ReverbWet),
            (S::Touch1X, T::DelayFeedback),
            (S::Touch1Y, T::DelayTime),
        ];
        for (slot, (source, target)) in st.preset.mod_slots.iter_mut().zip(list) {
            *slot = ModSlot {
                enabled: true,
                source,
                target,
                depth: 0.5,
            };
        }
    }
    st.looper = Some(crate::state::LoopView {
        transport: crate::state::LoopTransport::Playing,
        layers: [
            crate::state::LoopLayer::Playing,
            crate::state::LoopLayer::Playing,
            crate::state::LoopLayer::Recording,
            crate::state::LoopLayer::Empty,
        ],
        bpm: 82.0,
        beats_per_bar: 4,
        metronome: true,
        bars: 2,
        beat_pos: 5.3,
        offset_ms: 0.0,
        exporting: false,
    });
    st
}

#[test]
#[ignore = "writes PNG files; run by hand to check the look"]
fn snapshot() {
    let dir = std::env::var("PULSEPAD_SNAPSHOT_DIR")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/snapshots").into());
    std::fs::create_dir_all(&dir).unwrap();
    let k = ControllerKind::DualSense;
    let shots = [
        ("pulsepad-1120x700.png", Vec2::new(1120.0, 700.0), 1.0, k),
        ("pulsepad-960x600.png", Vec2::new(960.0, 600.0), 1.0, k),
        ("pulsepad-2000x590.png", Vec2::new(2000.0, 590.0), 1.0, k),
        ("pulsepad-2000x1100.png", Vec2::new(2000.0, 1100.0), 1.0, k),
        ("pulsepad-1120x700@2x.png", Vec2::new(1120.0, 700.0), 2.0, k),
        (
            "pulsepad-xbox-1120x700.png",
            Vec2::new(1120.0, 700.0),
            1.0,
            ControllerKind::Xbox,
        ),
    ];
    for (name, size, ppp, kind) in shots {
        let cv = render(size, ppp, &live_state(kind));
        std::fs::write(format!("{dir}/{name}"), png(&cv)).unwrap();
    }
}
