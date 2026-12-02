//! MIDI output: wire encoding, the [`MidiSink`] / [`MidiBackend`] seams, port-selection logic and
//! the `midir`-backed [`MidiOutHost`] (feature `midi`).
//!
//! The audio callback never touches this module's I/O: it pushes [`MidiMsg`]s into an `rtrb`
//! queue and the worker thread (see `worker.rs`) writes them to a [`MidiSink`].
use pulsepad_dsp::{MidiEvent, NoteExprKind};

/// Name of the virtual port created on Linux/macOS.
pub const VIRTUAL_PORT_NAME: &str = "PulsePad Out";
/// Entry shown in the UI for the virtual port.
pub const VIRTUAL_PORT_LABEL: &str = "PulsePad Out (virtual)";
/// Label used when no MIDI output is open.
pub use pulsepad_ui::state::NO_MIDI_LABEL;

/// A wire message ready for a queue (`Copy`, no heap): up to 3 bytes plus the real length.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct MidiMsg {
    pub bytes: [u8; 3],
    pub len: u8,
}

impl MidiMsg {
    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..(self.len as usize).min(3)]
    }
}

fn ch_bits(ch: u8) -> u8 {
    ch.min(15)
}

fn data7(n: u8) -> u8 {
    n.min(127)
}

/// Unipolar `0..=1` to `0..=127` (NaN -> 0).
fn unit_to_7bit(v: f32) -> u8 {
    if v.is_finite() {
        (v.clamp(0.0, 1.0) * 127.0).round() as u8
    } else {
        0
    }
}

/// Bipolar `-1..=1` to `0..=127` with centre 64 (NaN -> centre).
fn bipolar_to_7bit(v: f32) -> u8 {
    let v = if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    (64.0 + v * if v >= 0.0 { 63.0 } else { 64.0 }).round() as u8
}

/// Bipolar `-1..=1` to 14-bit `0..=16383` with centre 8192 (NaN -> centre).
fn bipolar_to_14bit(v: f32) -> u16 {
    let v = if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let raw = 8192.0 + v * if v >= 0.0 { 8191.0 } else { 8192.0 };
    (raw.round() as i32).clamp(0, 16383) as u16
}

fn msg3(status: u8, d1: u8, d2: u8) -> ([u8; 3], usize) {
    ([status, d1, d2], 3)
}

fn pitch_bend(ch: u8, v: f32) -> ([u8; 3], usize) {
    let raw = bipolar_to_14bit(v);
    msg3(0xE0 | ch_bits(ch), (raw & 0x7F) as u8, (raw >> 7) as u8)
}

fn cc(ch: u8, cc: u8, v: u8) -> ([u8; 3], usize) {
    msg3(0xB0 | ch_bits(ch), data7(cc), data7(v))
}

/// Encode to the real wire message: `(bytes, length)`; `length` is 2 or 3, or **0 when the event
/// has no wire form** (never the case today).
///
/// * `NoteOn` velocity is clamped to `1..=127` (velocity 0 would mean NoteOff on the wire).
/// * `ChannelPressure` is the only 2-byte message (`0xD0 | ch, value`).
/// * `PitchBend` is 14-bit, LSB first (`0xE0 | ch, lsb, msb`), centre 8192.
/// * `NoteExpression` has no standard MIDI form. Policy: MPE-style mapping where the channel
///   carries the note (the `note` field is not transmitted): `Pressure` -> channel pressure,
///   `Tuning` -> pitch bend, `Volume` -> CC7, `Pan` -> CC10 (bipolar), `Vibrato` -> CC1 (mod
///   wheel), `Expression` -> CC11, `Brightness` -> CC74.
///
/// Channels are clamped to `0..=15`, data bytes to `0..=127`, and NaN is treated as 0 / centre.
pub fn encode_midi(ev: &MidiEvent) -> ([u8; 3], usize) {
    match *ev {
        MidiEvent::NoteOn { ch, note, vel } => {
            msg3(0x90 | ch_bits(ch), data7(note), unit_to_7bit(vel).max(1))
        }
        MidiEvent::NoteOff { ch, note } => msg3(0x80 | ch_bits(ch), data7(note), 0),
        MidiEvent::ControlChange { ch, cc: c, value } => cc(ch, c, unit_to_7bit(value)),
        MidiEvent::PitchBend { ch, value } => pitch_bend(ch, value),
        MidiEvent::AllNotesOff { ch } => cc(ch, 123, 0),
        MidiEvent::ChannelPressure { ch, value } => {
            ([0xD0 | ch_bits(ch), unit_to_7bit(value), 0], 2)
        }
        MidiEvent::NoteExpression {
            ch, kind, value, ..
        } => match kind {
            NoteExprKind::Pressure => ([0xD0 | ch_bits(ch), unit_to_7bit(value), 0], 2),
            NoteExprKind::Tuning => pitch_bend(ch, value),
            NoteExprKind::Volume => cc(ch, 7, unit_to_7bit(value)),
            NoteExprKind::Pan => cc(ch, 10, bipolar_to_7bit(value)),
            NoteExprKind::Vibrato => cc(ch, 1, unit_to_7bit(value)),
            NoteExprKind::Expression => cc(ch, 11, unit_to_7bit(value)),
            NoteExprKind::Brightness => cc(ch, 74, unit_to_7bit(value)),
        },
    }
}

