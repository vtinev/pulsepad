//! Real-time audio engine: router -> poly synth + sample bank -> master FX -> limiter.
//!
//! RT rules for `process_block` (and `load_preset` / `swap_pad`): no allocation, no locks, no
//! I/O, no FFT. Everything heap-backed is created in `AudioEngine::new`. Objects that must be
//! freed (old preset, old sample buffer) are never dropped on the audio thread: they travel back
//! through the [`Reclaimed`] ring for off-thread disposal. WAV decoding / preset construction
//! happen off-thread; the audio thread only receives finished [`EngineCommand`]s.
//!
//! Preset switch policy: `load_preset` flushes the router (NoteOff for every sounding note +
//! `AllNotesOff`, queued and emitted at the start of the next block), panics the synth and
//! fades the sampler over ~4 ms (de-click). Pads still held when the preset changes stay
//! **blocked until released** (they do not retrigger under the new preset), like a panic.
use crate::fx::MasterFx;
use crate::performance::PadLatch;
use crate::presets::factory_presets;
use crate::router::{ControlRouter, MidiEvent, ARP_VELOCITY, PAD_BUTTONS};
use crate::sampler::{generate_factory_kit, generate_lofi_kit, SampleBank, SampleBuffer};
use crate::scale::{apply_curve, SmallNoteSet};
use crate::stutter::Stutter;
use crate::synth::PolySynth;
use pulsepad_core::{
    ControllerSnapshot, FilterParams, FxParams, HapticMode, KitKind, ModTarget, OutputCommand,
    PadRole, Preset, SamplerParams, SynthParams, PAD_COUNT,
};
use std::f32::consts::TAU;

const PENDING_CAP: usize = 300;
const CMD_CAP: usize = 16;
const RECLAIM_CAP: usize = 64;
const DECLICK_S: f32 = 0.004;
const SUB_LP_HZ: f32 = 120.0;
const DB_FLOOR: f32 = -120.0;
/// Shortest audible mouse audition.
const AUDITION_MIN_S: f32 = 0.05;

/// Delay time in seconds: a note length at `bpm` when synced (then `dt_mod` is ignored),
/// otherwise the preset's time scaled by `2^dt_mod`. Synced times are kept under the line's
/// maximum.
pub fn delay_time_s(fx: &FxParams, bpm: f32, dt_mod: f32) -> f32 {
    match fx.delay_sync.beats() {
        Some(b) => {
            let bpm = if bpm.is_finite() && bpm > 0.0 {
                bpm
            } else {
                120.0
            };
            (60.0 / bpm * b).min(crate::fx::MAX_DELAY_S)
        }
        None => finite_or(fx.delay_time_s, 0.3) * 2f32.powf(dt_mod),
    }
}

/// Vibrato rate (Hz), depth at full modulation (cents) and pitch update interval (samples).
const VIB_HZ: f32 = 5.5;
const VIB_MAX_CENTS: f32 = 50.0;
const VIB_STEP: usize = 32;

/// Work handed to the audio thread (build everything off-thread first).
pub enum EngineCommand {
    SwapPad {
        pad: usize,
        buf: SampleBuffer,
    },
    LoadPreset(Box<Preset>),
    /// Swap parameter values only: NO note flush, pad blocking, synth panic or drone reset.
    /// For live knob edits of the current preset; the old preset is reclaimed off-thread.
    UpdateParams(Box<Preset>),
    /// Same audio-side effect as the controller panic chord: release held notes (NoteOffs +
    /// AllNotesOff), ramp voices out, flush delay/reverb tails, drone stays off until the next
    /// `LoadPreset`. Allocation-free.
    Panic,
    /// Mouse audition of pad `pad`: `down` holds it like its controller button, `!down`
    /// releases it (a press shorter than ~50 ms still sounds). Out-of-range pads are ignored.
    Audition {
        pad: usize,
        down: bool,
    },
}

/// Objects returned from the audio thread to be dropped elsewhere.
pub enum Reclaimed {
    Sample(SampleBuffer),
    Preset(Box<Preset>),
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct EngineTelemetry {
    pub midi_count: usize,
    pub midi_dropped: usize,
    pub master_rms_db: f32,
    pub master_peak_db: f32,
    pub active_voices: u8,
    /// Bit per non-idle synth voice.
    pub voice_mask: u8,
    /// Bit per pad that currently sounds.
    pub pad_mask: u8,
    pub panic_triggered: bool,
    pub output: OutputCommand,
}

fn finite_or(v: f32, d: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        d
    }
}

fn to_db(x: f32) -> f32 {
    (20.0 * x.max(1e-6).log10()).max(DB_FLOOR)
}

pub struct AudioEngine {
    sr: f32,
    preset: Box<Preset>,
    router: ControlRouter,
    synth: PolySynth,
    sampler: SampleBank,
    /// The kit not in use; swapped with the bank's pads when a preset asks for it.
    spare_kit: [SampleBuffer; PAD_COUNT],
    active_kit: KitKind,
    fx: MasterFx,
    stutter: Stutter,
    fft_tx: rtrb::Producer<f32>,
    cmd_rx: rtrb::Consumer<EngineCommand>,
    cmd_tx: Option<rtrb::Producer<EngineCommand>>,
    reclaim_tx: rtrb::Producer<Reclaimed>,
    reclaim_rx: Option<rtrb::Consumer<Reclaimed>>,
    pending: [MidiEvent; PENDING_CAP],
    pending_n: usize,
    pending_pos: usize,
    prev_pads: u8,
    synth_notes: [SmallNoteSet; PAD_COUNT],
    last_buttons: u32,
    /// Toggled by the controller's Mute button: the app's own audio is off (MIDI still plays).
    user_mute: bool,
    fade_left: usize,
    fade_total: usize,
    drone_on: bool,
    /// Cleared by panic: the drone stays off until the next preset load.
    drone_enabled: bool,
    /// Holders (pads + drone) per MIDI note; the synth note is released with the last one.
    note_refs: [u8; 128],
    /// Remaining de-click ramp after a panic; FX tails are flushed when it ends.
    flush_left: usize,
    sub_lp: f32,
    sub_lp_a: f32,
    sub_env: f32,
    hit_env: f32,
    rms_env: f32,
    breath_phase: f32,
    /// Vibrato LFO phase (radians).
    vib_phase: f32,
    /// Pads held by mouse audition (bit per pad).
    audition: u8,
    /// Auditioned pads whose release waits for `audition_hold` to run out.
    audition_up: u8,
    /// Samples left before an auditioned pad may be released.
    audition_hold: [u32; PAD_COUNT],
    latch: PadLatch,
    /// Arpeggiator note held on the internal synth.
    arp_note: Option<u8>,
}

