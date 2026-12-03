#![allow(unknown_lints, float_literal_f32_fallback)]
//! PulsePad "Obsidian CAD" vector-studio UI built on `egui` (no windowing deps; hosts bring their own).
pub mod blueprint;
pub mod bridge;
pub mod labels;
pub mod loop_strip;
pub mod panels;
#[cfg(test)]
mod snapshot;
pub mod state;
pub mod theme;
pub mod visualizer;
pub mod widgets;

pub use blueprint::hit_test_control;
pub use state::*;
pub use visualizer::{FftAnalyzer, VizMode};

use egui::{Context, Frame, Panel, Rect, Ui, Vec2};
use panels::UiLocal;
use theme::*;
use visualizer::Visualizer;

/// Height of the bottom hardware rack panel (bays scroll vertically if they ever overflow).
pub const RACK_HEIGHT: f32 = 156.0;
/// Least height the spectrum keeps under the controller drawing.
pub const SPECTRUM_MIN_H: f32 = 120.0;

/// Panel rectangles from the last frame (layout diagnostics / tests).
#[derive(Clone, Debug)]
pub struct LayoutReport {
    pub screen: Rect,
    pub header: Rect,
    pub rack: Rect,
    pub left: Rect,
    pub right: Rect,
    pub center: Rect,
    /// Per rack bay: `(visible scroll-area rect, content size)`.
    pub rack_bays: Vec<(Rect, Vec2)>,
    /// The controller drawing as painted.
    pub blueprint: Rect,
    /// The spectrum area.
    pub spectrum: Rect,
    /// Control labels painted beside the drawing.
    pub labels: Vec<Rect>,
    /// Bounding box of the controller body on screen.
    pub shell: Rect,
    /// The looper strip under the header (standalone with a looper only).
    pub loop_strip: Option<Rect>,
}

impl Default for LayoutReport {
    fn default() -> Self {
        let z = Rect::ZERO;
        Self {
            screen: z,
            header: z,
            rack: z,
            left: z,
            right: z,
            center: z,
            rack_bays: Vec::new(),
            blueprint: z,
            spectrum: z,
            labels: Vec::new(),
            shell: z,
            loop_strip: None,
        }
    }
}

pub struct PulsePadUi {
    is_standalone: bool,
    fft_rx: rtrb::Consumer<f32>,
    viz: Visualizer,
    local: UiLocal,
    themed: bool,
    report: LayoutReport,
}

impl PulsePadUi {
    pub fn new(is_standalone: bool, fft_rx: rtrb::Consumer<f32>) -> Self {
        Self {
            is_standalone,
            fft_rx,
            viz: Visualizer::new(48_000.0),
            local: UiLocal {
                standalone: is_standalone,
                ..UiLocal::default()
            },
            themed: false,
            report: LayoutReport::default(),
        }
    }

    pub fn set_sample_rate(&mut self, sr: f32) {
        self.viz.analyzer.set_sample_rate(sr);
    }

    pub fn selected_control(&self) -> Option<pulsepad_core::ControlId> {
        self.local.selected_control
    }

    pub fn layout_report(&self) -> &LayoutReport {
        &self.report
    }

    pub fn viz_mode(&self) -> VizMode {
        self.viz.mode
    }

