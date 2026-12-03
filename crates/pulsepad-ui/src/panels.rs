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
    /// Pad held down by the mouse on the controller drawing.
    pub blueprint_audition: Option<usize>,
    /// Running as the standalone app (L3 / R3 / PS only act there).
    pub standalone: bool,
}

/// Nothing selected: how to use the drawing, and what each button does (click one to inspect).
fn inspector_empty(ui: &mut Ui, local: &mut UiLocal) {
    ui.label(
        RichText::new(
            "Click a control on the controller to shape its response. Hold a pad to play it.",
        )
        .size(10.0)
        .color(LABEL),
    );
    ui.add_space(6.0);
    caption(ui, "Buttons");
    use ControlId::*;
    let mut rows: Vec<(&str, ControlId, &str)> = vec![
        ("L1 / R1", L1, "Octave down / up"),
        ("TOUCHPAD", TouchClick, "Press: stutter"),
        ("MUTE", Mute, "App audio on / off"),
        ("OPT+CREATE", Options, "Panic"),
    ];
    if local.standalone {
        rows.extend([
            ("L3", L3, "Latch on / off"),
            ("R3", R3, "Arpeggiator on / off"),
            ("PS", Ps, "Next · L1+PS: back"),
            ("CREATE", Create, "Loop · hold: clear"),
            ("OPTIONS", Options, "Play/stop · hold: undo"),
        ]);
    }
    for (name, ctl, what) in rows {
        let r = ui
            .horizontal(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(72.0, 16.0),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_min_width(72.0);
                        ui.label(RichText::new(name).size(9.5).color(TEXT));
                    },
                );
                ui.label(RichText::new(what).size(9.5).color(LABEL));
            })
            .response
            .interact(Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if r.clicked() {
            local.selected_control = Some(ctl);
        }
    }
}

