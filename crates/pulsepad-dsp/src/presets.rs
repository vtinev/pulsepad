//! Twelve curated factory presets and the user-preset store (`.ron` files).
use pulsepad_core::{
    default_pad, ControlId, ControlShape, CurveKind, DelaySync, FilterMode, FilterParams, FxParams,
    HapticMode, KitKind, ModSlot, ModSource, ModTarget, PadConfig, PadRole, Preset, ScaleKind,
    SynthParams, TriggerProfile, MOD_SLOT_COUNT, PAD_COUNT,
};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const MAX_PRESET_FILE_BYTES: u64 = 1024 * 1024;

fn slots(list: &[(ModSource, ModTarget, f32)]) -> Vec<ModSlot> {
    let mut v: Vec<ModSlot> = list
        .iter()
        .take(MOD_SLOT_COUNT)
        .map(|&(source, target, depth)| ModSlot {
            enabled: true,
            source,
            target,
            depth,
        })
        .collect();
    v.resize(MOD_SLOT_COUNT, ModSlot::default());
    v
}

fn pads(notes: [u8; PAD_COUNT], roles: [PadRole; PAD_COUNT]) -> Vec<PadConfig> {
    (0..PAD_COUNT)
        .map(|i| PadConfig {
            midi_note: notes[i],
            curve: CurveKind::Linear,
            role: roles[i],
        })
        .collect()
}

/// Gyro tilt dead zone: normal handling around level changes nothing (spec 6.1).
fn gyro_shapes() -> Vec<(ControlId, ControlShape)> {
    let dz = ControlShape {
        deadzone: 0.15,
        ..ControlShape::default()
    };
    vec![(ControlId::GyroPitch, dz), (ControlId::GyroRoll, dz)]
}

const S: PadRole = PadRole::Sampler;
const Y: PadRole = PadRole::Synth;

