#![allow(unknown_lints, float_literal_f32_fallback)]
//! PulsePad "Obsidian CAD" vector-studio UI built on `egui` (no windowing deps; hosts bring their own).
pub mod blueprint;
pub mod bridge;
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
                let split = area.top() + area.height() * 0.58;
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
                );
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
                if visualizer::paint_visualizer(ui, vz, &self.viz) {
                    self.viz.mode = self.viz.mode.next();
                }
                area
            });
        rep.center = c.inner;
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