/// What a non-pad button does, for the Input Inspector.
pub fn button_role(ctl: ControlId, standalone: bool) -> Option<&'static str> {
    use ControlId::*;
    let app_only = |s| {
        if standalone {
            s
        } else {
            "No action in the plugin"
        }
    };
    Some(match ctl {
        L1 => "Hold: pads one octave down (when Octave shift is on)",
        R1 => "Hold: pads one octave up (when Octave shift is on)",
        L3 => app_only("Press: latch on / off"),
        R3 => app_only("Press: arpeggiator on / off"),
        Ps => app_only("Press: next preset"),
        Mute => "Press: app audio on / off (MIDI keeps playing; the button lights while off)",
        TouchClick | Touch1X | Touch1Y => "Press and hold the touchpad: stutter at full depth",
        Create if standalone => "Loop: record · hold: clear (with Options: panic)",
        Options if standalone => "Loop: play / stop · hold: undo (with Create: panic)",
        Options | Create => "Hold Options + Create: panic (all notes off)",
        _ => return None,
    })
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
const PAD_NAMES: [&str; PAD_COUNT] = [
    "CROSS", "CIRCLE", "SQUARE", "TRIANGLE", "UP", "DOWN", "LEFT", "RIGHT",
];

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
    let mut parts = vec![kind.to_string(), conn.to_string()];
    if s.poll_hz > 0 {
        parts.push(format!("{} Hz", s.poll_hz));
    }
    parts.push(format!("{}%", s.battery_pct));
    if focus {
        parts.push("Focus".into());
    }
    parts.join(" · ")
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
const TARGETS: [ModTarget; 18] = [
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
    ModTarget::Tape,
    ModTarget::Vibrato,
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
    // Two aligned rows of fixed-height groups. Row 1: the instrument (preset, scale, latch).
    // Row 2: input and output (controller, MIDI/audio out, meter, panic, device settings).
    ui.spacing_mut().interact_size.y = 20.0;
    ui.spacing_mut().button_padding = Vec2::new(7.0, 2.0);
    ui.horizontal(|ui| {
        led(ui, st.snapshot.connected);
        ui.label(RichText::new("PULSEPAD").color(TEXT).strong().size(12.0));
        group_gap(ui);
        caption(ui, "Preset");
        let n = st.preset_names.len();
        if ui.small_button("\u{25C0}").clicked() && n > 0 {
            out.push(UiAction::SelectPreset((st.preset_index + n - 1) % n));
        }
        let name = preset_box(ui, &st.preset.name);
        egui::Popup::menu(&name)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_min_width(220.0);
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        for (i, p) in st.preset_names.iter().enumerate() {
                            if ui.selectable_label(i == st.preset_index, p).clicked() {
                                out.push(UiAction::SelectPreset(i));
                                ui.close();
                            }
                        }
                    });
            });
        if ui.small_button("\u{25B6}").clicked() && n > 0 {
            out.push(UiAction::SelectPreset((st.preset_index + 1) % n));
        }
        if ui.small_button("Save").clicked() {
            out.push(UiAction::SavePreset(st.preset.name.clone()));
        }
        if ui.small_button("Init").clicked() {
            out.push(UiAction::SelectPreset(0));
        }
        group_gap(ui);
        caption(ui, "Scale");
        if let Some(s) = pick_dbg(ui, "scale", st.preset.scale, &SCALES) {
            out.push(UiAction::UpdateParam(ParamChange::Scale(s)));
        }
        let pc = st.preset.root_note % 12;
        let roots: Vec<(u8, String)> = (0..12u8)
            .map(|i| {
                let name = note_name(i + 12);
                (i, name[..name.len() - 1].to_string())
            })
            .collect();
        let opts: Vec<(u8, &str)> = roots.iter().map(|(i, s)| (*i, s.as_str())).collect();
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
    });
    ui.horizontal(|ui| {
        // Right-hand group first is not possible in a left-to-right row, so reserve its width.
        const RIGHT_W: f32 = 330.0 + 96.0;
        caption(ui, "Controller");
        let sel_text = st
            .controllers
            .iter()
            .find(|c| Some(&c.id) == st.selected_controller.as_ref())
            .map(|c| c.label.clone())
            .unwrap_or_else(|| "Auto".into());
        egui::ComboBox::from_id_salt("ctrl_sel")
            .selected_text(sel_text)
            .width(96.0)
            .truncate()
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(st.selected_controller.is_none(), "Auto")
                    .clicked()
                {
                    out.push(UiAction::SelectController(None));
                }
                for c in &st.controllers {
                    if ui
                        .selectable_label(Some(&c.id) == st.selected_controller.as_ref(), &c.label)
                        .clicked()
                    {
                        out.push(UiAction::SelectController(Some(c.id.clone())));
                    }
                }
            });
        let badge = status_badge(&st.snapshot, st.focus_claimed);
        let badge_col = if st.snapshot.connected {
            TEXT
        } else {
            TEXT_DIM
        };
        ui.label(RichText::new(badge).size(10.0).color(badge_col));
        if chip(ui, "FOCUS", st.focus_claimed).clicked() {
            out.push(UiAction::ClaimFocus);
        }
        group_gap(ui);
        caption(ui, "Out");
        let room = (ui.available_width() - RIGHT_W).max(0.0);
        let audio = st.current_output_device.as_deref();
        let midi_w = if audio.is_some() { room * 0.45 } else { room };
        trunc_label(ui, &format!("MIDI {}", st.midi_out_label), midi_w);
        if let Some(dev) = audio {
            trunc_label(ui, &format!("AUDIO {dev}"), room - midi_w - 6.0);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if standalone {
                audio_midi_popover(ui, st, out);
            }
            if ui
                .add(
                    egui::Button::new(RichText::new("PANIC").color(DANGER))
                        .stroke(Stroke::new(1.0, DANGER)),
                )
                .clicked()
            {
                out.push(UiAction::Panic);
            }
            let peak = peak_dbfs(st.visual.peak_l.max(st.visual.peak_r));
            let readout = if st.visual.muted {
                RichText::new("MUTED").size(10.0).color(AMBER_BRIGHT)
            } else {
                RichText::new(format!("{peak:>5.1} dB"))
                    .size(10.0)
                    .color(TEXT)
            };
            ui.add_sized([62.0, 20.0], egui::Label::new(readout))
                .on_hover_text("Mute button on the controller: app audio off, MIDI still plays");
            stereo_meter(ui, st.visual.peak_l, st.visual.peak_r);
            if let Some(v) = st.master_volume {
                if let Some(nv) = volume_slider(ui, v) {
                    out.push(UiAction::SetMasterVolume(nv));
                }
                caption(ui, "Vol");
            }
        });
    });
}