/// The 12 bundled presets, in order (`01` .. `12`).
pub fn factory_presets() -> Vec<Preset> {
    use ModSource as Src;
    use ModTarget as Tgt;
    let base = Preset::default();
    vec![
        // 01 Hybrid split: face buttons = foley/kit samples, D-pad = dark minor bass notes.
        Preset {
            name: "01 · Obsidian Reese + Foley".into(),
            root_note: 33,
            scale: ScaleKind::Minor,
            haptics: HapticMode::PadHits,
            synth: SynthParams {
                wave_morph: 0.0,
                unison_detune_cents: 25.0,
                sub_level: 0.6,
                attack_s: 0.02,
                decay_s: 0.3,
                sustain: 0.7,
                release_s: 0.6,
                volume: 0.8,
                ..SynthParams::default()
            },
            filter: FilterParams {
                cutoff_hz: 700.0,
                resonance: 0.35,
                drive: 0.3,
                mode: FilterMode::LowPass,
                slope_24db: true,
            },
            fx: FxParams {
                delay_time_s: 0.375,
                delay_feedback: 0.45,
                delay_wet: 0.25,
                reverb_wet: 0.25,
                ..FxParams::default()
            },
            // Shared layout (spec 6.1); L2 opens the filter.
            mod_slots: slots(&[
                (Src::L2, Tgt::FilterCutoff, 0.9),
                (Src::R2, Tgt::Volume, 0.6),
                (Src::R2, Tgt::FilterCutoff, 0.4),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.5),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::RightStickX, Tgt::Pitch, 0.17),
                (Src::RightStickY, Tgt::Vibrato, 1.0),
                (Src::LeftStickX, Tgt::DelayWet, 0.6),
                (Src::LeftStickY, Tgt::ReverbWet, 0.6),
                (Src::Touch1X, Tgt::DelayFeedback, 0.6),
                (Src::Touch1Y, Tgt::DelayTime, 0.5),
            ]),
            control_shapes: gyro_shapes(),
            octave_shift: true,
            pads: pads([36, 37, 38, 39, 33, 36, 38, 40], [S, S, S, S, Y, Y, Y, Y]),
            l2_trigger: TriggerProfile::Spring {
                start: 0.2,
                force: 0.8,
            },
            lightbar_rgb: [110, 60, 220],
            ..base.clone()
        },
        // 02 Hybrid split: face = lo-fi kit, D-pad = FM electric-piano 9th chords.
        Preset {
            name: "02 · Warm Lo-Fi Chords + Kit".into(),
            root_note: 50,
            scale: ScaleKind::Chord9th,
            synth: SynthParams {
                wave_morph: 2.6,
                attack_s: 0.005,
                decay_s: 0.6,
                sustain: 0.45,
                release_s: 0.9,
                sub_level: 0.0,
                unison_detune_cents: 4.0,
                volume: 0.75,
                ..SynthParams::default()
            },
            filter: FilterParams {
                cutoff_hz: 3500.0,
                resonance: 0.15,
                drive: 0.2,
                ..FilterParams::default()
            },
            fx: FxParams {
                delay_time_s: 0.4,
                delay_feedback: 0.35,
                delay_wet: 0.15,
                reverb_wet: 0.3,
                ..FxParams::default()
            },
            // Shared layout; L2 bends the tape, R2 keeps a little drive.
            mod_slots: slots(&[
                (Src::L2, Tgt::Tape, 1.0),
                (Src::R2, Tgt::Volume, 0.6),
                (Src::R2, Tgt::FilterCutoff, 0.4),
                (Src::R2, Tgt::FilterDrive, 0.3),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.5),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::RightStickX, Tgt::Pitch, 0.17),
                (Src::RightStickY, Tgt::Vibrato, 1.0),
                (Src::LeftStickX, Tgt::DelayWet, 0.6),
                (Src::LeftStickY, Tgt::ReverbWet, 0.6),
                (Src::Touch1X, Tgt::DelayTime, 0.5),
                (Src::Touch1Y, Tgt::DelayFeedback, 0.5),
            ]),
            control_shapes: gyro_shapes(),
            octave_shift: true,
            pads: pads([36, 37, 38, 39, 0, 0, 0, 0], [S, S, S, S, Y, Y, Y, Y]),
            r2_trigger: TriggerProfile::Spring {
                start: 0.3,
                force: 0.4,
            },
            lightbar_rgb: [230, 150, 60],
            ..base.clone()
        },
        // 03 Continuous drone, touch + tilt performance.
        Preset {
            name: "03 · Gyro Theremin & Drone".into(),
            root_note: 45,
            scale: ScaleKind::PentatonicMinor,
            drone_note: Some(45),
            synth: SynthParams {
                wave_morph: 1.5,
                attack_s: 2.0,
                sustain: 0.9,
                release_s: 3.0,
                unison_detune_cents: 20.0,
                sub_level: 0.3,
                volume: 0.7,
                ..SynthParams::default()
            },
            filter: FilterParams {
                cutoff_hz: 900.0,
                resonance: 0.4,
                mode: FilterMode::BandPass,
                ..FilterParams::default()
            },
            fx: FxParams {
                delay_time_s: 0.5,
                delay_feedback: 0.55,
                delay_wet: 0.35,
                reverb_wet: 0.6,
                ..FxParams::default()
            },
            // Touch + tilt performance on top of the shared layout; L2 swells the reverb.
            mod_slots: slots(&[
                (Src::Touch1Y, Tgt::Pitch, 0.5),
                (Src::Touch1X, Tgt::FilterCutoff, 0.4),
                (Src::Touch2X, Tgt::DelayWet, 0.6),
                (Src::Touch2Y, Tgt::DelayFeedback, 0.3),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.7),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::GyroYaw, Tgt::ReverbSize, 0.6),
                (Src::L2, Tgt::ReverbWet, 0.6),
                (Src::R2, Tgt::Volume, 0.6),
                (Src::R2, Tgt::FilterCutoff, 0.4),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::RightStickX, Tgt::Pitch, 0.17),
                (Src::RightStickY, Tgt::Vibrato, 1.0),
                (Src::LeftStickX, Tgt::DelayWet, 0.5),
                (Src::LeftStickY, Tgt::ReverbWet, 0.5),
            ]),
            control_shapes: gyro_shapes(),
            octave_shift: true,
            pads: pads([57, 60, 62, 64, 67, 69, 72, 74], [Y; 8]),
            lightbar_rgb: [60, 160, 255],
            output_gain: 6.0,
            ..base.clone()
        },
        // 04 Full 8-pad sample kit, shake stutter + touch crush.
        Preset {
            name: "04 · Glitch Breakbeat Mangler".into(),
            root_note: 36,
            scale: ScaleKind::Chromatic,
            haptics: HapticMode::PadHits,
            filter: FilterParams {
                cutoff_hz: 14_000.0,
                resonance: 0.15,
                drive: 0.25,
                ..FilterParams::default()
            },
            fx: FxParams {
                delay_time_s: 0.12,
                delay_feedback: 0.55,
                delay_wet: 0.2,
                reverb_wet: 0.1,
                ..FxParams::default()
            },
            // Drum targets on the shared layout; shake stutter stays the signature.
            mod_slots: slots(&[
                (Src::Touch1X, Tgt::Bitcrush, 0.8),
                (Src::Touch1Y, Tgt::SamplerPitch, 0.6),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::Shake, Tgt::SamplerStart, 0.3),
                (Src::R2, Tgt::Bitcrush, 0.9),
                (Src::L2, Tgt::FilterCutoff, -0.9),
                (Src::GyroPitch, Tgt::SamplerPitch, 0.4),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::RightStickX, Tgt::SamplerPitch, 0.5),
                (Src::RightStickY, Tgt::Tape, 1.0),
                (Src::LeftStickX, Tgt::DelayWet, 0.6),
                (Src::LeftStickY, Tgt::ReverbWet, 0.6),
            ]),
            control_shapes: gyro_shapes(),
            pads: pads([36, 37, 38, 39, 40, 41, 42, 43], [S; 8]),
            r2_trigger: TriggerProfile::Detent {
                start: 0.55,
                end: 0.65,
                force: 0.9,
            },
            lightbar_rgb: [255, 40, 90],
            ..base.clone()
        },
        // 05 Hybrid: 909-style kit on face buttons, squelchy acid bass on the D-pad.
        Preset {
            name: "05 · Acid Mono + 909".into(),
            root_note: 36,
            scale: ScaleKind::Minor,
            haptics: HapticMode::SubBassFollower,
            synth: SynthParams {
                wave_morph: 0.0,
                unison_detune_cents: 3.0,
                sub_level: 0.2,
                attack_s: 0.003,
                decay_s: 0.15,
                sustain: 0.35,
                release_s: 0.12,
                volume: 0.8,
                ..SynthParams::default()
            },
            filter: FilterParams {
                cutoff_hz: 600.0,
                resonance: 0.8,
                drive: 0.5,
                mode: FilterMode::LowPass,
                slope_24db: true,
            },
            fx: FxParams {
                delay_time_s: 0.19,
                delay_feedback: 0.3,
                delay_wet: 0.15,
                reverb_wet: 0.1,
                ..FxParams::default()
            },
            // Keeps its stick filter; triggers, tilt, shake and touch follow the shared layout.
            mod_slots: slots(&[
                (Src::LeftStickX, Tgt::FilterCutoff, 0.9),
                (Src::LeftStickY, Tgt::FilterResonance, 0.2),
                (Src::RightStickX, Tgt::Pitch, 0.17),
                (Src::RightStickY, Tgt::FilterDrive, 0.4),
                (Src::L2, Tgt::FilterCutoff, 0.7),
                (Src::L2, Tgt::FilterDrive, 0.4),
                (Src::R2, Tgt::Volume, 0.6),
                (Src::R2, Tgt::FilterCutoff, 0.4),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.5),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::Touch1X, Tgt::DelayTime, 0.5),
                (Src::Touch1Y, Tgt::DelayFeedback, 0.5),
            ]),
            control_shapes: gyro_shapes(),
            octave_shift: true,
            pads: pads([36, 37, 38, 39, 36, 39, 41, 43], [S, S, S, S, Y, Y, Y, Y]),
            lightbar_rgb: [120, 255, 60],
            arp: pulsepad_core::ArpParams {
                enabled: true,
                bpm: 125.0,
                division: pulsepad_core::ArpDivision::Sixteenth,
                pattern: pulsepad_core::ArpPattern::Up,
                gate: 0.5,
                octaves: 1,
            },
            ..base.clone()
        },
        // 06 Full scale keyboard of 7th chords; L1/R1 shift octaves; breathing amber lightbar.
        Preset {
            name: "06 · Astral Poly Pad".into(),
            root_note: 57,
            scale: ScaleKind::Chord7th,
            octave_shift: true,
            synth: SynthParams {
                wave_morph: 1.2,
                attack_s: 0.8,
                decay_s: 0.5,
                sustain: 0.9,
                release_s: 2.5,
                unison_detune_cents: 18.0,
                sub_level: 0.15,
                volume: 0.7,
                ..SynthParams::default()
            },
            filter: FilterParams {
                cutoff_hz: 5500.0,
                resonance: 0.2,
                ..FilterParams::default()
            },
            fx: FxParams {
                delay_time_s: 0.45,
                delay_feedback: 0.4,
                delay_wet: 0.2,
                reverb_wet: 0.35,
                ..FxParams::default()
            },
            // Shared layout; L2 swells the reverb.
            mod_slots: slots(&[
                (Src::L2, Tgt::ReverbWet, 0.65),
                (Src::L2, Tgt::ReverbSize, 0.5),
                (Src::L2, Tgt::DelayWet, 0.4),
                (Src::L2, Tgt::FilterResonance, 0.5),
                (Src::R2, Tgt::Volume, 0.6),
                (Src::R2, Tgt::FilterCutoff, 0.4),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.5),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::RightStickX, Tgt::Pitch, 0.17),
                (Src::RightStickY, Tgt::Vibrato, 1.0),
                (Src::LeftStickX, Tgt::DelayWet, 1.0),
                (Src::LeftStickY, Tgt::ReverbWet, 1.0),
                // Touch X: more and longer echoes; Y: more repeats.
                (Src::Touch1X, Tgt::DelayWet, 0.9),
                (Src::Touch1X, Tgt::DelayTime, 0.3),
                (Src::Touch1Y, Tgt::DelayFeedback, 0.6),
            ]),
            control_shapes: gyro_shapes(),
            pads: pads([60, 62, 64, 65, 67, 69, 71, 72], [Y; 8]),
            l2_trigger: TriggerProfile::Spring {
                start: 0.15,
                force: 0.25,
            },
            r2_trigger: TriggerProfile::Spring {
                start: 0.15,
                force: 0.25,
            },
            lightbar_rgb: [255, 150, 20],
            lightbar_breathe: true,
            output_gain: 2.0,
            ..base.clone()
        },
        // 07 Internal audio muted: controller -> MIDI only.
        Preset {
            name: "07 · Pure DAW MIDI Bridge".into(),
            mute_internal_audio: true,
            root_note: 36,
            scale: ScaleKind::Chromatic,
            mod_slots: slots(&[
                (Src::RightStickX, Tgt::Pitch, 1.0),
                (Src::LeftStickY, Tgt::FilterCutoff, 1.0),
                (Src::LeftStickX, Tgt::FilterResonance, 1.0),
                (Src::L2, Tgt::Volume, 1.0),
                (Src::R2, Tgt::Bitcrush, 1.0),
                (Src::RightStickY, Tgt::FilterDrive, 1.0),
                (Src::Touch1X, Tgt::DelayWet, 1.0),
                (Src::Touch1Y, Tgt::ReverbWet, 1.0),
                (Src::Touch2X, Tgt::SamplerPitch, 1.0),
                (Src::Touch2Y, Tgt::SamplerStart, 1.0),
                (Src::GyroPitch, Tgt::DelayFeedback, 1.0),
                (Src::GyroRoll, Tgt::Pan, 1.0),
                (Src::GyroYaw, Tgt::DelayTime, 1.0),
                (Src::Shake, Tgt::Vibrato, 1.0),
            ]),
            pads: (0..PAD_COUNT).map(default_pad).collect(),
            lightbar_rgb: [0, 200, 255],
            ..base.clone()
        },
        // 08 Dusty lo-fi drums on all eight pads.
        Preset {
            name: "08 · Lo-Fi Kit".into(),
            root_note: 36,
            scale: ScaleKind::Chromatic,
            kit: KitKind::LoFi,
            haptics: HapticMode::PadHits,
            filter: FilterParams {
                cutoff_hz: 6_000.0,
                resonance: 0.1,
                drive: 0.15,
                ..FilterParams::default()
            },
            fx: FxParams {
                tape: 0.35,
                delay_time_s: 0.3,
                delay_feedback: 0.3,
                delay_wet: 0.1,
                reverb_wet: 0.15,
                ..FxParams::default()
            },
            // Drum targets on the shared layout; L2 warps the tape.
            mod_slots: slots(&[
                (Src::L2, Tgt::Tape, 0.65),
                (Src::R2, Tgt::Bitcrush, 0.8),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::Touch1X, Tgt::SamplerPitch, 0.6),
                (Src::Touch1Y, Tgt::SamplerStart, 0.4),
                (Src::GyroPitch, Tgt::SamplerPitch, 0.4),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::RightStickX, Tgt::SamplerPitch, 0.5),
                (Src::RightStickY, Tgt::SamplerStart, 0.5),
                (Src::LeftStickX, Tgt::DelayWet, 0.7),
                (Src::LeftStickY, Tgt::ReverbWet, 0.7),
            ]),
            control_shapes: gyro_shapes(),
            pads: pads([36, 37, 38, 39, 40, 41, 42, 43], [S; 8]),
            lightbar_rgb: [200, 120, 80],
            ..base.clone()
        },
        // 09 Electric-piano 9th chords with a dotted-eighth echo; the lo-fi set shares D.
        Preset {
            name: "09 · Lo-Fi Keys".into(),
            root_note: 50,
            scale: ScaleKind::Chord9th,
            octave_shift: true,
            synth: SynthParams {
                wave_morph: 2.6,
                attack_s: 0.02,
                decay_s: 0.8,
                sustain: 0.5,
                release_s: 1.0,
                sub_level: 0.0,
                unison_detune_cents: 5.0,
                volume: 0.7,
                ..SynthParams::default()
            },
            filter: FilterParams {
                cutoff_hz: 3_000.0,
                resonance: 0.15,
                drive: 0.15,
                ..FilterParams::default()
            },
            fx: FxParams {
                tape: 0.3,
                delay_sync: DelaySync::DottedEighth,
                delay_feedback: 0.35,
                delay_wet: 0.2,
                reverb_wet: 0.25,
                ..FxParams::default()
            },
            // Shared layout; L2 warps the tape. The echo is tempo-synced, so the touchpad
            // sets its amount and repeats instead of its time.
            mod_slots: slots(&[
                (Src::L2, Tgt::Tape, 0.7),
                (Src::R2, Tgt::Volume, 0.6),
                (Src::R2, Tgt::FilterCutoff, 0.4),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.5),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::RightStickX, Tgt::Pitch, 0.17),
                (Src::RightStickY, Tgt::Vibrato, 1.0),
                (Src::LeftStickX, Tgt::DelayWet, 0.6),
                (Src::LeftStickY, Tgt::ReverbWet, 0.6),
                (Src::Touch1X, Tgt::DelayWet, 0.7),
                (Src::Touch1Y, Tgt::DelayFeedback, 0.6),
            ]),
            control_shapes: gyro_shapes(),
            pads: pads([0; PAD_COUNT], [Y; 8]),
            lightbar_rgb: [240, 170, 90],
            ..base.clone()
        },
        // 10 Round sine bass with sub, D Dorian.
        Preset {
            name: "10 · Lo-Fi Bass".into(),
            root_note: 38,
            scale: ScaleKind::Dorian,
            octave_shift: true,
            synth: SynthParams {
                wave_morph: 2.0,
                attack_s: 0.005,
                decay_s: 0.3,
                sustain: 0.7,
                release_s: 0.15,
                sub_level: 0.5,
                unison_detune_cents: 0.0,
                volume: 0.55,
                ..SynthParams::default()
            },
            filter: FilterParams {
                cutoff_hz: 900.0,
                resonance: 0.2,
                drive: 0.5,
                ..FilterParams::default()
            },
            fx: FxParams {
                tape: 0.2,
                delay_time_s: 0.3,
                delay_feedback: 0.25,
                delay_wet: 0.08,
                reverb_wet: 0.08,
                ..FxParams::default()
            },
            // Shared layout; L2 opens the filter.
            mod_slots: slots(&[
                (Src::L2, Tgt::FilterCutoff, 1.0),
                (Src::R2, Tgt::Volume, 0.6),
                (Src::R2, Tgt::FilterCutoff, 0.4),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.5),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::RightStickX, Tgt::Pitch, 0.17),
                (Src::RightStickY, Tgt::Vibrato, 1.0),
                (Src::LeftStickX, Tgt::DelayWet, 1.0),
                (Src::LeftStickY, Tgt::ReverbWet, 1.0),
                (Src::Touch1X, Tgt::DelayTime, 0.5),
                (Src::Touch1Y, Tgt::DelayFeedback, 0.5),
            ]),
            control_shapes: gyro_shapes(),
            pads: pads([38, 40, 41, 43, 45, 47, 48, 50], [Y; 8]),
            lightbar_rgb: [180, 90, 40],
            ..base.clone()
        },
        // 11 Mellow pulse / sine lead, D Dorian; right stick up = vibrato.
        Preset {
            name: "11 · Lo-Fi Lead".into(),
            root_note: 62,
            scale: ScaleKind::Dorian,
            octave_shift: true,
            synth: SynthParams {
                wave_morph: 1.6,
                attack_s: 0.03,
                decay_s: 0.4,
                sustain: 0.6,
                release_s: 0.4,
                sub_level: 0.0,
                unison_detune_cents: 6.0,
                volume: 0.65,
                ..SynthParams::default()
            },
            filter: FilterParams {
                cutoff_hz: 2_500.0,
                resonance: 0.2,
                ..FilterParams::default()
            },
            fx: FxParams {
                tape: 0.15,
                delay_time_s: 0.35,
                delay_feedback: 0.35,
                delay_wet: 0.15,
                reverb_wet: 0.2,
                ..FxParams::default()
            },
            // Shared layout; L2 swells reverb and echo.
            mod_slots: slots(&[
                (Src::L2, Tgt::ReverbWet, 0.7),
                (Src::L2, Tgt::DelayWet, 0.4),
                (Src::R2, Tgt::Volume, 0.6),
                (Src::R2, Tgt::FilterCutoff, 0.4),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.5),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::RightStickX, Tgt::Pitch, 0.17),
                (Src::RightStickY, Tgt::Vibrato, 1.0),
                (Src::LeftStickX, Tgt::DelayWet, 0.7),
                (Src::LeftStickY, Tgt::ReverbWet, 0.7),
                // Touch X: more and longer echoes; Y: more repeats.
                (Src::Touch1X, Tgt::DelayWet, 0.8),
                (Src::Touch1X, Tgt::DelayTime, 0.3),
                (Src::Touch1Y, Tgt::DelayFeedback, 0.6),
            ]),
            control_shapes: gyro_shapes(),
            pads: pads([62, 64, 65, 67, 69, 71, 72, 74], [Y; 8]),
            lightbar_rgb: [255, 200, 120],
            ..base.clone()
        },
        // 12 FM electric piano in C Phrygian: face buttons C, Db, Eb, F; D-pad G, Ab, Bb, C.
        Preset {
            name: "12 · Right Place Keys".into(),
            root_note: 60,
            scale: ScaleKind::Phrygian,
            octave_shift: true,
            synth: SynthParams {
                wave_morph: 2.8,
                attack_s: 0.005,
                decay_s: 0.5,
                sustain: 0.4,
                release_s: 0.6,
                sub_level: 0.0,
                unison_detune_cents: 4.0,
                volume: 0.7,
                ..SynthParams::default()
            },
            filter: FilterParams {
                cutoff_hz: 4_000.0,
                resonance: 0.15,
                ..FilterParams::default()
            },
            fx: FxParams {
                tape: 0.15,
                delay_sync: DelaySync::Eighth,
                delay_feedback: 0.3,
                delay_wet: 0.12,
                reverb_wet: 0.2,
                ..FxParams::default()
            },
            // Shared layout; L2 warps the tape. Synced echo: touchpad = amount / repeats.
            mod_slots: slots(&[
                (Src::L2, Tgt::Tape, 0.8),
                (Src::R2, Tgt::Volume, 0.6),
                (Src::R2, Tgt::FilterCutoff, 0.4),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.5),
                (Src::GyroRoll, Tgt::Pan, 0.8),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::RightStickX, Tgt::Pitch, 0.17),
                (Src::RightStickY, Tgt::Vibrato, 1.0),
                (Src::LeftStickX, Tgt::DelayWet, 0.7),
                (Src::LeftStickY, Tgt::ReverbWet, 0.7),
                (Src::Touch1X, Tgt::DelayWet, 0.7),
                (Src::Touch1Y, Tgt::DelayFeedback, 0.6),
            ]),
            control_shapes: gyro_shapes(),
            pads: pads([60, 61, 63, 65, 67, 68, 70, 72], [Y; 8]),
            lightbar_rgb: [90, 200, 170],
            ..base
        },
    ]
}

