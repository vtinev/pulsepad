//! Window regions: header strip, udev banner, left wing, right wing, bottom rack.
use crate::blueprint::{control_level, control_name};
use crate::state::*;
use crate::theme::*;
use crate::widgets::*;
use egui::{
    epaint::StrokeKind, Align2, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, Vec2,
};
use pulsepad_core::*;

/// GUI-only state that is not part of the engine (selection, dismissals, local control tuning).
#[derive(Default)]
pub struct UiLocal {
    pub selected_control: Option<ControlId>,
    pub udev_dismissed: bool,
    pub status_text: String,
    pub status_since: Option<std::time::Instant>,
    pub status_dismissed: bool,
    /// Pad currently held down by the mouse.
    pub audition: Option<usize>,
}

/// Pad `i` mirrors this physical control (`✕ ○ □ △` then D-pad `▲ ▼ ◀ ▶`); same order as the
/// engine's pad indices.
pub const PAD_CONTROLS: [ControlId; PAD_COUNT] = [
    ControlId::Cross,
    ControlId::Circle,
    ControlId::Square,
    ControlId::Triangle,
    ControlId::DpadUp,
    ControlId::DpadDown,
    ControlId::DpadLeft,
    ControlId::DpadRight,
];
const PAD_NAMES: [&str; PAD_COUNT] = ["X", "O", "SQR", "TRI", "UP", "DN", "LT", "RT"];

/// Indices of mod slots to show: any slot that is enabled or has a source/target assigned.
pub fn mod_visible_slots(slots: &[ModSlot]) -> Vec<usize> {
    slots
        .iter()
        .enumerate()
        .filter(|(_, s)| s.enabled || s.source != ModSource::None || s.target != ModTarget::None)
        .map(|(i, _)| i)
        .collect()
}

/// First hidden (unassigned) slot, the one `+ Add` activates.
pub fn next_free_slot(slots: &[ModSlot]) -> Option<usize> {
    let vis = mod_visible_slots(slots);
    (0..slots.len().min(MOD_SLOT_COUNT)).find(|i| !vis.contains(i))
}

pub fn note_name(n: u8) -> String {
    const N: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    format!("{}{}", N[(n % 12) as usize], n as i32 / 12 - 1)
}

pub fn peak_dbfs(peak: f32) -> f32 {
    if peak.is_finite() && peak > 1e-3 {
        (20.0 * peak.log10()).clamp(-60.0, 0.0)
    } else {
        -60.0
    }
}

pub fn status_badge(s: &ControllerSnapshot, focus: bool) -> String {
    if !s.connected {
        return "NO CONTROLLER".into();
    }
    let kind = match s.kind {
        ControllerKind::DualSense | ControllerKind::DualSenseEdge => "DS5",
        ControllerKind::DualShock4 => "DS4",
        ControllerKind::Xbox => "XBOX",
        ControllerKind::SwitchPro => "PRO",
        ControllerKind::Generic => "PAD",
    };
    let conn = match s.connection {
        ConnectionKind::Usb => "USB",
        ConnectionKind::Bluetooth => "BT",
        ConnectionKind::StandardGamepad => "GP",
    };
    format!(
        "{kind} {conn} {}Hz {}%{}",
        s.poll_hz,
        s.battery_pct,
        if focus { " Focus" } else { "" }
    )
}

fn param(
    ui: &mut Ui,
    out: &mut Vec<UiAction>,
    label: &str,
    v: f32,
    range: (f32, f32),
    unit: &str,
    dec: usize,
    mk: impl FnOnce(f32) -> ParamChange,
) {
    if let Some(nv) = param_slider(ui, label, v, range, unit, dec) {
        out.push(UiAction::UpdateParam(mk(nv)));
    }
}

fn pick_dbg<T: PartialEq + Copy + std::fmt::Debug>(
    ui: &mut Ui,
    id: &str,
    cur: T,
    all: &[T],
) -> Option<T> {
    let names: Vec<String> = all.iter().map(|v| format!("{v:?}")).collect();
    let opts: Vec<(T, &str)> = all
        .iter()
        .zip(names.iter())
        .map(|(v, n)| (*v, n.as_str()))
        .collect();
    pick(ui, id, cur, &opts)
}