/// Space between header groups, with a hairline divider.
fn group_gap(ui: &mut Ui) {
    ui.add_space(4.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 16.0), Sense::hover());
    ui.painter()
        .vline(rect.center().x, rect.y_range(), hairline());
    ui.add_space(4.0);
}

/// Inset readout box (preset name): amber text on the darkest surface.
/// `text` cut to fit `max_w` (as measured by `measure`), ending in "…" when cut.
pub(crate) fn elide(text: &str, max_w: f32, measure: impl Fn(&str) -> f32) -> String {
    if measure(text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    for n in (0..chars.len()).rev() {
        let s: String = chars[..n].iter().collect::<String>().trim_end().to_string() + "…";
        if measure(&s) <= max_w {
            return s;
        }
    }
    String::new()
}

/// Preset name: grows to fit (140..=320 pt), one line, "…" when cut. Click opens the list.
fn preset_box(ui: &mut Ui, text: &str) -> egui::Response {
    let font = egui::FontId::monospace(11.0);
    let measure = |s: &str| {
        ui.painter()
            .layout_no_wrap(s.to_string(), font.clone(), AMBER_BRIGHT)
            .size()
            .x
    };
    let w = (measure(text) + 12.0).clamp(140.0, 320.0);
    let shown = elide(text, w - 12.0, measure);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 20.0), Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), CANVAS);
    let stroke = if resp.hovered() {
        Stroke::new(1.0, LABEL)
    } else {
        hairline()
    };
    p.rect_stroke(rect, CornerRadius::same(2), stroke, StrokeKind::Inside);
    let galley = p.layout_no_wrap(shown, font, AMBER_BRIGHT);
    let pos = Pos2::new(rect.left() + 6.0, rect.center().y - galley.size().y * 0.5);
    p.galley(pos, galley, AMBER_BRIGHT);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(text)
}

/// Single-line label cut to `w` points (hover shows the full text).
fn trunc_label(ui: &mut Ui, text: &str, w: f32) {
    if w < 24.0 {
        return;
    }
    ui.allocate_ui_with_layout(
        Vec2::new(w, 20.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.add(egui::Label::new(RichText::new(text).size(10.0).color(TEXT)).truncate());
        },
    );
}

/// Stacked L/R peak bars, -60..0 dBFS, with a -6 dB tick.
fn stereo_meter(ui: &mut Ui, l: f32, r: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(96.0, 12.0), Sense::hover());
    for (k, p) in [l, r].into_iter().enumerate() {
        let db = peak_dbfs(p);
        let y0 = rect.top() + k as f32 * 7.0;
        let bar = Rect::from_min_size(Pos2::new(rect.left(), y0), Vec2::new(rect.width(), 5.0));
        hbar(
            ui,
            bar,
            (db + 60.0) / 60.0,
            None,
            if db > -1.0 { AMBER_BRIGHT } else { AMBER },
        );
    }
    let x = rect.left() + rect.width() * (54.0 / 60.0);
    ui.painter()
        .vline(x, rect.y_range(), Stroke::new(1.0, GRAPHITE));
}

/// One selectable row per choice; returns the clicked one. Inline (not a nested `ComboBox`):
/// egui keeps a single open popup, so a dropdown inside this popover would close it.
fn choice_list<'a>(
    ui: &mut Ui,
    id: &str,
    items: impl Iterator<Item = &'a str>,
    current: &str,
) -> Option<String> {
    let mut picked = None;
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(140.0)
        .show(ui, |ui| {
            for d in items {
                if ui.selectable_label(current == d, d).clicked() {
                    picked = Some(d.to_string());
                }
            }
        });
    picked
}

