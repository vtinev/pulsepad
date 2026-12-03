//! Pure UI -> engine translation: [`ParamChange`] applied to a [`Preset`].
use crate::state::ParamChange;
use pulsepad_core::{ControlId, ControlShape, Preset, MOD_SLOT_COUNT, PAD_COUNT};

fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        lo
    }
}

/// The stored response of `control`, created with defaults if missing.
fn shape_mut(p: &mut Preset, control: ControlId) -> &mut ControlShape {
    let i = match p.control_shapes.iter().rposition(|(c, _)| *c == control) {
        Some(i) => i,
        None => {
            p.control_shapes.push((control, ControlShape::default()));
            p.control_shapes.len() - 1
        }
    };
    &mut p.control_shapes[i].1
}

/// Apply one UI edit to `p`. Returns `true` when the preset changed and must be re-sent to the
/// engine.
///
/// Indices out of range are ignored.
pub fn apply_param(p: &mut Preset, change: &ParamChange) -> bool {
    use ParamChange as C;
    let before = p.clone();
    match change {
        C::Scale(s) => p.scale = *s,
        C::RootNote(n) => p.root_note = (*n).min(127),
        C::QuantizeLatch(b) => p.latch = *b,
        C::ArpEnabled(b) => p.arp.enabled = *b,
        C::ArpBpm(v) => p.arp.bpm = clamp(*v, 40.0, 300.0),
        C::ArpDivision(d) => p.arp.division = *d,
        C::ArpPattern(pt) => p.arp.pattern = *pt,
        C::ArpGate(v) => p.arp.gate = clamp(*v, 0.1, 0.95),
        C::ArpOctaves(n) => p.arp.octaves = (*n).clamp(1, 3),
        C::WaveMorph(v) => p.synth.wave_morph = clamp(*v, 0.0, 3.0),
        C::UnisonDetune(v) => p.synth.unison_detune_cents = clamp(*v, 0.0, 50.0),
        C::Attack(v) => p.synth.attack_s = clamp(*v, 0.001, 2.0),
        C::Release(v) => p.synth.release_s = clamp(*v, 0.01, 5.0),
        C::Decay(v) => p.synth.decay_s = clamp(*v, 0.0, 2.0),
        C::Sustain(v) => p.synth.sustain = clamp(*v, 0.0, 1.0),
        C::SubLevel(v) => p.synth.sub_level = clamp(*v, 0.0, 1.0),
        C::FilterCutoff(v) => p.filter.cutoff_hz = clamp(*v, 20.0, 20_000.0),
        C::FilterResonance(v) => p.filter.resonance = clamp(*v, 0.0, 1.0),
        C::FilterDrive(v) => p.filter.drive = clamp(*v, 0.0, 1.0),
        C::FilterSlope24(b) => p.filter.slope_24db = *b,
        C::SamplerStart(v) => p.sampler.start = clamp(*v, 0.0, 1.0),
        C::SamplerPitch(v) => p.sampler.pitch_semitones = clamp(*v, -12.0, 12.0),
        C::SamplerPunch(v) => p.sampler.punch = clamp(*v, 0.0, 1.0),
        C::SamplerBalance(v) => p.sampler.balance = clamp(*v, -1.0, 1.0),
        C::BitcrushBits(v) => p.fx.bitcrush_bits = clamp(*v, 1.0, 16.0),
        C::BitcrushRate(v) => p.fx.bitcrush_rate = clamp(*v, 0.01, 1.0),
        C::DelayTime(v) => p.fx.delay_time_s = clamp(*v, 0.0, 2.0),
        C::DelayWet(v) => p.fx.delay_wet = clamp(*v, 0.0, 1.0),
        C::ReverbWet(v) => p.fx.reverb_wet = clamp(*v, 0.0, 1.0),
        C::ReverbSize(v) => p.fx.reverb_size = clamp(*v, 0.0, 1.0),
        C::Tape(v) => p.fx.tape = clamp(*v, 0.0, 1.0),
        C::Haptics(h) => p.haptics = *h,
        C::ModEnabled { slot, enabled } => match p.mod_slots.get_mut(*slot) {
            Some(s) if *slot < MOD_SLOT_COUNT => s.enabled = *enabled,
            _ => return false,
        },
        C::ModDepth { slot, depth } => match p.mod_slots.get_mut(*slot) {
            Some(s) => s.depth = clamp(*depth, -1.0, 1.0),
            None => return false,
        },
        C::ModSource { slot, source } => match p.mod_slots.get_mut(*slot) {
            Some(s) => s.source = *source,
            None => return false,
        },
        C::ModTarget { slot, target } => match p.mod_slots.get_mut(*slot) {
            Some(s) => s.target = *target,
            None => return false,
        },
        C::PadCurve { pad, curve } => match p.pads.get_mut(*pad) {
            Some(c) if *pad < PAD_COUNT => c.curve = *curve,
            _ => return false,
        },
        C::PadNote { pad, note } => match p.pads.get_mut(*pad) {
            Some(c) => c.midi_note = (*note).min(127),
            None => return false,
        },
        C::ControlCurve { control, curve } => shape_mut(p, *control).curve = *curve,
        C::ControlDeadzone { control, value } => {
            shape_mut(p, *control).deadzone = clamp(*value, 0.0, 0.5)
        }
        C::ControlSmoothingMs { control, ms } => {
            shape_mut(p, *control).smoothing_ms = clamp(*ms, 0.0, 200.0)
        }
        C::TriggerProfile { left, profile } => {
            if *left {
                p.l2_trigger = *profile;
            } else {
                p.r2_trigger = *profile;
            }
        }
    }
    *p != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsepad_core::{ControlId, CurveKind, HapticMode, ModSource, ScaleKind};

    #[test]
    fn applies_values_clamped_and_reports_change() {
        let mut p = Preset::default();
        assert!(apply_param(&mut p, &ParamChange::FilterCutoff(1234.0)));
        assert_eq!(p.filter.cutoff_hz, 1234.0);
        assert!(
            !apply_param(&mut p, &ParamChange::FilterCutoff(1234.0)),
            "no-op is not a change"
        );
        assert!(apply_param(&mut p, &ParamChange::FilterCutoff(1e9)));
        assert_eq!(p.filter.cutoff_hz, 20_000.0);
        assert!(apply_param(&mut p, &ParamChange::Attack(f32::NAN)));
        assert_eq!(p.synth.attack_s, 0.001);
        assert!(apply_param(&mut p, &ParamChange::RootNote(200)));
        assert_eq!(p.root_note, 127);
        assert!(apply_param(&mut p, &ParamChange::Scale(ScaleKind::Minor)));
        assert!(apply_param(
            &mut p,
            &ParamChange::Haptics(HapticMode::PadHits)
        ));
        assert!(apply_param(&mut p, &ParamChange::ReverbWet(0.9)));
        assert_eq!(p.fx.reverb_wet, 0.9);
    }

    #[test]
    fn mod_slots_pads_and_triggers() {
        let mut p = Preset::default();
        assert!(apply_param(
            &mut p,
            &ParamChange::ModEnabled {
                slot: 3,
                enabled: true
            }
        ));
        assert!(p.mod_slots[3].enabled);
        assert!(apply_param(
            &mut p,
            &ParamChange::ModDepth {
                slot: 3,
                depth: -5.0
            }
        ));
        assert_eq!(p.mod_slots[3].depth, -1.0);
        assert!(apply_param(
            &mut p,
            &ParamChange::ModSource {
                slot: 3,
                source: ModSource::Shake
            }
        ));
        assert!(apply_param(
            &mut p,
            &ParamChange::PadCurve {
                pad: 7,
                curve: CurveKind::Exp
            }
        ));
        assert_eq!(p.pads[7].curve, CurveKind::Exp);
        assert!(apply_param(
            &mut p,
            &ParamChange::PadNote { pad: 0, note: 99 }
        ));
        assert_eq!(p.pads[0].midi_note, 99);
        let prof = pulsepad_core::TriggerProfile::Spring {
            start: 0.2,
            force: 0.5,
        };
        assert!(apply_param(
            &mut p,
            &ParamChange::TriggerProfile {
                left: false,
                profile: prof
            }
        ));
        assert_eq!(p.r2_trigger, prof);
        // out-of-range indices are ignored, never panic
        assert!(!apply_param(
            &mut p,
            &ParamChange::ModEnabled {
                slot: 99,
                enabled: true
            }
        ));
        assert!(!apply_param(
            &mut p,
            &ParamChange::PadCurve {
                pad: 99,
                curve: CurveKind::Log
            }
        ));
    }

    #[test]
    fn unbacked_params_do_not_touch_the_preset() {
        let mut p = Preset::default();
        let before = p.clone();
        assert!(apply_param(&mut p, &ParamChange::QuantizeLatch(true)));
        assert!(p.latch);
        assert!(apply_param(&mut p, &ParamChange::ArpOctaves(9)));
        assert_eq!(p.arp.octaves, 3);
        assert!(apply_param(&mut p, &ParamChange::ArpBpm(f32::NAN)));
        assert_eq!(p.arp.bpm, 40.0);
        assert_ne!(p, before);
    }

    #[test]
    fn control_shape_changes_update_the_preset() {
        let mut p = Preset::default();
        let c = ControlId::L2;
        assert!(apply_param(
            &mut p,
            &ParamChange::ControlCurve {
                control: c,
                curve: CurveKind::Exp
            }
        ));
        assert!(apply_param(
            &mut p,
            &ParamChange::ControlDeadzone {
                control: c,
                value: 0.9
            }
        ));
        assert!(apply_param(
            &mut p,
            &ParamChange::ControlSmoothingMs {
                control: c,
                ms: 50.0
            }
        ));
        assert_eq!(p.control_shapes.len(), 1);
        let sh = p.shape_for(c);
        assert_eq!(sh.curve, CurveKind::Exp);
        assert_eq!(sh.deadzone, 0.5);
        assert_eq!(sh.smoothing_ms, 50.0);
        assert!(!apply_param(
            &mut p,
            &ParamChange::ControlSmoothingMs {
                control: c,
                ms: 50.0
            }
        ));
    }
}