/// Fixed 3-byte form of [`encode_midi`] (second data byte is 0 for 2-byte messages).
pub fn encode_midi_bytes(ev: &MidiEvent) -> [u8; 3] {
    encode_midi(ev).0
}

/// Encode into a queueable [`MidiMsg`].
pub fn encode_msg(ev: &MidiEvent) -> MidiMsg {
    let (bytes, len) = encode_midi(ev);
    MidiMsg {
        bytes,
        len: len as u8,
    }
}

/// Where encoded messages finally go (a `midir` connection, or a test recorder).
pub trait MidiSink {
    fn send(&mut self, bytes: &[u8]) -> Result<(), String>;
}

/// Builds a sink on the worker thread, so non-`Send` OS handles never cross threads.
pub type SinkFactory = Box<dyn FnOnce() -> Result<Box<dyn MidiSink>, String> + Send>;

/// Port enumeration + sink creation seam (real: [`MidiOutHost`]; tests: fakes).
pub trait MidiBackend {
    /// Selectable output labels (virtual port first where supported, then hardware/loopback).
    fn list_ports(&self) -> Vec<String>;
    /// Factory opening the output named `label` (one of [`Self::list_ports`]).
    fn sink_factory(&self, label: &str) -> SinkFactory;
}

/// Windows' built-in synth plays notes itself on top of PulsePad's own sound, so it is only used
/// when the user picks it.
fn is_builtin_synth(name: &str) -> bool {
    name.contains("GS Wavetable")
}

/// Pure selection logic: index of the requested label, else the first choice (the virtual port
/// when available) that is not the Windows built-in synth, else `None`.
pub fn select_midi_port(choices: &[String], requested: Option<&str>) -> Option<usize> {
    if choices.is_empty() {
        return None;
    }
    requested
        .and_then(|r| choices.iter().position(|c| c == r))
        .or_else(|| choices.iter().position(|c| !is_builtin_synth(c)))
}

/// Compose the UI list: virtual port (Linux/macOS only) followed by hardware ports.
pub fn compose_port_list(hardware: &[String], virtual_supported: bool) -> Vec<String> {
    let mut v = Vec::with_capacity(hardware.len() + 1);
    if virtual_supported {
        v.push(VIRTUAL_PORT_LABEL.to_string());
    }
    v.extend(
        hardware
            .iter()
            .filter(|n| n.as_str() != VIRTUAL_PORT_NAME)
            .cloned(),
    );
    v
}

/// Real MIDI output host. With the `midi` feature it uses `midir`; without it, it lists no ports
/// and every sink factory fails with a clear message.
#[derive(Default)]
pub struct MidiOutHost;

impl MidiOutHost {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(feature = "midi")]
mod real {
    use super::*;
    use midir::{MidiOutput, MidiOutputConnection};

    struct MidirSink(MidiOutputConnection);