/// Compact horizontal level control (`0..=1`); returns the new value while dragged.
fn volume_slider(ui: &mut Ui, v: f32) -> Option<f32> {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(64.0, 12.0), Sense::click_and_drag());
    hbar(
        ui,
        rect,
        v.clamp(0.0, 1.0),
        None,
        if v > 0.0 { AMBER } else { GRAPHITE },
    );
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
        .on_hover_text(format!("Master volume {:.0}%", v * 100.0));
    let pos = resp.interact_pointer_pos()?;
    (resp.dragged() || resp.clicked())
        .then(|| ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0))
}

fn audio_midi_popover(ui: &mut Ui, st: &UiViewState, out: &mut Vec<UiAction>) {
    let btn = ui.button("\u{2699} Audio/MIDI");
    egui::Popup::menu(&btn)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(240.0);
            caption(ui, "Output device");
            let cur = st.current_output_device.as_deref().unwrap_or("");
            let devs = st.audio_output_devices.iter().map(String::as_str);
            if let Some(d) = choice_list(ui, "audio_dev", devs, cur) {
                out.push(UiAction::OpenAudioSettings(AudioSettingsChange {
                    output_device: Some(d),
                    ..Default::default()
                }));
            }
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
            if let Some(lv) = &st.looper {
                caption(ui, "Loop offset");
                let mut ms = lv.offset_ms;
                let r = ui
                    .add(
                        egui::DragValue::new(&mut ms)
                            .range(-100.0..=100.0)
                            .speed(0.5)
                            .fixed_decimals(0)
                            .suffix(" ms"),
                    )
                    .on_hover_text(
                        "Moves recordings earlier (+) or later (-) if loops sound late or early",
                    );
                if r.changed() {
                    out.push(UiAction::Loop(crate::state::LoopAction::SetOffsetMs(ms)));
                }
            }
            caption(ui, "MIDI out");
            let cur = st
                .current_midi_out
                .as_deref()
                .unwrap_or(crate::state::NO_MIDI_LABEL);
            let none = std::iter::once(crate::state::NO_MIDI_LABEL);
            let ports = none.chain(st.midi_outputs.iter().map(String::as_str));
            if let Some(d) = choice_list(ui, "midi_dev", ports, cur) {
                out.push(UiAction::OpenAudioSettings(AudioSettingsChange {
                    midi_out: Some(d),
                    ..Default::default()
                }));
            }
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
        TriggerProfile::Off => ("Free", None),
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
                        RichText::new(format!("{:>3.0}%", lvl * 100.0))
                            .size(9.5)
                            .color(if lvl > 0.02 { TEXT } else { TEXT_DIM }),
                    );
                    ui.label(RichText::new(mode).size(9.0).color(LABEL))
                        .on_hover_text("Trigger resistance (set it in the Input Inspector)");
                });
            }
            ui.add_space(8.0);
            module_header(ui, "6-Axis IMU");
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::hover());
            paint_horizon(ui, rect, &st.snapshot.imu);
            ui.horizontal(|ui| {
                let shake = st.snapshot.imu.shake.clamp(0.0, 1.0);
                let live = st.snapshot.connected && shake > 0.02;
                ui.label(RichText::new("Shake").size(10.0).color(if live {
                    AMBER_BRIGHT
                } else {
                    LABEL
                }));
                let (rect, _) = ui.allocate_exact_size(Vec2::new(60.0, 8.0), Sense::hover());
                hbar(ui, rect, if live { shake } else { 0.0 }, None, AMBER);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button("Recenter")
                        .on_hover_text("Make the controller's current position level")
                        .clicked()
                    {
                        out.push(UiAction::RecenterImu);
                    }
                });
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
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 34.0), Sense::click());
                let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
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
                } else if resp.hovered() {
                    TEXT_DIM
                } else {
                    BORDER
                };
                p.rect_stroke(
                    rect,
                    CornerRadius::same(2),
                    Stroke::new(1.0, sc),
                    StrokeKind::Inside,
                );
                let corner = if vel > 0.0 { AMBER_BRIGHT } else { LABEL };
                p.text(
                    rect.left_top() + Vec2::new(5.0, 3.0),
                    Align2::LEFT_TOP,
                    PAD_NAMES[i],
                    FontId::monospace(8.5),
                    corner,
                );
                let role = match st.preset.pads.get(i).map(|c| c.role) {
                    Some(PadRole::Sampler) => "SMP",
                    Some(PadRole::Both) => "BOTH",
                    _ => "SYN",
                };
                p.text(
                    rect.right_top() + Vec2::new(-5.0, 3.0),
                    Align2::RIGHT_TOP,
                    role,
                    FontId::monospace(8.0),
                    if vel > 0.0 { AMBER } else { TEXT_DIM },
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

pub(crate) fn pad_index(c: ControlId) -> Option<usize> {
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
        inspector_empty(ui, local);
        return;
    };
    ui.label(RichText::new(control_name(ctl)).color(TEXT));
    if let Some(role) = button_role(ctl, local.standalone) {
        ui.label(RichText::new(role).size(10.0).color(LABEL));
    }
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
    type Mk = fn(f32) -> ParamChange;
    {
        reports.push(bay(&mut cols[0], 0, |ui| {
            module_header_with(ui, "01 \u{00B7} Poly Synth", |ui| {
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
            let s = &p.synth;
            param_grid(
                ui,
                out,
                &[
                    (
                        "Attack",
                        s.attack_s,
                        (0.001, 2.0),
                        "s",
                        3,
                        ParamChange::Attack as Mk,
                    ),
                    ("Decay", s.decay_s, (0.0, 2.0), "s", 2, ParamChange::Decay),
                    (
                        "Sustain",
                        s.sustain,
                        (0.0, 1.0),
                        "",
                        2,
                        ParamChange::Sustain,
                    ),
                    (
                        "Release",
                        s.release_s,
                        (0.01, 5.0),
                        "s",
                        2,
                        ParamChange::Release,
                    ),
                    (
                        "Detune",
                        s.unison_detune_cents,
                        (0.0, 50.0),
                        "c",
                        1,
                        ParamChange::UnisonDetune,
                    ),
                    ("Sub", s.sub_level, (0.0, 1.0), "", 2, ParamChange::SubLevel),
                ],
            );
            arp_controls(ui, &p.arp, out);
        }));
        reports.push(bay(&mut cols[1], 1, |ui| {
            module_header(ui, "02 \u{00B7} Filter + Drive");
            ui.horizontal_wrapped(|ui| {
                if chip(ui, "12 dB", !p.filter.slope_24db).clicked() {
                    out.push(UiAction::UpdateParam(ParamChange::FilterSlope24(false)));
                }
                if chip(ui, "24 dB", p.filter.slope_24db).clicked() {
                    out.push(UiAction::UpdateParam(ParamChange::FilterSlope24(true)));
                }
            });
            let f = &p.filter;
            param_grid(
                ui,
                out,
                &[
                    (
                        "Cutoff",
                        f.cutoff_hz,
                        (20.0, 20_000.0),
                        "Hz",
                        0,
                        ParamChange::FilterCutoff as Mk,
                    ),
                    (
                        "Reson",
                        f.resonance,
                        (0.0, 1.0),
                        "",
                        2,
                        ParamChange::FilterResonance,
                    ),
                    (
                        "Drive",
                        f.drive,
                        (0.0, 1.0),
                        "",
                        2,
                        ParamChange::FilterDrive,
                    ),
                ],
            );
        }));
        reports.push(bay(&mut cols[2], 2, |ui| {
            module_header(ui, "03 \u{00B7} Sample Kit");
            let k = &p.sampler;
            param_grid(
                ui,
                out,
                &[
                    (
                        "Start",
                        k.start,
                        (0.0, 1.0),
                        "",
                        2,
                        ParamChange::SamplerStart as Mk,
                    ),
                    (
                        "Punch",
                        k.punch,
                        (0.0, 1.0),
                        "",
                        2,
                        ParamChange::SamplerPunch,
                    ),
                    (
                        "Pitch",
                        k.pitch_semitones,
                        (-12.0, 12.0),
                        "st",
                        1,
                        ParamChange::SamplerPitch,
                    ),
                    (
                        "Balance",
                        k.balance,
                        (-1.0, 1.0),
                        "",
                        2,
                        ParamChange::SamplerBalance,
                    ),
                ],
            );
        }));
        reports.push(bay(&mut cols[3], 3, |ui| {
            module_header_with(ui, "04 \u{00B7} FX + Haptics", |ui| {
                if let Some(h) = pick(ui, "haptic", p.haptics, &HAPTICS) {
                    out.push(UiAction::UpdateParam(ParamChange::Haptics(h)));
                }
                caption(ui, "Haptic");
            });
            let x = &p.fx;
            param_grid(
                ui,
                out,
                &[
                    (
                        "Crush",
                        x.bitcrush_bits,
                        (1.0, 16.0),
                        " bit",
                        0,
                        ParamChange::BitcrushBits as Mk,
                    ),
                    (
                        "Rate",
                        x.bitcrush_rate,
                        (0.01, 1.0),
                        "",
                        2,
                        ParamChange::BitcrushRate,
                    ),
                    (
                        "Delay",
                        x.delay_time_s,
                        (0.01, 2.0),
                        "s",
                        2,
                        ParamChange::DelayTime,
                    ),
                    (
                        "Dly wet",
                        x.delay_wet,
                        (0.0, 1.0),
                        "",
                        2,
                        ParamChange::DelayWet,
                    ),
                    (
                        "Rev wet",
                        x.reverb_wet,
                        (0.0, 1.0),
                        "",
                        2,
                        ParamChange::ReverbWet,
                    ),
                    (
                        "Rev size",
                        x.reverb_size,
                        (0.0, 1.0),
                        "",
                        2,
                        ParamChange::ReverbSize,
                    ),
                    ("Tape", x.tape, (0.0, 1.0), "", 2, ParamChange::Tape),
                ],
            );
        }));
    }
    reports
}

/// Sliders in two columns, filled row by row (left, right, left, ...).
#[allow(clippy::type_complexity)]
fn param_grid(
    ui: &mut Ui,
    out: &mut Vec<UiAction>,
    items: &[(&str, f32, (f32, f32), &str, usize, fn(f32) -> ParamChange)],
) {
    ui.columns(2, |cols| {
        for (k, (label, v, range, unit, dec, mk)) in items.iter().enumerate() {
            param(&mut cols[k % 2], out, label, *v, *range, unit, *dec, *mk);
        }
    });
}

/// One rack module: framed surface with its own vertical scroll area.
fn bay(ui: &mut Ui, id: usize, add: impl FnOnce(&mut Ui)) -> (Rect, Vec2) {
    egui::Frame::new()
        .fill(MODULE_B)
        .stroke(hairline())
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            let w = ui.available_width();
            let o = egui::ScrollArea::vertical()
                .id_salt(("bay", id))
                .max_width(w)
                .auto_shrink([false, false])
                .show(ui, add);
            (o.inner_rect, o.content_size)
        })
        .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elide_keeps_short_names_and_cuts_long_ones() {
        let m = |s: &str| s.chars().count() as f32 * 7.0;
        assert_eq!(elide("Lead", 100.0, m), "Lead");
        let long = elide("01 · Obsidian Reese + Foley", 100.0, m);
        assert!(long.ends_with('…'), "{long}");
        assert!(m(&long) <= 100.0, "{long}");
        assert_eq!(elide("", 100.0, m), "");
    }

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
        assert_eq!(status_badge(&s, true), "DS5 · USB · 250 Hz · 87% · Focus");
        s.poll_hz = 0;
        assert_eq!(status_badge(&s, false), "DS5 · USB · 87%");
    }
}