const SCALES: [ScaleKind; 9] = [
    ScaleKind::Chromatic,
    ScaleKind::Major,
    ScaleKind::Minor,
    ScaleKind::PentatonicMajor,
    ScaleKind::PentatonicMinor,
    ScaleKind::Dorian,
    ScaleKind::Phrygian,
    ScaleKind::Chord7th,
    ScaleKind::Chord9th,
];
const SOURCES: [ModSource; 15] = [
    ModSource::None,
    ModSource::LeftStickX,
    ModSource::LeftStickY,
    ModSource::RightStickX,
    ModSource::RightStickY,
    ModSource::L2,
    ModSource::R2,
    ModSource::GyroPitch,
    ModSource::GyroRoll,
    ModSource::GyroYaw,
    ModSource::Shake,
    ModSource::Touch1X,
    ModSource::Touch1Y,
    ModSource::Touch2X,
    ModSource::Touch2Y,
];
const TARGETS: [ModTarget; 16] = [
    ModTarget::None,
    ModTarget::Pitch,
    ModTarget::Volume,
    ModTarget::FilterCutoff,
    ModTarget::FilterResonance,
    ModTarget::FilterDrive,
    ModTarget::Bitcrush,
    ModTarget::DelayFeedback,
    ModTarget::DelayWet,
    ModTarget::ReverbWet,
    ModTarget::SamplerStart,
    ModTarget::SamplerPitch,
    ModTarget::DelayTime,
    ModTarget::Pan,
    ModTarget::Stutter,
    ModTarget::ReverbSize,
];
const CURVES: [(CurveKind, &str); 5] = [
    (CurveKind::Linear, "Linear"),
    (CurveKind::Exp, "Exp"),
    (CurveKind::Log, "Log"),
    (CurveKind::SCurve, "S-Curve"),
    (CurveKind::Stepped(8), "Stepped"),
];
const HAPTICS: [(HapticMode, &str); 3] = [
    (HapticMode::Off, "Off"),
    (HapticMode::SubBassFollower, "Sub-Bass Follower"),
    (HapticMode::PadHits, "Pad Hits"),
];

// ---------------------------------------------------------------- header

pub fn header(
    ui: &mut Ui,
    local: &mut UiLocal,
    st: &UiViewState,
    standalone: bool,
    out: &mut Vec<UiAction>,
) {
    let _ = local;
    // Two bounded rows inside a horizontal ScrollArea: header height stays ~2 rows at any width.
    egui::ScrollArea::horizontal()
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    led(ui, st.snapshot.connected);
                    ui.label(RichText::new("PULSEPAD").color(TEXT).strong());
                    ui.separator();
                    // Preset browser
                    let n = st.preset_names.len();
                    if ui.small_button("<").clicked() && n > 0 {
                        out.push(UiAction::SelectPreset((st.preset_index + n - 1) % n));
                    }
                    ui.label(RichText::new(&st.preset.name).color(AMBER_BRIGHT));
                    if ui.small_button(">").clicked() && n > 0 {
                        out.push(UiAction::SelectPreset((st.preset_index + 1) % n));
                    }
                    if ui.small_button("Save").clicked() {
                        out.push(UiAction::SavePreset(st.preset.name.clone()));
                    }
                    if ui.small_button("Init").clicked() {
                        out.push(UiAction::SelectPreset(0));
                    }
                    ui.separator();
                    if let Some(s) = pick_dbg(ui, "scale", st.preset.scale, &SCALES) {
                        out.push(UiAction::UpdateParam(ParamChange::Scale(s)));
                    }
                    let pc = st.preset.root_note % 12;
                    let roots: Vec<(u8, String)> = (0..12u8)
                        .map(|i| {
                            (
                                i,
                                note_name(i + 12)[..note_name(i + 12).len() - 1].to_string(),
                            )
                        })
                        .collect();
                    let opts: Vec<(u8, &str)> =
                        roots.iter().map(|(i, s)| (*i, s.as_str())).collect();
                    if let Some(new_pc) = pick(ui, "root", pc, &opts) {
                        let octave = st.preset.root_note / 12;
                        out.push(UiAction::UpdateParam(ParamChange::RootNote(
                            octave * 12 + new_pc,
                        )));
                    }
                    if chip(ui, "LATCH", st.preset.latch).clicked() {
                        out.push(UiAction::UpdateParam(ParamChange::QuantizeLatch(
                            !st.preset.latch,
                        )));
                    }
                    ui.label(
                        RichText::new(format!("MIDI OUT {}", st.midi_out_label))
                            .color(TEXT)
                            .size(10.0),
                    );
                    if let Some(dev) = &st.current_output_device {
                        ui.label(
                            RichText::new(format!("AUDIO OUT {dev}"))
                                .color(TEXT)
                                .size(10.0),
                        );
                    }
                });
                ui.horizontal(|ui| {
                    // Controller selector + status + focus
                    let sel_text = st
                        .controllers
                        .iter()
                        .find(|c| Some(&c.id) == st.selected_controller.as_ref())
                        .map(|c| c.label.clone())
                        .unwrap_or_else(|| "Auto".into());
                    egui::ComboBox::from_id_salt("ctrl_sel")
                        .selected_text(sel_text)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(st.selected_controller.is_none(), "Auto")
                                .clicked()
                            {
                                out.push(UiAction::SelectController(None));
                            }
                            for c in &st.controllers {
                                if ui
                                    .selectable_label(
                                        Some(&c.id) == st.selected_controller.as_ref(),
                                        &c.label,
                                    )
                                    .clicked()
                                {
                                    out.push(UiAction::SelectController(Some(c.id.clone())));
                                }
                            }
                        });
                    ui.label(
                        RichText::new(status_badge(&st.snapshot, st.focus_claimed))
                            .size(10.0)
                            .color(TEXT),
                    );
                    if chip(ui, "FOCUS", st.focus_claimed).clicked() {
                        out.push(UiAction::ClaimFocus);
                    }
                    ui.separator();
                    // Peak meter
                    for p in [st.visual.peak_l, st.visual.peak_r] {
                        let db = peak_dbfs(p);
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(44.0, 6.0), Sense::hover());
                        hbar(
                            ui,
                            rect,
                            (db + 60.0) / 60.0,
                            None,
                            if db > -1.0 { AMBER_BRIGHT } else { AMBER },
                        );
                    }
                    ui.label(
                        RichText::new(format!(
                            "{:>5.1} dBFS",
                            peak_dbfs(st.visual.peak_l.max(st.visual.peak_r))
                        ))
                        .size(10.0),
                    );
                    if ui
                        .add(
                            egui::Button::new(RichText::new("PANIC").color(DANGER))
                                .stroke(Stroke::new(1.0, DANGER)),
                        )
                        .clicked()
                    {
                        out.push(UiAction::Panic);
                    }
                    if standalone {
                        audio_midi_popover(ui, st, out);
                    }
                });
            });
        });
}

