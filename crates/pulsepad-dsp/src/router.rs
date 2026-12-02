//! Control router: pads -> MIDI notes, panic chord, mod-matrix evaluation.
//!
//! Real-time rules: `process`, `release_all` and `ScaleQuantizer::notes_for_pad`
//! use stack storage only.
//!
//! Output-buffer policy: events that do not fit in `out_midi` are dropped and
//! counted in `RouterFrame::dropped`, but note bookkeeping stays consistent:
//! a NoteOn that does not fit is simply retried next frame (state is derived
//! from "pad wants note" vs "pad sounds note"), and a NoteOff that does not fit
//! keeps the note in the active table until it can be emitted. Panic /
//! `release_all` emit NoteOffs while keeping one slot for the final
//! `AllNotesOff`, which implicitly silences anything that did not fit.
use crate::scale::{apply_curve, ScaleKind};
use pulsepad_core::{ControlId, ControllerSnapshot, ModSource, ModTarget, Preset, PAD_COUNT};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NoteExprKind {
    Volume,
    Pan,
    Tuning,
    Vibrato,
    Expression,
    Brightness,
    Pressure,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum MidiEvent {
    NoteOn {
        ch: u8,
        note: u8,
        vel: f32,
    },
    NoteOff {
        ch: u8,
        note: u8,
    },
    ControlChange {
        ch: u8,
        cc: u8,
        value: f32,
    },
    PitchBend {
        ch: u8,
        value: f32,
    },
    AllNotesOff {
        ch: u8,
    },
    ChannelPressure {
        ch: u8,
        value: f32,
    },
    NoteExpression {
        ch: u8,
        note: u8,
        kind: NoteExprKind,
        value: f32,
    },
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct RouterFrame {
    pub midi_count: usize,
    pub panic_triggered: bool,
    /// Events that did not fit in the output buffer this frame.
    pub dropped: usize,
    /// Smoothed modulation per target, indexed by `mod_target_index`. Range -1..=1.
    pub mod_values: [f32; 32],
}

impl RouterFrame {
    pub fn mod_value(&self, t: ModTarget) -> f32 {
        mod_target_index(t).map_or(0.0, |i| self.mod_values[i])
    }
}

pub fn mod_target_index(t: ModTarget) -> Option<usize> {
    use ModTarget::*;
    Some(match t {
        None => return Option::None,
        Pitch => 0,
        Volume => 1,
        FilterCutoff => 2,
        FilterResonance => 3,
        FilterDrive => 4,
        Bitcrush => 5,
        DelayFeedback => 6,
        DelayWet => 7,
        ReverbWet => 8,
        SamplerStart => 9,
        SamplerPitch => 10,
    })
}

const NO_NOTE: u8 = 255;
const CH: u8 = 0;
const PAD_BUTTONS: [ControlId; PAD_COUNT] = [
    ControlId::Cross,
    ControlId::Circle,
    ControlId::Square,
    ControlId::Triangle,
    ControlId::DpadUp,
    ControlId::DpadDown,
    ControlId::DpadLeft,
    ControlId::DpadRight,
];
const SMOOTH_TAU_S: f32 = 0.005;
const CC_FILTER_CUTOFF: u8 = 74;
const CC_FILTER_RESONANCE: u8 = 71;

struct Out<'a> {
    buf: &'a mut [MidiEvent],
    n: usize,
    dropped: usize,
}

impl Out<'_> {
    fn push(&mut self, e: MidiEvent) -> bool {
        if self.n < self.buf.len() {
            self.buf[self.n] = e;
            self.n += 1;
            true
        } else {
            self.dropped += 1;
            false
        }
    }
    fn has_room_beyond_reserve(&self) -> bool {
        self.n + 1 < self.buf.len()
    }
}

