use crate::controller::{ControlId, TriggerProfile};
use crate::mapping::{ControlShape, CurveKind, ModSlot};
use serde::{Deserialize, Serialize};

pub const MOD_SLOT_COUNT: usize = 16;
pub const PAD_COUNT: usize = 8;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Waveform {
    Sine,
    #[default]
    Saw,
    Square,
    Triangle,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SynthParams {
    /// Legacy selector; the synth oscillator is driven by `wave_morph`.
    pub waveform: Waveform,
    pub attack_s: f32,
    pub release_s: f32,
    pub volume: f32,
    /// Oscillator morph `0..=3`: saw -> pulse -> sine -> 2-op FM.
    pub wave_morph: f32,
    /// Sub oscillator level `0..=1`.
    pub sub_level: f32,
    /// Unison detune in cents (`0..=50`).
    pub unison_detune_cents: f32,
    pub decay_s: f32,
    /// Sustain level `0..=1`.
    pub sustain: f32,
}
impl Default for SynthParams {
    fn default() -> Self {
        Self {
            waveform: Waveform::Saw,
            attack_s: 0.01,
            release_s: 0.3,
            volume: 0.7,
            wave_morph: 0.0,
            sub_level: 0.25,
            unison_detune_cents: 7.0,
            decay_s: 0.1,
            sustain: 0.8,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FilterMode {
    #[default]
    LowPass,
    BandPass,
    HighPass,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterParams {
    pub cutoff_hz: f32,
    pub resonance: f32,
    pub drive: f32,
    pub mode: FilterMode,
    /// `false` = 12 dB/oct, `true` = 24 dB/oct.
    pub slope_24db: bool,
}
impl Default for FilterParams {
    fn default() -> Self {
        Self {
            cutoff_hz: 4000.0,
            resonance: 0.2,
            drive: 0.0,
            mode: FilterMode::LowPass,
            slope_24db: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SamplerParams {
    pub sample_path: Option<String>,
    pub start: f32,
    pub pitch_semitones: f32,
    /// Extra attack gain `0..=1`: `1 + 2 * punch * exp(-t / 15 ms)`. 0 = off.
    pub punch: f32,
    /// Synth/sampler mix `-1..=1`: -1 = synth only, 0 = both at full level, 1 = sampler only.
    pub balance: f32,
}
impl Default for SamplerParams {
    fn default() -> Self {
        Self {
            sample_path: None,
            start: 0.0,
            pitch_semitones: 0.0,
            punch: 0.0,
            balance: 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FxParams {
    /// 16.0 = bitcrusher off.
    pub bitcrush_bits: f32,
    /// Sample-rate reduction factor `0.01..=1.0`; 1.0 = full rate (off).
    pub bitcrush_rate: f32,
    pub delay_time_s: f32,
    pub delay_feedback: f32,
    pub delay_wet: f32,
    pub reverb_wet: f32,
    /// Room size `0..=1`; comb feedback is `0.70 + 0.28 * size` (0.5 = the original room).
    pub reverb_size: f32,
    /// Tape character `0..=1` (0 = off).
    pub tape: f32,
    /// Delay time follows the tempo when not `Off` (then `delay_time_s` is ignored).
    #[serde(deserialize_with = "lenient")]
    pub delay_sync: DelaySync,
}

/// Delay time as a note length at the current tempo.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DelaySync {
    #[default]
    Off,
    Quarter,
    Eighth,
    DottedEighth,
}

impl DelaySync {
    /// Length in beats (`None` when off).
    pub fn beats(self) -> Option<f32> {
        match self {
            DelaySync::Off => None,
            DelaySync::Quarter => Some(1.0),
            DelaySync::Eighth => Some(0.5),
            DelaySync::DottedEighth => Some(0.75),
        }
    }
}

/// Which built-in drum kit the sampler pads start with.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum KitKind {
    #[default]
    Classic,
    LoFi,
}

/// A value the file names but this version does not know becomes the default instead of
/// failing the whole preset.
fn lenient<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(T::deserialize(d).unwrap_or_default())
}
impl Default for FxParams {
    fn default() -> Self {
        Self {
            bitcrush_bits: 16.0,
            bitcrush_rate: 1.0,
            delay_time_s: 0.35,
            delay_feedback: 0.3,
            delay_wet: 0.1,
            reverb_wet: 0.1,
            reverb_size: 0.5,
            tape: 0.0,
            delay_sync: DelaySync::Off,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HapticMode {
    #[default]
    Off,
    /// Low-frequency rumble follows the sub-bass energy of the output.
    SubBassFollower,
    /// Short rumble pulse on every pad hit.
    PadHits,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScaleKind {
    Chromatic,
    #[default]
    Major,
    Minor,
    PentatonicMajor,
    PentatonicMinor,
    Dorian,
    Phrygian,
    /// Pads play diatonic 7th chords (degree = pad position among synth pads).
    Chord7th,
    /// Pads play diatonic 9th chords (5th omitted).
    Chord9th,
}

impl ScaleKind {
    pub fn is_chord(self) -> bool {
        matches!(self, ScaleKind::Chord7th | ScaleKind::Chord9th)
    }
}

/// What a pad triggers.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PadRole {
    /// Poly synth note / chord.
    #[default]
    Synth,
    /// WAV sample slot (same index as the pad).
    Sampler,
    Both,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PadConfig {
    pub midi_note: u8,
    pub curve: CurveKind,
    #[serde(default)]
    pub role: PadRole,
}

fn default_lightbar() -> [u8; 3] {
    [255, 140, 0]
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    pub mute_internal_audio: bool,
    pub root_note: u8,
    pub scale: ScaleKind,
    pub haptics: HapticMode,
    pub synth: SynthParams,
    pub filter: FilterParams,
    pub sampler: SamplerParams,
    pub fx: FxParams,
    /// Always `MOD_SLOT_COUNT` entries.
    pub mod_slots: Vec<ModSlot>,
    /// Always `PAD_COUNT` entries.
    pub pads: Vec<PadConfig>,
    /// L1 / R1 shift pad notes one octave down / up while held.
    pub octave_shift: bool,
    /// Held synth drone (root MIDI note + fifth + octave), no pad needed.
    pub drone_note: Option<u8>,
    pub l2_trigger: TriggerProfile,
    pub r2_trigger: TriggerProfile,
    /// Base lightbar colour; scaled by output level.
    pub lightbar_rgb: [u8; 3],
    /// Slow breathing on top of the audio-reactive level.
    pub lightbar_breathe: bool,
    /// Linear gain on the internal mix before the master FX (0..=8, default 1).
    pub output_gain: f32,
    /// Response per analog control; controls not listed use `ControlShape::default()`.
    pub control_shapes: Vec<(ControlId, ControlShape)>,
    /// Synth pads toggle: press once to hold, press again to release.
    pub latch: bool,
    pub arp: ArpParams,
    /// Dropped WAVs kept with this preset, by content hash (standalone sample library).
    pub pad_samples: Vec<PadSampleRef>,
    #[serde(deserialize_with = "lenient")]
    pub kit: KitKind,
}

/// A pad's sample in the user's sample library: `<library>/<sha256>.wav`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PadSampleRef {
    pub pad: u8,
    /// Display name (the dropped file's name without extension).
    pub name: String,
    /// Lowercase hex SHA-256 of the file.
    pub sha256: String,
}

/// Longest sample display name kept in a preset.
pub const MAX_SAMPLE_NAME: usize = 64;

/// `s` is 64 hex digits (any case).
pub fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArpDivision {
    Quarter,
    Eighth,
    #[default]
    Sixteenth,
}

impl ArpDivision {
    /// Step length in beats.
    pub fn beats(self) -> f32 {
        match self {
            ArpDivision::Quarter => 1.0,
            ArpDivision::Eighth => 0.5,
            ArpDivision::Sixteenth => 0.25,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArpPattern {
    #[default]
    Up,
    Down,
    /// Up then down; the end notes are not repeated.
    UpDown,
}

/// Arpeggiator over the held synth pads.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArpParams {
    pub enabled: bool,
    /// `40..=300`; a host tempo overrides it.
    pub bpm: f32,
    pub division: ArpDivision,
    pub pattern: ArpPattern,
    /// Note length as a fraction of a step, `0.1..=0.95`.
    pub gate: f32,
    /// `1..=3`.
    pub octaves: u8,
}

impl Default for ArpParams {
    fn default() -> Self {
        Self {
            enabled: false,
            bpm: 120.0,
            division: ArpDivision::Sixteenth,
            pattern: ArpPattern::Up,
            gate: 0.5,
            octaves: 1,
        }
    }
}

impl ArpParams {
    /// Ranges enforced; NaN becomes the default.
    pub fn normalized(self) -> Self {
        let d = Self::default();
        let fin = |v: f32, dv: f32, lo: f32, hi: f32| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                dv
            }
        };
        Self {
            bpm: fin(self.bpm, d.bpm, 40.0, 300.0),
            gate: fin(self.gate, d.gate, 0.1, 0.95),
            octaves: self.octaves.clamp(1, 3),
            ..self
        }
    }
}

/// One entry per `ControlId` at most.
pub const MAX_CONTROL_SHAPES: usize = 31;

/// `output_gain` made safe: NaN/inf become 1, then clamp to `0..=8`.
pub fn sanitize_output_gain(g: f32) -> f32 {
    if g.is_finite() {
        g.clamp(0.0, 8.0)
    } else {
        1.0
    }
}

pub fn default_pad(i: usize) -> PadConfig {
    PadConfig {
        midi_note: 36u8.saturating_add(i as u8),
        curve: CurveKind::Linear,
        role: PadRole::Synth,
    }
}

impl Preset {
    /// Force `mod_slots` to `MOD_SLOT_COUNT` and `pads` to `PAD_COUNT` (truncate / pad with defaults).
    pub fn normalized(mut self) -> Self {
        self.mod_slots.truncate(MOD_SLOT_COUNT);
        self.mod_slots.resize(MOD_SLOT_COUNT, ModSlot::default());
        self.pads.truncate(PAD_COUNT);
        while self.pads.len() < PAD_COUNT {
            let i = self.pads.len();
            self.pads.push(default_pad(i));
        }
        self.output_gain = sanitize_output_gain(self.output_gain);
        let unit = |x: f32, nan: f32, lo: f32| if x.is_finite() { x.clamp(lo, 1.0) } else { nan };
        self.fx.reverb_size = unit(self.fx.reverb_size, 0.5, 0.0);
        self.fx.tape = unit(self.fx.tape, 0.0, 0.0);
        self.sampler.punch = unit(self.sampler.punch, 0.0, 0.0);
        self.sampler.balance = unit(self.sampler.balance, 0.0, -1.0);
        // Keep the last entry per control, in order of those last entries.
        let mut shapes: Vec<(ControlId, ControlShape)> = Vec::new();
        for (i, (c, sh)) in self.control_shapes.iter().enumerate() {
            if !self.control_shapes[i + 1..].iter().any(|(d, _)| d == c) {
                shapes.push((*c, sh.normalized()));
            }
        }
        shapes.truncate(MAX_CONTROL_SHAPES);
        self.control_shapes = shapes;
        self.arp = self.arp.normalized();
        // Keep the last valid entry per pad, sorted by pad.
        let mut samples: Vec<PadSampleRef> = Vec::new();
        for r in self.pad_samples.iter().rev() {
            if (r.pad as usize) < PAD_COUNT
                && is_sha256_hex(&r.sha256)
                && !samples.iter().any(|k| k.pad == r.pad)
            {
                samples.push(PadSampleRef {
                    pad: r.pad,
                    name: r.name.chars().take(MAX_SAMPLE_NAME).collect(),
                    sha256: r.sha256.to_ascii_lowercase(),
                });
            }
        }
        samples.sort_by_key(|r| r.pad);
        self.pad_samples = samples;
        self
    }

    /// Response of `control` (default if not set). Allocation-free.
    pub fn shape_for(&self, control: ControlId) -> ControlShape {
        self.control_shapes
            .iter()
            .rev()
            .find(|(c, _)| *c == control)
            .map_or_else(ControlShape::default, |(_, s)| s.normalized())
    }

    pub fn has_valid_lengths(&self) -> bool {
        self.mod_slots.len() == MOD_SLOT_COUNT && self.pads.len() == PAD_COUNT
    }
}

impl Default for Preset {
    fn default() -> Self {
        Self {
            name: "Init".into(),
            mute_internal_audio: false,
            root_note: 60,
            scale: ScaleKind::default(),
            haptics: HapticMode::default(),
            synth: SynthParams::default(),
            filter: FilterParams::default(),
            sampler: SamplerParams::default(),
            fx: FxParams::default(),
            mod_slots: vec![ModSlot::default(); MOD_SLOT_COUNT],
            pads: (0..PAD_COUNT).map(default_pad).collect(),
            octave_shift: false,
            drone_note: None,
            l2_trigger: TriggerProfile::Off,
            r2_trigger: TriggerProfile::Off,
            lightbar_rgb: default_lightbar(),
            lightbar_breathe: false,
            output_gain: 1.0,
            pad_samples: Vec::new(),
            kit: KitKind::Classic,
            control_shapes: Vec::new(),
            latch: false,
            arp: ArpParams::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_preset_files_load_with_new_fields_off() {
        let p: Preset = ron::from_str(r#"(name: "Old", fx: (delay_wet: 0.2))"#).unwrap();
        let p = p.normalized();
        assert_eq!(p.fx.tape, 0.0);
        assert_eq!(p.fx.delay_sync, DelaySync::Off);
        assert_eq!(p.kit, KitKind::Classic);
        assert_eq!(p.fx.delay_wet, 0.2);
    }

    #[test]
    fn new_fields_are_cleaned() {
        let load = |fx: &str, kit: &str| -> Preset {
            ron::from_str::<Preset>(&format!(
                r#"(name: "N", fx: ({fx}), kit: {kit}, mod_slots: [(enabled: true, source: L2, target: Pan, depth: 0.5)])"#
            ))
            .unwrap_or_else(|e| panic!("{fx} / {kit}: {e}"))
            .normalized()
        };
        assert_eq!(load("tape: 9.0", "LoFi").fx.tape, 1.0);
        assert_eq!(load("tape: -2.0", "LoFi").fx.tape, 0.0);
        let p = load("tape: 0.5, delay_sync: Bogus", "Bogus");
        assert_eq!(p.fx.tape, 0.5);
        assert_eq!(p.fx.delay_sync, DelaySync::Off);
        assert_eq!(p.kit, KitKind::Classic);
        assert_eq!(p.name, "N");
        assert_eq!(p.mod_slots[0].target, crate::ModTarget::Pan);
        let nan = Preset {
            fx: FxParams {
                tape: f32::NAN,
                ..FxParams::default()
            },
            ..Preset::default()
        };
        assert_eq!(nan.normalized().fx.tape, 0.0);
        assert_eq!(
            load("delay_sync: DottedEighth", "LoFi").fx.delay_sync,
            DelaySync::DottedEighth
        );
        assert_eq!(DelaySync::DottedEighth.beats(), Some(0.75));
        assert_eq!(DelaySync::Off.beats(), None);
    }
    use crate::controller::{ControlId, ControllerSnapshot};

    #[test]
    fn preset_round_trips_ron_and_json_with_fixed_slot_counts() {
        let preset = Preset::default();
        assert_eq!(preset.mod_slots.len(), MOD_SLOT_COUNT);
        assert_eq!(preset.pads.len(), PAD_COUNT);

        let ron_str = ron::to_string(&preset).expect("ron serialize");
        let from_ron: Preset = ron::from_str(&ron_str).expect("ron deserialize");
        assert_eq!(from_ron, preset);

        let json_str = serde_json::to_string(&preset).expect("json serialize");
        let from_json: Preset = serde_json::from_str(&json_str).expect("json deserialize");
        assert_eq!(from_json, preset);
    }

    #[test]
    fn normalized_pads_and_truncates_to_fixed_lengths() {
        let mut p = Preset::default();
        p.mod_slots.truncate(3);
        p.pads.truncate(2);
        assert!(!p.has_valid_lengths());
        let n = p.normalized();
        assert!(n.has_valid_lengths());
        let mut big = Preset::default();
        big.mod_slots.resize(40, ModSlot::default());
        big.pads.resize(20, default_pad(0));
        assert!(big.normalized().has_valid_lengths());
    }

    #[test]
    fn old_preset_without_new_fields_deserializes_with_defaults() {
        let json = serde_json::to_value(Preset::default()).unwrap();
        let mut obj = json.as_object().unwrap().clone();
        obj.remove("octave_shift");
        obj.remove("l2_trigger");
        let mut synth = obj["synth"].as_object().unwrap().clone();
        synth.remove("wave_morph");
        obj.insert("synth".into(), synth.into());
        let p: Preset = serde_json::from_value(obj.into()).unwrap();
        assert_eq!(p, Preset::default());
    }

    #[test]
    fn old_preset_without_output_gain_loads_as_1() {
        let json = serde_json::to_value(Preset::default()).unwrap();
        let mut obj = json.as_object().unwrap().clone();
        obj.remove("output_gain");
        let p: Preset = serde_json::from_value(obj.into()).unwrap();
        assert_eq!(p.output_gain, 1.0);
        let mut bad = Preset::default();
        bad.output_gain = f32::NAN;
        assert_eq!(bad.normalized().output_gain, 1.0);
        let mut big = Preset::default();
        big.output_gain = 100.0;
        assert_eq!(big.normalized().output_gain, 8.0);
    }

    #[test]
    fn old_sampler_and_fx_params_load_with_defaults_and_are_cleaned() {
        let s: SamplerParams =
            serde_json::from_str(r#"{"sample_path":null,"start":0.25,"pitch_semitones":2.0}"#)
                .unwrap();
        assert_eq!((s.start, s.punch, s.balance), (0.25, 0.0, 0.0));
        let f: FxParams = serde_json::from_str(r#"{"reverb_wet":0.3}"#).unwrap();
        assert_eq!((f.reverb_wet, f.reverb_size), (0.3, 0.5));
        let mut p = Preset::default();
        p.fx.reverb_size = f32::NAN;
        p.sampler.punch = 7.0;
        p.sampler.balance = -3.0;
        let n = p.clone().normalized();
        assert_eq!(
            (n.fx.reverb_size, n.sampler.punch, n.sampler.balance),
            (0.5, 1.0, -1.0)
        );
        p.sampler.balance = f32::NAN;
        assert_eq!(p.normalized().sampler.balance, 0.0);
    }

    #[test]
    fn normalized_cleans_pad_samples() {
        let h = |c: char| c.to_string().repeat(64);
        let r = |pad: u8, name: &str, sha: String| PadSampleRef {
            pad,
            name: name.into(),
            sha256: sha,
        };
        let mut p = Preset::default();
        p.pad_samples = vec![
            r(3, "old", h('a')),
            r(8, "too high", h('b')),
            r(1, "bad hash", "xyz".into()),
            r(1, "non hex", h('g')),
            r(3, &"n".repeat(100), h('C')),
            r(0, "kick", h('d')),
        ];
        let n = p.normalized().pad_samples;
        assert_eq!(n.len(), 2);
        assert_eq!((n[0].pad, n[0].name.as_str()), (0, "kick"));
        assert_eq!(n[1].pad, 3, "the last entry for pad 3 wins");
        assert_eq!(n[1].name.chars().count(), MAX_SAMPLE_NAME);
        assert_eq!(n[1].sha256, h('c'), "hash is lowercased");
        // Older presets without the field load with no samples.
        let json = serde_json::to_value(Preset::default()).unwrap();
        let mut obj = json.as_object().unwrap().clone();
        obj.remove("pad_samples");
        let old: Preset = serde_json::from_value(obj.into()).unwrap();
        assert!(old.pad_samples.is_empty());
    }

    #[test]
    fn normalized_cleans_control_shapes() {
        let mut p = Preset::default();
        let sh = |dz: f32, ms: f32| ControlShape {
            deadzone: dz,
            smoothing_ms: ms,
            ..Default::default()
        };
        p.control_shapes = vec![
            (ControlId::L2, sh(0.9, 500.0)),
            (ControlId::R2, sh(f32::NAN, f32::NAN)),
            (ControlId::L2, sh(-1.0, -5.0)),
        ];
        let n = p.normalized();
        assert_eq!(
            n.control_shapes,
            vec![(ControlId::R2, sh(0.0, 0.0)), (ControlId::L2, sh(0.0, 0.0))]
        );
        let mut p = Preset::default();
        p.control_shapes = vec![(ControlId::L2, sh(0.9, 500.0))];
        assert_eq!(p.normalized().control_shapes[0].1, sh(0.5, 200.0));
        let mut big = Preset::default();
        big.control_shapes = (0..1000)
            .map(|_| (ControlId::Shake, sh(0.1, 0.0)))
            .collect();
        assert_eq!(big.normalized().control_shapes.len(), 1);
        assert!(MAX_CONTROL_SHAPES >= 31);
        let mut many = Preset::default();
        many.control_shapes = vec![(ControlId::L2, ControlShape::default()); 40];
        assert!(many.normalized().control_shapes.len() <= MAX_CONTROL_SHAPES);
        assert_eq!(
            Preset::default().shape_for(ControlId::L2),
            ControlShape::default()
        );
    }

    #[test]
    fn arp_params_default_and_clamp() {
        let json = serde_json::to_value(Preset::default()).unwrap();
        let mut obj = json.as_object().unwrap().clone();
        obj.remove("arp");
        obj.remove("latch");
        let p: Preset = serde_json::from_value(obj.into()).unwrap();
        assert_eq!(p, Preset::default());
        let mut p = Preset::default();
        p.arp = ArpParams {
            bpm: f32::NAN,
            gate: 5.0,
            octaves: 9,
            ..Default::default()
        };
        let a = p.normalized().arp;
        assert_eq!((a.bpm, a.gate, a.octaves), (120.0, 0.95, 3));
    }

    #[test]
    fn controller_snapshot_is_copy_and_zero_initialized() {
        let snap = ControllerSnapshot::default();
        let copy = snap;
        assert!(!copy.connected);
        assert_eq!(copy.buttons, 0);
        assert_eq!(copy.l2, 0.0);
        assert_eq!(copy.r2, 0.0);
    }

    #[test]
    fn button_bits_are_distinct_and_settable() {
        let mut s = ControllerSnapshot::default();
        let ids = [
            ControlId::Cross,
            ControlId::Circle,
            ControlId::Square,
            ControlId::Triangle,
            ControlId::DpadUp,
            ControlId::DpadDown,
            ControlId::DpadLeft,
            ControlId::DpadRight,
            ControlId::L1,
            ControlId::R1,
            ControlId::L3,
            ControlId::R3,
            ControlId::Create,
            ControlId::Options,
            ControlId::Ps,
            ControlId::Mute,
            ControlId::TouchClick,
        ];
        for (i, id) in ids.iter().enumerate() {
            s.set_button(*id, true);
            assert_eq!(s.buttons.count_ones() as usize, i + 1);
        }
        s.set_button(ControlId::Cross, false);
        assert!(!s.button(ControlId::Cross) && s.button(ControlId::Circle));
        assert!(!s.button(ControlId::LeftStickX));
    }
}