    /// Show the studio as the whole window. Non-blocking: only drains the lock-free FFT tap.
    #[allow(deprecated)]
    pub fn show(&mut self, ctx: &Context, state: &UiViewState, actions: &mut Vec<UiAction>) {
        egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ctx, |ui| self.show_ui(ui, state, actions));
    }

    /// Same as [`Self::show`] for hosts that hand out a root `Ui` (egui >= 0.34 `App::ui`).
    pub fn show_ui(&mut self, ui: &mut Ui, state: &UiViewState, actions: &mut Vec<UiAction>) {
        if !self.themed {
            theme::apply(ui.ctx());
            self.themed = true;
        }
        self.viz.ingest(&mut self.fft_rx);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(16));
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, CANVAS);

        let mut rep = LayoutReport {
            screen: full,
            ..Default::default()
        };
        rep.header = Panel::top("header")
            .frame(module_frame(false).inner_margin(egui::Margin::symmetric(8, 4)))
            .show_inside(ui, |ui| {
                panels::header(ui, &mut self.local, state, self.is_standalone, actions);
            })
            .response
            .rect;
        if let Some(lv) = &state.looper {
            rep.loop_strip = Some(
                Panel::top("loop")
                    .frame(module_frame(false).inner_margin(egui::Margin::symmetric(8, 2)))
                    .show_inside(ui, |ui| loop_strip::loop_strip(ui, lv, actions))
                    .response
                    .rect,
            );
        }
        if panels::status_line_visible(&mut self.local, &state.status, std::time::Instant::now()) {
            Panel::top("status")
                .frame(module_frame(false))
                .show_inside(ui, |ui| {
                    panels::status_line(ui, &mut self.local, &state.status);
                });
        }
        if panels::udev_banner_visible(state.permission_hint, self.local.udev_dismissed) {
            Panel::top("udev")
                .frame(module_frame(true))
                .show_inside(ui, |ui| {
                    panels::udev_banner(ui, &mut self.local, state.permission_hint);
                });
        }
        let r = Panel::bottom("rack")
            .exact_size(RACK_HEIGHT)
            .resizable(false)
            .frame(panel_frame())
            .show_inside(ui, |ui| panels::rack(ui, state, actions));
        rep.rack = r.response.rect;
        rep.rack_bays = r.inner;
        rep.left = Panel::left("left")
            .exact_size(LEFT_WING_W)
            .resizable(false)
            .frame(panel_frame())
            .show_inside(ui, |ui| {
                panels::left_wing(ui, &mut self.local, state, actions);
            })
            .response
            .rect;
        rep.right = Panel::right("right")
            .exact_size(RIGHT_WING_W)
            .resizable(false)
            .frame(panel_frame())
            .show_inside(ui, |ui| {
                panels::right_wing(ui, &mut self.local, state, actions);
            })
            .response
            .rect;
        let c = egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show_inside(ui, |ui| {
                let area = ui.max_rect();
                paint_dotted_grid(ui.painter(), area, GRID_SPACING);
                // The drawing never needs more height than its capped width gives it, and the
                // spectrum keeps at least SPECTRUM_MIN_H: the drawing shrinks first.
                let bp_h = (area.height() * 0.58)
                    .min(blueprint::MAX_DRAWING_W / blueprint::ASPECT + 12.0)
                    .min(area.height() - SPECTRUM_MIN_H)
                    .max(0.0);
                let split = area.top() + bp_h;
                let bp = Rect::from_min_max(area.min, egui::pos2(area.right(), split))
                    .shrink2(Vec2::new(6.0, 6.0));
                let vz = Rect::from_min_max(egui::pos2(area.left(), split), area.max)
                    .shrink2(Vec2::new(6.0, 6.0));
                let kind = state.snapshot.kind;
                let input = blueprint::paint_blueprint(
                    ui,
                    bp,
                    kind,
                    &state.snapshot,
                    self.local.selected_control,
                    &labels::control_labels(&state.preset),
                );
                self.report.labels = input.labels.clone();
                self.report.shell = input.shell;
                if let Some(c) = input.clicked.or(input.held) {
                    self.local.selected_control = Some(c);
                }
                // Holding a pad on the drawing plays it, like the pad buttons on the left.
                let focused = ui.input(|i| i.focused);
                let pad = input.held.and_then(panels::pad_index).filter(|_| focused);
                if pad != self.local.blueprint_audition {
                    if let Some(prev) = self.local.blueprint_audition {
                        actions.push(UiAction::AuditionPad {
                            pad: prev,
                            down: false,
                        });
                    }
                    if let Some(p) = pad {
                        actions.push(UiAction::AuditionPad { pad: p, down: true });
                    }
                    self.local.blueprint_audition = pad;
                }
                self.report.blueprint = blueprint::drawing_rect(kind, bp);
                self.report.spectrum = vz;
                if visualizer::paint_visualizer(ui, vz, &self.viz) {
                    self.viz.mode = self.viz.mode.next();
                }
                area
            });
        rep.center = c.inner;
        rep.blueprint = self.report.blueprint;
        rep.labels = std::mem::take(&mut self.report.labels);
        rep.shell = self.report.shell;
        rep.spectrum = self.report.spectrum;
        self.report = rep;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, RawInput};
    use pulsepad_core::{ControllerKind, PermissionHint};

    fn run(ui: &mut PulsePadUi, size: Vec2, st: &UiViewState, input: RawInput) -> Vec<UiAction> {
        let ctx = Context::default();
        let mut raw = input;
        raw.screen_rect = Some(Rect::from_min_size(egui::Pos2::ZERO, size));
        let mut actions = Vec::new();
        #[allow(deprecated)]
        let _ = ctx.run(raw, |ctx| ui.show(ctx, st, &mut actions));
        actions
    }

    fn state(kind: ControllerKind) -> UiViewState {
        let mut st = UiViewState::default();
        st.snapshot.kind = kind;
        st.snapshot.connected = true;
        st.snapshot.lx = 0.4;
        st.snapshot.l2 = 0.5;
        st.snapshot.touch[0] = pulsepad_core::TouchPoint {
            active: true,
            x: 0.3,
            y: 0.5,
        };
        st.snapshot
            .set_button(pulsepad_core::ControlId::Cross, true);
        st.preset_names = vec!["Init".into(), "Pad".into()];
        st.preset.mod_slots[0].enabled = true;
        st.preset = st.preset.clone().normalized();
        st
    }

    /// Runs several frames in ONE context so layout settles, then returns the layout report.
    /// Factory preset 01's mapping (the UI crate cannot see the DSP presets): every label
    /// group has a role.
    fn preset_01_like() -> pulsepad_core::Preset {
        use pulsepad_core::{ModSlot, ModSource as S, ModTarget as T};
        let mut p = pulsepad_core::Preset::default();
        p.name = "01 · Obsidian Reese + Foley".into();
        p.octave_shift = true;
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
        for (slot, (source, target)) in p.mod_slots.iter_mut().zip(list) {
            *slot = ModSlot {
                enabled: true,
                source,
                target,
                depth: 0.5,
            };
        }
        p
    }

    #[test]
    fn labels_do_not_overlap_at_min_window() {
        let mut st = state(ControllerKind::DualSense);
        st.preset = preset_01_like();
        for size in [MIN_WINDOW, DEFAULT_WINDOW] {
            let r = settle(size, &st, true);
            assert_eq!(r.labels.len(), 8, "{size:?}: every group labelled");
            let shell = r.shell;
            for (i, a) in r.labels.iter().enumerate() {
                assert!(
                    r.center.contains_rect(*a),
                    "{size:?} label {a:?} outside centre"
                );
                assert!(
                    !a.intersects(shell),
                    "{size:?} label {a:?} on the shell {shell:?}"
                );
                for b in &r.labels[i + 1..] {
                    assert!(!a.intersects(*b), "{size:?} labels {a:?} and {b:?} overlap");
                }
            }
        }
    }

    fn settle(size: Vec2, st: &UiViewState, standalone: bool) -> LayoutReport {
        let ctx = Context::default();
        let (_tx, rx) = rtrb::RingBuffer::<f32>::new(64);
        let mut ui = PulsePadUi::new(standalone, rx);
        let mut actions = Vec::new();
        for _ in 0..4 {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            #[allow(deprecated)]
            let _ = ctx.run(raw, |c| ui.show(c, st, &mut actions));
        }
        ui.layout_report().clone()
    }

    /// Proves: header bounded, rack bays fit (nothing unreachable/clipped), stage has room,
    /// and no panel extends outside the screen - at both supported window sizes.
    #[test]
    fn layout_fits_at_min_and_default_window() {
        const HEADER_MAX: f32 = 64.0;
        const CENTER_MIN: f32 = 200.0;
        let mut with_banner = state(ControllerKind::DualSense);
        with_banner.permission_hint = PermissionHint::UdevRequired {
            udev_command: "sudo cp 70-pulsepad.rules /etc/udev/rules.d/",
        };
        for size in [MIN_WINDOW, DEFAULT_WINDOW] {
            for st in [state(ControllerKind::DualSense), with_banner.clone()] {
                let r = settle(size, &st, true);
                let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
                assert!(
                    r.header.height() <= HEADER_MAX,
                    "{size:?} header {} > {HEADER_MAX}",
                    r.header.height()
                );
                assert!(
                    r.header.height() > 20.0,
                    "header must exist: {:?}",
                    r.header
                );
                assert!(
                    r.center.height() >= CENTER_MIN,
                    "{size:?} centre stage only {}",
                    r.center.height()
                );
                assert_eq!(r.rack_bays.len(), 4);
                for (i, (inner, content)) in r.rack_bays.iter().enumerate() {
                    assert!(
                        content.y <= inner.height() + 0.5,
                        "{size:?} bay {i} content {} > visible {}",
                        content.y,
                        inner.height()
                    );
                    assert!(
                        inner.height() > 40.0 && r.rack.contains_rect(*inner),
                        "bay {i} {inner:?} outside rack {:?}",
                        r.rack
                    );
                }
                for (name, rect) in [
                    ("header", r.header),
                    ("rack", r.rack),
                    ("left", r.left),
                    ("right", r.right),
                    ("center", r.center),
                ] {
                    assert!(
                        screen.expand(0.5).contains_rect(rect),
                        "{size:?} {name} {rect:?} outside screen"
                    );
                }
                assert!(r.left.width() > 0.0 && r.right.width() > 0.0);
            }
        }
    }

    #[test]
    fn smoke_every_controller_kind_at_both_window_sizes_emits_no_actions() {
        for kind in [
            ControllerKind::DualSense,
            ControllerKind::DualSenseEdge,
            ControllerKind::DualShock4,
            ControllerKind::Xbox,
            ControllerKind::SwitchPro,
            ControllerKind::Generic,
        ] {
            for size in [DEFAULT_WINDOW, MIN_WINDOW] {
                for standalone in [true, false] {
                    let (_tx, rx) = rtrb::RingBuffer::<f32>::new(4096);
                    let mut ui = PulsePadUi::new(standalone, rx);
                    let actions = run(&mut ui, size, &state(kind), RawInput::default());
                    assert!(
                        actions.is_empty(),
                        "{kind:?} {size:?}: unexpected {actions:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn smoke_with_udev_hint_and_audio_in_every_viz_mode() {
        let (mut tx, rx) = rtrb::RingBuffer::<f32>::new(8192);
        for i in 0..4096 {
            tx.push((i as f32 * 0.1).sin()).unwrap();
        }
        let mut ui = PulsePadUi::new(true, rx);
        let mut st = state(ControllerKind::DualSense);
        st.permission_hint = PermissionHint::UdevRequired {
            udev_command: "sudo cp rules /etc/udev/rules.d/",
        };
        for _ in 0..3 {
            assert!(run(&mut ui, DEFAULT_WINDOW, &st, RawInput::default()).is_empty());
            ui.viz.mode = ui.viz.mode.next();
        }
        assert!(ui.viz.analyzer.bands_db().iter().any(|&d| d > -60.0));
    }

    /// Pressing a pad sends one audition down, releasing it sends one up, for the same pad.
    #[test]
    fn pad_press_and_release_audition_exactly_once() {
        let st = state(ControllerKind::DualSense);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_WINDOW);
        let mut found = false;
        'o: for yy in (250..680).step_by(10) {
            for xx in (10..220).step_by(20) {
                let pos = egui::pos2(xx as f32, yy as f32);
                let mut u = PulsePadUi::new(false, rtrb::RingBuffer::<f32>::new(8).1);
                let ctx = Context::default();
                let mut a = Vec::new();
                let mk = |events: Vec<Event>| RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                };
                let btn = |pressed| Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                for ev in [
                    vec![Event::PointerMoved(pos)],
                    vec![btn(true)],
                    vec![],
                    vec![btn(false)],
                    vec![],
                ] {
                    #[allow(deprecated)]
                    let _ = ctx.run(mk(ev), |c| u.show(c, &st, &mut a));
                }
                let aud: Vec<_> = a
                    .iter()
                    .filter(|x| matches!(x, UiAction::AuditionPad { .. }))
                    .cloned()
                    .collect();
                if let Some(UiAction::AuditionPad { pad, .. }) = aud.first().cloned() {
                    assert_eq!(
                        aud,
                        vec![
                            UiAction::AuditionPad { pad, down: true },
                            UiAction::AuditionPad { pad, down: false }
                        ]
                    );
                    found = true;
                    break 'o;
                }
            }
        }
        assert!(found, "no pad found in the left wing");
    }

    /// Holding a face button on the drawing plays its pad once and selects it.
    #[test]
    fn pressing_a_pad_on_the_drawing_auditions_it() {
        let st = state(ControllerKind::DualSense);
        let mut probe = PulsePadUi::new(false, rtrb::RingBuffer::<f32>::new(8).1);
        run(&mut probe, DEFAULT_WINDOW, &st, RawInput::default());
        let c = probe.report.center;
        let screen = Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_WINDOW);
        // Same split as `show`: the drawing fills the upper 58 % of the centre.
        let bp = Rect::from_min_max(c.min, egui::pos2(c.right(), c.top() + c.height() * 0.58))
            .shrink2(Vec2::new(6.0, 6.0));
        let mut seen = std::collections::BTreeSet::new();
        for want in panels::PAD_CONTROLS {
            // Centre of the pixels that hit this control.
            let hits: Vec<egui::Pos2> = (0..bp.height() as i32)
                .flat_map(|y| (0..bp.width() as i32).map(move |x| (x, y)))
                .map(|(x, y)| bp.min + Vec2::new(x as f32, y as f32))
                .filter(|p| {
                    blueprint::hit_test_control(ControllerKind::DualSense, bp, *p) == Some(want)
                })
                .collect();
            assert!(!hits.is_empty(), "{want:?} is on the drawing");
            let sum = hits.iter().fold(Vec2::ZERO, |a, p| a + p.to_vec2());
            let pos = (sum / hits.len() as f32).to_pos2();
            {
                let mut u = PulsePadUi::new(false, rtrb::RingBuffer::<f32>::new(8).1);
                let ctx = Context::default();
                let mut a = Vec::new();
                let mk = |events: Vec<Event>| RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                };
                let btn = |pressed| Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                for ev in [
                    vec![Event::PointerMoved(pos)],
                    vec![btn(true)],
                    vec![],
                    vec![btn(false)],
                    vec![],
                ] {
                    #[allow(deprecated)]
                    let _ = ctx.run(mk(ev), |c| u.show(c, &st, &mut a));
                }
                let aud: Vec<_> = a
                    .iter()
                    .filter(|x| matches!(x, UiAction::AuditionPad { .. }))
                    .cloned()
                    .collect();
                if let Some(UiAction::AuditionPad { pad, .. }) = aud.first().cloned() {
                    assert_eq!(
                        aud,
                        vec![
                            UiAction::AuditionPad { pad, down: true },
                            UiAction::AuditionPad { pad, down: false }
                        ],
                        "at {pos:?}"
                    );
                    assert_eq!(u.selected_control(), Some(panels::PAD_CONTROLS[pad]));
                    seen.insert(pad);
                }
            }
        }
        assert_eq!(
            seen.len(),
            pulsepad_core::PAD_COUNT,
            "every pad is playable: {seen:?}"
        );
    }

    fn loop_state(layers: [LoopLayer; 4], transport: LoopTransport) -> UiViewState {
        let mut st = state(ControllerKind::DualSense);
        st.looper = Some(LoopView {
            transport,
            layers,
            bpm: 90.0,
            beats_per_bar: 4,
            metronome: true,
            bars: 1,
            beat_pos: 1.5,
            offset_ms: 0.0,
            exporting: false,
        });
        st
    }

    fn loop_actions(d: &drive::Driver) -> Vec<LoopAction> {
        d.actions
            .iter()
            .filter_map(|a| match a {
                UiAction::Loop(l) => Some(l.clone()),
                _ => None,
            })
            .collect()
    }

    const ONE_LAYER: [LoopLayer; 4] = [
        LoopLayer::Playing,
        LoopLayer::Empty,
        LoopLayer::Empty,
        LoopLayer::Empty,
    ];

    #[test]
    fn loop_strip_buttons_emit_actions() {
        let st = loop_state(ONE_LAYER, LoopTransport::Playing);
        let mut d = drive::Driver::new(true, DEFAULT_WINDOW);
        d.frame(&st, vec![]);
        d.frame(&st, vec![]);
        let strip = d.ui.layout_report().loop_strip.expect("strip shown");
        for needle in [
            "\u{25CF}", "\u{25A0}", "Undo", "Clear", "click", "1", "Export",
        ] {
            let r = d
                .find_in(needle, strip)
                .unwrap_or_else(|| panic!("{needle:?} not in the strip"));
            d.click_at(&st, r.center());
        }
        assert_eq!(
            loop_actions(&d),
            vec![
                LoopAction::Record,
                LoopAction::PlayStop,
                LoopAction::Undo,
                LoopAction::Clear,
                LoopAction::SetMetronome(false),
                LoopAction::SetLayerMuted {
                    layer: 0,
                    muted: true
                },
                LoopAction::Export,
            ]
        );
    }

    #[test]
    fn loop_strip_is_absent_without_a_looper() {
        let with = loop_state(ONE_LAYER, LoopTransport::Playing);
        let without = state(ControllerKind::DualSense);
        for standalone in [true, false] {
            let a = settle(MIN_WINDOW, &with, standalone);
            let b = settle(MIN_WINDOW, &without, standalone);
            assert!(a.loop_strip.is_some());
            assert_eq!(b.loop_strip, None);
            assert_eq!((a.header, a.rack), (b.header, b.rack));
            let strip_h = a.loop_strip.unwrap().height();
            assert!((b.center.top() + strip_h - a.center.top()).abs() < 1.0);
        }
    }

    #[test]
    fn tempo_is_locked_while_layers_exist() {
        for (layers, want) in [(ONE_LAYER, false), ([LoopLayer::Empty; 4], true)] {
            let st = loop_state(layers, LoopTransport::Idle);
            let mut d = drive::Driver::new(true, DEFAULT_WINDOW);
            d.frame(&st, vec![]);
            d.frame(&st, vec![]);
            let strip = d.ui.layout_report().loop_strip.expect("strip shown");
            let r = d.find_in("90", strip).expect("bpm value shown");
            d.drag(&st, r.center(), Vec2::new(40.0, 0.0));
            let moved = loop_actions(&d)
                .iter()
                .any(|a| matches!(a, LoopAction::SetBpm(_)));
            assert_eq!(moved, want, "layers {layers:?}: {:?}", d.actions);
        }
    }

    #[test]
    fn layout_fits_with_the_loop_strip() {
        let st = loop_state(ONE_LAYER, LoopTransport::Playing);
        let mut d = drive::Driver::new(true, MIN_WINDOW);
        for _ in 0..4 {
            d.frame(&st, vec![]);
        }
        let r = d.ui.layout_report().clone();
        let strip = r.loop_strip.expect("strip shown");
        assert!(strip.height() <= 34.0, "one row: {strip:?}");
        assert!(strip.right() <= MIN_WINDOW.x + 0.5);
        let export = d.find_in("Export", strip).expect("whole strip visible");
        assert!(export.right() <= strip.right(), "{export:?} in {strip:?}");
        assert!(r.center.height() >= 200.0, "{:?}", r.center);
        for pad in ["TRIANGLE", "RIGHT"] {
            let t = d.find(pad).expect("last pad row drawn");
            // The pad is 34 px tall; its label sits 3 px below its top.
            assert!(
                t.top() - 3.0 + 34.0 <= r.left.bottom() + 0.5,
                "{pad} {t:?} below the wing {:?}",
                r.left
            );
        }
    }

    #[test]
    fn loop_offset_row_emits_action() {
        let mut st = popover_state();
        st.looper = loop_state(ONE_LAYER, LoopTransport::Playing).looper;
        let mut d = drive::Driver::new(true, DEFAULT_WINDOW);
        d.frame(&st, vec![]);
        d.click(&st, "\u{2699} Audio/MIDI");
        // The popover is painted last: the topmost "0" is its offset value.
        let r = d.find("0").expect("loop offset row");
        d.drag(&st, r.center(), Vec2::new(30.0, 0.0));
        let offs: Vec<f32> = loop_actions(&d)
            .iter()
            .filter_map(|a| match a {
                LoopAction::SetOffsetMs(v) => Some(*v),
                _ => None,
            })
            .collect();
        assert!(!offs.is_empty(), "{:?}", d.actions);
        assert!(
            offs.iter().all(|v| (-100.0..=100.0).contains(v)),
            "{offs:?}"
        );
    }

    fn popover_state() -> UiViewState {
        let mut st = state(ControllerKind::DualSense);
        st.audio_output_devices = vec!["Speakers".into(), "Headphones".into()];
        st.current_output_device = Some("Speakers".into());
        st.midi_outputs = vec!["Port A".into(), "Port B".into()];
        st.current_midi_out = Some("Port A".into());
        st.buffer_size = 128;
        st
    }

    #[test]
    fn audio_popover_dropdown_picks_a_device() {
        let st = popover_state();
        let mut d = drive::Driver::new(true, DEFAULT_WINDOW);
        d.frame(&st, vec![]);
        d.click(&st, "\u{2699} Audio/MIDI");
        d.click(&st, "Headphones");
        assert!(
            d.actions
                .contains(&UiAction::OpenAudioSettings(AudioSettingsChange {
                    output_device: Some("Headphones".into()),
                    ..Default::default()
                })),
            "{:?}",
            d.actions
        );
    }

    #[test]
    fn audio_popover_dropdown_picks_a_midi_port() {
        let st = popover_state();
        let mut d = drive::Driver::new(true, DEFAULT_WINDOW);
        d.frame(&st, vec![]);
        d.click(&st, "\u{2699} Audio/MIDI");
        d.click(&st, "Port B");
        assert!(
            d.actions
                .contains(&UiAction::OpenAudioSettings(AudioSettingsChange {
                    midi_out: Some("Port B".into()),
                    ..Default::default()
                })),
            "{:?}",
            d.actions
        );
    }

    #[test]
    fn preset_list_selects_a_preset() {
        let mut st = state(ControllerKind::DualSense);
        st.preset_names = vec!["Alpha".into(), "Beta".into(), "Gamma Long Name".into()];
        st.preset.name = "Alpha".into();
        let mut d = drive::Driver::new(true, DEFAULT_WINDOW);
        d.frame(&st, vec![]);
        d.click(&st, "Alpha");
        d.click(&st, "Gamma Long Name");
        assert!(
            d.actions.contains(&UiAction::SelectPreset(2)),
            "{:?}",
            d.actions
        );
    }

    #[test]
    fn wide_window_keeps_spectrum_tall_and_drawing_capped() {
        let st = state(ControllerKind::DualSense);
        for size in [Vec2::new(2000.0, 590.0), Vec2::new(2000.0, 1100.0)] {
            let rep = settle(size, &st, true);
            let (sp, bp, c) = (rep.spectrum, rep.blueprint, rep.center);
            assert!(sp.height() >= 110.0, "{size:?} spectrum {sp:?}");
            assert!(bp.width() <= 760.0, "{size:?} drawing {bp:?}");
            assert!(bp.width() > 300.0, "{size:?} drawing {bp:?}");
            // In a tall window the height the capped drawing does not use goes to the spectrum.
            if size.y > 1000.0 {
                assert!(sp.height() >= c.height() * 0.4, "{size:?} {sp:?} of {c:?}");
            }
        }
    }

    #[test]
    fn master_volume_slider_emits_action() {
        let mut st = state(ControllerKind::DualSense);
        st.master_volume = Some(1.0);
        let mut d = drive::Driver::new(true, DEFAULT_WINDOW);
        d.frame(&st, vec![]);
        let r = d.find("VOL").expect("volume caption");
        // The slider sits right of its caption; click a little into it.
        d.click_at(&st, egui::pos2(r.right() + 20.0, r.center().y));
        let v = d.actions.iter().find_map(|a| match a {
            UiAction::SetMasterVolume(v) => Some(*v),
            _ => None,
        });
        let v = v.unwrap_or_else(|| panic!("{:?}", d.actions));
        assert!((0.0..=1.0).contains(&v), "{v}");
        // Hidden without a value (the plugin): nothing to click.
        st.master_volume = None;
        let mut d = drive::Driver::new(false, DEFAULT_WINDOW);
        d.frame(&st, vec![]);
        assert!(d.find("VOL").is_none());
    }

    #[test]
    fn panic_button_click_emits_panic_action() {
        // Find the PANIC button by scanning the header band for a click that yields Panic.
        let st = state(ControllerKind::DualSense);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, DEFAULT_WINDOW);
        let mut found = false;
        'o: for yy in [38.0f32] {
            for xx in (300..1100).step_by(8) {
                let pos = egui::pos2(xx as f32, yy);
                let mut u = PulsePadUi::new(false, rtrb::RingBuffer::<f32>::new(8).1);
                let ctx = Context::default();
                let mut a = Vec::new();
                let mk = |events: Vec<Event>| RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                };
                #[allow(deprecated)]
                let _ = ctx.run(mk(vec![Event::PointerMoved(pos)]), |c| {
                    u.show(c, &st, &mut a)
                });
                let down = |pressed| Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                #[allow(deprecated)]
                let _ = ctx.run(mk(vec![down(true)]), |c| u.show(c, &st, &mut a));
                #[allow(deprecated)]
                let _ = ctx.run(mk(vec![down(false)]), |c| u.show(c, &st, &mut a));
                if a.contains(&UiAction::Panic) {
                    found = true;
                    break 'o;
                }
            }
        }
        assert!(
            found,
            "PANIC button should emit UiAction::Panic when clicked"
        );
    }
}