pub struct ControlRouter {
    /// Note currently sounded by each pad (`NO_NOTE` = none).
    pad_note: [u8; PAD_COUNT],
    /// Pads that must be released before they may sound again (after a panic).
    blocked: u8,
    /// 128-bit set of sounding notes.
    active: [u8; 16],
    prev_panic: bool,
    pending_all_off: bool,
    smoothed: [f32; 32],
    /// Last emitted Pitch / Cutoff / Resonance values.
    last_sent: [f32; 3],
}

impl Default for ControlRouter {
    fn default() -> Self {
        Self::new()
    }
}

fn finite(x: f32) -> f32 {
    if x.is_finite() {
        x
    } else {
        0.0
    }
}

fn source_value(s: ModSource, snap: &ControllerSnapshot) -> f32 {
    let touch = |i: usize, y: bool| {
        let t = &snap.touch[i];
        if t.active {
            finite(if y { t.y } else { t.x })
        } else {
            0.0
        }
    };
    let v = match s {
        ModSource::None => 0.0,
        ModSource::LeftStickX => snap.lx,
        ModSource::LeftStickY => snap.ly,
        ModSource::RightStickX => snap.rx,
        ModSource::RightStickY => snap.ry,
        ModSource::L2 => snap.l2,
        ModSource::R2 => snap.r2,
        ModSource::GyroPitch => snap.imu.pitch,
        ModSource::GyroRoll => snap.imu.roll,
        ModSource::GyroYaw => snap.imu.yaw,
        ModSource::Shake => snap.imu.shake,
        ModSource::Touch1X => touch(0, false),
        ModSource::Touch1Y => touch(0, true),
        ModSource::Touch2X => touch(1, false),
        ModSource::Touch2Y => touch(1, true),
    };
    finite(v).clamp(-1.0, 1.0)
}

impl ControlRouter {
    pub fn new() -> Self {
        Self {
            pad_note: [NO_NOTE; PAD_COUNT],
            blocked: 0,
            active: [0; 16],
            prev_panic: false,
            pending_all_off: false,
            smoothed: [0.0; 32],
            last_sent: [0.0; 3],
        }
    }

    pub fn active_note_count(&self) -> usize {
        self.active.iter().map(|b| b.count_ones() as usize).sum()
    }

    fn is_active(&self, n: u8) -> bool {
        self.active[(n >> 3) as usize] & (1 << (n & 7)) != 0
    }
    fn set_active(&mut self, n: u8, on: bool) {
        let (i, m) = ((n >> 3) as usize, 1u8 << (n & 7));
        if on {
            self.active[i] |= m
        } else {
            self.active[i] &= !m
        }
    }

    fn clear_all(&mut self) {
        self.active = [0; 16];
        self.pad_note = [NO_NOTE; PAD_COUNT];
        self.pending_all_off = false;
    }

    /// Emit NoteOff for every active note, then `AllNotesOff`; one slot is kept
    /// for the latter. State is cleared once `AllNotesOff` is emitted.
    fn flush_all(&mut self, out: &mut Out) {
        for note in 0..128u8 {
            if self.is_active(note) && out.has_room_beyond_reserve() {
                out.push(MidiEvent::NoteOff { ch: CH, note });
                self.set_active(note, false);
            }
        }
        if out.push(MidiEvent::AllNotesOff { ch: CH }) {
            self.clear_all();
        } else {
            self.pending_all_off = true;
        }
    }

    /// Release every sounding note (NoteOff each + `AllNotesOff`). Use on preset
    /// load. Returns the number of events written (zero allocation).
    pub fn release_all(&mut self, out_midi: &mut [MidiEvent]) -> usize {
        let mut out = Out {
            buf: out_midi,
            n: 0,
            dropped: 0,
        };
        self.flush_all(&mut out);
        out.n
    }

    fn release_pad(&mut self, i: usize, out: &mut Out) {
        let note = self.pad_note[i];
        if note == NO_NOTE {
            return;
        }
        let shared = (0..PAD_COUNT).any(|j| j != i && self.pad_note[j] == note);
        if shared {
            self.pad_note[i] = NO_NOTE;
        } else if out.push(MidiEvent::NoteOff { ch: CH, note }) {
            self.set_active(note, false);
            self.pad_note[i] = NO_NOTE;
        } // else: stays active, retried next frame
    }