impl AudioEngine {
    /// `fft_tx` receives post-master mono samples (dropped silently when the ring is full).
    pub fn new(sample_rate: f32, fft_tx: rtrb::Producer<f32>) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 1000.0 {
            sample_rate
        } else {
            48_000.0
        };
        let (cmd_tx, cmd_rx) = rtrb::RingBuffer::new(CMD_CAP);
        let (reclaim_tx, reclaim_rx) = rtrb::RingBuffer::new(RECLAIM_CAP);
        let mut sampler = SampleBank::new(sr);
        for (i, b) in generate_factory_kit(sr as u32).into_iter().enumerate() {
            sampler.swap_pad(i, b);
        }
        let spare_kit = generate_lofi_kit(sr as u32);
        let first = factory_presets().into_iter().next().unwrap_or_default();
        let mut e = Self {
            spare_kit,
            active_kit: KitKind::Classic,
            sr,
            preset: Box::new(first),
            router: ControlRouter::new(),
            synth: PolySynth::new(sr),
            sampler,
            fx: MasterFx::new(sr),
            stutter: Stutter::new(sr),
            fft_tx,
            cmd_rx,
            cmd_tx: Some(cmd_tx),
            reclaim_tx,
            reclaim_rx: Some(reclaim_rx),
            pending: [MidiEvent::AllNotesOff { ch: 0 }; PENDING_CAP],
            pending_n: 0,
            pending_pos: 0,
            prev_pads: 0,
            synth_notes: [SmallNoteSet::default(); PAD_COUNT],
            last_buttons: 0,
            user_mute: false,
            fade_left: 0,
            fade_total: ((DECLICK_S * sr) as usize).max(1),
            drone_on: false,
            drone_enabled: true,
            note_refs: [0; 128],
            flush_left: 0,
            sub_lp: 0.0,
            sub_lp_a: 1.0 - (-TAU * SUB_LP_HZ / sr).exp(),
            sub_env: 0.0,
            hit_env: 0.0,
            rms_env: 0.0,
            breath_phase: 0.0,
            vib_phase: 0.0,
            audition: 0,
            audition_up: 0,
            audition_hold: [0; PAD_COUNT],
            latch: PadLatch::default(),
            arp_note: None,
        };
        e.pending_n = 0;
        e
    }

    /// Producer for [`EngineCommand`]s (hand to the UI/loader thread). Available once.
    pub fn command_producer(&mut self) -> Option<rtrb::Producer<EngineCommand>> {
        self.cmd_tx.take()
    }

    /// Consumer of objects the audio thread wants dropped elsewhere. Available once.
    pub fn reclaim_consumer(&mut self) -> Option<rtrb::Consumer<Reclaimed>> {
        self.reclaim_rx.take()
    }

    pub fn preset(&self) -> &Preset {
        &self.preset
    }

    /// Replace a sampler pad; returns the old buffer (drop it off the audio thread).
    pub fn swap_pad(&mut self, pad: usize, buf: SampleBuffer) -> SampleBuffer {
        self.sampler.swap_pad(pad, buf)
    }

    /// Switch preset (stuck-note safe, see module docs). Returns the previous preset so the
    /// caller can drop it off the audio thread.
    /// Tempo from the host transport for the arpeggiator (`None`: the preset's bpm).
    /// Non-finite values are ignored.
    pub fn set_host_tempo(&mut self, bpm: Option<f32>) {
        self.router.set_host_tempo(bpm);
    }

    pub fn load_preset(&mut self, preset: Preset) -> Preset {
        let old = std::mem::replace(&mut *self.preset, preset);
        self.after_preset_change();
        old
    }

    /// Compact unsent events, then queue the router's release-all flush behind them.
    fn queue_release_all(&mut self) {
        if self.pending_pos > 0 {
            self.pending
                .copy_within(self.pending_pos..self.pending_n, 0);
            self.pending_n -= self.pending_pos;
            self.pending_pos = 0;
        }
        let w = self.router.release_all(&mut self.pending[self.pending_n..]);
        self.pending_n += w;
    }

    /// Audio-side panic shared by the controller chord and `EngineCommand::Panic`.
    fn silence_everything(&mut self) {
        self.clear_audition();
        self.synth.panic();
        self.sampler.silence();
        self.stutter.reset();
        self.silence_voices_state();
        self.drone_enabled = false;
        self.flush_left = self.fade_total;
    }

    fn after_preset_change(&mut self) {
        self.clear_audition();
        self.router.reset_smoothing();
        self.queue_release_all();
        self.router.block_held_pads(self.last_buttons);
        self.synth.panic();
        self.sampler.silence();
        if self.preset.kit != self.active_kit {
            self.sampler.swap_kit(&mut self.spare_kit);
            self.active_kit = self.preset.kit;
        }
        self.stutter.reset();
        self.synth.set_pitch_ratio(1.0);
        self.silence_voices_state();
        self.drone_enabled = true;
        self.hit_env = 0.0;
        self.fade_left = if self.preset.mute_internal_audio || self.user_mute {
            self.fade_total
        } else {
            0
        };
    }

    /// Drop pads held by mouse audition and by latch.
    fn clear_audition(&mut self) {
        self.latch.clear();
        self.audition = 0;
        self.audition_up = 0;
        self.audition_hold = [0; PAD_COUNT];
    }

    /// The controller snapshot the router sees: `snap` plus the pads held by mouse audition
    /// (a disconnected controller counts as all-released). Advances audition hold timers by
    /// `frames`. Allocation-free.
    pub fn effective_snapshot(
        &mut self,
        snap: &ControllerSnapshot,
        frames: usize,
    ) -> ControllerSnapshot {
        let mut eff = *snap;
        if self.audition != 0 {
            if !eff.connected {
                eff = ControllerSnapshot::default();
            }
            eff.connected = true;
            for (i, b) in PAD_BUTTONS.iter().enumerate() {
                if self.audition & (1 << i) != 0 {
                    eff.set_button(*b, true);
                }
            }
        }
        // Latch after audition; a disconnected controller drops every latched pad.
        if eff.connected {
            eff.buttons = self.latch.apply(eff.buttons, &self.preset);
        } else {
            self.latch.clear();
        }
        for i in 0..PAD_COUNT {
            let h = &mut self.audition_hold[i];
            *h = h.saturating_sub(frames as u32);
            if *h == 0 && self.audition_up & (1 << i) != 0 {
                self.audition &= !(1 << i);
                self.audition_up &= !(1 << i);
            }
        }
        eff
    }

    /// Forget every held synth note (voices are ramped out by `synth.panic()`).
    fn silence_voices_state(&mut self) {
        // Anything the router still reports as sounding (flush did not fit) is not a new pad start.
        self.prev_pads = self.router.sounding_pads();
        self.synth_notes = [SmallNoteSet::default(); PAD_COUNT];
        self.note_refs = [0; 128];
        self.arp_note = None;
        self.drone_on = false;
    }

    fn acquire_note(&mut self, note: u8, vel: f32) {
        let r = &mut self.note_refs[(note & 127) as usize];
        *r = r.saturating_add(1);
        if *r == 1 {
            self.synth.note_on(note, vel);
        }
    }

    fn release_note(&mut self, note: u8) {
        let r = &mut self.note_refs[(note & 127) as usize];
        if *r > 0 {
            *r -= 1;
            if *r == 0 {
                self.synth.note_off(note);
            }
        }
    }

    fn reclaim<T>(tx: &mut rtrb::Producer<Reclaimed>, item: T, wrap: impl FnOnce(T) -> Reclaimed) {
        if let Err(rtrb::PushError::Full(v)) = tx.push(wrap(item)) {
            // Room was checked beforehand; if it ever fails, leak rather than free on this thread.
            std::mem::forget(v);
        }
    }

    fn drain_commands(&mut self) {
        while !self.reclaim_tx.is_full() {
            match self.cmd_rx.pop() {
                Ok(EngineCommand::SwapPad { pad, buf }) => {
                    let old = self.sampler.swap_pad(pad, buf);
                    Self::reclaim(&mut self.reclaim_tx, old, Reclaimed::Sample);
                }
                Ok(EngineCommand::LoadPreset(new)) => {
                    let old = std::mem::replace(&mut self.preset, new);
                    self.after_preset_change();
                    Self::reclaim(&mut self.reclaim_tx, old, Reclaimed::Preset);
                }
                Ok(EngineCommand::UpdateParams(new)) => {
                    let old = std::mem::replace(&mut self.preset, new);
                    Self::reclaim(&mut self.reclaim_tx, old, Reclaimed::Preset);
                }
                Ok(EngineCommand::Audition { pad, down }) if pad < PAD_COUNT => {
                    let bit = 1u8 << pad;
                    if down {
                        self.audition |= bit;
                        self.audition_up &= !bit;
                        self.audition_hold[pad] = (AUDITION_MIN_S * self.sr) as u32;
                    } else if self.audition & bit != 0 {
                        self.audition_up |= bit;
                    }
                }
                Ok(EngineCommand::Audition { .. }) => {}
                Ok(EngineCommand::Panic) => {
                    self.queue_release_all();
                    self.router.block_held_pads(self.last_buttons);
                    self.silence_everything();
                }
                Err(_) => break,
            }
        }
    }

    pub fn process_block(
        &mut self,
        snap: &ControllerSnapshot,
        out_l: &mut [f32],
        out_r: &mut [f32],
        out_midi: &mut [MidiEvent],
    ) -> EngineTelemetry {
        self.drain_commands();
        let n = out_l.len().min(out_r.len());
        out_l[n..].iter_mut().for_each(|s| *s = 0.0);
        out_r[n..].iter_mut().for_each(|s| *s = 0.0);
        let dt = n as f32 / self.sr;

        // Queued preset-switch flush goes out first so NoteOffs precede any new NoteOn.
        let mut mc = 0;
        while self.pending_pos < self.pending_n && mc < out_midi.len() {
            out_midi[mc] = self.pending[self.pending_pos];
            self.pending_pos += 1;
            mc += 1;
        }
        if self.pending_pos >= self.pending_n {
            self.pending_pos = 0;
            self.pending_n = 0;
        }
        // The router gets no room until the queued flush is fully sent, so no NoteOn can
        // overtake (and then be cancelled by) a pending NoteOff / AllNotesOff. If the flush left fewer than 4 free
        // slots the router also gets nothing (its partial-chord rule assumes it sees the whole
        // buffer); pads then start one block later.
        let queue_left = self.pending_pos < self.pending_n || (mc > 0 && out_midi.len() - mc < 4);
        let room: &mut [MidiEvent] = if queue_left {
            &mut []
        } else {
            &mut out_midi[mc..]
        };
        let eff = self.effective_snapshot(snap, n);
        let snap = &eff;
        let frame = self.router.process(snap, &self.preset, dt, room);
        mc += frame.midi_count;
        let buttons = if snap.connected { snap.buttons } else { 0 };
        let mute_bit = pulsepad_core::ControlId::Mute
            .button_bit()
            .map_or(0, |b| 1u32 << b);
        if buttons & !self.last_buttons & mute_bit != 0 {
            self.user_mute = !self.user_mute;
            if self.user_mute {
                self.fade_left = self.fade_total;
            }
        }
        self.last_buttons = buttons;

        let muted = self.preset.mute_internal_audio || self.user_mute;
        let dsp_on = !muted || self.fade_left > 0;

        // Modulated sample start, needed by this block's triggers.
        let sampler_start = finite_or(self.preset.sampler.start, 0.0)
            + 0.5 * frame.mod_value(ModTarget::SamplerStart);

        // Pad edges -> synth notes / sampler triggers / haptic hits.
        let now = self.router.sounding_pads();
        let (started, stopped) = (now & !self.prev_pads, self.prev_pads & !now);
        self.prev_pads = now;
        for i in 0..PAD_COUNT {
            let bit = 1u8 << i;
            if started & bit != 0 {
                self.hit_env = 1.0;
                if dsp_on {
                    let (curve, role) = self
                        .preset
                        .pads
                        .get(i)
                        .map_or((Default::default(), PadRole::Synth), |p| (p.curve, p.role));
                    let vel = apply_curve(0.8, 0.0, curve).clamp(0.01, 1.0);
                    if role != PadRole::Sampler {
                        let mut set = SmallNoteSet::default();
                        let mut held = SmallNoteSet::default();
                        for &note in self.router.pad_notes(i) {
                            held.push(note);
                        }
                        for &note in held.as_slice() {
                            self.acquire_note(note, vel);
                            set.push(note);
                        }
                        self.synth_notes[i] = set;
                    }
                    if role != PadRole::Synth {
                        self.sampler.trigger(i, vel, sampler_start);
                    }
                }
            }
            if stopped & bit != 0 {
                let set = self.synth_notes[i];
                for &note in set.as_slice() {
                    self.release_note(note);
                }
                self.synth_notes[i] = SmallNoteSet::default();
            }
        }

        // Arpeggiator notes on the internal synth (Off before On).
        if let Some(n) = frame.arp_off {
            if self.arp_note == Some(n) {
                self.release_note(n);
                self.arp_note = None;
            }
        }
        if let Some(n) = frame.arp_on {
            if dsp_on && self.arp_note.is_none() {
                self.acquire_note(n, ARP_VELOCITY);
                self.arp_note = Some(n);
            }
        }

        if frame.panic_triggered {
            // Same audio-side work as a preset switch: ramp voices out, forget held notes and
            // flush delay/reverb tails behind a de-click ramp. Drone stays off until a preset load.
            self.silence_everything();
        }

        if !muted && self.drone_enabled && !self.drone_on && !self.synth.is_panicking() {
            if let Some(root) = self.preset.drone_note {
                let root = root.min(115);
                for off in [0u8, 7, 12] {
                    self.acquire_note(root + off, 0.6);
                }
                self.drone_on = true;
            }
        }

        // Modulated parameters for this block (plain-old-data copies, no heap).
        let mv = |t: ModTarget| frame.mod_value(t);
        let p = &*self.preset;
        let synth_p = SynthParams {
            volume: (finite_or(p.synth.volume, 0.7) * (1.0 + mv(ModTarget::Volume)))
                .clamp(0.0, 1.0),
            ..p.synth.clone()
        };
        let filter_p = FilterParams {
            cutoff_hz: finite_or(p.filter.cutoff_hz, 4000.0)
                * 2f32.powf(3.0 * mv(ModTarget::FilterCutoff)),
            resonance: finite_or(p.filter.resonance, 0.2) + 0.5 * mv(ModTarget::FilterResonance),
            drive: finite_or(p.filter.drive, 0.0) + mv(ModTarget::FilterDrive),
            mode: p.filter.mode,
            slope_24db: p.filter.slope_24db,
        };
        let crush = mv(ModTarget::Bitcrush).max(0.0);
        let bpm = self.router.tempo(p.arp.normalized().bpm);
        let bpm = if bpm.is_finite() {
            bpm.clamp(20.0, 999.0)
        } else {
            120.0
        };
        let fx_p = FxParams {
            bitcrush_bits: finite_or(p.fx.bitcrush_bits, 16.0) - 12.0 * crush,
            bitcrush_rate: finite_or(p.fx.bitcrush_rate, 1.0) * (1.0 - 0.9 * crush),
            delay_time_s: delay_time_s(&p.fx, bpm, mv(ModTarget::DelayTime)),
            delay_feedback: finite_or(p.fx.delay_feedback, 0.3)
                + 0.5 * mv(ModTarget::DelayFeedback),
            delay_wet: finite_or(p.fx.delay_wet, 0.1) + 0.5 * mv(ModTarget::DelayWet),
            reverb_wet: finite_or(p.fx.reverb_wet, 0.1) + 0.5 * mv(ModTarget::ReverbWet),
            reverb_size: (finite_or(p.fx.reverb_size, 0.5) + 0.5 * mv(ModTarget::ReverbSize))
                .clamp(0.0, 1.0),
            tape: (finite_or(p.fx.tape, 0.0) + mv(ModTarget::Tape)).clamp(0.0, 1.0),
            ..p.fx
        };
        let sampler_p = SamplerParams {
            sample_path: None,
            start: sampler_start,
            pitch_semitones: finite_or(p.sampler.pitch_semitones, 0.0)
                + 12.0 * mv(ModTarget::SamplerPitch)
                + 12.0 * mv(ModTarget::Pitch),
            punch: p.sampler.punch,
            balance: p.sampler.balance,
        };
        let pan = mv(ModTarget::Pan).clamp(-1.0, 1.0);
        let gain = pulsepad_core::sanitize_output_gain(p.output_gain);
        let balance = finite_or(p.sampler.balance, 0.0).clamp(-1.0, 1.0);
        let (synth_g, sampler_g) = ((1.0 - balance).min(1.0), (1.0 + balance).min(1.0));
        // Pressing the touchpad stutters at full depth, on top of any mod slot.
        let touch_click = if snap.button(pulsepad_core::ControlId::TouchClick) {
            1.0
        } else {
            0.0
        };
        let stutter_amount = mv(ModTarget::Stutter).max(touch_click);
        let stutter_loop_s = 60.0 / bpm / 4.0;
        let bend = 2f32.powf(mv(ModTarget::Pitch));
        self.synth.set_pitch_ratio(bend);
        // Vibrato: up to +-VIB_MAX_CENTS at VIB_HZ, pitch updated every VIB_STEP samples.
        let vib = mv(ModTarget::Vibrato).abs().min(1.0);
        let vib_inc = TAU * VIB_HZ / self.sr;

        let (mut sum_sq, mut peak, mut lp_peak) = (0.0f32, 0.0f32, 0.0f32);
        if dsp_on {
            for i in 0..n {
                if vib > 0.0 && i % VIB_STEP == 0 {
                    let cents = VIB_MAX_CENTS * vib * self.vib_phase.sin();
                    self.synth.set_pitch_ratio(bend * 2f32.powf(cents / 1200.0));
                    let step = VIB_STEP.min(n - i) as f32;
                    self.vib_phase = (self.vib_phase + vib_inc * step) % TAU;
                }
                let (sl, sr) = self.synth.next_stereo(&synth_p);
                let (kl, kr) = self.sampler.next_stereo(&sampler_p);
                let (mut l, mut r) = (
                    (sl * synth_g + kl * sampler_g) * 0.8,
                    (sr * synth_g + kr * sampler_g) * 0.8,
                );
                if pan > 0.0 {
                    l *= 1.0 - pan;
                } else {
                    r *= 1.0 + pan;
                }
                let (l, r) = self
                    .stutter
                    .tick(l * gain, r * gain, stutter_amount, stutter_loop_s);
                let (mut ol, mut or) = self.fx.process_stereo(l, r, &filter_p, &fx_p);
                if muted {
                    let g = self.fade_left as f32 / self.fade_total as f32;
                    self.fade_left = self.fade_left.saturating_sub(1);
                    ol *= g;
                    or *= g;
                } else if self.flush_left > 0 {
                    let g = self.flush_left as f32 / self.fade_total as f32;
                    self.flush_left -= 1;
                    ol *= g;
                    or *= g;
                    if self.flush_left == 0 {
                        self.fx.reset();
                    }
                }
                out_l[i] = ol;
                out_r[i] = or;
                let mono = (ol + or) * 0.5;
                let _ = self.fft_tx.push(mono); // full ring: drop silently
                sum_sq += mono * mono;
                peak = peak.max(ol.abs()).max(or.abs());
                self.sub_lp += self.sub_lp_a * (mono - self.sub_lp);
                lp_peak = lp_peak.max(self.sub_lp.abs());
            }
            if muted && self.fade_left == 0 {
                self.synth.reset();
                self.sampler.reset();
                self.fx.reset();
                self.sub_lp = 0.0;
            }
        } else {
            out_l[..n].iter_mut().for_each(|s| *s = 0.0);
            out_r[..n].iter_mut().for_each(|s| *s = 0.0);
        }
        let rms = if n > 0 {
            (sum_sq / n as f32).sqrt()
        } else {
            0.0
        };

        // Haptics.
        self.sub_env = lp_peak.max(self.sub_env * (-dt / 0.12).exp());
        let hit = self.hit_env;
        self.hit_env *= (-dt / 0.08).exp();
        let (rumble_low, rumble_high) = match self.preset.haptics {
            HapticMode::Off => (0.0, 0.0),
            HapticMode::SubBassFollower => ((self.sub_env * 3.0).min(1.0), 0.0),
            HapticMode::PadHits => (hit * 0.5, hit * 0.8),
        };

        // Audio-reactive lightbar.
        self.rms_env = rms.max(self.rms_env * (-dt / 0.25).exp());
        let react = (self.rms_env * 3.0).min(1.0);
        let level = if self.preset.lightbar_breathe {
            self.breath_phase = (self.breath_phase + dt * TAU * 0.25) % TAU;
            0.2 + 0.35 * (0.5 + 0.5 * self.breath_phase.sin()) + 0.45 * react
        } else {
            0.3 + 0.7 * react
        };
        let rgb = self
            .preset
            .lightbar_rgb
            .map(|c| (c as f32 * level).round().clamp(0.0, 255.0) as u8);

        EngineTelemetry {
            midi_count: mc,
            midi_dropped: frame.dropped,
            master_rms_db: to_db(rms),
            master_peak_db: to_db(peak),
            active_voices: (self.synth.active_voices() + self.sampler.active_voices()).min(255)
                as u8,
            voice_mask: self.synth.voice_mask(),
            pad_mask: now | self.router.arp_pads(),
            panic_triggered: frame.panic_triggered,
            output: OutputCommand {
                left_trigger: self.preset.l2_trigger,
                right_trigger: self.preset.r2_trigger,
                rumble_low,
                rumble_high,
                lightbar_rgb: rgb,
                player_leds: 0,
                mute_led: muted,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{factory_presets, MidiEvent};
    use pulsepad_core::{ControlId, ControllerSnapshot, DelaySync, Preset};

    const SR: f32 = 48_000.0;
    const BLOCK: usize = 256;

    fn engine() -> (AudioEngine, rtrb::Consumer<f32>) {
        let (tx, rx) = rtrb::RingBuffer::new(1 << 16);
        (AudioEngine::new(SR, tx), rx)
    }
    fn snap() -> ControllerSnapshot {
        ControllerSnapshot {
            connected: true,
            ..Default::default()
        }
    }
    struct Out {
        l: Vec<f32>,
        r: Vec<f32>,
        midi: Vec<MidiEvent>,
    }
    impl Out {
        fn new() -> Self {
            Self {
                l: vec![0.0; BLOCK],
                r: vec![0.0; BLOCK],
                midi: vec![MidiEvent::AllNotesOff { ch: 0 }; 256],
            }
        }
    }
    fn block(
        e: &mut AudioEngine,
        s: &ControllerSnapshot,
        o: &mut Out,
    ) -> (EngineTelemetry, Vec<MidiEvent>) {
        let t = e.process_block(s, &mut o.l, &mut o.r, &mut o.midi);
        (t, o.midi[..t.midi_count].to_vec())
    }
    fn peak(o: &Out) -> f32 {
        o.l.iter()
            .chain(o.r.iter())
            .fold(0.0, |a, x| a.max(x.abs()))
    }

    /// Render `blocks` blocks of `p` with Cross held and L2 at `l2`; returns left samples.
    fn render_l2(p: &Preset, l2: f32, blocks: usize) -> Vec<f32> {
        let (mut e, _rx) = engine();
        e.load_preset(p.clone());
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        s.l2 = l2;
        let mut all = Vec::new();
        for _ in 0..blocks {
            block(&mut e, &s, &mut o);
            all.extend_from_slice(&o.l);
        }
        all
    }

    fn with_slot(target: ModTarget, depth: f32) -> Preset {
        let mut p = Preset::default();
        p.mod_slots[0] = pulsepad_core::ModSlot {
            enabled: true,
            source: pulsepad_core::ModSource::L2,
            target,
            depth,
        };
        p
    }

    /// A clean sine voice so pitch can be read from zero crossings.
    fn sine_voice(target: ModTarget, depth: f32) -> Preset {
        let mut p = with_slot(target, depth);
        p.synth.wave_morph = 2.0;
        p.synth.unison_detune_cents = 0.0;
        p.synth.sub_level = 0.0;
        p.filter.cutoff_hz = 18_000.0;
        p.fx.delay_wet = 0.0;
        p.fx.reverb_wet = 0.0;
        p.pads[0].midi_note = 69;
        p
    }

    /// Per-cycle frequency (Hz) from rising zero crossings.
    fn cycle_freqs(x: &[f32]) -> Vec<f32> {
        let mut cross = Vec::new();
        for i in 1..x.len() {
            if x[i - 1] < 0.0 && x[i] >= 0.0 {
                cross.push(i as f32 - 1.0 + x[i - 1] / (x[i - 1] - x[i]));
            }
        }
        cross.windows(2).map(|w| SR / (w[1] - w[0])).collect()
    }

    #[test]
    fn vibrato_wobbles_synth_pitch_at_about_5_5_hz() {
        let blocks = (2.2 * SR) as usize / BLOCK;
        let x = render_l2(&sine_voice(ModTarget::Vibrato, 1.0), 1.0, blocks);
        let f = cycle_freqs(&x[(0.2 * SR) as usize..]);
        let mean = f.iter().sum::<f32>() / f.len() as f32;
        let cents: Vec<f32> = f.iter().map(|v| 1200.0 * (v / mean).log2()).collect();
        let sm: Vec<f32> = cents
            .windows(3)
            .map(|w| (w[0] + w[1] + w[2]) / 3.0)
            .collect();
        let peak = sm.iter().fold(0.0f32, |a, c| a.max(c.abs()));
        assert!((40.0..=60.0).contains(&peak), "peak deviation {peak} cents");
        let flips = sm
            .windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count();
        // 2 s at 5.5 Hz = 11 cycles = 22 sign changes.
        assert!((18..=26).contains(&flips), "{flips} sign changes");
        // Without vibrato the pitch is steady.
        let y = render_l2(&sine_voice(ModTarget::Vibrato, 1.0), 0.0, blocks);
        let g = cycle_freqs(&y[(0.2 * SR) as usize..]);
        let (lo, hi) = g
            .iter()
            .fold((f32::MAX, f32::MIN), |a, &v| (a.0.min(v), a.1.max(v)));
        assert!(1200.0 * (hi / lo).log2() < 5.0, "steady pitch {lo}..{hi}");
    }

    #[test]
    fn zero_vibrato_is_bit_identical() {
        let plain = render_l2(&Preset::default(), 1.0, 60);
        assert_eq!(
            render_l2(&with_slot(ModTarget::Vibrato, 0.0), 1.0, 60),
            plain
        );
    }

    #[test]
    fn synced_delay_follows_tempo() {
        let fx = |sync| FxParams {
            delay_sync: sync,
            delay_time_s: 0.35,
            ..FxParams::default()
        };
        let near = |a: f32, b: f32| (a - b).abs() < 1e-4;
        assert!(near(delay_time_s(&fx(DelaySync::Eighth), 120.0, 0.0), 0.25));
        assert!(near(
            delay_time_s(&fx(DelaySync::DottedEighth), 80.0, 0.0),
            0.5625
        ));
        assert!(near(delay_time_s(&fx(DelaySync::Quarter), 100.0, 0.0), 0.6));
        // Synced: the DelayTime mod target is ignored.
        assert!(near(delay_time_s(&fx(DelaySync::Eighth), 120.0, 1.0), 0.25));
    }

    #[test]
    fn unsynced_delay_is_unchanged() {
        let fx = FxParams {
            delay_time_s: 0.35,
            ..FxParams::default()
        };
        assert_eq!(delay_time_s(&fx, 120.0, 0.0), 0.35);
        assert_eq!(delay_time_s(&fx, 120.0, 1.0), 0.35 * 2.0);
    }

    #[test]
    fn synced_delay_time_is_clamped() {
        let fx = FxParams {
            delay_sync: DelaySync::Quarter,
            ..FxParams::default()
        };
        let t = delay_time_s(&fx, 20.0, 0.0);
        assert!(t <= crate::fx::MAX_DELAY_S && t > 0.0, "{t}");
        assert!(delay_time_s(&fx, f32::NAN, 0.0).is_finite());
    }

    fn kit_preset(kit: pulsepad_core::KitKind) -> Preset {
        let mut p = Preset::default();
        p.kit = kit;
        p.pads[0].role = pulsepad_core::PadRole::Sampler;
        p.fx.delay_wet = 0.0;
        p.fx.reverb_wet = 0.0;
        p
    }

    /// Hold Cross for 20 blocks (captured), then let go for 150 (~0.8 s) so the sample's
    /// tail has ended: a preset load fades sounding voices and drops triggers for ~4 ms.
    fn hit_cross(e: &mut AudioEngine) -> Vec<f32> {
        let mut o = Out::new();
        let mut s = snap();
        let mut got = Vec::new();
        s.set_button(ControlId::Cross, true);
        for _ in 0..20 {
            block(e, &s, &mut o);
            got.extend_from_slice(&o.l);
        }
        s.set_button(ControlId::Cross, false);
        for _ in 0..150 {
            block(e, &s, &mut o);
        }
        got
    }

    #[test]
    fn loading_a_lofi_preset_switches_the_kit_and_back() {
        use pulsepad_core::KitKind;
        let (mut e, _rx) = engine();
        e.load_preset(kit_preset(KitKind::LoFi));
        let lofi = hit_cross(&mut e);
        e.load_preset(kit_preset(KitKind::Classic));
        let classic = hit_cross(&mut e);
        let (mut f, _rx2) = engine();
        f.load_preset(kit_preset(KitKind::Classic));
        let fresh = hit_cross(&mut f);
        let diff = |a: &[f32], b: &[f32]| {
            a.iter()
                .zip(b)
                .fold(0.0f32, |m, (x, y)| m.max((x - y).abs()))
        };
        assert!(diff(&lofi, &classic) > 0.05, "kits sound the same");
        assert!(diff(&classic, &fresh) < 1e-3, "classic kit not restored");
    }

    #[test]
    fn engine_output_unchanged_when_tape_is_zero() {
        let plain = render_l2(&Preset::default(), 1.0, 60);
        assert_eq!(render_l2(&with_slot(ModTarget::Tape, 0.0), 1.0, 60), plain);
    }

    #[test]
    fn tape_slot_changes_the_sound() {
        let p = with_slot(ModTarget::Tape, 1.0);
        assert_ne!(render_l2(&p, 1.0, 60), render_l2(&p, 0.0, 60));
    }

    #[test]
    fn preset_07_outputs_exact_silence_but_midi_flows() {
        let (mut e, mut rx) = engine();
        e.load_preset(factory_presets()[6].clone());
        let mut o = Out::new();
        let mut s = snap();
        let mut got_on = false;
        for _ in 0..8 {
            block(&mut e, &s, &mut o); // let the de-click window pass
        }
        while rx.pop().is_ok() {}
        s.set_button(ControlId::Cross, true);
        s.rx = 1.0;
        for _ in 0..50 {
            let (t, ev) = block(&mut e, &s, &mut o);
            got_on |= ev.iter().any(|x| matches!(x, MidiEvent::NoteOn { .. }));
            assert!(o.l.iter().chain(&o.r).all(|&x| x == 0.0));
            assert_eq!(t.voice_mask, 0);
        }
        assert!(got_on);
        assert!(
            rx.pop().is_err(),
            "muted engine pushes nothing to the FFT tap"
        );
    }

    #[test]
    fn preset_switch_with_held_chord_has_no_stuck_notes_and_blocks_retrigger() {
        let (mut e, _rx) = engine();
        let presets = factory_presets();
        e.load_preset(presets[5].clone()); // 06 chords
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::DpadUp, true);
        s.set_button(ControlId::Triangle, true);
        let mut on = std::collections::HashMap::<u8, i32>::new();
        let mut track = |ev: &[MidiEvent]| {
            for x in ev {
                match x {
                    MidiEvent::NoteOn { note, .. } => *on.entry(*note).or_default() += 1,
                    MidiEvent::NoteOff { note, .. } => *on.entry(*note).or_default() -= 1,
                    _ => {}
                }
            }
        };
        let mut sounded = false;
        for _ in 0..40 {
            let (t, ev) = block(&mut e, &s, &mut o);
            track(&ev);
            sounded |= peak(&o) > 0.01 && t.voice_mask != 0;
        }
        assert!(sounded);
        e.load_preset(presets[1].clone()); // 02 (chords + kit) while buttons still held
        let mut saw_all_off = false;
        for _ in 0..400 {
            let (t, ev) = block(&mut e, &s, &mut o); // still holding
            saw_all_off |= ev
                .iter()
                .any(|x| matches!(x, MidiEvent::AllNotesOff { .. }));
            track(&ev);
            assert_eq!(t.pad_mask, 0, "held pads blocked after preset switch");
        }
        assert!(saw_all_off);
        assert!(
            on.values().all(|&c| c <= 0),
            "unbalanced NoteOn/NoteOff: {on:?}"
        );
        // after the de-click ramp and fx tails: nothing sounds
        let (t, _) = block(&mut e, &s, &mut o);
        assert_eq!((t.voice_mask, t.pad_mask, t.active_voices), (0, 0, 0));
        assert!(peak(&o) < 1e-3, "tail {}", peak(&o));
        // releasing and pressing again plays under the new preset
        let rel = snap();
        block(&mut e, &rel, &mut o);
        s.set_button(ControlId::Triangle, false);
        let (t, ev) = block(&mut e, &s, &mut o);
        assert!(ev.iter().any(|x| matches!(x, MidiEvent::NoteOn { .. })));
        assert_ne!(t.pad_mask, 0);
    }

    #[test]
    fn load_preset_declicks_instead_of_cutting_instantly() {
        let (mut e, _rx) = engine();
        let presets = factory_presets();
        e.load_preset(presets[5].clone());
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::DpadUp, true);
        for _ in 0..60 {
            block(&mut e, &s, &mut o);
        }
        // switch to muted bridge: output must ramp, not step
        let last = o.l[BLOCK - 1];
        e.load_preset(presets[6].clone());
        block(&mut e, &s, &mut o);
        assert!((o.l[0] - last).abs() < 0.2);
        assert!(o.l[BLOCK - 1] == 0.0);
        for _ in 0..3 {
            block(&mut e, &s, &mut o);
            assert!(o.l.iter().chain(&o.r).all(|&x| x == 0.0));
        }
    }

    #[test]
    fn every_factory_preset_stays_finite_and_under_minus_0_3_dbfs_under_extreme_input() {
        let mut seed = 7u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / 8_388_608.0 - 1.0
        };
        for preset in factory_presets() {
            let (mut e, _rx) = engine();
            e.load_preset(preset.clone());
            let mut o = Out::new();
            for i in 0..(SR as usize * 3 / BLOCK) {
                let mut s = snap();
                s.lx = rnd() * 3.0;
                s.ly = rnd() * 3.0;
                s.rx = rnd() * 3.0;
                s.ry = if i % 50 == 0 { f32::NAN } else { rnd() * 3.0 };
                s.l2 = rnd().abs() * 2.0;
                s.r2 = rnd().abs() * 2.0;
                s.imu.pitch = rnd() * 50.0;
                s.imu.roll = rnd() * 50.0;
                s.imu.yaw = if i % 70 == 0 {
                    f32::INFINITY
                } else {
                    rnd() * 50.0
                };
                s.imu.shake = rnd().abs() * 9.0;
                s.touch[0] = pulsepad_core::TouchPoint {
                    active: i % 3 != 0,
                    x: rnd(),
                    y: rnd(),
                };
                s.touch[1] = pulsepad_core::TouchPoint {
                    active: i % 5 != 0,
                    x: rnd(),
                    y: rnd(),
                };
                s.buttons = (rnd().to_bits() ^ (i as u32).wrapping_mul(2654435761)) & 0x1FFFF;
                let t = e.process_block(&s, &mut o.l, &mut o.r, &mut o.midi);
                assert!(
                    o.l.iter()
                        .chain(&o.r)
                        .all(|x| x.is_finite() && x.abs() <= 0.97),
                    "{}",
                    preset.name
                );
                assert!(t.master_peak_db.is_finite() && t.master_rms_db.is_finite());
                assert!(
                    t.master_peak_db <= -0.29,
                    "{} {}",
                    preset.name,
                    t.master_peak_db
                );
            }
        }
        // worst case: engine pushed to resonance 0.99, feedback 0.98, crush, all wets
        let mut p = Preset::default();
        p.filter.resonance = 0.99;
        p.filter.drive = 1.0;
        p.fx.delay_feedback = 0.98;
        p.fx.bitcrush_bits = 3.0;
        p.fx.delay_wet = 1.0;
        p.fx.reverb_wet = 1.0;
        p.synth.volume = 1.0;
        let (mut e, _rx) = engine();
        e.load_preset(p);
        let mut o = Out::new();
        let mut s = snap();
        s.buttons = 0xFF;
        for _ in 0..400 {
            e.process_block(&s, &mut o.l, &mut o.r, &mut o.midi);
            assert!(o
                .l
                .iter()
                .chain(&o.r)
                .all(|x| x.is_finite() && x.abs() <= 0.97));
        }
    }

    #[test]
    fn fft_tap_gets_mono_samples_and_never_blocks_when_full() {
        let (tx, mut rx) = rtrb::RingBuffer::new(100);
        let mut e = AudioEngine::new(SR, tx);
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::DpadUp, true);
        for _ in 0..20 {
            e.process_block(&s, &mut o.l, &mut o.r, &mut o.midi); // overflows the 100-slot ring
        }
        let mut n = 0;
        while rx.pop().is_ok() {
            n += 1;
        }
        assert_eq!(n, 100);
    }

    #[test]
    fn sampler_pad_press_sounds_and_sets_masks() {
        let (mut e, _rx) = engine();
        e.load_preset(factory_presets()[3].clone()); // 04: 8 sample pads
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        let (t, _) = block(&mut e, &s, &mut o);
        assert_eq!(t.pad_mask & 1, 1);
        let mut max = peak(&o);
        for _ in 0..20 {
            block(&mut e, &s, &mut o);
            max = max.max(peak(&o));
        }
        assert!(max > 0.05);
    }

    #[test]
    fn update_params_keeps_held_chord_sounding_without_flush_or_block() {
        let (mut e, _rx) = engine();
        let mut cmd = e.command_producer().unwrap();
        let mut reclaim = e.reclaim_consumer().unwrap();
        let presets = factory_presets();
        e.load_preset(presets[5].clone()); // 06 chords
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::DpadUp, true);
        s.set_button(ControlId::Triangle, true);
        for _ in 0..40 {
            block(&mut e, &s, &mut o);
        }
        let (t0, _) = block(&mut e, &s, &mut o);
        assert_ne!(t0.pad_mask, 0);
        let mut edited = presets[5].clone();
        edited.filter.cutoff_hz = 1234.0;
        edited.fx.reverb_wet = 0.5;
        cmd.push(EngineCommand::UpdateParams(Box::new(edited)))
            .ok()
            .unwrap();
        for _ in 0..40 {
            let (t, ev) = block(&mut e, &s, &mut o);
            assert!(
                !ev.iter().any(|x| matches!(
                    x,
                    MidiEvent::NoteOff { .. } | MidiEvent::AllNotesOff { .. }
                )),
                "no flush on param update: {ev:?}"
            );
            assert_ne!(t.pad_mask, 0, "pad must not be blocked");
            assert!(
                t.active_voices > 0 && peak(&o) > 0.01,
                "notes keep sounding"
            );
        }
        assert_eq!(e.preset().filter.cutoff_hz, 1234.0);
        assert!(
            matches!(reclaim.pop(), Ok(Reclaimed::Preset(_))),
            "old preset reclaimed off-thread"
        );
    }

    #[test]
    fn commands_swap_pads_and_presets_and_reclaim_old_buffers_off_thread() {
        let (mut e, _rx) = engine();
        let mut cmd = e.command_producer().unwrap();
        let mut reclaim = e.reclaim_consumer().unwrap();
        assert!(e.command_producer().is_none());
        let buf = crate::SampleBuffer::new(vec![0.5; 1000], 48_000, 1, "custom");
        cmd.push(EngineCommand::SwapPad { pad: 2, buf })
            .ok()
            .unwrap();
        cmd.push(EngineCommand::LoadPreset(Box::new(
            factory_presets()[4].clone(),
        )))
        .ok()
        .unwrap();
        let mut o = Out::new();
        block(&mut e, &snap(), &mut o);
        assert_eq!(e.preset().name, factory_presets()[4].name);
        let mut kinds = (0, 0);
        while let Ok(r) = reclaim.pop() {
            match r {
                Reclaimed::Sample(b) => {
                    kinds.0 += 1;
                    assert_eq!(b.name, "Metallic Hat");
                }
                Reclaimed::Preset(_) => kinds.1 += 1,
            }
        }
        assert_eq!(kinds, (1, 1));
        // invalid pad index comes straight back through the ring too
        cmd.push(EngineCommand::SwapPad {
            pad: 99,
            buf: crate::SampleBuffer::empty(),
        })
        .ok()
        .unwrap();
        block(&mut e, &snap(), &mut o);
        assert!(matches!(reclaim.pop(), Ok(Reclaimed::Sample(_))));
    }

    #[test]
    fn output_command_triggers_lightbar_and_haptics_follow_preset() {
        let presets = factory_presets();
        let (mut e, _rx) = engine();
        e.load_preset(presets[5].clone());
        let mut o = Out::new();
        let mut s = snap();
        let (idle, _) = block(&mut e, &s, &mut o);
        assert_eq!(idle.output.left_trigger, presets[5].l2_trigger);
        assert_ne!(idle.output.left_trigger, pulsepad_core::TriggerProfile::Off);
        assert_eq!(idle.output.rumble_low + idle.output.rumble_high, 0.0);
        s.set_button(ControlId::DpadUp, true);
        let mut loud = idle;
        for _ in 0..80 {
            loud = block(&mut e, &s, &mut o).0;
        }
        let [r, g, b] = loud.output.lightbar_rgb;
        assert!(r > g && g > b, "amber {r} {g} {b}");
        // preset 05: sub-bass kick -> rumble; preset 04: pad hits -> rumble pulse then decays
        let (mut e, _rx) = engine();
        e.load_preset(presets[4].clone());
        let mut s = snap();
        s.set_button(ControlId::Cross, true); // sub kick sampler pad
        let mut max_low = 0.0f32;
        for _ in 0..60 {
            max_low = max_low.max(block(&mut e, &s, &mut o).0.output.rumble_low);
        }
        assert!(max_low > 0.05, "{max_low}");
        let (mut e, _rx) = engine();
        e.load_preset(presets[3].clone());
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        let hit = block(&mut e, &s, &mut o).0.output;
        assert!(hit.rumble_high > 0.1);
        for _ in 0..200 {
            block(&mut e, &s, &mut o);
        }
        assert!(block(&mut e, &s, &mut o).0.output.rumble_high < 0.01);
    }

    #[test]
    fn disconnected_controller_releases_everything() {
        let (mut e, _rx) = engine();
        e.load_preset(factory_presets()[5].clone());
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        block(&mut e, &s, &mut o);
        s.connected = false;
        let (t, ev) = block(&mut e, &s, &mut o);
        assert!(ev.iter().any(|x| matches!(x, MidiEvent::NoteOff { .. })));
        assert_eq!(t.pad_mask, 0);
    }

    // --- zero-allocation proof for process_block -------------------------------------------
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    thread_local! {
        static COUNTING: Cell<bool> = const { Cell::new(false) };
        static ALLOCS: Cell<usize> = const { Cell::new(0) };
    }
    fn bump() {
        COUNTING.with(|c| {
            if c.get() {
                ALLOCS.with(|a| a.set(a.get() + 1))
            }
        });
    }
    struct CountingAlloc;
    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            bump();
            System.alloc(l)
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            bump();
            System.dealloc(p, l)
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
            bump();
            System.realloc(p, l, n)
        }
    }
    #[global_allocator]
    static GLOBAL: CountingAlloc = CountingAlloc;

    #[test]
    fn process_block_and_preset_commands_never_allocate_or_free() {
        let presets = factory_presets();
        let (mut e, _rx) = engine();
        let mut cmd = e.command_producer().unwrap();
        let _reclaim = e.reclaim_consumer().unwrap();
        let mut o = Out::new();
        let boxes: Vec<Box<Preset>> = presets
            .iter()
            .cloned()
            .cycle()
            .take(14)
            .enumerate()
            .map(|(i, mut p)| {
                // Alternate kits so LoadPreset also swaps the whole sample kit.
                if i % 2 == 1 {
                    p.kit = pulsepad_core::KitKind::LoFi;
                }
                Box::new(p)
            })
            .collect();
        let mut boxes = boxes.into_iter();
        let mut s = snap();
        s.rx = 0.7;
        s.l2 = 0.5;
        block(&mut e, &s, &mut o);
        COUNTING.with(|c| c.set(true));
        for i in 0..400 {
            if i % 25 == 0 {
                if let Some(b) = boxes.next() {
                    cmd.push(EngineCommand::LoadPreset(b)).ok().unwrap();
                }
            }
            s.buttons = if i % 7 < 4 { 0xFF } else { 0 };
            e.process_block(&s, &mut o.l, &mut o.r, &mut o.midi);
        }
        COUNTING.with(|c| c.set(false));
        assert_eq!(ALLOCS.with(|a| a.get()), 0, "audio path allocated/freed");
    }

    fn short_release(mut p: Preset) -> Preset {
        p.synth.release_s = 0.05;
        p
    }

    #[test]
    fn panic_chord_silences_drone_and_fx_tails_and_drone_stays_off_until_preset_load() {
        let (mut e, _rx) = engine();
        let preset = factory_presets()[2].clone(); // 03 drone
        e.load_preset(preset.clone());
        let mut o = Out::new();
        let mut s = snap();
        let mut max = 0.0f32;
        for _ in 0..150 {
            block(&mut e, &s, &mut o);
            max = max.max(peak(&o));
        }
        assert!(max > 0.005, "drone audible {max}");
        s.set_button(ControlId::Options, true);
        s.set_button(ControlId::Create, true);
        let (t, _) = block(&mut e, &s, &mut o);
        assert!(t.panic_triggered);
        for _ in 0..20 {
            block(&mut e, &s, &mut o);
        }
        for _ in 0..300 {
            let (t, _) = block(&mut e, &s, &mut o);
            assert!(peak(&o) < 1e-3, "not silent after panic: {}", peak(&o));
            assert_eq!(t.voice_mask, 0);
        }
        s = snap();
        for _ in 0..100 {
            block(&mut e, &s, &mut o);
            assert!(peak(&o) < 1e-3, "drone restarted after panic");
        }
        // pad still works after panic
        s.set_button(ControlId::Cross, true);
        let mut max = 0.0f32;
        for _ in 0..60 {
            block(&mut e, &s, &mut o);
            max = max.max(peak(&o));
        }
        assert!(max > 0.005);
        // a new preset load brings the drone back
        s = snap();
        e.load_preset(preset);
        let mut max = 0.0f32;
        for _ in 0..150 {
            block(&mut e, &s, &mut o);
            max = max.max(peak(&o));
        }
        assert!(max > 0.005);
    }

    #[test]
    fn panic_command_matches_chord_panic_drone_fx_tail_and_notes() {
        let (mut e, _rx) = engine();
        let mut cmd = e.command_producer().unwrap();
        let _reclaim = e.reclaim_consumer().unwrap();
        e.load_preset(factory_presets()[2].clone()); // 03 drone + delay
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        let mut max = 0.0f32;
        for _ in 0..150 {
            block(&mut e, &s, &mut o);
            max = max.max(peak(&o));
        }
        assert!(max > 0.005, "audible {max}");
        cmd.push(EngineCommand::Panic).ok().unwrap();
        let mut events = Vec::new();
        let (_, ev) = block(&mut e, &s, &mut o);
        events.extend(ev);
        for _ in 0..20 {
            let (_, ev) = block(&mut e, &s, &mut o);
            events.extend(ev);
        }
        assert!(
            events
                .iter()
                .any(|x| matches!(x, MidiEvent::AllNotesOff { .. })),
            "notes released: {events:?}"
        );
        for _ in 0..300 {
            let (t, _) = block(&mut e, &s, &mut o);
            assert!(peak(&o) < 1e-3, "not silent after Panic: {}", peak(&o));
            assert_eq!(t.voice_mask, 0);
        }
        s = snap();
        for _ in 0..100 {
            block(&mut e, &s, &mut o);
            assert!(peak(&o) < 1e-3, "drone restarted or FX tail returned");
        }
    }

    #[test]
    fn releasing_one_chord_keeps_notes_shared_with_another_held_pad() {
        let (mut e, _rx) = engine();
        e.load_preset(short_release(factory_presets()[5].clone())); // 06 chords
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::Cross, true); // degrees 0,2,4,6
        s.set_button(ControlId::Square, true); // degrees 2,4,6,8
        for _ in 0..20 {
            block(&mut e, &s, &mut o);
        }
        s.set_button(ControlId::Cross, false);
        let mut t = block(&mut e, &s, &mut o).0;
        for _ in 0..80 {
            t = block(&mut e, &s, &mut o).0;
        }
        assert_eq!(
            t.active_voices, 4,
            "Square's 4 chord tones must keep sounding"
        );
        s.set_button(ControlId::Square, false);
        for _ in 0..80 {
            t = block(&mut e, &s, &mut o).0;
        }
        assert_eq!(t.active_voices, 0);
    }

    #[test]
    fn drone_note_survives_pad_press_and_release_on_the_same_note() {
        let (mut e, _rx) = engine();
        e.load_preset(short_release(factory_presets()[2].clone())); // drone 45/52/57, pad 0 = 57
        let mut o = Out::new();
        let mut s = snap();
        for _ in 0..10 {
            block(&mut e, &s, &mut o);
        }
        s.set_button(ControlId::Cross, true);
        for _ in 0..20 {
            block(&mut e, &s, &mut o);
        }
        s.set_button(ControlId::Cross, false);
        let mut t = block(&mut e, &s, &mut o).0;
        for _ in 0..80 {
            t = block(&mut e, &s, &mut o).0;
        }
        assert_eq!(t.active_voices, 3, "drone voices must survive");
    }

    #[test]
    fn tiny_midi_buffer_drains_switch_flush_before_any_new_note_on() {
        let (mut e, _rx) = engine();
        let presets = factory_presets();
        e.load_preset(presets[5].clone());
        let mut o = Out::new();
        let mut s = snap();
        s.set_button(ControlId::Cross, true);
        s.set_button(ControlId::Square, true);
        let mut pre: Vec<MidiEvent> = Vec::new();
        for _ in 0..10 {
            pre.extend(block(&mut e, &s, &mut o).1);
        }
        e.load_preset(presets[5].clone()); // switch: >2 queued NoteOffs
        let mut tiny = [MidiEvent::AllNotesOff { ch: 0 }; 4];
        s = snap();
        s.set_button(ControlId::DpadUp, true); // a pad that was not held
        let mut log: Vec<MidiEvent> = Vec::new();
        let mut masks = Vec::new();
        for _ in 0..40 {
            let t = e.process_block(&s, &mut o.l, &mut o.r, &mut tiny);
            log.extend_from_slice(&tiny[..t.midi_count]);
            masks.push(t.pad_mask);
        }
        let first_on = log
            .iter()
            .position(|x| matches!(x, MidiEvent::NoteOn { .. }));
        // The flush (NoteOffs + AllNotesOff) completes before the first NoteOn of the new press.
        let all_off = log
            .iter()
            .position(|x| matches!(x, MidiEvent::AllNotesOff { .. }))
            .unwrap();
        assert!(first_on.is_some_and(|f| f > all_off), "{log:?}");
        let mut bal = std::collections::HashMap::<u8, i32>::new();
        for x in pre.iter().chain(&log) {
            match x {
                MidiEvent::NoteOn { note, .. } => *bal.entry(*note).or_default() += 1,
                MidiEvent::NoteOff { note, .. } => *bal.entry(*note).or_default() -= 1,
                _ => {}
            }
        }
        // DpadUp still held: only its chord is on; nothing orphaned from the old preset's pads.
        let held: i32 = bal.values().sum();
        assert_eq!(held, 4, "{bal:?}");
        assert!(bal.values().all(|&c| c == 0 || c == 1));
        // No fake pad start: pad mask has exactly pad 4 once playing.
        assert_eq!(*masks.last().unwrap(), 1 << 4);
    }

    impl AudioEngine {
        fn command_producer_for_test(&mut self) -> &mut rtrb::Producer<EngineCommand> {
            self.cmd_tx.as_mut().expect("tests keep the producer")
        }
    }

    fn audition(e: &mut AudioEngine, pad: usize, down: bool) {
        e.command_producer_for_test()
            .push(EngineCommand::Audition { pad, down })
            .ok()
            .unwrap();
    }

    fn notes(ev: &[MidiEvent]) -> (usize, usize) {
        let on = ev
            .iter()
            .filter(|x| matches!(x, MidiEvent::NoteOn { .. }))
            .count();
        let off = ev
            .iter()
            .filter(|x| matches!(x, MidiEvent::NoteOff { .. }))
            .count();
        (on, off)
    }

    #[test]
    fn audition_plays_without_a_controller() {
        let (mut e, _rx) = engine(); // preset 01: pad 4 is a synth pad
        let mut o = Out::new();
        let off = ControllerSnapshot::default();
        audition(&mut e, 4, true);
        let (mut on, mut pk) = (0, 0.0f32);
        for _ in 0..10 {
            let (_, ev) = block(&mut e, &off, &mut o);
            on += notes(&ev).0;
            pk = pk.max(peak(&o));
        }
        assert_eq!(on, 1);
        assert!(pk > 0.01, "peak {pk}");
        audition(&mut e, 4, false);
        let mut offs = 0;
        for _ in 0..20 {
            let (_, ev) = block(&mut e, &off, &mut o);
            offs += notes(&ev).1;
        }
        assert_eq!(offs, 1);
    }

    #[test]
    fn audition_down_and_up_in_one_block_still_sounds() {
        let (mut e, _rx) = engine();
        let mut o = Out::new();
        audition(&mut e, 4, true);
        audition(&mut e, 4, false);
        let (mut on, mut off) = (0, 0);
        // 100 ms = 19 blocks of 256 at 48 kHz
        for _ in 0..19 {
            let (_, ev) = block(&mut e, &snap(), &mut o);
            let (a, b) = notes(&ev);
            on += a;
            off += b;
        }
        assert_eq!((on, off), (1, 1));
    }

    #[test]
    fn audition_ends_on_panic_and_preset_change() {
        for kind in 0..3 {
            let (mut e, _rx) = engine();
            let mut o = Out::new();
            audition(&mut e, 4, true);
            for _ in 0..4 {
                block(&mut e, &snap(), &mut o);
            }
            match kind {
                0 => e
                    .command_producer_for_test()
                    .push(EngineCommand::Panic)
                    .ok()
                    .unwrap(),
                1 => {
                    let mut chord = snap();
                    chord.set_button(ControlId::Options, true);
                    chord.set_button(ControlId::Create, true);
                    block(&mut e, &chord, &mut o);
                }
                _ => {
                    e.load_preset(factory_presets()[0].clone());
                }
            }
            let mut last = 1;
            for _ in 0..40 {
                last = block(&mut e, &snap(), &mut o).0.pad_mask;
            }
            assert_eq!(last, 0, "case {kind}");
        }
    }

    #[test]
    fn audition_ignores_bad_pad() {
        let (mut e, _rx) = engine();
        let mut o = Out::new();
        audition(&mut e, 99, true);
        for _ in 0..10 {
            let (t, ev) = block(&mut e, &snap(), &mut o);
            assert_eq!(notes(&ev).0, 0);
            assert_eq!(t.pad_mask, 0);
        }
    }

    /// Presets 01-06 with Cross held (sampler pads retriggered every 0.5 s) reach a usable level.
    #[test]
    fn factory_presets_are_audible() {
        let presets = factory_presets();
        let blocks = (6.0 * SR) as usize / BLOCK;
        let tail = (2.0 * SR) as usize / BLOCK;
        let retrig = (0.5 * SR) as usize / BLOCK;
        let mut report = Vec::new();
        for (idx, p) in presets.iter().take(6).enumerate() {
            let (mut e, mut rx) = engine();
            e.load_preset(p.clone());
            let sampler = p.pads[0].role == pulsepad_core::PadRole::Sampler;
            let mut o = Out::new();
            let mut pk = 0.0f32;
            for b in 0..blocks {
                let mut s = snap();
                // One released block before each retrigger of a sampler pad.
                let gap = sampler && b % retrig == retrig - 1;
                s.set_button(ControlId::Cross, !gap);
                block(&mut e, &s, &mut o);
                while rx.pop().is_ok() {}
                if b >= blocks - tail {
                    pk = pk.max(peak(&o));
                }
            }
            report.push((idx + 1, pk));
        }
        for &(n, pk) in &report {
            assert!(
                (0.15..=0.97).contains(&pk),
                "preset {n:02} peak {pk}: {report:?}"
            );
        }
    }

    /// Per-note NoteOn minus NoteOff over `ev`, added to `tally`.
    fn tally_notes(tally: &mut [i32; 128], ev: &[MidiEvent]) {
        for x in ev {
            match x {
                MidiEvent::NoteOn { note, .. } => tally[*note as usize] += 1,
                MidiEvent::NoteOff { note, .. } => tally[*note as usize] -= 1,
                MidiEvent::AllNotesOff { .. } => {}
                _ => {}
            }
            assert!(
                tally.iter().all(|&t| (0..=1).contains(&t)),
                "{x:?}: {tally:?}"
            );
        }
    }

    fn run_blocks(
        e: &mut AudioEngine,
        s: &ControllerSnapshot,
        o: &mut Out,
        n: usize,
        tally: &mut [i32; 128],
    ) -> EngineTelemetry {
        let mut last = None;
        for _ in 0..n {
            let (t, ev) = block(e, s, o);
            tally_notes(tally, &ev);
            last = Some(t);
        }
        last.unwrap()
    }

    fn update(e: &mut AudioEngine, p: &Preset) {
        e.command_producer_for_test()
            .push(EngineCommand::UpdateParams(Box::new(p.clone())))
            .ok()
            .unwrap();
    }

    fn latched_preset() -> Preset {
        let mut p = Preset::default();
        p.latch = true;
        p
    }

    #[test]
    fn latch_holds_until_pressed_again() {
        let (mut e, _rx) = engine();
        e.load_preset(latched_preset());
        let mut o = Out::new();
        let mut t = [0i32; 128];
        let mut down = snap();
        down.set_button(ControlId::Cross, true);
        run_blocks(&mut e, &down, &mut o, 3, &mut t);
        let tel = run_blocks(&mut e, &snap(), &mut o, 10, &mut t);
        assert_eq!(tel.pad_mask, 1, "released pad stays latched");
        run_blocks(&mut e, &down, &mut o, 3, &mut t);
        let tel = run_blocks(&mut e, &snap(), &mut o, 10, &mut t);
        assert_eq!(tel.pad_mask, 0);
        assert!(t.iter().all(|&x| x == 0));
    }

    #[test]
    fn latch_ends_on_off_panic_preset_change_and_disconnect() {
        for case in 0..4 {
            let (mut e, _rx) = engine();
            e.load_preset(latched_preset());
            let mut o = Out::new();
            let mut t = [0i32; 128];
            let mut down = snap();
            down.set_button(ControlId::Cross, true);
            down.set_button(ControlId::DpadUp, true);
            run_blocks(&mut e, &down, &mut o, 3, &mut t);
            assert_ne!(run_blocks(&mut e, &snap(), &mut o, 3, &mut t).pad_mask, 0);
            let idle = match case {
                0 => {
                    update(&mut e, &Preset::default());
                    snap()
                }
                1 => {
                    e.command_producer_for_test()
                        .push(EngineCommand::Panic)
                        .ok()
                        .unwrap();
                    snap()
                }
                2 => {
                    e.load_preset(latched_preset());
                    snap()
                }
                _ => ControllerSnapshot::default(),
            };
            let tel = run_blocks(&mut e, &idle, &mut o, 20, &mut t);
            assert_eq!(tel.pad_mask, 0, "case {case}");
            assert!(t.iter().all(|&x| x == 0), "case {case}: {t:?}");
            // Reconnecting does not bring latched notes back.
            let tel = run_blocks(&mut e, &snap(), &mut o, 5, &mut t);
            assert_eq!(tel.pad_mask, 0, "case {case}");
        }
    }

    #[test]
    fn balance_mutes_one_side_only() {
        use pulsepad_core::PadRole;
        let render = |role: PadRole, balance: f32| -> Vec<f32> {
            let (mut e, _rx) = engine();
            let mut p = Preset::default();
            p.pads[0].role = role;
            p.sampler.balance = balance;
            e.load_preset(p);
            let mut o = Out::new();
            let mut held = snap();
            held.set_button(ControlId::Cross, true);
            let (mut l, mut r) = (vec![0.0; 256], vec![0.0; 256]);
            let mut out = Vec::new();
            for _ in 0..40 {
                e.process_block(&held, &mut l, &mut r, &mut o.midi);
                out.extend_from_slice(&l);
            }
            out
        };
        let both = render(PadRole::Both, 0.0);
        let synth = render(PadRole::Synth, 0.0);
        let sampler = render(PadRole::Sampler, 0.0);
        assert_ne!(both, synth);
        assert_ne!(both, sampler);
        assert_eq!(
            render(PadRole::Both, -1.0),
            synth,
            "-1 silences the sampler"
        );
        assert_eq!(render(PadRole::Both, 1.0), sampler, "+1 silences the synth");
        assert_eq!(render(PadRole::Both, f32::NAN), both, "NaN acts as 0");
    }

    #[test]
    fn stutter_stops_on_panic_and_preset_change() {
        let stutter_preset = || {
            let mut p = Preset::default();
            p.mod_slots[0] = pulsepad_core::ModSlot {
                enabled: true,
                source: pulsepad_core::ModSource::L2,
                target: ModTarget::Stutter,
                depth: 1.0,
            };
            p
        };
        for case in 0..2 {
            let (mut e, _rx) = engine();
            e.load_preset(stutter_preset());
            let mut o = Out::new();
            let mut t = [0i32; 128];
            let mut held = snap();
            held.set_button(ControlId::Cross, true);
            held.l2 = 1.0;
            run_blocks(&mut e, &held, &mut o, 10, &mut t);
            assert!(e.stutter.active(), "L2 -> Stutter turns it on");
            if case == 0 {
                e.command_producer_for_test()
                    .push(EngineCommand::Panic)
                    .ok()
                    .unwrap();
            } else {
                e.load_preset(stutter_preset());
            }
            // Well inside the 0.25 s minimum on-time: only the reset can stop it.
            run_blocks(&mut e, &snap(), &mut o, 1, &mut t);
            assert!(!e.stutter.active(), "case {case}");
        }
    }

    #[test]
    fn touchpad_click_stutters_without_a_mod_slot() {
        let (mut e, _rx) = engine();
        let mut o = Out::new();
        let mut t = [0i32; 128];
        let mut held = snap();
        held.set_button(ControlId::Cross, true);
        run_blocks(&mut e, &held, &mut o, 10, &mut t);
        assert!(!e.stutter.active());
        held.set_button(ControlId::TouchClick, true);
        run_blocks(&mut e, &held, &mut o, 2, &mut t);
        assert!(e.stutter.active(), "touchpad click turns stutter on");
    }

    #[test]
    fn mute_button_toggles_internal_audio_and_its_light() {
        let (mut e, _rx) = engine();
        let mut o = Out::new();
        // Audio and telemetry only (MIDI is checked elsewhere).
        let run = |e: &mut AudioEngine, s: &ControllerSnapshot, o: &mut Out, n: usize| {
            (0..n).map(|_| block(e, s, o).0).last().unwrap()
        };
        let mut held = snap();
        held.set_button(ControlId::Cross, true);
        let tel = run(&mut e, &held, &mut o, 20);
        assert!(peak(&o) > 1e-3 && !tel.output.mute_led);
        // Press Mute (held for several blocks: toggles once).
        let mut mute = held;
        mute.set_button(ControlId::Mute, true);
        let tel = run(&mut e, &mute, &mut o, 20);
        assert!(tel.output.mute_led);
        assert!(peak(&o) < 1e-6, "silent once the fade is done");
        // Release, then press another pad: it still plays (MIDI) while muted.
        run(&mut e, &held, &mut o, 2);
        let mut other = held;
        other.set_button(ControlId::Circle, true);
        let tel = run(&mut e, &other, &mut o, 5);
        assert_ne!(tel.pad_mask & 0b10, 0, "pads still play (MIDI) while muted");
        // Press again: sound and the light come back.
        let mut unmute = other;
        unmute.set_button(ControlId::Mute, true);
        block(&mut e, &unmute, &mut o);
        let tel = run(&mut e, &other, &mut o, 20);
        assert!(!tel.output.mute_led);
        let mut again = snap();
        again.set_button(ControlId::Square, true);
        run(&mut e, &snap(), &mut o, 2);
        run(&mut e, &again, &mut o, 20);
        assert!(peak(&o) > 1e-3, "audible again");
        // A preset change keeps the user's choice.
        block(&mut e, &mute, &mut o);
        e.load_preset(Preset::default());
        let tel = run(&mut e, &snap(), &mut o, 2);
        assert!(tel.output.mute_led);
    }

    fn arp_preset() -> Preset {
        let mut p = Preset::default();
        p.arp.enabled = true;
        // Cross is a Both pad on the same note as DpadUp (an arp pad).
        p.pads[0].role = pulsepad_core::PadRole::Both;
        p.pads[0].midi_note = p.pads[4].midi_note;
        p
    }

    #[test]
    fn arp_midi_balanced() {
        for case in 0..4 {
            let (mut e, _rx) = engine();
            e.load_preset(arp_preset());
            let mut o = Out::new();
            let mut t = [0i32; 128];
            let mut ons = 0;
            let mut held = snap();
            held.set_button(ControlId::DpadUp, true);
            held.set_button(ControlId::DpadDown, true);
            if case == 3 {
                held.set_button(ControlId::Cross, true);
            }
            for _ in 0..60 {
                let (tel, ev) = block(&mut e, &held, &mut o);
                ons += notes(&ev).0;
                tally_notes(&mut t, &ev);
                assert_eq!(tel.pad_mask & 0b11_0000, 0b11_0000, "arp pads shown");
            }
            assert!(ons >= 2, "case {case}: arp played {ons}");
            let idle = match case {
                1 => {
                    e.command_producer_for_test()
                        .push(EngineCommand::Panic)
                        .ok()
                        .unwrap();
                    held
                }
                2 => {
                    let mut p = arp_preset();
                    p.arp.enabled = false;
                    update(&mut e, &p);
                    run_blocks(&mut e, &held, &mut o, 5, &mut t);
                    snap()
                }
                _ => snap(),
            };
            run_blocks(&mut e, &idle, &mut o, 20, &mut t);
            run_blocks(&mut e, &snap(), &mut o, 20, &mut t);
            assert!(t.iter().all(|&x| x == 0), "case {case}: {t:?}");
            assert_eq!(e.note_refs.iter().map(|&r| r as u32).sum::<u32>(), 0);
        }
    }

    #[test]
    fn host_tempo_overrides_preset_bpm() {
        let count = |host: Option<f32>| {
            let (mut e, _rx) = engine();
            e.load_preset(arp_preset());
            e.set_host_tempo(host);
            let mut o = Out::new();
            let mut s = snap();
            s.set_button(ControlId::DpadUp, true);
            (0..(4.0 * SR) as usize / BLOCK)
                .map(|_| notes(&block(&mut e, &s, &mut o).1).0)
                .sum::<usize>()
        };
        let base = count(None); // preset 120 bpm
        let fast = count(Some(240.0));
        assert!(fast as f32 > base as f32 * 1.7, "{base} vs {fast}");
        let mut nan = {
            let (mut e, _rx) = engine();
            e.set_host_tempo(Some(240.0));
            e.set_host_tempo(Some(f32::NAN));
            e
        };
        let _ = &mut nan;
        assert_eq!(nan.router.host_bpm_for_test(), Some(240.0));
    }
}