fn audio_midi_popover(ui: &mut Ui, st: &UiViewState, out: &mut Vec<UiAction>) {
    let btn = ui.button("\u{2699} Audio/MIDI");
    egui::Popup::menu(&btn).show(|ui| {
        ui.set_min_width(240.0);
        caption(ui, "Output device");
        let cur = st
            .current_output_device
            .clone()
            .unwrap_or_else(|| "Default".into());
        egui::ComboBox::from_id_salt("audio_dev")
            .selected_text(cur)
            .show_ui(ui, |ui| {
                for d in &st.audio_output_devices {
                    if ui
                        .selectable_label(st.current_output_device.as_ref() == Some(d), d)
                        .clicked()
                    {
                        out.push(UiAction::OpenAudioSettings(AudioSettingsChange {
                            output_device: Some(d.clone()),
                            ..Default::default()
                        }));
                    }
                }
            });
        caption(ui, "Buffer size");
        ui.horizontal(|ui| {
            for b in [64u32, 128, 256, 512, 1024] {
                if chip(ui, &b.to_string(), st.buffer_size == b).clicked() {
                    out.push(UiAction::OpenAudioSettings(AudioSettingsChange {
                        buffer_size: Some(b),
                        ..Default::default()
                    }));
                }
            }
        });
        caption(ui, "MIDI out");
        let cur = st
            .current_midi_out
            .as_deref()
            .unwrap_or(crate::state::NO_MIDI_LABEL);
        egui::ComboBox::from_id_salt("midi_dev")
            .selected_text(cur)
            .show_ui(ui, |ui| {
                let none = std::iter::once(crate::state::NO_MIDI_LABEL);
                for d in none.chain(st.midi_outputs.iter().map(String::as_str)) {
                    if ui.selectable_label(cur == d, d).clicked() {
                        out.push(UiAction::OpenAudioSettings(AudioSettingsChange {
                            midi_out: Some(d.to_string()),
                            ..Default::default()
                        }));
                    }
                }
            });
    });
}

/// Dismissible Linux udev banner; returns true if it should be shown this frame.
pub fn udev_banner_visible(hint: PermissionHint, dismissed: bool) -> bool {
    matches!(hint, PermissionHint::UdevRequired { .. }) && !dismissed
}

pub fn udev_banner(ui: &mut Ui, local: &mut UiLocal, hint: PermissionHint) {
    let PermissionHint::UdevRequired { udev_command } = hint else {
        return;
    };
    ui.horizontal(|ui| {
        ui.label(RichText::new("! Controller access blocked (udev rule needed):").color(WARN_TEXT));
        ui.label(RichText::new(udev_command).monospace().color(TEXT));
        if ui.small_button("Copy").clicked() {
            ui.ctx().copy_text(udev_command.to_string());
        }
        if ui.small_button("x").on_hover_text("Dismiss").clicked() {
            local.udev_dismissed = true;
        }
    });
}

/// How long a status line stays visible after it first appears.
pub const STATUS_VISIBLE_FOR: std::time::Duration = std::time::Duration::from_secs(10);

/// Tracks the host status text: a new text re-arms the line; it hides when dismissed, empty, or
/// older than [`STATUS_VISIBLE_FOR`].
pub fn status_line_visible(local: &mut UiLocal, status: &str, now: std::time::Instant) -> bool {
    if status.is_empty() {
        local.status_text.clear();
        local.status_since = None;
        return false;
    }
    if local.status_text != status {
        local.status_text = status.to_string();
        local.status_since = Some(now);
        local.status_dismissed = false;
    }
    let since = local.status_since.unwrap_or(now);
    !local.status_dismissed && now.saturating_duration_since(since) < STATUS_VISIBLE_FOR
}

/// Neutral (non-amber) status / error line with a dismiss button.
pub fn status_line(ui: &mut Ui, local: &mut UiLocal, status: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(status).color(WARN_TEXT));
        if ui.small_button("x").on_hover_text("Dismiss").clicked() {
            local.status_dismissed = true;
        }
    });
}

// ---------------------------------------------------------------- left wing

fn profile_mode(p: &TriggerProfile) -> (&'static str, Option<f32>) {
    match p {
        TriggerProfile::Off => ("Off", None),
        TriggerProfile::Spring { start, .. } => ("Spring", Some(*start)),
        TriggerProfile::Detent { start, .. } => ("Detent", Some(*start)),
        TriggerProfile::Buzz { start, .. } => ("Buzz", Some(*start)),
    }
}