    pub fn process(
        &mut self,
        snap: &ControllerSnapshot,
        preset: &Preset,
        dt_s: f32,
        out_midi: &mut [MidiEvent],
    ) -> RouterFrame {
        let mut out = Out {
            buf: out_midi,
            n: 0,
            dropped: 0,
        };
        // Disconnected controller == everything released / centered.
        let snap = if snap.connected {
            *snap
        } else {
            ControllerSnapshot::default()
        };

        if self.pending_all_off {
            self.flush_all(&mut out);
        }

        // Panic chord (edge-triggered).
        let panic_now = snap.button(ControlId::Options) && snap.button(ControlId::Create);
        let panic_triggered = panic_now && !self.prev_panic;
        self.prev_panic = panic_now;
        if panic_triggered {
            for (i, b) in PAD_BUTTONS.iter().enumerate() {
                if snap.button(*b) {
                    self.blocked |= 1 << i;
                }
            }
            self.flush_all(&mut out);
        }

        // Pads.
        let scale = ScaleKind::from(preset.scale);
        for (i, b) in PAD_BUTTONS.iter().enumerate() {
            let pressed = snap.button(*b) && preset.pads.get(i).is_some();
            if !snap.button(*b) {
                self.blocked &= !(1 << i);
            }
            let want = pressed && self.blocked & (1 << i) == 0;
            let sounding = self.pad_note[i] != NO_NOTE;
            if want && !sounding {
                let pad = &preset.pads[i];
                let note = scale.snap(preset.root_note.min(127), pad.midi_note.min(127));
                let vel = apply_curve(0.8, 0.0, pad.curve).clamp(0.01, 1.0);
                if out.push(MidiEvent::NoteOn { ch: CH, note, vel }) {
                    self.pad_note[i] = note;
                    self.set_active(note, true);
                }
            } else if !want && sounding {
                self.release_pad(i, &mut out);
            }
        }

        // Mod matrix.
        let mut raw = [0.0f32; 32];
        for slot in preset.mod_slots.iter().take(16) {
            if !slot.enabled {
                continue;
            }
            if let Some(t) = mod_target_index(slot.target) {
                raw[t] += source_value(slot.source, &snap) * finite(slot.depth);
            }
        }
        let alpha = if dt_s.is_finite() && dt_s > 0.0 {
            1.0 - (-dt_s / SMOOTH_TAU_S).exp()
        } else {
            0.0
        };
        let mut mod_values = [0.0f32; 32];
        for i in 0..32 {
            let target = finite(raw[i]).clamp(-1.0, 1.0);
            self.smoothed[i] += alpha * (target - self.smoothed[i]);
            mod_values[i] = self.smoothed[i];
        }

        // Continuous controller output for targets with a MIDI hook.
        let hooks: [(usize, usize); 3] = [(0, 0), (2, 1), (3, 2)];
        for (ti, li) in hooks {
            let v = mod_values[ti];
            let v = if li == 0 { v } else { v.clamp(0.0, 1.0) };
            if (v - self.last_sent[li]).abs() > 0.002 {
                let ev = match li {
                    0 => MidiEvent::PitchBend { ch: CH, value: v },
                    1 => MidiEvent::ControlChange {
                        ch: CH,
                        cc: CC_FILTER_CUTOFF,
                        value: v,
                    },
                    _ => MidiEvent::ControlChange {
                        ch: CH,
                        cc: CC_FILTER_RESONANCE,
                        value: v,
                    },
                };
                if out.push(ev) {
                    self.last_sent[li] = v;
                }
            }
        }

        RouterFrame {
            midi_count: out.n,
            panic_triggered,
            dropped: out.dropped,
            mod_values,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsepad_core::ModSlot;

    fn snap() -> ControllerSnapshot {
        ControllerSnapshot {
            connected: true,
            ..Default::default()
        }
    }
    fn buf() -> [MidiEvent; 32] {
        [MidiEvent::AllNotesOff { ch: 0 }; 32]
    }

    #[test]
    fn options_plus_create_panic_releases_every_active_note() {
        let mut router = ControlRouter::new();
        let preset = Preset::default();
        let mut midi_buf = buf();

        let mut held = snap();
        held.set_button(ControlId::Cross, true);
        let f = router.process(&held, &preset, 0.0026, &mut midi_buf);
        assert!(midi_buf[..f.midi_count]
            .iter()
            .any(|e| matches!(e, MidiEvent::NoteOn { .. })));
        assert_eq!(router.active_note_count(), 1);

        held.set_button(ControlId::Options, true);
        held.set_button(ControlId::Create, true);
        let frame = router.process(&held, &preset, 0.0026, &mut midi_buf);
        assert!(frame.panic_triggered);
        let ev = &midi_buf[..frame.midi_count];
        assert!(ev
            .iter()
            .any(|e| matches!(e, MidiEvent::AllNotesOff { .. })));
        assert!(ev.iter().any(|e| matches!(e, MidiEvent::NoteOff { .. })));
        assert_eq!(router.active_note_count(), 0);

        // Chord still held with Cross: edge-triggered, no re-fire, no retrigger.
        let f = router.process(&held, &preset, 0.0026, &mut midi_buf);
        assert!(!f.panic_triggered);
        assert_eq!(f.midi_count, 0);
        // Release everything: nothing stuck, no stray NoteOff.
        let f = router.process(&snap(), &preset, 0.0026, &mut midi_buf);
        assert_eq!(f.midi_count, 0);
        assert_eq!(router.active_note_count(), 0);
        // Pad works again afterwards.
        let mut again = snap();
        again.set_button(ControlId::Cross, true);
        let f = router.process(&again, &preset, 0.0026, &mut midi_buf);
        assert_eq!(f.midi_count, 1);
    }

    #[test]
    fn pad_release_emits_matching_note_off() {
        let mut r = ControlRouter::new();
        let p = Preset::default();
        let mut b = buf();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        let f = r.process(&s, &p, 0.0026, &mut b);
        let on = b[0];
        assert_eq!(f.midi_count, 1);
        s.set_button(ControlId::Cross, false);
        let f = r.process(&s, &p, 0.0026, &mut b);
        match (on, b[0]) {
            (MidiEvent::NoteOn { note: a, .. }, MidiEvent::NoteOff { note: c, .. }) => {
                assert_eq!(a, c)
            }
            x => panic!("unexpected {x:?}"),
        }
        assert_eq!(f.midi_count, 1);
        assert_eq!(r.active_note_count(), 0);
    }

    #[test]
    fn release_all_flushes_held_chord_for_preset_switch() {
        let mut r = ControlRouter::new();
        let p = Preset::default();
        let mut b = buf();
        let mut s = snap();
        for id in [ControlId::Cross, ControlId::Square, ControlId::DpadUp] {
            s.set_button(id, true);
        }
        r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(r.active_note_count(), 3);
        let n = r.release_all(&mut b);
        assert_eq!(n, 4);
        assert_eq!(
            b[..3]
                .iter()
                .filter(|e| matches!(e, MidiEvent::NoteOff { .. }))
                .count(),
            3
        );
        assert!(matches!(b[3], MidiEvent::AllNotesOff { .. }));
        assert_eq!(r.active_note_count(), 0);
        s = snap();
        assert_eq!(r.process(&s, &p, 0.0026, &mut b).midi_count, 0);
    }

    #[test]
    fn full_buffer_never_panics_and_keeps_bookkeeping() {
        let mut r = ControlRouter::new();
        let p = Preset::default();
        let mut tiny = [MidiEvent::AllNotesOff { ch: 0 }; 1];
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        s.set_button(ControlId::Square, true);
        let f = r.process(&s, &p, 0.0026, &mut tiny);
        assert_eq!(f.midi_count, 1);
        assert!(f.dropped >= 1);
        assert_eq!(r.active_note_count(), 1);
        // Square retried on the next frame.
        r.process(&s, &p, 0.0026, &mut tiny);
        assert_eq!(r.active_note_count(), 2);
        // Releasing with a 1-slot buffer retires one note per frame, never stuck.
        s = snap();
        r.process(&s, &p, 0.0026, &mut tiny);
        r.process(&s, &p, 0.0026, &mut tiny);
        assert_eq!(r.active_note_count(), 0);
        // Zero-length buffer is safe.
        let mut empty: [MidiEvent; 0] = [];
        r.process(&s, &p, 0.0026, &mut empty);
        assert_eq!(r.release_all(&mut empty), 0);
    }

    #[test]
    fn mod_matrix_applies_depth_sign_source_target_and_ignores_disabled() {
        let mut r = ControlRouter::new();
        let mut p = Preset::default();
        p.mod_slots[0] = ModSlot {
            enabled: true,
            source: ModSource::R2,
            target: ModTarget::ReverbWet,
            depth: 0.5,
        };
        p.mod_slots[1] = ModSlot {
            enabled: true,
            source: ModSource::L2,
            target: ModTarget::DelayWet,
            depth: -0.5,
        };
        p.mod_slots[15] = ModSlot {
            enabled: false,
            source: ModSource::R2,
            target: ModTarget::Volume,
            depth: 1.0,
        };
        let mut s = snap();
        s.r2 = 1.0;
        s.l2 = 1.0;
        let mut b = buf();
        let mut f = r.process(&s, &p, 0.0026, &mut b);
        for _ in 0..200 {
            f = r.process(&s, &p, 0.0026, &mut b);
        }
        assert!((f.mod_value(ModTarget::ReverbWet) - 0.5).abs() < 1e-3);
        assert!((f.mod_value(ModTarget::DelayWet) + 0.5).abs() < 1e-3);
        assert_eq!(f.mod_value(ModTarget::Volume), 0.0);
        assert_eq!(f.mod_value(ModTarget::None), 0.0);
        assert!(f.mod_values.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn mod_matrix_smooths_and_sanitizes_non_finite() {
        let mut r = ControlRouter::new();
        let mut p = Preset::default();
        p.mod_slots[3] = ModSlot {
            enabled: true,
            source: ModSource::LeftStickX,
            target: ModTarget::FilterCutoff,
            depth: 1.0,
        };
        let mut s = snap();
        s.lx = f32::NAN;
        let mut b = buf();
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(f.mod_value(ModTarget::FilterCutoff), 0.0);
        s.lx = 1.0;
        let f = r.process(&s, &p, 0.0026, &mut b);
        let v = f.mod_value(ModTarget::FilterCutoff);
        assert!(v > 0.0 && v < 1.0, "smoothed, got {v}");
        // CC74 hook emitted.
        assert!(b[..f.midi_count]
            .iter()
            .any(|e| matches!(e, MidiEvent::ControlChange { cc: 74, .. })));
    }

    #[test]
    fn pitch_target_emits_pitch_bend() {
        let mut r = ControlRouter::new();
        let mut p = Preset::default();
        p.mod_slots[0] = ModSlot {
            enabled: true,
            source: ModSource::RightStickX,
            target: ModTarget::Pitch,
            depth: 1.0,
        };
        let mut s = snap();
        s.rx = -1.0;
        let mut b = buf();
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert!(b[..f.midi_count]
            .iter()
            .any(|e| matches!(e, MidiEvent::PitchBend { value, .. } if *value < 0.0)));
    }

    #[test]
    fn disconnected_snapshot_releases_notes() {
        let mut r = ControlRouter::new();
        let p = Preset::default();
        let mut b = buf();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        r.process(&s, &p, 0.0026, &mut b);
        s.connected = false;
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert!(matches!(b[0], MidiEvent::NoteOff { .. }));
        assert_eq!(f.midi_count, 1);
    }
}