    impl MidiSink for MidirSink {
        fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.0.send(bytes).map_err(|e| e.to_string())
        }
    }

    pub const VIRTUAL_SUPPORTED: bool = cfg!(unix);

    pub fn hardware_ports() -> Vec<String> {
        let Ok(out) = MidiOutput::new("PulsePad Probe") else {
            return Vec::new();
        };
        out.ports()
            .iter()
            .filter_map(|p| out.port_name(p).ok())
            .collect()
    }

    pub fn open(label: &str) -> Result<Box<dyn MidiSink>, String> {
        let out = MidiOutput::new("PulsePad").map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if label == VIRTUAL_PORT_LABEL {
            use midir::os::unix::VirtualOutput;
            let conn = out
                .create_virtual(VIRTUAL_PORT_NAME)
                .map_err(|e| e.to_string())?;
            return Ok(Box::new(MidirSink(conn)));
        }
        let port = out
            .ports()
            .into_iter()
            .find(|p| out.port_name(p).is_ok_and(|n| n == label))
            .ok_or_else(|| format!("MIDI output '{label}' not found"))?;
        let conn = out
            .connect(&port, "PulsePad Out")
            .map_err(|e| e.to_string())?;
        Ok(Box::new(MidirSink(conn)))
    }
}

#[cfg(feature = "midi")]
impl MidiBackend for MidiOutHost {
    fn list_ports(&self) -> Vec<String> {
        compose_port_list(&real::hardware_ports(), real::VIRTUAL_SUPPORTED)
    }
    fn sink_factory(&self, label: &str) -> SinkFactory {
        let label = label.to_string();
        Box::new(move || real::open(&label))
    }
}

