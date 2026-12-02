use crate::mapping::{CurveKind, ModSlot};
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
pub struct SynthParams {
    pub waveform: Waveform,
    pub attack_s: f32,
    pub release_s: f32,
    pub volume: f32,
}
impl Default for SynthParams {
    fn default() -> Self {
        Self { waveform: Waveform::Saw, attack_s: 0.01, release_s: 0.3, volume: 0.7 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FilterParams {
    pub cutoff_hz: f32,
    pub resonance: f32,
    pub drive: f32,
}
impl Default for FilterParams {
    fn default() -> Self {
        Self { cutoff_hz: 4000.0, resonance: 0.2, drive: 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SamplerParams {
    pub sample_path: Option<String>,
    pub start: f32,
    pub pitch_semitones: f32,
}
impl Default for SamplerParams {
    fn default() -> Self {
        Self { sample_path: None, start: 0.0, pitch_semitones: 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FxParams {
    /// 16.0 = bitcrusher off.
    pub bitcrush_bits: f32,
    pub delay_time_s: f32,
    pub delay_feedback: f32,
    pub delay_wet: f32,
    pub reverb_wet: f32,
}
impl Default for FxParams {
    fn default() -> Self {
        Self { bitcrush_bits: 16.0, delay_time_s: 0.35, delay_feedback: 0.3, delay_wet: 0.1, reverb_wet: 0.1 }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HapticMode {
    Off,
    #[default]
    Pulse,
    Texture,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScaleKind {
    Chromatic,
    #[default]
    Major,
    Minor,
    PentatonicMajor,
    PentatonicMinor,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PadConfig {
    pub midi_note: u8,
    pub curve: CurveKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
            pads: (0..PAD_COUNT)
                .map(|i| PadConfig { midi_note: 36 + i as u8, curve: CurveKind::Linear })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let ids = [ControlId::Cross, ControlId::Circle, ControlId::Square, ControlId::Triangle,
            ControlId::DpadUp, ControlId::DpadDown, ControlId::DpadLeft, ControlId::DpadRight,
            ControlId::L1, ControlId::R1, ControlId::L3, ControlId::R3, ControlId::Create,
            ControlId::Options, ControlId::Ps, ControlId::Mute, ControlId::TouchClick];
        for (i, id) in ids.iter().enumerate() {
            s.set_button(*id, true);
            assert_eq!(s.buttons.count_ones() as usize, i + 1);
        }
        s.set_button(ControlId::Cross, false);
        assert!(!s.button(ControlId::Cross) && s.button(ControlId::Circle));
        assert!(!s.button(ControlId::LeftStickX));
    }
}