/// Headless click-by-text driver for UI tests: finds widgets by the text they paint.
#[cfg(test)]
pub(crate) mod drive {
    use super::*;
    use egui::{epaint::Shape, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput};

    pub struct Driver {
        pub ctx: Context,
        pub ui: PulsePadUi,
        pub size: Vec2,
        pub actions: Vec<UiAction>,
        pub last: Option<FullOutput>,
    }

    fn texts(s: &Shape, out: &mut Vec<(String, Rect)>) {
        match s {
            Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
            Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
            _ => {}
        }
    }

    impl Driver {
        pub fn new(standalone: bool, size: Vec2) -> Self {
            Self {
                ctx: Context::default(),
                ui: PulsePadUi::new(standalone, rtrb::RingBuffer::<f32>::new(64).1),
                size,
                actions: Vec::new(),
                last: None,
            }
        }

        pub fn frame(&mut self, st: &UiViewState, events: Vec<Event>) {
            let raw = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
                events,
                ..Default::default()
            };
            let (ui, actions) = (&mut self.ui, &mut self.actions);
            #[allow(deprecated)]
            let out = self.ctx.run(raw, |c| ui.show(c, st, actions));
            self.last = Some(out);
        }

        /// All painted text in the last frame, with screen rects (later = drawn on top).
        pub fn painted_text(&self) -> Vec<(String, Rect)> {
            let mut v = Vec::new();
            if let Some(o) = &self.last {
                for c in &o.shapes {
                    texts(&c.shape, &mut v);
                }
            }
            v
        }