pub fn left_wing(ui: &mut Ui, local: &mut UiLocal, st: &UiViewState, out: &mut Vec<UiAction>) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            module_header(ui, "Adaptive Triggers");
            for (name, lvl, prof) in [
                ("L2", st.snapshot.l2, &st.preset.l2_trigger),
                ("R2", st.snapshot.r2, &st.preset.r2_trigger),
            ] {
                let (mode, start) = profile_mode(prof);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name).size(10.0));
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(100.0, 12.0), Sense::hover());
                    hbar(ui, rect, lvl, start, AMBER);
                    ui.label(
                        RichText::new(format!("{:>3.0}% {mode}", lvl * 100.0))
                            .size(9.5)
                            .color(TEXT_DIM),
                    );
                });
            }
            ui.add_space(8.0);
            module_header(ui, "6-Axis IMU");
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 56.0), Sense::hover());
            paint_horizon(ui, rect, &st.snapshot.imu);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if st.snapshot.imu.shake > 0.3 {
                        "SHAKE!"
                    } else {
                        "shake -"
                    })
                    .size(9.5)
                    .color(if st.snapshot.imu.shake > 0.3 {
                        AMBER_BRIGHT
                    } else {
                        TEXT_DIM
                    }),
                );
                if ui.small_button("Zero / Recenter").clicked() {
                    out.push(UiAction::RecenterImu);
                }
            });
            ui.add_space(8.0);
            module_header(ui, "Pad Bank");
            pad_bank(ui, local, st, out);
        });
}

fn paint_horizon(ui: &Ui, rect: Rect, imu: &ImuState) {
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), MODULE_A);
    paint_dotted_grid(&p.with_clip_rect(rect), rect, GRID_SPACING);
    let c = rect.center();
    let roll = imu.roll.clamp(-1.0, 1.0) * 0.8;
    let dy = imu.pitch.clamp(-1.0, 1.0) * rect.height() * 0.35;
    let half = rect.width() * 0.4;
    let d = Vec2::new(roll.cos(), roll.sin()) * half;
    let mid = c + Vec2::new(0.0, dy);
    let col = if imu.pitch.abs() + imu.roll.abs() > 0.02 {
        AMBER
    } else {
        GRAPHITE
    };
    p.with_clip_rect(rect)
        .line_segment([mid - d, mid + d], Stroke::new(1.5, col));
    p.circle_filled(mid, 3.0, AMBER_BRIGHT);
    p.rect_stroke(rect, CornerRadius::same(2), hairline(), StrokeKind::Inside);
}

fn pad_label(st: &UiViewState, i: usize) -> String {
    let Some(cfg) = st.preset.pads.get(i) else {
        return "-".into();
    };
    match cfg.role {
        PadRole::Sampler | PadRole::Both => {
            let name = st
                .pad_sample_names
                .iter()
                .find(|(p, _)| *p == i)
                .map(|(_, n)| n.as_str())
                .unwrap_or("sample");
            name.chars().take(7).collect()
        }
        PadRole::Synth if st.preset.scale.is_chord() => "chord".into(),
        PadRole::Synth => note_name(cfg.midi_note),
    }
}

fn pad_bank(ui: &mut Ui, local: &mut UiLocal, st: &UiViewState, out: &mut Vec<UiAction>) {
    let ctx = ui.ctx().clone();
    let dropped: Vec<_> = ctx.input(|i| i.raw.dropped_files.clone());
    let hovering_file = ctx.input(|i| !i.raw.hovered_files.is_empty());
    let pointer = ctx.input(|i| i.pointer.latest_pos());
    if !ctx.input(|i| i.focused) {
        if let Some(pad) = local.audition.take() {
            out.push(UiAction::AuditionPad { pad, down: false });
        }
    }
    let w = (ui.available_width() - 6.0) / 2.0;
    egui::Grid::new("pads").spacing([6.0, 6.0]).show(ui, |ui| {
        for row in 0..4 {
            for col in 0..2 {
                // 2x4: left column = face pads, right column = d-pad pads
                let i = col * 4 + row;
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 38.0), Sense::click());
                let ctl = PAD_CONTROLS[i];
                let vel = if st.snapshot.connected {
                    control_level(&st.snapshot, ctl)
                } else {
                    0.0
                };
                let over = pointer.is_some_and(|p| rect.contains(p));
                let p = ui.painter();
                p.rect_filled(
                    rect,
                    CornerRadius::same(2),
                    if vel > 0.0 {
                        amber_alpha(0.14 + 0.4 * vel)
                    } else {
                        MODULE_B
                    },
                );
                let sel = local.selected_control == Some(ctl);
                let sc = if hovering_file && over {
                    AMBER_BRIGHT
                } else if vel > 0.0 {
                    AMBER
                } else if sel {
                    TEXT
                } else {
                    BORDER
                };
                p.rect_stroke(
                    rect,
                    CornerRadius::same(2),
                    Stroke::new(1.0, sc),
                    StrokeKind::Inside,
                );
                p.text(
                    rect.left_top() + Vec2::new(4.0, 3.0),
                    Align2::LEFT_TOP,
                    PAD_NAMES[i],
                    FontId::monospace(9.0),
                    TEXT_DIM,
                );
                p.text(
                    rect.center() + Vec2::new(0.0, 5.0),
                    Align2::CENTER_CENTER,
                    pad_label(st, i),
                    FontId::monospace(10.5),
                    if vel > 0.0 { AMBER_BRIGHT } else { TEXT },
                );
                let held = resp.is_pointer_button_down_on();
                if held && local.audition != Some(i) {
                    if let Some(prev) = local.audition.replace(i) {
                        out.push(UiAction::AuditionPad {
                            pad: prev,
                            down: false,
                        });
                    }
                    local.selected_control = Some(ctl);
                    out.push(UiAction::AuditionPad { pad: i, down: true });
                } else if !held && local.audition == Some(i) {
                    local.audition = None;
                    out.push(UiAction::AuditionPad {
                        pad: i,
                        down: false,
                    });
                }
                if over {
                    for f in &dropped {
                        if let Some(path) = &f.path {
                            out.push(UiAction::DropWav {
                                pad: i,
                                path: path.clone(),
                            });
                        }
                    }
                }
            }
            ui.end_row();
        }
    });
}