/// User preset persistence (`.ron`, with `.json` also accepted on load).
pub struct PresetStore;

fn file_stem(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        let c = if c.is_ascii_alphanumeric() { c } else { '_' };
        if c == '_' && out.ends_with('_') {
            continue;
        }
        out.push(c);
    }
    let t = out.trim_matches('_');
    if t.is_empty() {
        "preset".into()
    } else {
        t.chars().take(64).collect()
    }
}

impl PresetStore {
    /// Write `<dir>/<sanitized name>.ron` (creating `dir`); returns the path.
    pub fn save_preset(preset: &Preset, dir: &Path) -> Result<PathBuf, io::Error> {
        fs::create_dir_all(dir)?;
        let text = ron::ser::to_string_pretty(preset, ron::ser::PrettyConfig::default())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
        let path = dir.join(format!("{}.ron", file_stem(&preset.name)));
        // Temporary name, then rename: a crash never leaves half a preset.
        let tmp = path.with_extension("ron.tmp");
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &path)?;
        Ok(path)
    }

    /// Load every readable `.ron` / `.json` preset in `dir`, sorted by file name. Corrupt,
    /// oversized or unreadable files are skipped; slot/pad counts are normalized.
    pub fn load_user_presets(dir: &Path) -> Vec<Preset> {
        let Ok(rd) = fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut paths: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && matches!(p.extension().and_then(|e| e.to_str()), Some("ron" | "json"))
            })
            .collect();
        paths.sort();
        let mut out = Vec::new();
        for p in paths {
            if fs::metadata(&p).map_or(true, |m| m.len() > MAX_PRESET_FILE_BYTES) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            let parsed: Option<Preset> = if p.extension().is_some_and(|e| e == "json") {
                serde_json::from_str(&text).ok()
            } else {
                ron::from_str(&text).ok()
            };
            if let Some(preset) = parsed {
                out.push(preset.normalized());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsepad_core::{ModSlot, ScaleKind, MOD_SLOT_COUNT, PAD_COUNT};
    use std::fs;
    use std::path::PathBuf;

    use crate::engine::AudioEngine;
    use crate::router::{MidiEvent, PAD_BUTTONS};
    use pulsepad_core::ControllerSnapshot;

    /// An analog control the audibility test moves from rest to full travel.
    #[derive(Copy, Clone, Debug, PartialEq)]
    pub(crate) enum Probe {
        L2,
        R2,
        LeftStick,
        RightStick,
        GyroPitch,
        GyroRoll,
        Shake,
        Touchpad,
    }

    const PROBES: [Probe; 8] = [
        Probe::L2,
        Probe::R2,
        Probe::LeftStick,
        Probe::RightStick,
        Probe::GyroPitch,
        Probe::GyroRoll,
        Probe::Shake,
        Probe::Touchpad,
    ];

    /// (preset name, control, reason) pairs that may stay inaudible.
    const EXEMPT: &[(&str, Probe, &str)] = &[];

    const SR: f32 = 48_000.0;
    const BLOCK: usize = 256;
    const RENDER_S: f32 = 1.5;
    /// Skip the first part of each render (smoothing ramps, attacks).
    const SKIP_S: f32 = 0.25;

    fn moved(probe: Probe, s: &mut ControllerSnapshot) {
        match probe {
            Probe::L2 => s.l2 = 1.0,
            Probe::R2 => s.r2 = 1.0,
            Probe::LeftStick => (s.lx, s.ly) = (1.0, 1.0),
            Probe::RightStick => (s.rx, s.ry) = (1.0, 1.0),
            Probe::GyroPitch => s.imu.pitch = 0.8,
            Probe::GyroRoll => s.imu.roll = 0.8,
            Probe::Shake => s.imu.shake = 1.0,
            Probe::Touchpad => {
                s.touch[0].active = true;
                s.touch[0].x = 0.9;
                s.touch[0].y = 0.1;
            }
        }
    }

    struct Render {
        l: Vec<f32>,
        r: Vec<f32>,
        midi: Vec<MidiEvent>,
    }

    /// 1.5 s of `preset` with pads 0 and 4 held, the control at rest or at full travel.
    fn render(preset: &Preset, probe: Option<Probe>) -> Render {
        let (tx, _rx) = rtrb::RingBuffer::new(1 << 16);
        let mut e = AudioEngine::new(SR, tx);
        e.load_preset(preset.clone());
        let mut s = ControllerSnapshot {
            connected: true,
            ..Default::default()
        };
        s.set_button(PAD_BUTTONS[0], true);
        s.set_button(PAD_BUTTONS[4], true);
        if let Some(p) = probe {
            moved(p, &mut s);
        }
        let (mut l, mut r) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
        let mut midi = vec![MidiEvent::AllNotesOff { ch: 0 }; 256];
        let mut out = Render {
            l: Vec::new(),
            r: Vec::new(),
            midi: Vec::new(),
        };
        for _ in 0..(RENDER_S * SR) as usize / BLOCK {
            let t = e.process_block(&s, &mut l, &mut r, &mut midi);
            out.l.extend_from_slice(&l);
            out.r.extend_from_slice(&r);
            out.midi.extend_from_slice(&midi[..t.midi_count]);
        }
        out
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    fn db(a: f32, b: f32) -> f32 {
        20.0 * (a.max(1e-9) / b.max(1e-9)).log10()
    }

    /// RMS frequency estimate: rms(diff) / rms(x) (tracks the spectral centroid).
    fn brightness(x: &[f32]) -> f32 {
        let d: Vec<f32> = x.windows(2).map(|w| w[1] - w[0]).collect();
        rms(&d) / rms(x).max(1e-9)
    }

    fn crossings(x: &[f32]) -> f32 {
        x.windows(2)
            .filter(|w| (w[0] < 0.0) != (w[1] < 0.0))
            .count() as f32
    }

    /// RMS per 10 ms frame.
    fn envelope(x: &[f32]) -> Vec<f32> {
        x.chunks(480).map(rms).collect()
    }

    fn correlation(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len()) as f32;
        let (ma, mb) = (a.iter().sum::<f32>() / n, b.iter().sum::<f32>() / n);
        let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(b) {
            ab += (x - ma) * (y - mb);
            aa += (x - ma) * (x - ma);
            bb += (y - mb) * (y - mb);
        }
        if aa < 1e-12 || bb < 1e-12 {
            return if aa < 1e-12 && bb < 1e-12 { 1.0 } else { 0.0 };
        }
        ab / (aa * bb).sqrt()
    }

    /// How clearly `probe` changes the sound: >= 1.0 is audible. Takes the largest of level
    /// (3 dB), brightness (20 %), pitch (30 cents), balance (3 dB) and envelope (0.2 drop in
    /// correlation).
    pub(crate) fn audible_score(preset: &Preset, probe: Probe) -> f32 {
        let a = render(preset, None);
        let b = render(preset, Some(probe));
        let k = (SKIP_S * SR) as usize;
        let mono = |r: &Render| -> Vec<f32> {
            r.l[k..]
                .iter()
                .zip(&r.r[k..])
                .map(|(l, r)| 0.5 * (l + r))
                .collect()
        };
        let (ma, mb) = (mono(&a), mono(&b));
        let level = db(rms(&mb), rms(&ma)).abs() / 3.0;
        let bright = ((brightness(&mb) / brightness(&ma).max(1e-9)) - 1.0).abs() * 100.0 / 20.0;
        let pitch =
            (1200.0 * (crossings(&mb).max(1.0) / crossings(&ma).max(1.0)).log2()).abs() / 30.0;
        let bal = |r: &Render| db(rms(&r.l[k..]), rms(&r.r[k..]));
        let balance = (bal(&b) - bal(&a)).abs() / 3.0;
        let env = (1.0 - correlation(&envelope(&ma), &envelope(&mb))).max(0.0) / 0.2;
        level.max(bright).max(pitch).max(balance).max(env)
    }

    /// The 7-bit value a CC (or pitch bend, key -1) holds before anything is sent (README,
    /// "MIDI output"): centred targets 64, volume 100, the rest 0.
    fn midi_rest(key: i32) -> f32 {
        match key {
            -1 => 63.5,
            10 | 71 | 74 => 64.0,
            7 => 100.0,
            _ => 0.0,
        }
    }

    /// Largest change (7-bit steps) of any CC or pitch bend while the control moves.
    fn midi_change(preset: &Preset, probe: Probe) -> f32 {
        let r = render(preset, Some(probe));
        let mut span: std::collections::HashMap<i32, (f32, f32)> = Default::default();
        for e in &r.midi {
            let (key, v) = match *e {
                MidiEvent::ControlChange { cc, value, .. } => (cc as i32, value * 127.0),
                MidiEvent::PitchBend { value, .. } => (-1, (value + 1.0) * 63.5),
                _ => continue,
            };
            let rest = midi_rest(key);
            let s = span.entry(key).or_insert((rest, rest));
            *s = (s.0.min(v), s.1.max(v));
        }
        span.values().fold(0.0, |m, (lo, hi)| m.max(hi - lo))
    }

    fn by_name(prefix: &str) -> Preset {
        factory_presets()
            .into_iter()
            .find(|p| p.name.starts_with(prefix))
            .unwrap_or_else(|| panic!("no preset {prefix}"))
    }

    #[test]
    fn lofi_presets_share_a_key() {
        let (keys, bass, lead) = (by_name("09"), by_name("10"), by_name("11"));
        assert_eq!(keys.root_note % 12, bass.root_note % 12);
        assert_eq!(lead.root_note % 12, bass.root_note % 12);
        assert!(bass.root_note + 12 <= lead.root_note);
    }

    #[test]
    fn lofi_kit_uses_the_lofi_kit_on_all_pads() {
        let p = by_name("08");
        assert_eq!(p.kit, pulsepad_core::KitKind::LoFi);
        assert_eq!(p.pads.len(), PAD_COUNT);
        assert!(p.pads.iter().all(|c| c.role == PadRole::Sampler));
        assert!(p.fx.tape > 0.0);
    }

    #[test]
    fn right_place_keys_plays_c_phrygian() {
        use crate::scale::QuantScale;
        let p = by_name("12");
        let q = QuantScale::from(p.scale);
        let notes: std::collections::BTreeSet<u8> = p
            .pads
            .iter()
            .map(|c| q.snap(p.root_note, c.midi_note))
            .collect();
        assert_eq!(
            notes.into_iter().collect::<Vec<_>>(),
            [60, 61, 63, 65, 67, 68, 70, 72]
        );
        assert!(p.synth.wave_morph >= 2.5, "FM electric piano");
        assert!(p.octave_shift);
    }

    #[test]
    fn every_analog_control_is_audible_in_every_factory_preset() {
        let dead: Vec<String> = std::thread::scope(|sc| {
            let jobs: Vec<_> = factory_presets()
                .into_iter()
                .map(|p| {
                    sc.spawn(move || {
                        let mut dead = Vec::new();
                        for probe in PROBES {
                            if EXEMPT.iter().any(|(n, c, _)| *n == p.name && *c == probe) {
                                continue;
                            }
                            if p.mute_internal_audio {
                                let m = midi_change(&p, probe);
                                if m < 16.0 {
                                    dead.push(format!("{} / {probe:?}: MIDI span {m:.1}", p.name));
                                }
                            } else {
                                let sc = audible_score(&p, probe);
                                if sc < 1.0 {
                                    dead.push(format!("{} / {probe:?}: score {sc:.2}", p.name));
                                }
                            }
                        }
                        dead
                    })
                })
                .collect();
            jobs.into_iter().flat_map(|j| j.join().unwrap()).collect()
        });
        assert!(dead.is_empty(), "dead controls:\n{}", dead.join("\n"));
    }

    fn tmp(name: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-tmp")
            .join(name);
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn factory_presets_contain_7_distinct_presets_and_preset_07_is_silent_midi_bridge() {
        let presets = factory_presets();
        assert_eq!(presets.len(), 12);
        assert!(presets[6].name.contains("MIDI Bridge"));
        assert!(presets[6].mute_internal_audio);
        assert!(presets
            .iter()
            .enumerate()
            .all(|(i, p)| i == 6 || !p.mute_internal_audio));
    }

    #[test]
    fn factory_presets_are_named_per_spec_valid_and_ron_round_trip() {
        let presets = factory_presets();
        let names: Vec<&str> = presets.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "01 · Obsidian Reese + Foley",
                "02 · Warm Lo-Fi Chords + Kit",
                "03 · Gyro Theremin & Drone",
                "04 · Glitch Breakbeat Mangler",
                "05 · Acid Mono + 909",
                "06 · Astral Poly Pad",
                "07 · Pure DAW MIDI Bridge",
                "08 · Lo-Fi Kit",
                "09 · Lo-Fi Keys",
                "10 · Lo-Fi Bass",
                "11 · Lo-Fi Lead",
                "12 · Right Place Keys",
            ]
        );
        for (i, p) in presets.iter().enumerate() {
            assert!(p.name.starts_with(&format!("{:02} · ", i + 1)));
            assert!(p.has_valid_lengths(), "{}", p.name);
            let s = ron::to_string(p).unwrap();
            assert_eq!(&ron::from_str::<Preset>(&s).unwrap(), p, "{}", p.name);
            assert!(
                p.mod_slots.iter().any(|m: &ModSlot| m.enabled),
                "{}",
                p.name
            );
        }
        for i in 0..presets.len() {
            for j in i + 1..presets.len() {
                assert_ne!(presets[i], presets[j]);
            }
        }
        // spec: 02 / 06 use chords; 06 lightbar breathes amber; 03 drones; 05 rumble follows sub
        assert!(presets[1].scale.is_chord() && presets[5].scale.is_chord());
        assert_eq!(presets[1].scale, ScaleKind::Chord9th);
        assert!(presets[5].lightbar_breathe);
        assert!(presets[2].drone_note.is_some());
        assert_eq!(
            presets[4].haptics,
            pulsepad_core::HapticMode::SubBassFollower
        );
    }

    #[test]
    fn store_saves_ron_and_loads_back() {
        let dir = tmp("store_roundtrip");
        let mut p = Preset::default();
        p.name = "My / Odd: Name ·".into();
        let path = PresetStore::save_preset(&p, &dir).unwrap();
        assert_eq!(path.extension().unwrap(), "ron");
        assert!(path.starts_with(&dir));
        let loaded = PresetStore::load_user_presets(&dir);
        assert_eq!(loaded, vec![p]);
    }

    #[test]
    fn store_skips_corrupt_and_normalizes_wrong_lengths() {
        let dir = tmp("store_corrupt");
        fs::write(dir.join("bad.ron"), "(((not ron").unwrap();
        fs::write(dir.join("empty.ron"), "").unwrap();
        fs::write(dir.join("notes.txt"), "ignore me").unwrap();
        let mut short = Preset {
            name: "short".into(),
            ..Preset::default()
        };
        short.mod_slots.truncate(2);
        short.pads.truncate(3);
        fs::write(dir.join("short.ron"), ron::to_string(&short).unwrap()).unwrap();
        let mut long = Preset {
            name: "long".into(),
            ..Preset::default()
        };
        long.mod_slots.resize(40, ModSlot::default());
        long.pads.resize(30, long.pads[0].clone());
        fs::write(dir.join("long.ron"), ron::to_string(&long).unwrap()).unwrap();
        let loaded = PresetStore::load_user_presets(&dir);
        assert_eq!(loaded.len(), 2);
        for p in &loaded {
            assert_eq!(p.mod_slots.len(), MOD_SLOT_COUNT);
            assert_eq!(p.pads.len(), PAD_COUNT);
        }
        assert!(PresetStore::load_user_presets(&dir.join("missing")).is_empty());
    }
}
