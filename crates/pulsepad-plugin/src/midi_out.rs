//! Engine [`MidiEvent`] -> host [`NoteEvent`] translation (pure, allocation-free).
//!
//! Value ranges: engine CC / pressure / velocity are `0..=1`, engine pitch bend is `-1..=1`
//! (nice-plug: `0..=1`, centre `0.5`). `AllNotesOff` becomes CC 123.
//!
//! Note ids: every note event carries `voice_id = Some(note_id(ch, note))`. The id is a pure
//! function of `(channel, key)`, so a `NoteExpression` can be matched to its `NoteOn`/`NoteOff`
//! without any state; this is sound because the engine ref-counts notes (a key is never
//! sounding twice on one channel) and sends balanced NoteOn/NoteOff pairs.
//!
//! `NoteExpression` kinds -> CLAP expressions: `Volume` -> `PolyVolume` (linear gain, `0..=1`),
//! `Pan` -> `PolyPan` (`-1..=1` mapped to nice-plug's `0..=1`), `Tuning` -> `PolyTuning`
//! (engine `-1..=1` = +-[`TUNING_RANGE_SEMITONES`]), `Vibrato`/`Expression`/`Brightness`/
//! `Pressure` -> the same-named `Poly*` event (`0..=1`).
use nice_plug::prelude::NoteEvent;
use pulsepad_dsp::{MidiEvent, NoteExprKind};

/// Pitch range represented by an engine `Tuning` value of +-1 (the MIDI default bend range).
pub const TUNING_RANGE_SEMITONES: f32 = 2.0;

pub fn note_id(ch: u8, note: u8) -> i32 {
    ((ch & 15) as i32) << 8 | (note & 127) as i32
}