        /// Rect of the topmost painted text equal to `needle` (exact, trimmed).
        pub fn find(&self, needle: &str) -> Option<Rect> {
            self.painted_text()
                .into_iter()
                .rev()
                .find(|(t, _)| t.trim() == needle)
                .map(|(_, r)| r)
        }

        /// Move, press and release at `pos`, then settle one more frame.
        pub fn click_at(&mut self, st: &UiViewState, pos: Pos2) {
            let b = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(st, vec![Event::PointerMoved(pos)]);
            self.frame(st, vec![b(true)]);
            self.frame(st, vec![b(false)]);
            self.frame(st, vec![]);
        }

        /// Rect of the topmost painted text equal to `needle` inside `area`.
        pub fn find_in(&self, needle: &str, area: Rect) -> Option<Rect> {
            self.painted_text()
                .into_iter()
                .rev()
                .find(|(t, r)| t.trim() == needle && area.contains(r.center()))
                .map(|(_, r)| r)
        }

        /// Press at `from`, move by `delta` in steps, release, then settle one more frame.
        pub fn drag(&mut self, st: &UiViewState, from: Pos2, delta: Vec2) {
            let b = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(st, vec![Event::PointerMoved(from)]);
            self.frame(st, vec![b(from, true)]);
            for k in 1..=4 {
                let p = from + delta * (k as f32 / 4.0);
                self.frame(st, vec![Event::PointerMoved(p)]);
            }
            self.frame(st, vec![b(from + delta, false)]);
            self.frame(st, vec![]);
        }

        /// Click the topmost text equal to `needle`; panics with the visible texts if absent.
        pub fn click(&mut self, st: &UiViewState, needle: &str) {
            let r = self.find(needle).unwrap_or_else(|| {
                let all: Vec<String> = self.painted_text().into_iter().map(|t| t.0).collect();
                panic!("no text {needle:?} on screen; saw {all:?}")
            });
            self.click_at(st, r.center());
        }
    }
}
