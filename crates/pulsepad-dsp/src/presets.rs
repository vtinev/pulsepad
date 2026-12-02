//! Seven curated factory presets and the user-preset store (`.ron` files).
use pulsepad_core::{
    default_pad, CurveKind, FilterMode, FilterParams, FxParams, HapticMode, ModSlot, ModSource,
    ModTarget, PadConfig, PadRole, Preset, ScaleKind, SynthParams, TriggerProfile, MOD_SLOT_COUNT,
    PAD_COUNT,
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

const S: PadRole = PadRole::Sampler;
const Y: PadRole = PadRole::Synth;

/// The 7 bundled presets, in spec order (`01` ..`07`).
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
            mod_slots: slots(&[
                (Src::L2, Tgt::FilterCutoff, 0.9),
                (Src::Touch1X, Tgt::DelayFeedback, 0.6),
                (Src::Touch1Y, Tgt::DelayTime, 0.5),
                (Src::GyroPitch, Tgt::ReverbWet, 0.7),
            ]),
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
            mod_slots: slots(&[
                (Src::R2, Tgt::FilterDrive, 0.6),
                (Src::R2, Tgt::Bitcrush, 0.25),
                (Src::GyroRoll, Tgt::Pan, 0.8),
            ]),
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
            mod_slots: slots(&[
                (Src::Touch1Y, Tgt::Pitch, 0.5),
                (Src::Touch1X, Tgt::FilterCutoff, 0.4),
                (Src::Touch2X, Tgt::DelayWet, 0.6),
                (Src::Touch2Y, Tgt::DelayFeedback, 0.3),
                (Src::GyroPitch, Tgt::FilterCutoff, 0.7),
                (Src::GyroRoll, Tgt::ReverbSize, 0.6),
                (Src::GyroYaw, Tgt::Pan, 0.5),
            ]),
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
            mod_slots: slots(&[
                (Src::Touch1X, Tgt::Bitcrush, 0.8),
                (Src::Touch1Y, Tgt::SamplerPitch, 0.6),
                (Src::Shake, Tgt::Stutter, 1.0),
                (Src::Shake, Tgt::SamplerStart, 0.3),
                (Src::R2, Tgt::Bitcrush, 0.9),
            ]),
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
            mod_slots: slots(&[
                (Src::LeftStickX, Tgt::FilterCutoff, 0.9),
                (Src::LeftStickY, Tgt::FilterResonance, 0.2),
                (Src::RightStickX, Tgt::Pitch, 0.1),
                (Src::RightStickY, Tgt::FilterDrive, 0.4),
            ]),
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
                reverb_wet: 0.55,
                ..FxParams::default()
            },
            mod_slots: slots(&[
                (Src::L2, Tgt::Volume, 0.5),
                (Src::R2, Tgt::ReverbWet, 0.4),
                (Src::R2, Tgt::DelayWet, 0.3),
                (Src::GyroRoll, Tgt::Pan, 0.4),
            ]),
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
                (Src::Shake, Tgt::Volume, 1.0),
            ]),
            pads: (0..PAD_COUNT).map(default_pad).collect(),
            lightbar_rgb: [0, 200, 255],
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
        assert_eq!(presets.len(), 7);
        assert!(presets[6].name.contains("MIDI Bridge"));
        assert!(presets[6].mute_internal_audio);
        assert!(presets[..6].iter().all(|p| !p.mute_internal_audio));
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
            ]
        );
        for (i, p) in presets.iter().enumerate() {
            assert!(p.name.starts_with(&format!("0{} · ", i + 1)));
            assert!(p.has_valid_lengths(), "{}", p.name);
            let s = ron::to_string(p).unwrap();
            assert_eq!(&ron::from_str::<Preset>(&s).unwrap(), p, "{}", p.name);
            assert!(
                p.mod_slots.iter().any(|m: &ModSlot| m.enabled),
                "{}",
                p.name
            );
        }
        for i in 0..7 {
            for j in i + 1..7 {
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
