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
use crate::performance::{Arp, ArpFrame, NotePool};
use crate::scale::{apply_curve, QuantScale, ScaleQuantizer, SmallNoteSet};
use pulsepad_core::{
    ControlId, ControlShape, ControllerSnapshot, ModSource, ModTarget, PadConfig, PadRole, Preset,
    PAD_COUNT,
};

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
    /// Arpeggiator note to start on the internal synth this frame (after `arp_off`).
    pub arp_on: Option<u8>,
    /// Arpeggiator note to stop on the internal synth this frame.
    pub arp_off: Option<u8>,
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
        DelayTime => 11,
        Pan => 12,
        Stutter => 13,
        ReverbSize => 14,
        Tape => 15,
        Vibrato => 16,
    })
}

const CH: u8 = 0;
/// Velocity of arpeggiated notes.
pub const ARP_VELOCITY: f32 = 0.8;
/// Controller button of each pad, in pad order.
pub const PAD_BUTTONS: [ControlId; PAD_COUNT] = [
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

/// Fixed MIDI mapping of every mod-matrix target (all on channel 1, zero-alloc, emitted only
/// when the 7-bit quantised value changes). `Pan`, `FilterCutoff` and `FilterResonance` are
/// centred (-1..1 -> 0..127, rest = 64). `Volume` rests at 100, the General MIDI default, so
/// that letting go of a control never mutes the receiver (1 -> 127, -1 -> 0). Every other CC
/// target sends the modulation value clamped to 0..1. `Pitch` is sent as a pitch-bend (-1..1,
/// centre = no bend). `None` has no output.
///
/// | target          | message      |
/// |-----------------|--------------|
/// | Pitch           | PitchBend    |
/// | Volume          | CC 7         |
/// | Pan             | CC 10        |
/// | FilterResonance | CC 71        |
/// | FilterCutoff    | CC 74        |
/// | ReverbWet       | CC 91        |
/// | DelayWet        | CC 94        |
/// | FilterDrive     | CC 16        |
/// | Bitcrush        | CC 17        |
/// | DelayFeedback   | CC 18        |
/// | DelayTime       | CC 19        |
/// | SamplerStart    | CC 20        |
/// | SamplerPitch    | CC 21        |
/// | Stutter         | CC 22        |
/// | ReverbSize      | CC 23        |
/// | Tape            | CC 85        |
/// | Vibrato         | CC 1 (mod)   |
pub fn mod_target_cc(t: ModTarget) -> Option<u8> {
    use ModTarget::*;
    Some(match t {
        None | Pitch => return Option::None,
        Volume => 7,
        Pan => 10,
        FilterResonance => 71,
        FilterCutoff => 74,
        ReverbWet => 91,
        DelayWet => 94,
        FilterDrive => 16,
        Bitcrush => 17,
        DelayFeedback => 18,
        DelayTime => 19,
        SamplerStart => 20,
        SamplerPitch => 21,
        Stutter => 22,
        ReverbSize => 23,
        Tape => 85,
        Vibrato => 1,
    })
}

const MIDI_TARGETS: [ModTarget; 17] = [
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

/// CC 7 value at rest (General MIDI default channel volume).
const VOLUME_REST: f32 = 100.0 / 127.0;

/// Wire value (0..1 for CCs, -1..1 for bend) of a modulation value `v` for `t`.
fn midi_wire_value(t: ModTarget, v: f32) -> f32 {
    match t {
        ModTarget::Pitch => v,
        ModTarget::Pan | ModTarget::FilterCutoff | ModTarget::FilterResonance => v * 0.5 + 0.5,
        ModTarget::Volume if v >= 0.0 => VOLUME_REST + v * (1.0 - VOLUME_REST),
        ModTarget::Volume => VOLUME_REST * (1.0 + v),
        _ => v.clamp(0.0, 1.0),
    }
}

fn q7(x: f32) -> i32 {
    (x * 127.0).round() as i32
}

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
    /// Notes currently sounded by each pad (empty = none). Chord pads hold several.
    pad_notes: [SmallNoteSet; PAD_COUNT],
    /// Pads that must be released before they may sound again (after a panic).
    blocked: u8,
    /// 128-bit set of sounding notes.
    active: [u8; 16],
    prev_panic: bool,
    pending_all_off: bool,
    smoothed: [f32; 32],
    /// Last emitted wire value per mod target index (initialised to the rest value).
    last_sent: [f32; 32],
    /// Bitmask of targets that were ever sent.
    touched: u32,
    /// Bitmask of targets to send again even if unchanged (after panic / preset change).
    resync: u32,
    /// Per `ModSource` (index `as usize`): value after deadzone, curve and smoothing.
    shaped: [f32; 15],
    arp: Arp,
    /// Note the arpeggiator sent a MIDI NoteOn for (it owns the NoteOff).
    arp_owned: Option<u8>,
    /// Arp NoteOff that did not fit in the buffer; sent before anything else next frame.
    arp_off_pending: Option<u8>,
    /// Pads feeding the arpeggiator.
    arp_pads: u8,
    host_bpm: Option<f32>,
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
            pad_notes: [SmallNoteSet::default(); PAD_COUNT],
            blocked: 0,
            active: [0; 16],
            prev_panic: false,
            pending_all_off: false,
            smoothed: [0.0; 32],
            last_sent: {
                let mut l = [0.0; 32];
                for t in MIDI_TARGETS {
                    if let Some(i) = mod_target_index(t) {
                        l[i] = midi_wire_value(t, 0.0);
                    }
                }
                l
            },
            touched: 0,
            resync: 0,
            shaped: [0.0; 15],
            arp: Arp::default(),
            arp_owned: None,
            arp_off_pending: None,
            arp_pads: 0,
            host_bpm: None,
        }
    }

    /// Host tempo for the arpeggiator (`None`: use the preset's bpm). Non-finite is ignored.
    pub fn set_host_tempo(&mut self, bpm: Option<f32>) {
        match bpm {
            Some(b) if !b.is_finite() => {}
            b => self.host_bpm = b,
        }
    }

    /// Tempo for tempo-synced effects: the host tempo, else `preset_bpm`.
    pub fn tempo(&self, preset_bpm: f32) -> f32 {
        self.host_bpm.unwrap_or(preset_bpm)
    }

    #[cfg(test)]
    pub(crate) fn host_bpm_for_test(&self) -> Option<f32> {
        self.host_bpm
    }

    /// Pads currently feeding the arpeggiator.
    pub fn arp_pads(&self) -> u8 {
        self.arp_pads
    }

    /// Forget per-control smoothing state (preset change; not on parameter updates).
    pub fn reset_smoothing(&mut self) {
        self.shaped = [0.0; 15];
    }

    /// Last shaped value of `s` (deadzone, curve, smoothing applied).
    pub fn shaped_source(&self, s: ModSource) -> f32 {
        self.shaped[s as usize]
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
        self.pad_notes = [SmallNoteSet::default(); PAD_COUNT];
        self.pending_all_off = false;
    }

    /// Emit NoteOff for every active note, then `AllNotesOff`; one slot is kept
    /// for the latter. State is cleared once `AllNotesOff` is emitted.
    fn flush_all(&mut self, out: &mut Out) {
        self.resync = self.touched;
        // Arp notes are active notes: the loop below sends their NoteOff.
        self.arp.clear();
        self.arp_owned = None;
        self.arp_off_pending = None;
        self.arp_pads = 0;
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

    /// Bitmask of pads that currently sound at least one note.
    pub fn sounding_pads(&self) -> u8 {
        let mut m = 0;
        for (i, p) in self.pad_notes.iter().enumerate() {
            if p.len > 0 {
                m |= 1 << i;
            }
        }
        m
    }

    /// Notes currently sounded by pad `i` (empty when silent or out of range).
    pub fn pad_notes(&self, i: usize) -> &[u8] {
        self.pad_notes.get(i).map_or(&[], |p| p.as_slice())
    }

    /// Block every pad whose button is held in `buttons` until it is released
    /// (used on preset switch so held pads do not retrigger under the new preset).
    pub fn block_held_pads(&mut self, buttons: u32) {
        for (i, b) in PAD_BUTTONS.iter().enumerate() {
            if b.button_bit().is_some_and(|bit| buttons & (1 << bit) != 0) {
                self.blocked |= 1 << i;
            }
        }
    }

    fn note_held_elsewhere(&self, i: usize, note: u8) -> bool {
        (0..PAD_COUNT).any(|j| j != i && self.pad_notes[j].as_slice().contains(&note))
    }

    fn release_pad(&mut self, i: usize, out: &mut Out) {
        let cur = self.pad_notes[i];
        let mut left = SmallNoteSet::default();
        for &note in cur.as_slice() {
            if self.note_held_elsewhere(i, note) || self.arp_owned == Some(note) {
                continue;
            }
            if out.push(MidiEvent::NoteOff { ch: CH, note }) {
                self.set_active(note, false);
            } else {
                left.push(note); // stays active, retried next frame
            }
        }
        self.pad_notes[i] = left;
    }

    /// All-or-nothing chord start (partial only if the buffer can never fit the chord).
    /// A NoteOn is sent only for notes that are not already sounding (another pad holds
    /// them), so the MIDI stream stays balanced: one NoteOn / one NoteOff per note.
    fn start_pad(&mut self, i: usize, set: SmallNoteSet, vel: f32, out: &mut Out) {
        let need = set
            .as_slice()
            .iter()
            .filter(|&&n| !self.is_active(n))
            .count();
        let room = out.buf.len() - out.n;
        let mut allow = if room >= need {
            need
        } else if out.n == 0 {
            room
        } else {
            0
        };
        if need > 0 && allow == 0 {
            out.dropped += need;
            return;
        }
        let mut got = SmallNoteSet::default();
        for &note in set.as_slice() {
            if self.is_active(note) {
                got.push(note);
            } else if allow > 0 {
                out.push(MidiEvent::NoteOn { ch: CH, note, vel });
                self.set_active(note, true);
                got.push(note);
                allow -= 1;
            }
        }
        self.pad_notes[i] = got;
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
        let scale = QuantScale::from(preset.scale);
        let root = preset.root_note.min(127);
        let octave = if preset.octave_shift {
            snap.button(ControlId::R1) as i32 - snap.button(ControlId::L1) as i32
        } else {
            0
        };
        let arp_on = preset.arp.enabled;
        let mut pool = NotePool::default();
        let mut arp_pads = 0u8;
        let mut synth_degree = 0usize;
        for (i, b) in PAD_BUTTONS.iter().enumerate() {
            let cfg = preset.pads.get(i);
            let degree = synth_degree;
            if cfg.is_some_and(|c| c.role != PadRole::Sampler) {
                synth_degree += 1;
            }
            let pressed = snap.button(*b) && cfg.is_some();
            if !snap.button(*b) {
                self.blocked &= !(1 << i);
            }
            let want = pressed && self.blocked & (1 << i) == 0;
            let sounding = self.pad_notes[i].len > 0;
            let note_set = |pad: &PadConfig| {
                if scale.is_chord() && pad.role != PadRole::Sampler {
                    let mut s = ScaleQuantizer::notes_for_pad(root, scale, octave as i8, degree);
                    s.len = s.len.min(4);
                    s
                } else {
                    let n = scale.snap(root, pad.midi_note.min(127)) as i32 + 12 * octave;
                    let mut s = SmallNoteSet::default();
                    s.push(n.clamp(0, 127) as u8);
                    s
                }
            };
            // With the arpeggiator on, synth-only pads feed its pool instead of sounding.
            if arp_on && cfg.is_some_and(|c| c.role == PadRole::Synth) {
                if sounding {
                    self.release_pad(i, &mut out);
                }
                if want {
                    for &n in note_set(&preset.pads[i]).as_slice() {
                        pool.insert(n);
                    }
                    arp_pads |= 1 << i;
                }
                continue;
            }
            if want && !sounding {
                let pad = &preset.pads[i];
                let vel = apply_curve(0.8, 0.0, pad.curve).clamp(0.01, 1.0);
                let set = note_set(pad);
                self.start_pad(i, set, vel, &mut out);
            } else if !want && sounding {
                self.release_pad(i, &mut out);
            }
        }

        // Arpeggiator: a NoteOff that did not fit last frame goes first, then Off before On.
        self.arp_pads = arp_pads;
        if let Some(n) = self.arp_off_pending {
            if out.push(MidiEvent::NoteOff { ch: CH, note: n }) {
                self.set_active(n, false);
                self.arp_off_pending = None;
            }
        }
        let bpm = self.host_bpm.unwrap_or(preset.arp.bpm);
        let af = if arp_on {
            self.arp.step(pool.as_slice(), &preset.arp, bpm, dt_s)
        } else {
            ArpFrame {
                off: self.arp.clear(),
                on: None,
            }
        };
        if let Some(n) = af.off {
            if self.arp_owned == Some(n) {
                self.arp_owned = None;
                // A pad that took the note over sends its NoteOff on release.
                if !self.note_held_elsewhere(PAD_COUNT, n) {
                    if out.push(MidiEvent::NoteOff { ch: CH, note: n }) {
                        self.set_active(n, false);
                    } else {
                        self.arp_off_pending = Some(n);
                    }
                }
            }
        }
        if let Some(n) = af.on {
            if !self.is_active(n)
                && self.arp_off_pending.is_none()
                && out.has_room_beyond_reserve()
                && out.push(MidiEvent::NoteOn {
                    ch: CH,
                    note: n,
                    vel: ARP_VELOCITY,
                })
            {
                self.set_active(n, true);
                self.arp_owned = Some(n);
            }
        }

        // Per-control response: deadzone, curve, then one-pole smoothing.
        for src in ModSource::ALL.iter().skip(1) {
            let i = *src as usize;
            let shape = src
                .control()
                .map_or_else(ControlShape::default, |c| preset.shape_for(c));
            let x = shape.shape(source_value(*src, &snap));
            let tau = shape.smoothing_ms / 1000.0;
            let a = if tau > 0.0 && dt_s.is_finite() && dt_s > 0.0 {
                1.0 - (-dt_s / tau).exp()
            } else if tau > 0.0 {
                0.0
            } else {
                1.0
            };
            let y = self.shaped[i] + a * (x - self.shaped[i]);
            self.shaped[i] = if y.is_finite() { y } else { 0.0 };
        }

        // Mod matrix.
        let mut raw = [0.0f32; 32];
        for slot in preset.mod_slots.iter().take(16) {
            if !slot.enabled {
                continue;
            }
            if let Some(t) = mod_target_index(slot.target) {
                raw[t] += self.shaped[slot.source as usize] * finite(slot.depth);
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

        // Continuous controller output for every target (see `mod_target_cc`). Sent only when
        // the value changed; always leaves one slot free so a pending AllNotesOff still fits.
        for t in MIDI_TARGETS {
            let Some(i) = mod_target_index(t) else {
                continue;
            };
            let v = midi_wire_value(t, mod_values[i]);
            let changed = if t == ModTarget::Pitch {
                (v - self.last_sent[i]).abs() > 0.002
            } else {
                q7(v) != q7(self.last_sent[i])
            };
            let bit = 1u32 << i;
            if !(changed || self.resync & bit != 0) || !out.has_room_beyond_reserve() {
                continue;
            }
            let ev = match mod_target_cc(t) {
                Some(cc) => MidiEvent::ControlChange {
                    ch: CH,
                    cc,
                    value: v,
                },
                Option::None => MidiEvent::PitchBend { ch: CH, value: v },
            };
            if out.push(ev) {
                self.last_sent[i] = v;
                self.touched |= bit;
                self.resync &= !bit;
            }
        }

        RouterFrame {
            midi_count: out.n,
            panic_triggered,
            dropped: out.dropped,
            mod_values,
            arp_on: af.on,
            arp_off: af.off,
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

    fn drive(slot_target: ModTarget, src: ModSource, set: impl Fn(&mut ControllerSnapshot, f32)) {
        let mut p = Preset::default();
        p.mod_slots = vec![ModSlot {
            enabled: true,
            source: src,
            target: slot_target,
            depth: 1.0,
        }];
        let mut r = ControlRouter::new();
        let mut b = buf();
        let mut s = snap();
        set(&mut s, 1.0);
        let mut got = Vec::new();
        for _ in 0..300 {
            let f = r.process(&s, &p, 0.0026, &mut b);
            got.extend_from_slice(&b[..f.midi_count]);
        }
        let want_cc = mod_target_cc(slot_target);
        let last = got.last().copied();
        match (want_cc, last) {
            (
                Some(cc),
                Some(MidiEvent::ControlChange {
                    ch: 0,
                    cc: c,
                    value,
                }),
            ) => {
                assert_eq!(c, cc, "{slot_target:?}");
                assert!(value > 0.95, "{slot_target:?} {value}");
            }
            (None, Some(MidiEvent::PitchBend { ch: 0, value })) => assert!(value > 0.95),
            (_, other) => panic!("{slot_target:?}: unexpected {other:?}"),
        }
        assert!(got.iter().all(|e| !matches!(e, MidiEvent::NoteOn { .. })));
        // unchanged input -> nothing more
        for _ in 0..50 {
            assert_eq!(
                r.process(&s, &p, 0.0026, &mut b).midi_count,
                0,
                "{slot_target:?}"
            );
        }
    }

    #[test]
    fn every_mod_target_emits_its_documented_midi_only_on_change() {
        for t in MIDI_TARGETS {
            drive(t, ModSource::L2, |s, v| s.l2 = v);
        }
        let mut seen = std::collections::HashSet::new();
        for t in MIDI_TARGETS {
            if let Some(cc) = mod_target_cc(t) {
                assert!(seen.insert(cc), "duplicate CC {cc}");
            }
        }
        assert_eq!(seen.len(), 16);
    }

    #[test]
    fn preset_07_every_mapped_control_reaches_midi_and_rest_state_is_silent() {
        let p = crate::presets::factory_presets()[6].clone();
        for slot in p.mod_slots.iter().filter(|s| s.enabled) {
            assert!(
                slot.target == ModTarget::Pitch || mod_target_cc(slot.target).is_some(),
                "{:?} has no MIDI mapping",
                slot.target
            );
        }
        // at rest (all controls neutral): nothing is emitted, not even Pan's centre
        let mut r = ControlRouter::new();
        let mut b = buf();
        for _ in 0..100 {
            assert_eq!(r.process(&snap(), &p, 0.0026, &mut b).midi_count, 0);
        }
        // L2 -> CC7, R2 -> CC17, right stick Y -> CC16
        let mut s = snap();
        s.l2 = 1.0;
        s.r2 = 1.0;
        let mut got = Vec::new();
        for _ in 0..200 {
            let f = r.process(&s, &p, 0.0026, &mut b);
            got.extend_from_slice(&b[..f.midi_count]);
        }
        for cc in [7u8, 17] {
            assert!(
                got.iter()
                    .any(|e| matches!(e, MidiEvent::ControlChange { cc: c, .. } if *c == cc)),
                "CC{cc} missing in {got:?}"
            );
        }
    }

    /// Regression: releasing a Volume trigger on preset 06 sent CC7 = 0, which muted the receiving synth for
    /// good (preset changes never restored it).
    #[test]
    fn releasing_a_trigger_mapped_to_volume_never_mutes_the_receiving_synth() {
        let presets = crate::presets::factory_presets();
        let mut r = ControlRouter::new();
        let mut b = buf();
        let mut pull = snap();
        pull.r2 = 1.0; // preset 06: R2 -> Volume
        let mut volumes = Vec::new();
        for s in [&pull, &snap()] {
            for _ in 0..200 {
                let f = r.process(s, &presets[5], 0.0026, &mut b);
                volumes.extend(b[..f.midi_count].iter().filter_map(|e| match e {
                    MidiEvent::ControlChange { cc: 7, value, .. } => Some(q7(*value)),
                    _ => None,
                }));
            }
        }
        assert!(
            volumes.iter().any(|v| *v > 100),
            "swell reaches MIDI: {volumes:?}"
        );
        assert!(
            volumes.iter().all(|v| *v >= 100),
            "never below rest: {volumes:?}"
        );
        assert_eq!(volumes.last().copied(), Some(100), "returns to rest");
    }

    #[test]
    fn panic_resends_the_rest_value_of_every_touched_controller() {
        let preset = crate::presets::factory_presets()[5].clone();
        let mut r = ControlRouter::new();
        let mut b = buf();
        let mut pull = snap();
        pull.r2 = 1.0; // preset 06: R2 -> Volume
        for s in [&pull, &snap()] {
            for _ in 0..200 {
                r.process(s, &preset, 0.0026, &mut b);
            }
        }
        r.release_all(&mut b);
        let f = r.process(&snap(), &preset, 0.0026, &mut b);
        let sent = &b[..f.midi_count];
        assert!(
            sent.iter().any(|e| matches!(e,
                MidiEvent::ControlChange { cc: 7, value, .. } if q7(*value) == 100)),
            "{sent:?}"
        );
        assert!(
            !sent
                .iter()
                .any(|e| matches!(e, MidiEvent::ControlChange { cc: 17, .. })),
            "untouched controllers stay quiet"
        );
        assert_eq!(r.process(&snap(), &preset, 0.0026, &mut b).midi_count, 0);
    }

    #[test]
    fn nan_modulation_input_emits_no_midi() {
        let mut p = Preset::default();
        p.mod_slots = vec![ModSlot {
            enabled: true,
            source: ModSource::L2,
            target: ModTarget::Pan,
            depth: f32::NAN,
        }];
        let mut r = ControlRouter::new();
        let mut b = buf();
        let mut s = snap();
        s.l2 = f32::NAN;
        for _ in 0..50 {
            assert_eq!(r.process(&s, &p, 0.0026, &mut b).midi_count, 0);
        }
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

    fn chord_preset() -> Preset {
        Preset {
            scale: pulsepad_core::ScaleKind::Chord7th,
            root_note: 60,
            ..Preset::default()
        }
    }

    fn count(ev: &[MidiEvent]) -> (usize, usize) {
        (
            ev.iter()
                .filter(|e| matches!(e, MidiEvent::NoteOn { .. }))
                .count(),
            ev.iter()
                .filter(|e| matches!(e, MidiEvent::NoteOff { .. }))
                .count(),
        )
    }

    #[test]
    fn chord_pad_emits_four_notes_and_releases_all_on_button_up() {
        let mut r = ControlRouter::new();
        let p = chord_preset();
        let mut b = buf();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(count(&b[..f.midi_count]), (4, 0));
        assert_eq!(r.pad_notes(0), &[60, 64, 67, 71]);
        assert_eq!(r.active_note_count(), 4);
        s.set_button(ControlId::Cross, false);
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(count(&b[..f.midi_count]), (0, 4));
        assert_eq!(r.active_note_count(), 0);
        assert_eq!(r.sounding_pads(), 0);
    }

    #[test]
    fn chord_is_released_by_panic_release_all_and_disconnect() {
        let p = chord_preset();
        let mut b = buf();
        // panic
        let mut r = ControlRouter::new();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        s.set_button(ControlId::Square, true);
        r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(r.active_note_count(), 5); // overlapping chords share notes
        s.set_button(ControlId::Options, true);
        s.set_button(ControlId::Create, true);
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(count(&b[..f.midi_count]).1, 5);
        assert_eq!((r.active_note_count(), r.sounding_pads()), (0, 0));
        // release_all (preset switch)
        let mut r = ControlRouter::new();
        let mut s = snap();
        s.set_button(ControlId::DpadUp, true);
        r.process(&s, &p, 0.0026, &mut b);
        let n = r.release_all(&mut b);
        assert_eq!(count(&b[..n]).1, 4);
        assert!(matches!(b[n - 1], MidiEvent::AllNotesOff { .. }));
        assert_eq!((r.active_note_count(), r.sounding_pads()), (0, 0));
        // block held pads: no retrigger until released
        r.block_held_pads(s.buttons);
        assert_eq!(r.process(&s, &p, 0.0026, &mut b).midi_count, 0);
        s = snap();
        r.process(&s, &p, 0.0026, &mut b);
        s.set_button(ControlId::DpadUp, true);
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(count(&b[..f.midi_count]).0, 4);
        // disconnect
        s.connected = false;
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(count(&b[..f.midi_count]).1, 4);
    }

    #[test]
    fn chord_with_small_buffer_is_stuck_note_safe() {
        let mut r = ControlRouter::new();
        let p = chord_preset();
        let mut tiny = [MidiEvent::AllNotesOff { ch: 0 }; 2];
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        let f = r.process(&s, &p, 0.0026, &mut tiny);
        assert_eq!(f.midi_count, 2);
        assert_eq!(r.active_note_count(), r.pad_notes(0).len());
        s = snap();
        for _ in 0..8 {
            r.process(&s, &p, 0.0026, &mut tiny);
        }
        assert_eq!((r.active_note_count(), r.sounding_pads()), (0, 0));
    }

    #[test]
    fn chord_degree_counts_only_synth_pads_and_sampler_pads_play_single_notes() {
        let mut r = ControlRouter::new();
        let mut p = chord_preset();
        for i in 0..4 {
            p.pads[i].role = pulsepad_core::PadRole::Sampler;
        }
        let mut b = buf();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        s.set_button(ControlId::DpadUp, true);
        r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(r.pad_notes(0).len(), 1);
        assert_eq!(r.pad_notes(4), &[60, 64, 67, 71]); // first synth pad = degree 0
    }

    #[test]
    fn l1_r1_shift_octaves_when_enabled() {
        let mut r = ControlRouter::new();
        let mut p = chord_preset();
        p.octave_shift = true;
        let mut b = buf();
        let mut s = snap();
        s.set_button(ControlId::R1, true);
        s.set_button(ControlId::Cross, true);
        r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(r.pad_notes(0), &[72, 76, 79, 83]);
        // release uses stored notes even after the shift button is gone
        s = snap();
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(count(&b[..f.midi_count]).1, 4);
    }

    #[test]
    fn overlapping_chords_send_exactly_one_note_on_and_off_per_note() {
        let mut r = ControlRouter::new();
        let p = chord_preset();
        let mut b = buf();
        let mut s = snap();
        let mut ons = std::collections::HashMap::<u8, i32>::new();
        let mut offs = std::collections::HashMap::<u8, i32>::new();
        let mut rec = |ev: &[MidiEvent]| {
            for e in ev {
                match e {
                    MidiEvent::NoteOn { note, .. } => *ons.entry(*note).or_default() += 1,
                    MidiEvent::NoteOff { note, .. } => *offs.entry(*note).or_default() += 1,
                    _ => {}
                }
            }
        };
        s.set_button(ControlId::Cross, true); // degrees 0,2,4,6
        let f = r.process(&s, &p, 0.0026, &mut b);
        rec(&b[..f.midi_count]);
        s.set_button(ControlId::Square, true); // degrees 2,4,6,8: 3 shared
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(count(&b[..f.midi_count]), (1, 0));
        rec(&b[..f.midi_count]);
        s.set_button(ControlId::Cross, false);
        let f = r.process(&s, &p, 0.0026, &mut b);
        assert_eq!(count(&b[..f.midi_count]), (0, 1)); // only the unshared note
        rec(&b[..f.midi_count]);
        s.set_button(ControlId::Square, false);
        let f = r.process(&s, &p, 0.0026, &mut b);
        rec(&b[..f.midi_count]);
        assert_eq!(ons.len(), 5);
        assert!(ons.values().all(|&c| c == 1), "{ons:?}");
        assert_eq!(ons, offs);
        assert_eq!(r.active_note_count(), 0);
    }

    #[test]
    fn overlapping_chords_with_tiny_buffer_stay_balanced_and_stuck_free() {
        let mut r = ControlRouter::new();
        let p = chord_preset();
        let mut s = snap();
        let mut bal = std::collections::HashMap::<u8, i32>::new();
        let step = |r: &mut ControlRouter,
                    s: &ControllerSnapshot,
                    bal: &mut std::collections::HashMap<u8, i32>| {
            let mut tiny = [MidiEvent::AllNotesOff { ch: 0 }; 2];
            let f = r.process(s, &p, 0.0026, &mut tiny);
            for e in &tiny[..f.midi_count] {
                match e {
                    MidiEvent::NoteOn { note, .. } => *bal.entry(*note).or_default() += 1,
                    MidiEvent::NoteOff { note, .. } => *bal.entry(*note).or_default() -= 1,
                    _ => {}
                }
            }
        };
        s.set_button(ControlId::Cross, true);
        s.set_button(ControlId::Square, true);
        for _ in 0..12 {
            step(&mut r, &s, &mut bal);
        }
        assert!(bal.values().all(|&c| c == 0 || c == 1), "{bal:?}");
        s = snap();
        for _ in 0..30 {
            step(&mut r, &s, &mut bal);
        }
        assert!(bal.values().all(|&c| c == 0), "{bal:?}");
        assert_eq!((r.active_note_count(), r.sounding_pads()), (0, 0));
    }

    fn volume_from_l2(shape: pulsepad_core::ControlShape) -> Preset {
        let mut p = Preset::default();
        p.mod_slots[0] = ModSlot {
            enabled: true,
            source: ModSource::L2,
            target: ModTarget::Volume,
            depth: 1.0,
        };
        p.control_shapes = vec![(ControlId::L2, shape)];
        p
    }

    #[test]
    fn deadzone_zeroes_small_trigger_pull() {
        let p = volume_from_l2(pulsepad_core::ControlShape {
            deadzone: 0.2,
            ..Default::default()
        });
        let mut r = ControlRouter::new();
        let mut b = buf();
        let mut s = snap();
        s.l2 = 0.1;
        let mut v = 1.0;
        for _ in 0..100 {
            v = r
                .process(&s, &p, 0.0026, &mut b)
                .mod_value(ModTarget::Volume);
        }
        assert_eq!(v, 0.0);
    }

    #[test]
    fn smoothing_slows_a_step() {
        let p = volume_from_l2(pulsepad_core::ControlShape {
            smoothing_ms: 100.0,
            ..Default::default()
        });
        let mut r = ControlRouter::new();
        let mut b = buf();
        let mut s = snap();
        let dt = 0.001;
        for _ in 0..50 {
            r.process(&s, &p, dt, &mut b);
        }
        s.l2 = 1.0;
        let mut v = 0.0;
        for _ in 0..100 {
            v = r.process(&s, &p, dt, &mut b).mod_value(ModTarget::Volume);
        }
        assert!((0.55..=0.70).contains(&v), "after 100 ms: {v}");
        // Without smoothing the same step is nearly complete.
        let p0 = volume_from_l2(Default::default());
        let mut r = ControlRouter::new();
        for _ in 0..100 {
            v = r.process(&s, &p0, dt, &mut b).mod_value(ModTarget::Volume);
        }
        assert!(v > 0.99, "{v}");
        // Reset forgets the smoothed state.
        let mut r = ControlRouter::new();
        for _ in 0..100 {
            r.process(&s, &p, dt, &mut b);
        }
        r.reset_smoothing();
        assert_eq!(r.shaped_source(ModSource::L2), 0.0);
    }

    #[test]
    fn arp_noteoff_is_delayed_by_a_full_buffer_never_lost() {
        let mut p = Preset::default();
        p.arp.enabled = true;
        let mut r = ControlRouter::new();
        let mut b = buf();
        let mut s = snap();
        s.set_button(ControlId::DpadUp, true);
        let f = r.process(&s, &p, 0.001, &mut b);
        let on: Vec<_> = b[..f.midi_count]
            .iter()
            .filter_map(|e| match e {
                MidiEvent::NoteOn { note, .. } => Some(*note),
                _ => None,
            })
            .collect();
        assert_eq!(on.len(), 1);
        // Let go with no room at all: the NoteOff must wait.
        let f = r.process(&snap(), &p, 0.001, &mut []);
        assert_eq!(f.midi_count, 0);
        let f = r.process(&snap(), &p, 0.001, &mut b);
        assert!(b[..f.midi_count]
            .iter()
            .any(|e| matches!(e, MidiEvent::NoteOff { note, .. } if *note == on[0])));
        assert_eq!(r.active_note_count(), 0);
    }
}