// ---------------------------------------------------------------- right wing

fn pad_index(c: ControlId) -> Option<usize> {
    PAD_CONTROLS.iter().position(|p| *p == c)
}

pub fn right_wing(ui: &mut Ui, local: &mut UiLocal, st: &UiViewState, out: &mut Vec<UiAction>) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            inspector(ui, local, st, out);
            ui.add_space(8.0);
            mod_matrix(ui, st, out);
        });
}

fn inspector(ui: &mut Ui, local: &mut UiLocal, st: &UiViewState, out: &mut Vec<UiAction>) {
    module_header(ui, "Input Inspector");
    let Some(ctl) = local.selected_control else {
        ui.label(RichText::new("Click a control on the blueprint").color(TEXT_DIM));
        return;
    };
    ui.label(RichText::new(control_name(ctl)).color(TEXT));
    let pad = pad_index(ctl);
    let is_button = ctl.button_bit().is_some();
    let shape = st.preset.shape_for(ctl);
    let curve = match pad {
        Some(i) => st.preset.pads.get(i).map(|p| p.curve).unwrap_or_default(),
        None => shape.curve,
    };
    if is_button && pad.is_none() {
        inspector_tail(ui, ctl, st, out);
        return;
    }
    // response curve graph with live dot
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 84.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), MODULE_A);
    paint_dotted_grid(&p.with_clip_rect(rect), rect, GRID_SPACING);
    let to = |x: f32, y: f32| {
        Pos2::new(
            rect.left() + 4.0 + x * (rect.width() - 8.0),
            rect.bottom() - 4.0 - y * (rect.height() - 8.0),
        )
    };
    let pts: Vec<Pos2> = (0..=48)
        .map(|k| {
            let x = k as f32 / 48.0;
            to(x, curve.apply(x))
        })
        .collect();
    p.add(egui::Shape::line(pts, Stroke::new(1.2, AMBER)));
    let live = control_level(&st.snapshot, ctl);
    p.circle_filled(to(live, curve.apply(live)), 3.5, AMBER_BRIGHT);
    p.rect_stroke(rect, CornerRadius::same(2), hairline(), StrokeKind::Inside);
    if let Some(c) = pick(
        ui,
        "curve",
        std::mem::discriminant(&curve),
        &CURVES.map(|(c, n)| (std::mem::discriminant(&c), n)),
    ) {
        let new = CURVES
            .iter()
            .find(|(k, _)| std::mem::discriminant(k) == c)
            .map(|(k, _)| *k)
            .unwrap_or_default();
        match pad {
            Some(i) => out.push(UiAction::UpdateParam(ParamChange::PadCurve {
                pad: i,
                curve: new,
            })),
            None => {
                for &control in shape_group(ctl) {
                    out.push(UiAction::UpdateParam(ParamChange::ControlCurve {
                        control,
                        curve: new,
                    }));
                }
            }
        }
    }
    if !is_button {
        if let Some(v) = param_slider(ui, "Deadzone", shape.deadzone, (0.0, 0.5), "", 2) {
            for &control in shape_group(ctl) {
                out.push(UiAction::UpdateParam(ParamChange::ControlDeadzone {
                    control,
                    value: v,
                }));
            }
        }
        if let Some(v) = param_slider(ui, "Smooth", shape.smoothing_ms, (0.0, 200.0), "ms", 0) {
            for &control in shape_group(ctl) {
                out.push(UiAction::UpdateParam(ParamChange::ControlSmoothingMs {
                    control,
                    ms: v,
                }));
            }
        }
    }
    inspector_tail(ui, ctl, st, out);
}

