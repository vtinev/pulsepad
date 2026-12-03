//! Host-visible parameters, the persisted preset state and the preset <-> parameter mapping.
//!
//! Split of responsibilities (see crate docs): every knob that makes sense to automate is a real
//! parameter; everything else of a [`Preset`] (pad curves/notes/roles, trigger profiles, drone,
//! lightbar, name ...) lives in [`PersistedState`], saved by the host under `preset_state`.
//! The effective preset is `PersistedState::preset` overlaid with the parameter values
//! ([`PulsePadParams::apply_to`]).
use nice_plug::params::InternalParamMut;
use nice_plug::prelude::*;
use pulsepad_core::{
    FilterMode, HapticMode, ModSlot, ModSource, ModTarget, Preset, ScaleKind, MOD_SLOT_COUNT,
    PAD_COUNT,
};
use pulsepad_dsp::factory_presets;
use pulsepad_ui::ParamChange;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

/// Everything saved in the host project besides the plain parameter values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedState {
    /// Full preset: pad curves/notes/roles, L2/R2 trigger profiles, ... Param-backed fields in
    /// here are kept current by [`PulsePadParams::sync_into`] so the blob is self-contained.
    pub preset: Preset,
    /// WAVs assigned to pads (see [`PadSample`]); restored off the audio thread on load.
    pub pad_samples: Vec<PadSample>,
}

/// Source files below this size are embedded in the saved state ("< 2 MB" in the spec).
pub const MAX_EMBED_FILE_BYTES: usize = 2 * 1024 * 1024;
/// Total embedded WAV bytes per plugin instance (bounds the host project size).
pub const MAX_EMBED_TOTAL_BYTES: usize = 2 * 1024 * 1024;

/// One pad sample as saved in the host project. Small files travel inside the project
/// (`embedded`, base64 of the original file bytes) so it restores without the file; larger ones
/// (or ones over the per-instance cap) are referenced by `path` + content `hash` and reported as
/// "missing WAV" if the file moved or changed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PadSample {
    pub pad: usize,
    pub path: String,
    /// FNV-1a 64 of the source file bytes (0 = unknown).
    pub hash: u64,
    pub embedded: Option<String>,
}

impl PadSample {
    /// Decoded size of the embedded blob (upper bound, no decoding).
    fn embedded_bytes(&self) -> usize {
        self.embedded.as_ref().map_or(0, |e| e.len() / 4 * 3)
    }
}

pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

impl PersistedState {
    /// Insert/replace the sample of `pad`, embedding `bytes` only if the file is under
    /// [`MAX_EMBED_FILE_BYTES`] and the instance stays within [`MAX_EMBED_TOTAL_BYTES`].
    pub fn upsert_sample(&mut self, pad: usize, path: String, bytes: &[u8]) {
        use base64::Engine;
        self.pad_samples.retain(|s| s.pad != pad);
        let others: usize = self.pad_samples.iter().map(|s| s.embedded_bytes()).sum();
        let embed =
            bytes.len() < MAX_EMBED_FILE_BYTES && others + bytes.len() <= MAX_EMBED_TOTAL_BYTES;
        self.pad_samples.push(PadSample {
            pad,
            path,
            hash: fnv1a(bytes),
            embedded: embed.then(|| base64::engine::general_purpose::STANDARD.encode(bytes)),
        });
    }

    /// Samples safe to restore from an untrusted blob: pad in range, last entry per pad wins,
    /// at most `PAD_COUNT` entries, oversized embedded blobs dropped (path fallback stays).
    pub fn sanitized_samples(&self) -> Vec<PadSample> {
        let mut out: Vec<PadSample> = Vec::new();
        for s in self.pad_samples.iter().rev() {
            if s.pad >= PAD_COUNT || out.iter().any(|o| o.pad == s.pad) {
                continue;
            }
            let mut s = s.clone();
            if s.embedded_bytes() > MAX_EMBED_FILE_BYTES + 3 {
                s.embedded = None;
            }
            out.push(s);
        }
        out.sort_by_key(|s| s.pad);
        out
    }
}