#[cfg(not(feature = "midi"))]
impl MidiBackend for MidiOutHost {
    fn list_ports(&self) -> Vec<String> {
        Vec::new()
    }
    fn sink_factory(&self, _label: &str) -> SinkFactory {
        Box::new(|| Err("built without the `midi` feature".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsepad_dsp::NoteExprKind as K;

    #[test]
    fn encodes_midi_events_to_spec_compliant_bytes() {
        assert_eq!(
            encode_midi_bytes(&MidiEvent::NoteOn {
                ch: 0,
                note: 60,
                vel: 1.0
            }),
            [0x90, 60, 127]
        );
        assert_eq!(
            encode_midi_bytes(&MidiEvent::NoteOff { ch: 2, note: 64 }),
            [0x82, 64, 0]
        );
        assert_eq!(
            encode_midi_bytes(&MidiEvent::ControlChange {
                ch: 0,
                cc: 74,
                value: 0.5
            }),
            [0xB0, 74, 64]
        );
        assert_eq!(
            encode_midi_bytes(&MidiEvent::AllNotesOff { ch: 0 }),
            [0xB0, 123, 0]
        );
    }

    #[test]
    fn note_on_velocity_never_zero_and_clamped() {
        assert_eq!(
            encode_midi(&MidiEvent::NoteOn {
                ch: 1,
                note: 60,
                vel: 0.0
            }),
            ([0x91, 60, 1], 3)
        );
        assert_eq!(
            encode_midi(&MidiEvent::NoteOn {
                ch: 1,
                note: 60,
                vel: f32::NAN
            })
            .0[2],
            1
        );
        assert_eq!(
            encode_midi(&MidiEvent::NoteOn {
                ch: 1,
                note: 60,
                vel: 9.0
            })
            .0[2],
            127
        );
    }

    #[test]
    fn channels_and_data_bytes_are_clamped() {
        assert_eq!(
            encode_midi(&MidiEvent::NoteOff { ch: 200, note: 250 }),
            ([0x8F, 127, 0], 3)
        );
        assert_eq!(
            encode_midi(&MidiEvent::AllNotesOff { ch: 16 }).0,
            [0xBF, 123, 0]
        );
        assert_eq!(
            encode_midi(&MidiEvent::ControlChange {
                ch: 0,
                cc: 255,
                value: -3.0
            })
            .0,
            [0xB0, 127, 0]
        );
        assert_eq!(
            encode_midi(&MidiEvent::ControlChange {
                ch: 0,
                cc: 1,
                value: f32::NAN
            })
            .0,
            [0xB0, 1, 0]
        );
        assert_eq!(
            encode_midi(&MidiEvent::ControlChange {
                ch: 0,
                cc: 1,
                value: 7.0
            })
            .0,
            [0xB0, 1, 127]
        );
    }

    #[test]
    fn pitch_bend_is_14_bit_lsb_first() {
        let pb = |v| encode_midi(&MidiEvent::PitchBend { ch: 3, value: v });
        assert_eq!(pb(0.0), ([0xE3, 0x00, 0x40], 3)); // 8192 = 0x2000
        assert_eq!(pb(1.0), ([0xE3, 0x7F, 0x7F], 3)); // 16383
        assert_eq!(pb(-1.0), ([0xE3, 0x00, 0x00], 3));
        assert_eq!(pb(f32::NAN).0, [0xE3, 0x00, 0x40]);
        assert_eq!(pb(5.0).0, [0xE3, 0x7F, 0x7F]);
        assert_eq!(pb(-5.0).0, [0xE3, 0x00, 0x00]);
        // 0.5 -> 8192 + 4095.5 -> 12288 = 0x3000 -> lsb 0, msb 0x60
        assert_eq!(pb(0.5).0, [0xE3, 0x00, 0x60]);
    }

    #[test]
    fn channel_pressure_is_two_bytes() {
        assert_eq!(
            encode_midi(&MidiEvent::ChannelPressure { ch: 4, value: 1.0 }),
            ([0xD4, 127, 0], 2)
        );
        assert_eq!(
            encode_midi(&MidiEvent::ChannelPressure {
                ch: 4,
                value: f32::NAN
            }),
            ([0xD4, 0, 0], 2)
        );
        assert_eq!(
            encode_msg(&MidiEvent::ChannelPressure { ch: 0, value: 0.5 }).as_slice(),
            &[0xD0, 64]
        );
    }

    #[test]
    fn note_expression_maps_to_mpe_style_messages() {
        let ne = |kind, value| {
            encode_midi(&MidiEvent::NoteExpression {
                ch: 5,
                note: 60,
                kind,
                value,
            })
        };
        assert_eq!(ne(K::Pressure, 1.0), ([0xD5, 127, 0], 2));
        assert_eq!(ne(K::Tuning, 0.0), ([0xE5, 0x00, 0x40], 3));
        assert_eq!(ne(K::Volume, 1.0), ([0xB5, 7, 127], 3));
        assert_eq!(ne(K::Pan, -1.0), ([0xB5, 10, 0], 3));
        assert_eq!(ne(K::Pan, 0.0), ([0xB5, 10, 64], 3));
        assert_eq!(ne(K::Pan, 1.0), ([0xB5, 10, 127], 3));
        assert_eq!(ne(K::Vibrato, 0.5), ([0xB5, 1, 64], 3));
        assert_eq!(ne(K::Expression, 1.0), ([0xB5, 11, 127], 3));
        assert_eq!(ne(K::Brightness, 0.0), ([0xB5, 74, 0], 3));
    }

    #[test]
    fn every_variant_encodes_with_status_byte_and_valid_data() {
        let evs = [
            MidiEvent::NoteOn {
                ch: 0,
                note: 1,
                vel: 0.3,
            },
            MidiEvent::NoteOff { ch: 0, note: 1 },
            MidiEvent::ControlChange {
                ch: 0,
                cc: 1,
                value: 0.3,
            },
            MidiEvent::PitchBend { ch: 0, value: 0.3 },
            MidiEvent::AllNotesOff { ch: 0 },
            MidiEvent::ChannelPressure { ch: 0, value: 0.3 },
            MidiEvent::NoteExpression {
                ch: 0,
                note: 1,
                kind: K::Tuning,
                value: 0.3,
            },
        ];
        for e in evs {
            let m = encode_msg(&e);
            assert!(m.bytes[0] >= 0x80 && (2..=3).contains(&m.len), "{e:?}");
            assert!(m.as_slice()[1..].iter().all(|b| *b < 0x80), "{e:?}");
        }
    }

    #[test]
    fn port_selection_prefers_request_then_virtual() {
        let list = compose_port_list(
            &["Synth A".into(), "PulsePad Out".into(), "loopMIDI".into()],
            true,
        );
        assert_eq!(list, vec![VIRTUAL_PORT_LABEL, "Synth A", "loopMIDI"]);
        assert_eq!(select_midi_port(&list, Some("loopMIDI")), Some(2));
        assert_eq!(select_midi_port(&list, Some("gone")), Some(0));
        assert_eq!(select_midi_port(&list, None), Some(0));
        assert_eq!(select_midi_port(&[], Some("x")), None);
        let gs = "Microsoft GS Wavetable Synth".to_string();
        let win = vec![gs.clone(), "loopMIDI".to_string()];
        assert_eq!(select_midi_port(&win, None), Some(1));
        assert_eq!(select_midi_port(&win[..1], None), None);
        assert_eq!(select_midi_port(&win, Some(&gs)), Some(0));
        let win = compose_port_list(&["loopMIDI".into()], false);
        assert_eq!(win, vec!["loopMIDI"]);
    }
}