/// ARP chip; when on, division and pattern chips plus BPM, Gate and Octaves sliders.
/// Arpeggiator settings, shown only while ARP (on the Bay 01 title line) is on.
fn arp_controls(ui: &mut Ui, arp: &ArpParams, out: &mut Vec<UiAction>) {
    if !arp.enabled {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        for (d, name) in [
            (ArpDivision::Quarter, "1/4"),
            (ArpDivision::Eighth, "1/8"),
            (ArpDivision::Sixteenth, "1/16"),
        ] {
            if chip(ui, name, arp.division == d).clicked() {
                out.push(UiAction::UpdateParam(ParamChange::ArpDivision(d)));
            }
        }
        for (pt, name) in [
            (ArpPattern::Up, "UP"),
            (ArpPattern::Down, "DN"),
            (ArpPattern::UpDown, "UP/DN"),
        ] {
            if chip(ui, name, arp.pattern == pt).clicked() {
                out.push(UiAction::UpdateParam(ParamChange::ArpPattern(pt)));
            }
        }
    });
    param(
        ui,
        out,
        "BPM",
        arp.bpm,
        (40.0, 300.0),
        "",
        0,
        ParamChange::ArpBpm,
    );
    param(
        ui,
        out,
        "Gate",
        arp.gate,
        (0.1, 0.95),
        "",
        2,
        ParamChange::ArpGate,
    );
    param(
        ui,
        out,
        "Octaves",
        arp.octaves as f32,
        (1.0, 3.0),
        "",
        0,
        |v| ParamChange::ArpOctaves(v.round() as u8),
    );
}

/// Controls edited together: both axes of a stick, all four touch axes.
fn shape_group(ctl: ControlId) -> &'static [ControlId] {
    use ControlId as C;
    match ctl {
        C::LeftStickX | C::LeftStickY => &[C::LeftStickX, C::LeftStickY],
        C::RightStickX | C::RightStickY => &[C::RightStickX, C::RightStickY],
        C::Touch1X | C::Touch1Y | C::Touch2X | C::Touch2Y => {
            &[C::Touch1X, C::Touch1Y, C::Touch2X, C::Touch2Y]
        }
        C::L2 => &[C::L2],
        C::R2 => &[C::R2],
        C::GyroPitch => &[C::GyroPitch],
        C::GyroRoll => &[C::GyroRoll],
        C::GyroYaw => &[C::GyroYaw],
        C::Shake => &[C::Shake],
        _ => &[],
    }
}

/// Inspector rows after the response editor: L2/R2 adaptive trigger, pad MIDI note.
fn inspector_tail(ui: &mut Ui, ctl: ControlId, st: &UiViewState, out: &mut Vec<UiAction>) {
    let pad = pad_index(ctl);
    if matches!(ctl, ControlId::L2 | ControlId::R2) {
        let left = ctl == ControlId::L2;
        let cur = if left {
            st.preset.l2_trigger
        } else {
            st.preset.r2_trigger
        };
        let (mode, _) = profile_mode(&cur);
        caption(ui, "Adaptive trigger");
        ui.horizontal(|ui| {
            for (name, p) in [
                ("Off", TriggerProfile::Off),
                (
                    "Spring",
                    TriggerProfile::Spring {
                        start: 0.3,
                        force: 0.6,
                    },
                ),
                (
                    "Detent",
                    TriggerProfile::Detent {
                        start: 0.3,
                        end: 0.6,
                        force: 0.7,
                    },
                ),
                (
                    "Buzz",
                    TriggerProfile::Buzz {
                        start: 0.3,
                        frequency_hz: 30,
                        force: 0.5,
                    },
                ),
            ] {
                if chip(ui, name, mode == name).clicked() {
                    out.push(UiAction::UpdateParam(ParamChange::TriggerProfile {
                        left,
                        profile: p,
                    }));
                }
            }
        });
    }
    if let Some(i) = pad {
        if let Some(cfg) = st.preset.pads.get(i) {
            param(
                ui,
                out,
                "MIDI Note",
                cfg.midi_note as f32,
                (0.0, 127.0),
                "",
                0,
                |v| ParamChange::PadNote {
                    pad: i,
                    note: v.round() as u8,
                },
            );
        }
    }
}

fn mod_matrix(ui: &mut Ui, st: &UiViewState, out: &mut Vec<UiAction>) {
    let slots = &st.preset.mod_slots;
    module_header(
        ui,
        &format!(
            "Mod Matrix {}/{}",
            mod_visible_slots(slots).len(),
            MOD_SLOT_COUNT
        ),
    );
    for i in mod_visible_slots(slots) {
        let s = slots[i];
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("{:02}", i + 1))
                    .size(9.5)
                    .color(TEXT_DIM),
            );
            if chip(ui, if s.enabled { "ON" } else { "--" }, s.enabled).clicked() {
                out.push(UiAction::UpdateParam(ParamChange::ModEnabled {
                    slot: i,
                    enabled: !s.enabled,
                }));
            }
        });
        ui.horizontal(|ui| {
            if let Some(v) = pick_dbg(ui, &format!("msrc{i}"), s.source, &SOURCES) {
                out.push(UiAction::UpdateParam(ParamChange::ModSource {
                    slot: i,
                    source: v,
                }));
            }
            ui.label("->");
            if let Some(v) = pick_dbg(ui, &format!("mtgt{i}"), s.target, &TARGETS) {
                out.push(UiAction::UpdateParam(ParamChange::ModTarget {
                    slot: i,
                    target: v,
                }));
            }
        });
        if let Some(v) = param_slider(ui, "Depth", s.depth * 100.0, (-100.0, 100.0), "%", 0) {
            out.push(UiAction::UpdateParam(ParamChange::ModDepth {
                slot: i,
                depth: v / 100.0,
            }));
        }
        ui.add_space(2.0);
    }
    if let Some(free) = next_free_slot(slots) {
        if ui.button("+ Add").clicked() {
            out.push(UiAction::UpdateParam(ParamChange::ModEnabled {
                slot: free,
                enabled: true,
            }));
        }
    }
}