impl Default for PersistedState {
    fn default() -> Self {
        Self {
            preset: default_preset(),
            pad_samples: Vec::new(),
        }
    }
}

pub fn default_preset() -> Preset {
    factory_presets().into_iter().next().unwrap_or_default()
}

pub const MOD_SOURCES: [ModSource; 15] = [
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

pub const MOD_TARGETS: [ModTarget; 18] = [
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

#[derive(Enum, Debug, Copy, Clone, PartialEq, Eq)]
pub enum ScaleChoice {
    #[name = "Chromatic"]
    Chromatic,
    #[name = "Major"]
    Major,
    #[name = "Minor"]
    Minor,
    #[name = "Pentatonic Major"]
    PentatonicMajor,
    #[name = "Pentatonic Minor"]
    PentatonicMinor,
    #[name = "Dorian"]
    Dorian,
    #[name = "Phrygian"]
    Phrygian,
    #[name = "7th Chords"]
    Chord7th,
    #[name = "9th Chords"]
    Chord9th,
}

impl From<ScaleKind> for ScaleChoice {
    fn from(s: ScaleKind) -> Self {
        match s {
            ScaleKind::Chromatic => Self::Chromatic,
            ScaleKind::Major => Self::Major,
            ScaleKind::Minor => Self::Minor,
            ScaleKind::PentatonicMajor => Self::PentatonicMajor,
            ScaleKind::PentatonicMinor => Self::PentatonicMinor,
            ScaleKind::Dorian => Self::Dorian,
            ScaleKind::Phrygian => Self::Phrygian,
            ScaleKind::Chord7th => Self::Chord7th,
            ScaleKind::Chord9th => Self::Chord9th,
        }
    }
}
impl From<ScaleChoice> for ScaleKind {
    fn from(s: ScaleChoice) -> Self {
        match s {
            ScaleChoice::Chromatic => Self::Chromatic,
            ScaleChoice::Major => Self::Major,
            ScaleChoice::Minor => Self::Minor,
            ScaleChoice::PentatonicMajor => Self::PentatonicMajor,
            ScaleChoice::PentatonicMinor => Self::PentatonicMinor,
            ScaleChoice::Dorian => Self::Dorian,
            ScaleChoice::Phrygian => Self::Phrygian,
            ScaleChoice::Chord7th => Self::Chord7th,
            ScaleChoice::Chord9th => Self::Chord9th,
        }
    }
}

#[derive(Enum, Debug, Copy, Clone, PartialEq, Eq)]
pub enum FilterChoice {
    #[name = "Low-pass"]
    LowPass,
    #[name = "Band-pass"]
    BandPass,
    #[name = "High-pass"]
    HighPass,
}
impl From<FilterMode> for FilterChoice {
    fn from(m: FilterMode) -> Self {
        match m {
            FilterMode::LowPass => Self::LowPass,
            FilterMode::BandPass => Self::BandPass,
            FilterMode::HighPass => Self::HighPass,
        }
    }
}
impl From<FilterChoice> for FilterMode {
    fn from(m: FilterChoice) -> Self {
        match m {
            FilterChoice::LowPass => Self::LowPass,
            FilterChoice::BandPass => Self::BandPass,
            FilterChoice::HighPass => Self::HighPass,
        }
    }
}

#[derive(Enum, Debug, Copy, Clone, PartialEq, Eq)]
pub enum HapticChoice {
    #[name = "Off"]
    Off,
    #[name = "Sub-bass follower"]
    SubBassFollower,
    #[name = "Pad hits"]
    PadHits,
}
impl From<HapticMode> for HapticChoice {
    fn from(m: HapticMode) -> Self {
        match m {
            HapticMode::Off => Self::Off,
            HapticMode::SubBassFollower => Self::SubBassFollower,
            HapticMode::PadHits => Self::PadHits,
        }
    }
}
impl From<HapticChoice> for HapticMode {
    fn from(m: HapticChoice) -> Self {
        match m {
            HapticChoice::Off => Self::Off,
            HapticChoice::SubBassFollower => Self::SubBassFollower,
            HapticChoice::PadHits => Self::PadHits,
        }
    }
}

/// One of the 16 fixed modulation-matrix slots.
#[derive(Params)]
pub struct ModSlotParams {
    #[id = "en"]
    pub enable: BoolParam,
    /// Bipolar depth, -100..100 %.
    #[id = "depth"]
    pub depth: FloatParam,
    /// Index into [`MOD_SOURCES`].
    #[id = "src"]
    pub source: IntParam,
    /// Index into [`MOD_TARGETS`].
    #[id = "tgt"]
    pub target: IntParam,
}

impl ModSlotParams {
    fn new(n: usize, slot: ModSlot) -> Self {
        let n1 = n + 1;
        Self {
            enable: BoolParam::new(format!("Mod {n1} Enable"), slot.enabled),
            depth: FloatParam::new(
                format!("Mod {n1} Depth"),
                slot.depth.clamp(-1.0, 1.0),
                FloatRange::Linear {
                    min: -1.0,
                    max: 1.0,
                },
            )
            .with_unit(" %")
            .with_value_to_string(Arc::new(|v| format!("{:.0}", v * 100.0)))
            .with_string_to_value(Arc::new(|s| {
                s.trim()
                    .trim_end_matches('%')
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .map(|v| v / 100.0)
            })),
            source: IntParam::new(
                format!("Mod {n1} Source"),
                index_of(&MOD_SOURCES, slot.source),
                IntRange::Linear {
                    min: 0,
                    max: MOD_SOURCES.len() as i32 - 1,
                },
            )
            .with_value_to_string(Arc::new(|v| {
                format!(
                    "{:?}",
                    MOD_SOURCES[(v.max(0) as usize).min(MOD_SOURCES.len() - 1)]
                )
            })),
            target: IntParam::new(
                format!("Mod {n1} Target"),
                index_of(&MOD_TARGETS, slot.target),
                IntRange::Linear {
                    min: 0,
                    max: MOD_TARGETS.len() as i32 - 1,
                },
            )
            .with_value_to_string(Arc::new(|v| {
                format!(
                    "{:?}",
                    MOD_TARGETS[(v.max(0) as usize).min(MOD_TARGETS.len() - 1)]
                )
            })),
        }
    }
}

fn float(name: &str, default: f32, min: f32, max: f32) -> FloatParam {
    FloatParam::new(
        name,
        default.clamp(min, max),
        FloatRange::Linear { min, max },
    )
}

fn seconds(name: &str, default: f32, min: f32, max: f32) -> FloatParam {
    FloatParam::new(
        name,
        default.clamp(min, max),
        FloatRange::Skewed {
            min,
            max,
            factor: FloatRange::skew_factor(-2.0),
        },
    )
    .with_unit(" s")
    .with_value_to_string(formatters::v2s_f32_rounded(3))
}

#[derive(Params)]
pub struct PulsePadParams {
    #[cfg(feature = "gui")]
    #[persist = "editor-state"]
    pub editor_state: Arc<nice_plug_egui::EguiState>,

    /// Pad curves, trigger profiles, pad configs and pad sample paths (see [`PersistedState`]).
    #[persist = "preset_state"]
    pub preset_state: Arc<Mutex<PersistedState>>,

    #[id = "scale"]
    pub scale: EnumParam<ScaleChoice>,
    #[id = "root"]
    pub root_note: IntParam,
    #[id = "haptics"]
    pub haptics: EnumParam<HapticChoice>,

    #[id = "volume"]
    pub volume: FloatParam,
    #[id = "morph"]
    pub wave_morph: FloatParam,
    #[id = "unison"]
    pub unison_detune: FloatParam,
    #[id = "sub"]
    pub sub_level: FloatParam,
    #[id = "attack"]
    pub attack: FloatParam,
    #[id = "decay"]
    pub decay: FloatParam,
    #[id = "sustain"]
    pub sustain: FloatParam,
    #[id = "release"]
    pub release: FloatParam,

    #[id = "cutoff"]
    pub cutoff_hz: FloatParam,
    #[id = "reso"]
    pub resonance: FloatParam,
    #[id = "drive"]
    pub drive: FloatParam,
    #[id = "fmode"]
    pub filter_mode: EnumParam<FilterChoice>,
    #[id = "slope24"]
    pub slope_24db: BoolParam,

    #[id = "smp_start"]
    pub sampler_start: FloatParam,
    #[id = "smp_pitch"]
    pub sampler_pitch: FloatParam,
    #[id = "smp_punch"]
    pub sampler_punch: FloatParam,
    #[id = "smp_bal"]
    pub sampler_balance: FloatParam,

    #[id = "crush_bits"]
    pub bitcrush_bits: FloatParam,
    #[id = "crush_rate"]
    pub bitcrush_rate: FloatParam,
    #[id = "dly_time"]
    pub delay_time: FloatParam,
    #[id = "dly_fb"]
    pub delay_feedback: FloatParam,
    #[id = "dly_wet"]
    pub delay_wet: FloatParam,
    #[id = "rev_wet"]
    pub reverb_wet: FloatParam,
    #[id = "rev_size"]
    pub reverb_size: FloatParam,
    #[id = "tape"]
    pub tape: FloatParam,

    /// 16 fixed slots (`mod_en_1`, `mod_depth_1`, ... via the `mod` group).
    #[nested(array, group = "Mod")]
    pub mod_slots: [ModSlotParams; MOD_SLOT_COUNT],
}

impl Default for PulsePadParams {
    fn default() -> Self {
        Self::from_preset(&default_preset())
    }
}

fn unit_pct(p: FloatParam) -> FloatParam {
    p.with_value_to_string(formatters::v2s_f32_percentage(0))
        .with_string_to_value(formatters::s2v_f32_percentage())
}

impl PulsePadParams {
    /// Parameters whose *default* values are taken from `p`.
    pub fn from_preset(p: &Preset) -> Self {
        let (s, f, sm, fx) = (&p.synth, &p.filter, &p.sampler, &p.fx);
        Self {
            #[cfg(feature = "gui")]
            editor_state: nice_plug_egui::EguiState::from_size(1120, 700),
            preset_state: Arc::new(Mutex::new(PersistedState {
                preset: p.clone(),
                pad_samples: Vec::new(),
            })),
            scale: EnumParam::new("Scale", p.scale.into()),
            root_note: IntParam::new(
                "Root Note",
                p.root_note.min(127) as i32,
                IntRange::Linear { min: 0, max: 127 },
            ),
            haptics: EnumParam::new("Haptics", p.haptics.into()),
            volume: unit_pct(float("Volume", s.volume, 0.0, 1.0)),
            wave_morph: float("Wave Morph", s.wave_morph, 0.0, 3.0),
            unison_detune: float("Unison Detune", s.unison_detune_cents, 0.0, 50.0)
                .with_unit(" ct"),
            sub_level: unit_pct(float("Sub Level", s.sub_level, 0.0, 1.0)),
            attack: seconds("Attack", s.attack_s, 0.001, 2.0),
            decay: seconds("Decay", s.decay_s, 0.0, 2.0),
            sustain: unit_pct(float("Sustain", s.sustain, 0.0, 1.0)),
            release: seconds("Release", s.release_s, 0.01, 5.0),
            cutoff_hz: FloatParam::new(
                "Cutoff",
                f.cutoff_hz.clamp(20.0, 20_000.0),
                FloatRange::Skewed {
                    min: 20.0,
                    max: 20_000.0,
                    factor: FloatRange::skew_factor(-2.5),
                },
            )
            .with_unit(" Hz")
            .with_value_to_string(formatters::v2s_f32_hz_then_khz(1))
            .with_string_to_value(formatters::s2v_f32_hz_then_khz()),
            resonance: unit_pct(float("Resonance", f.resonance, 0.0, 1.0)),
            drive: unit_pct(float("Drive", f.drive, 0.0, 1.0)),
            filter_mode: EnumParam::new("Filter Mode", f.mode.into()),
            slope_24db: BoolParam::new("Filter 24 dB/oct", f.slope_24db),
            sampler_start: unit_pct(float("Sample Start", sm.start, 0.0, 1.0)),
            sampler_pitch: float("Sample Pitch", sm.pitch_semitones, -12.0, 12.0).with_unit(" st"),
            sampler_punch: unit_pct(float("Sample Punch", sm.punch, 0.0, 1.0)),
            sampler_balance: float("Synth/Sample Balance", sm.balance, -1.0, 1.0),
            bitcrush_bits: float("Bitcrush Bits", fx.bitcrush_bits, 1.0, 16.0),
            bitcrush_rate: float("Bitcrush Rate", fx.bitcrush_rate, 0.01, 1.0),
            delay_time: seconds("Delay Time", fx.delay_time_s, 0.0, 2.0),
            delay_feedback: unit_pct(float("Delay Feedback", fx.delay_feedback, 0.0, 0.95)),
            delay_wet: unit_pct(float("Delay Mix", fx.delay_wet, 0.0, 1.0)),
            reverb_wet: unit_pct(float("Reverb Mix", fx.reverb_wet, 0.0, 1.0)),
            reverb_size: unit_pct(float("Reverb Size", fx.reverb_size, 0.0, 1.0)),
            tape: unit_pct(float("Tape", fx.tape, 0.0, 1.0)),
            mod_slots: std::array::from_fn(|i| {
                ModSlotParams::new(i, p.mod_slots.get(i).copied().unwrap_or_default())
            }),
        }
    }

    /// Overlay all parameter values onto `p` (non-RT: clones strings / vec elements only on the
    /// caller's side, this itself does not allocate).
    pub fn apply_to(&self, p: &mut Preset) {
        p.scale = self.scale.value().into();
        p.root_note = self.root_note.value().clamp(0, 127) as u8;
        p.haptics = self.haptics.value().into();
        p.synth.volume = self.volume.value();
        p.synth.wave_morph = self.wave_morph.value();
        p.synth.unison_detune_cents = self.unison_detune.value();
        p.synth.sub_level = self.sub_level.value();
        p.synth.attack_s = self.attack.value();
        p.synth.decay_s = self.decay.value();
        p.synth.sustain = self.sustain.value();
        p.synth.release_s = self.release.value();
        p.filter.cutoff_hz = self.cutoff_hz.value();
        p.filter.resonance = self.resonance.value();
        p.filter.drive = self.drive.value();
        p.filter.mode = self.filter_mode.value().into();
        p.filter.slope_24db = self.slope_24db.value();
        p.sampler.start = self.sampler_start.value();
        p.sampler.pitch_semitones = self.sampler_pitch.value();
        p.sampler.punch = self.sampler_punch.value();
        p.sampler.balance = self.sampler_balance.value();
        p.fx.bitcrush_bits = self.bitcrush_bits.value();
        p.fx.bitcrush_rate = self.bitcrush_rate.value();
        p.fx.delay_time_s = self.delay_time.value();
        p.fx.delay_feedback = self.delay_feedback.value();
        p.fx.delay_wet = self.delay_wet.value();
        p.fx.reverb_wet = self.reverb_wet.value();
        p.fx.reverb_size = self.reverb_size.value();
        p.fx.tape = self.tape.value();
        p.mod_slots.resize(MOD_SLOT_COUNT, Default::default());
        for (slot, m) in p.mod_slots.iter_mut().zip(self.mod_slots.iter()) {
            slot.enabled = m.enable.value();
            slot.depth = m.depth.value();
            slot.source =
                MOD_SOURCES[m.source.value().clamp(0, MOD_SOURCES.len() as i32 - 1) as usize];
            slot.target =
                MOD_TARGETS[m.target.value().clamp(0, MOD_TARGETS.len() as i32 - 1) as usize];
        }
    }

    /// The preset the engine should run: persisted base overlaid with live parameter values.
    pub fn effective_preset(&self) -> Preset {
        let mut p = self.lock_state().preset.clone();
        self.apply_to(&mut p);
        p.normalized()
    }

    pub fn lock_state(&self) -> std::sync::MutexGuard<'_, PersistedState> {
        self.preset_state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Fold the current parameter values back into the persisted preset so the saved blob is
    /// complete on its own (called by the worker thread, never the audio thread).
    pub fn sync_into(&self) {
        let mut g = self.lock_state();
        let mut p = std::mem::take(&mut g.preset);
        self.apply_to(&mut p);
        g.preset = p.normalized();
    }

    /// Write every param-backed field of `p` to the parameters (a preset switch from the UI).
    pub fn write_preset(&self, w: &mut impl ParamWriter, p: &Preset) {
        w.enumerated(&self.scale, p.scale.into());
        w.int(&self.root_note, p.root_note.min(127) as i32);
        w.enumerated(&self.haptics, p.haptics.into());
        w.float(&self.volume, p.synth.volume);
        w.float(&self.wave_morph, p.synth.wave_morph);
        w.float(&self.unison_detune, p.synth.unison_detune_cents);
        w.float(&self.sub_level, p.synth.sub_level);
        w.float(&self.attack, p.synth.attack_s);
        w.float(&self.decay, p.synth.decay_s);
        w.float(&self.sustain, p.synth.sustain);
        w.float(&self.release, p.synth.release_s);
        w.float(&self.cutoff_hz, p.filter.cutoff_hz);
        w.float(&self.resonance, p.filter.resonance);
        w.float(&self.drive, p.filter.drive);
        w.enumerated(&self.filter_mode, p.filter.mode.into());
        w.boolean(&self.slope_24db, p.filter.slope_24db);
        w.float(&self.sampler_start, p.sampler.start);
        w.float(&self.sampler_pitch, p.sampler.pitch_semitones);
        w.float(&self.sampler_punch, p.sampler.punch);
        w.float(&self.sampler_balance, p.sampler.balance);
        w.float(&self.bitcrush_bits, p.fx.bitcrush_bits);
        w.float(&self.bitcrush_rate, p.fx.bitcrush_rate);
        w.float(&self.delay_time, p.fx.delay_time_s);
        w.float(&self.delay_feedback, p.fx.delay_feedback);
        w.float(&self.delay_wet, p.fx.delay_wet);
        w.float(&self.reverb_wet, p.fx.reverb_wet);
        w.float(&self.reverb_size, p.fx.reverb_size);
        w.float(&self.tape, p.fx.tape);
        for (i, m) in self.mod_slots.iter().enumerate() {
            let s = p.mod_slots.get(i).copied().unwrap_or_default();
            w.boolean(&m.enable, s.enabled);
            w.float(&m.depth, s.depth);
            w.int(&m.source, index_of(&MOD_SOURCES, s.source));
            w.int(&m.target, index_of(&MOD_TARGETS, s.target));
        }
    }

    /// Route one UI edit to the matching parameter. Returns `false` when the edit is not backed
    /// by a parameter (pad curve/note, trigger profile ...): the caller edits the persisted
    /// preset instead.
    pub fn write_change(&self, w: &mut impl ParamWriter, c: &ParamChange) -> bool {
        use ParamChange as C;
        match c {
            C::Scale(s) => w.enumerated(&self.scale, (*s).into()),
            C::RootNote(n) => w.int(&self.root_note, (*n).min(127) as i32),
            C::WaveMorph(v) => w.float(&self.wave_morph, *v),
            C::UnisonDetune(v) => w.float(&self.unison_detune, *v),
            C::Attack(v) => w.float(&self.attack, *v),
            C::Release(v) => w.float(&self.release, *v),
            C::Decay(v) => w.float(&self.decay, *v),
            C::Sustain(v) => w.float(&self.sustain, *v),
            C::SubLevel(v) => w.float(&self.sub_level, *v),
            C::FilterCutoff(v) => w.float(&self.cutoff_hz, *v),
            C::FilterResonance(v) => w.float(&self.resonance, *v),
            C::FilterDrive(v) => w.float(&self.drive, *v),
            C::FilterSlope24(b) => w.boolean(&self.slope_24db, *b),
            C::SamplerStart(v) => w.float(&self.sampler_start, *v),
            C::SamplerPitch(v) => w.float(&self.sampler_pitch, *v),
            C::SamplerPunch(v) => w.float(&self.sampler_punch, *v),
            C::SamplerBalance(v) => w.float(&self.sampler_balance, *v),
            C::BitcrushBits(v) => w.float(&self.bitcrush_bits, *v),
            C::BitcrushRate(v) => w.float(&self.bitcrush_rate, *v),
            C::DelayTime(v) => w.float(&self.delay_time, *v),
            C::DelayWet(v) => w.float(&self.delay_wet, *v),
            C::ReverbWet(v) => w.float(&self.reverb_wet, *v),
            C::ReverbSize(v) => w.float(&self.reverb_size, *v),
            C::Tape(v) => w.float(&self.tape, *v),
            C::Haptics(h) => w.enumerated(&self.haptics, (*h).into()),
            C::ModEnabled { slot, enabled } => match self.mod_slots.get(*slot) {
                Some(m) => w.boolean(&m.enable, *enabled),
                None => return false,
            },
            C::ModDepth { slot, depth } => match self.mod_slots.get(*slot) {
                Some(m) => w.float(&m.depth, *depth),
                None => return false,
            },
            C::ModSource { slot, source } => match self.mod_slots.get(*slot) {
                Some(m) => w.int(&m.source, index_of(&MOD_SOURCES, *source)),
                None => return false,
            },
            C::ModTarget { slot, target } => match self.mod_slots.get(*slot) {
                Some(m) => w.int(&m.target, index_of(&MOD_TARGETS, *target)),
                None => return false,
            },
            C::QuantizeLatch(_)
            | C::ArpEnabled(_)
            | C::ArpBpm(_)
            | C::ArpDivision(_)
            | C::ArpPattern(_)
            | C::ArpGate(_)
            | C::ArpOctaves(_)
            | C::PadCurve { .. }
            | C::PadNote { .. }
            | C::ControlCurve { .. }
            | C::ControlDeadzone { .. }
            | C::ControlSmoothingMs { .. }
            | C::TriggerProfile { .. } => return false,
        }
        true
    }
}

fn index_of<T: PartialEq>(all: &[T], v: T) -> i32 {
    all.iter().position(|x| *x == v).unwrap_or(0) as i32
}

/// Writes parameter values the way a host-visible edit must happen (begin/set/end gestures for
/// the editor; plain stores in tests).
pub trait ParamWriter {
    fn float(&mut self, p: &FloatParam, v: f32);
    fn int(&mut self, p: &IntParam, v: i32);
    fn boolean(&mut self, p: &BoolParam, v: bool);
    fn enumerated<E: Enum + PartialEq>(&mut self, p: &EnumParam<E>, v: E);
}

impl ParamWriter for &ParamSetter<'_> {
    fn float(&mut self, p: &FloatParam, v: f32) {
        self.begin_set_parameter(p);
        self.set_parameter(p, v);
        self.end_set_parameter(p);
    }
    fn int(&mut self, p: &IntParam, v: i32) {
        self.begin_set_parameter(p);
        self.set_parameter(p, v);
        self.end_set_parameter(p);
    }
    fn boolean(&mut self, p: &BoolParam, v: bool) {
        self.begin_set_parameter(p);
        self.set_parameter(p, v);
        self.end_set_parameter(p);
    }
    fn enumerated<E: Enum + PartialEq>(&mut self, p: &EnumParam<E>, v: E) {
        self.begin_set_parameter(p);
        self.set_parameter(p, v);
        self.end_set_parameter(p);
    }
}

/// Direct writer without a host (unit tests, state restore helpers).
pub struct DirectWriter;

fn store<P: InternalParamMut>(p: &P, v: P::Plain) {
    let n = p.preview_normalized(v);
    // SAFETY: same call the host wrappers make; the param is alive and only atomics are written.
    unsafe {
        p._internal_set_normalized_value(n);
    }
}

impl ParamWriter for DirectWriter {
    fn float(&mut self, p: &FloatParam, v: f32) {
        store(p, v)
    }
    fn int(&mut self, p: &IntParam, v: i32) {
        store(p, v)
    }
    fn boolean(&mut self, p: &BoolParam, v: bool) {
        store(p, v)
    }
    fn enumerated<E: Enum + PartialEq>(&mut self, p: &EnumParam<E>, v: E) {
        store(p, v)
    }
}