fn unit(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn bipolar(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Translate one engine event at sample offset `timing` within the block.
pub fn to_note_event(ev: &MidiEvent, timing: u32) -> NoteEvent<()> {
    match *ev {
        MidiEvent::NoteOn { ch, note, vel } => NoteEvent::NoteOn {
            timing,
            voice_id: Some(note_id(ch, note)),
            channel: ch & 15,
            note: note & 127,
            velocity: unit(vel),
        },
        MidiEvent::NoteOff { ch, note } => NoteEvent::NoteOff {
            timing,
            voice_id: Some(note_id(ch, note)),
            channel: ch & 15,
            note: note & 127,
            velocity: 0.0,
        },
        MidiEvent::ControlChange { ch, cc, value } => NoteEvent::MidiCC {
            timing,
            channel: ch & 15,
            cc: cc & 127,
            value: unit(value),
        },
        MidiEvent::PitchBend { ch, value } => NoteEvent::MidiPitchBend {
            timing,
            channel: ch & 15,
            value: (bipolar(value) + 1.0) * 0.5,
        },
        MidiEvent::AllNotesOff { ch } => NoteEvent::MidiCC {
            timing,
            channel: ch & 15,
            cc: 123,
            value: 0.0,
        },
        MidiEvent::ChannelPressure { ch, value } => NoteEvent::MidiChannelPressure {
            timing,
            channel: ch & 15,
            pressure: unit(value),
        },
        MidiEvent::NoteExpression {
            ch,
            note,
            kind,
            value,
        } => {
            let (voice_id, channel, note) = (Some(note_id(ch, note)), ch & 15, note & 127);
            match kind {
                NoteExprKind::Volume => NoteEvent::PolyVolume {
                    timing,
                    voice_id,
                    channel,
                    note,
                    gain: unit(value),
                },
                NoteExprKind::Pan => NoteEvent::PolyPan {
                    timing,
                    voice_id,
                    channel,
                    note,
                    pan: (bipolar(value) + 1.0) * 0.5,
                },
                NoteExprKind::Tuning => NoteEvent::PolyTuning {
                    timing,
                    voice_id,
                    channel,
                    note,
                    tuning: bipolar(value) * TUNING_RANGE_SEMITONES,
                },
                NoteExprKind::Vibrato => NoteEvent::PolyVibrato {
                    timing,
                    voice_id,
                    channel,
                    note,
                    vibrato: unit(value),
                },
                NoteExprKind::Expression => NoteEvent::PolyExpression {
                    timing,
                    voice_id,
                    channel,
                    note,
                    expression: unit(value),
                },
                NoteExprKind::Brightness => NoteEvent::PolyBrightness {
                    timing,
                    voice_id,
                    channel,
                    note,
                    brightness: unit(value),
                },
                NoteExprKind::Pressure => NoteEvent::PolyPressure {
                    timing,
                    voice_id,
                    channel,
                    note,
                    pressure: unit(value),
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_ccs_and_bend_map_with_timing_and_ids() {
        assert_eq!(
            to_note_event(
                &MidiEvent::NoteOn {
                    ch: 2,
                    note: 60,
                    vel: 0.5
                },
                7
            ),
            NoteEvent::NoteOn {
                timing: 7,
                voice_id: Some(0x23C),
                channel: 2,
                note: 60,
                velocity: 0.5
            }
        );
        assert!(matches!(
            to_note_event(&MidiEvent::NoteOff { ch: 2, note: 60 }, 8),
            NoteEvent::NoteOff {
                timing: 8,
                voice_id: Some(0x23C),
                channel: 2,
                note: 60,
                ..
            }
        ));
        assert!(matches!(
            to_note_event(&MidiEvent::ControlChange { ch: 0, cc: 74, value: 2.0 }, 0),
            NoteEvent::MidiCC { cc: 74, value, .. } if value == 1.0
        ));
        assert!(matches!(
            to_note_event(&MidiEvent::PitchBend { ch: 0, value: -1.0 }, 0),
            NoteEvent::MidiPitchBend { value, .. } if value == 0.0
        ));
        assert!(matches!(
            to_note_event(&MidiEvent::PitchBend { ch: 0, value: 0.0 }, 0),
            NoteEvent::MidiPitchBend { value, .. } if value == 0.5
        ));
        assert!(matches!(
            to_note_event(&MidiEvent::ChannelPressure { ch: 1, value: 0.25 }, 3),
            NoteEvent::MidiChannelPressure { timing: 3, channel: 1, pressure, .. } if pressure == 0.25
        ));
    }

    #[test]
    fn all_notes_off_is_cc123_and_nan_is_sanitised() {
        assert!(matches!(
            to_note_event(&MidiEvent::AllNotesOff { ch: 9 }, 1),
            NoteEvent::MidiCC { channel: 9, cc: 123, value, .. } if value == 0.0
        ));
        assert!(matches!(
            to_note_event(&MidiEvent::NoteOn { ch: 0, note: 1, vel: f32::NAN }, 0),
            NoteEvent::NoteOn { velocity, .. } if velocity == 0.0
        ));
    }

    #[test]
    fn note_expressions_map_to_clap_poly_events_with_the_note_id() {
        let ne = |kind, value| {
            to_note_event(
                &MidiEvent::NoteExpression {
                    ch: 1,
                    note: 64,
                    kind,
                    value,
                },
                5,
            )
        };
        let id = Some(note_id(1, 64));
        assert_eq!(
            ne(NoteExprKind::Volume, 0.5),
            NoteEvent::PolyVolume {
                timing: 5,
                voice_id: id,
                channel: 1,
                note: 64,
                gain: 0.5
            }
        );
        assert_eq!(
            ne(NoteExprKind::Pan, -1.0),
            NoteEvent::PolyPan {
                timing: 5,
                voice_id: id,
                channel: 1,
                note: 64,
                pan: 0.0
            }
        );
        assert_eq!(
            ne(NoteExprKind::Tuning, 0.5),
            NoteEvent::PolyTuning {
                timing: 5,
                voice_id: id,
                channel: 1,
                note: 64,
                tuning: 1.0
            }
        );
        assert!(matches!(
            ne(NoteExprKind::Vibrato, 0.1),
            NoteEvent::PolyVibrato { .. }
        ));
        assert!(matches!(
            ne(NoteExprKind::Expression, 0.1),
            NoteEvent::PolyExpression { .. }
        ));
        assert!(matches!(
            ne(NoteExprKind::Brightness, 0.1),
            NoteEvent::PolyBrightness { .. }
        ));
        assert!(matches!(
            ne(NoteExprKind::Pressure, 0.1),
            NoteEvent::PolyPressure { .. }
        ));
    }
}