// ---------------------------------------------------------------- bottom rack

/// Returns `(visible inner rect, content size)` per bay scroll area.
pub fn rack(ui: &mut Ui, st: &UiViewState, out: &mut Vec<UiAction>) -> Vec<(Rect, Vec2)> {
    let p = &st.preset;
    let mut reports = Vec::new();
    let area = ui.available_rect_before_wrap();
    let gap = 6.0;
    let colw = ((area.width() - 3.0 * gap) / 4.0).floor();
    let mut cols: Vec<Ui> = (0..4)
        .map(|k| {
            let x = area.left() + k as f32 * (colw + gap);
            ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(Rect::from_min_size(
                        Pos2::new(x, area.top()),
                        Vec2::new(colw, area.height()),
                    ))
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            )
        })
        .collect();
    ui.allocate_rect(area, Sense::hover());
    {
        reports.push(bay(&mut cols[0], 0, |ui| {
            module_header_with(ui, "Bay 01 - Poly Synth", |ui| {
                if chip(ui, "ARP", p.arp.enabled).clicked() {
                    out.push(UiAction::UpdateParam(ParamChange::ArpEnabled(
                        !p.arp.enabled,
                    )));
                }
            });
            const MORPH: [&str; 4] = ["Saw", "Pulse", "Sine", "2-Op FM"];
            let m = p.synth.wave_morph.clamp(0.0, 3.0);
            ui.horizontal_wrapped(|ui| {
                for (k, n) in MORPH.iter().enumerate() {
                    if chip(ui, n, m.round() as usize == k).clicked() {
                        out.push(UiAction::UpdateParam(ParamChange::WaveMorph(k as f32)));
                    }
                }
            });
            param(
                ui,
                out,
                "Detune",
                p.synth.unison_detune_cents,
                (0.0, 50.0),
                "c",
                1,
                ParamChange::UnisonDetune,
            );
            param(
                ui,
                out,
                "Attack",
                p.synth.attack_s,
                (0.001, 2.0),
                "s",
                3,
                ParamChange::Attack,
            );
            param(
                ui,
                out,
                "Decay",
                p.synth.decay_s,
                (0.0, 2.0),
                "s",
                2,
                ParamChange::Decay,
            );
            param(
                ui,
                out,
                "Sustain",
                p.synth.sustain,
                (0.0, 1.0),
                "",
                2,
                ParamChange::Sustain,
            );
            param(
                ui,
                out,
                "Release",
                p.synth.release_s,
                (0.01, 5.0),
                "s",
                2,
                ParamChange::Release,
            );
            param(
                ui,
                out,
                "Sub",
                p.synth.sub_level,
                (0.0, 1.0),
                "",
                2,
                ParamChange::SubLevel,
            );
            arp_controls(ui, &p.arp, out);
        }));
        reports.push(bay(&mut cols[1], 1, |ui| {
            module_header(ui, "Bay 02 - Filter + Drive");
            ui.horizontal_wrapped(|ui| {
                if chip(ui, "12 dB", !p.filter.slope_24db).clicked() {
                    out.push(UiAction::UpdateParam(ParamChange::FilterSlope24(false)));
                }
                if chip(ui, "24 dB", p.filter.slope_24db).clicked() {
                    out.push(UiAction::UpdateParam(ParamChange::FilterSlope24(true)));
                }
            });
            param(
                ui,
                out,
                "Cutoff",
                p.filter.cutoff_hz,
                (20.0, 20_000.0),
                "Hz",
                0,
                ParamChange::FilterCutoff,
            );
            param(
                ui,
                out,
                "Reson",
                p.filter.resonance,
                (0.0, 1.0),
                "",
                2,
                ParamChange::FilterResonance,
            );
            param(
                ui,
                out,
                "Drive",
                p.filter.drive,
                (0.0, 1.0),
                "",
                2,
                ParamChange::FilterDrive,
            );
        }));
        reports.push(bay(&mut cols[2], 2, |ui| {
            module_header(ui, "Bay 03 - Sample Kit");
            param(
                ui,
                out,
                "Start",
                p.sampler.start,
                (0.0, 1.0),
                "",
                2,
                ParamChange::SamplerStart,
            );
            param(
                ui,
                out,
                "Punch",
                p.sampler.punch,
                (0.0, 1.0),
                "",
                2,
                ParamChange::SamplerPunch,
            );
            param(
                ui,
                out,
                "Pitch",
                p.sampler.pitch_semitones,
                (-12.0, 12.0),
                "st",
                1,
                ParamChange::SamplerPitch,
            );
            param(
                ui,
                out,
                "Balance",
                p.sampler.balance,
                (-1.0, 1.0),
                "",
                2,
                ParamChange::SamplerBalance,
            );
        }));
        reports.push(bay(&mut cols[3], 3, |ui| {
            module_header(ui, "Bay 04 - FX + Haptics");
            param(
                ui,
                out,
                "Crush bits",
                p.fx.bitcrush_bits,
                (1.0, 16.0),
                "",
                1,
                ParamChange::BitcrushBits,
            );
            param(
                ui,
                out,
                "Crush rate",
                p.fx.bitcrush_rate,
                (0.01, 1.0),
                "",
                2,
                ParamChange::BitcrushRate,
            );
            param(
                ui,
                out,
                "Delay time",
                p.fx.delay_time_s,
                (0.01, 2.0),
                "s",
                2,
                ParamChange::DelayTime,
            );
            param(
                ui,
                out,
                "Delay wet",
                p.fx.delay_wet,
                (0.0, 1.0),
                "",
                2,
                ParamChange::DelayWet,
            );
            param(
                ui,
                out,
                "Reverb wet",
                p.fx.reverb_wet,
                (0.0, 1.0),
                "",
                2,
                ParamChange::ReverbWet,
            );
            param(
                ui,
                out,
                "Reverb size",
                p.fx.reverb_size,
                (0.0, 1.0),
                "",
                2,
                ParamChange::ReverbSize,
            );
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Haptic").size(9.5).color(TEXT_DIM));
                if let Some(h) = pick(ui, "haptic", p.haptics, &HAPTICS) {
                    out.push(UiAction::UpdateParam(ParamChange::Haptics(h)));
                }
            });
        }));
    }
    reports
}

fn bay(ui: &mut Ui, id: usize, add: impl FnOnce(&mut Ui)) -> (Rect, Vec2) {
    let w = ui.available_width();
    let o = egui::ScrollArea::vertical()
        .id_salt(("bay", id))
        .max_width(w)
        .auto_shrink([false, false])
        .show(ui, add);
    (o.inner_rect, o.content_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots_with(active: &[usize]) -> Vec<ModSlot> {
        let mut v = vec![ModSlot::default(); MOD_SLOT_COUNT];
        for &i in active {
            v[i].enabled = true;
        }
        v
    }

    #[test]
    fn sampler_pad_label_shows_the_loaded_sample_name() {
        let mut st = UiViewState::default();
        st.preset.pads[0].role = PadRole::Sampler;
        assert_eq!(pad_label(&st, 0), "sample");
        st.pad_sample_names.push((0, "kick_long_01".into()));
        assert_eq!(pad_label(&st, 0), "kick_lo");
    }

    #[test]
    fn mod_matrix_hides_unassigned_until_add() {
        let s = slots_with(&[]);
        assert!(mod_visible_slots(&s).is_empty());
        assert_eq!(next_free_slot(&s), Some(0));
        let mut s = slots_with(&[0, 1]);
        s[5].source = ModSource::L2; // assigned but disabled still visible
        assert_eq!(mod_visible_slots(&s), vec![0, 1, 5]);
        assert_eq!(next_free_slot(&s), Some(2));
    }

    #[test]
    fn all_sixteen_slots_are_addressable() {
        let all: Vec<usize> = (0..16).collect();
        let s = slots_with(&all);
        assert_eq!(mod_visible_slots(&s).len(), 16);
        assert_eq!(next_free_slot(&s), None);
    }

    #[test]
    fn udev_banner_only_when_required_and_not_dismissed() {
        let h = PermissionHint::UdevRequired {
            udev_command: "sudo x",
        };
        assert!(udev_banner_visible(h, false));
        assert!(!udev_banner_visible(h, true));
        assert!(!udev_banner_visible(PermissionHint::None, false));
    }

    #[test]
    fn status_line_shows_then_fades_and_can_be_dismissed() {
        use std::time::{Duration, Instant};
        let mut l = UiLocal::default();
        let t0 = Instant::now();
        assert!(!status_line_visible(&mut l, "", t0));
        assert!(status_line_visible(&mut l, "audio: no device", t0));
        assert!(status_line_visible(
            &mut l,
            "audio: no device",
            t0 + Duration::from_secs(5)
        ));
        assert!(!status_line_visible(
            &mut l,
            "audio: no device",
            t0 + STATUS_VISIBLE_FOR
        ));
        // a new message re-arms the line
        let t1 = t0 + Duration::from_secs(30);
        assert!(status_line_visible(&mut l, "wav: bad file", t1));
        l.status_dismissed = true;
        assert!(!status_line_visible(&mut l, "wav: bad file", t1));
        assert!(!status_line_visible(&mut l, "", t1));
        assert!(status_line_visible(&mut l, "wav: bad file", t1));
    }

    #[test]
    fn helpers_format_values() {
        assert_eq!(note_name(60), "C4");
        assert_eq!(note_name(69), "A4");
        assert_eq!(peak_dbfs(1.0), 0.0);
        assert_eq!(peak_dbfs(0.0), -60.0);
        assert_eq!(peak_dbfs(f32::NAN), -60.0);
        let mut s = ControllerSnapshot::default();
        assert_eq!(status_badge(&s, false), "NO CONTROLLER");
        s.connected = true;
        s.kind = ControllerKind::DualSense;
        s.battery_pct = 87;
        s.poll_hz = 250;
        assert_eq!(status_badge(&s, true), "DS5 USB 250Hz 87% Focus");
    }
}
