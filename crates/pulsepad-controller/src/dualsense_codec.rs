use pulsepad_core::{ControlId, OutputCommand, TouchPoint, TriggerProfile};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HidParseError {
    TooShort { expected: usize, actual: usize },
    UnexpectedReportId(u8),
    InvalidChecksum,
}

/// Decoded DualSense input. Buttons use the `ControllerSnapshot::buttons` bit layout.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct RawDualSenseInput {
    pub lx: f32,
    pub ly: f32,
    pub rx: f32,
    pub ry: f32,
    pub l2: f32,
    pub r2: f32,
    pub buttons: u32,
    pub touch: [TouchPoint; 2],
    /// rad/s, axes in report order.
    pub gyro: [f32; 3],
    /// g, axes in report order.
    pub accel: [f32; 3],
    pub battery_pct: u8,
}

const USB_LEN: usize = 64;
const BT_LEN: usize = 78;

pub fn crc32_with_seed(seed: u8, data: &[u8]) -> u32 {
    let mut h = crc32fast::Hasher::new();
    h.update(&[seed]);
    h.update(data);
    h.finalize()
}

fn stick(b: u8) -> f32 {
    (b as f32 - 127.5) / 127.5
}

fn i16_at(p: &[u8], i: usize) -> i16 {
    i16::from_le_bytes([p[i], p[i + 1]])
}

fn touch_at(p: &[u8], i: usize) -> TouchPoint {
    let active = p[i] & 0x80 == 0;
    let x = p[i + 1] as u32 | ((p[i + 2] as u32 & 0x0F) << 8);
    let y = (p[i + 2] as u32 >> 4) | ((p[i + 3] as u32) << 4);
    TouchPoint {
        active,
        x: (x as f32 / 1919.0).clamp(0.0, 1.0),
        y: (y as f32 / 1079.0).clamp(0.0, 1.0),
    }
}

/// `p` is the USB-layout report (index 0 = report id 0x01).
fn decode(p: &[u8]) -> RawDualSenseInput {
    let mut snap = pulsepad_core::ControllerSnapshot::default();
    let b8 = p[8];
    snap.set_button(ControlId::Square, b8 & 0x10 != 0);
    snap.set_button(ControlId::Cross, b8 & 0x20 != 0);
    snap.set_button(ControlId::Circle, b8 & 0x40 != 0);
    snap.set_button(ControlId::Triangle, b8 & 0x80 != 0);
    // Hat: 0 = up, clockwise, 8 = released.
    let hat = b8 & 0x0F;
    snap.set_button(ControlId::DpadUp, matches!(hat, 0 | 1 | 7));
    snap.set_button(ControlId::DpadRight, matches!(hat, 1..=3));
    snap.set_button(ControlId::DpadDown, matches!(hat, 3..=5));
    snap.set_button(ControlId::DpadLeft, matches!(hat, 5..=7));
    let b9 = p[9];
    snap.set_button(ControlId::L1, b9 & 0x01 != 0);
    snap.set_button(ControlId::R1, b9 & 0x02 != 0);
    snap.set_button(ControlId::Create, b9 & 0x10 != 0);
    snap.set_button(ControlId::Options, b9 & 0x20 != 0);
    snap.set_button(ControlId::L3, b9 & 0x40 != 0);
    snap.set_button(ControlId::R3, b9 & 0x80 != 0);
    let b10 = p[10];
    snap.set_button(ControlId::Ps, b10 & 0x01 != 0);
    snap.set_button(ControlId::TouchClick, b10 & 0x02 != 0);
    snap.set_button(ControlId::Mute, b10 & 0x04 != 0);

    let level = (p[53] & 0x0F).min(10) as u32;
    let gyro = [16, 18, 20].map(|i| i16_at(p, i) as f32 / 1024.0 * (std::f32::consts::PI / 180.0));
    let accel = [22, 24, 26].map(|i| i16_at(p, i) as f32 / 8192.0);
    RawDualSenseInput {
        lx: stick(p[1]),
        ly: -stick(p[2]),
        rx: stick(p[3]),
        ry: -stick(p[4]),
        l2: p[5] as f32 / 255.0,
        r2: p[6] as f32 / 255.0,
        buttons: snap.buttons,
        touch: [touch_at(p, 33), touch_at(p, 37)],
        gyro,
        accel,
        battery_pct: (level * 10).min(100) as u8,
    }
}

pub fn parse_usb_report_01(bytes: &[u8]) -> Result<RawDualSenseInput, HidParseError> {
    if bytes.len() < USB_LEN {
        return Err(HidParseError::TooShort {
            expected: USB_LEN,
            actual: bytes.len(),
        });
    }
    if bytes[0] != 0x01 {
        return Err(HidParseError::UnexpectedReportId(bytes[0]));
    }
    Ok(decode(bytes))
}

pub fn parse_bt_report_31(bytes: &[u8]) -> Result<RawDualSenseInput, HidParseError> {
    if bytes.len() < BT_LEN {
        return Err(HidParseError::TooShort {
            expected: BT_LEN,
            actual: bytes.len(),
        });
    }
    if bytes[0] != 0x31 {
        return Err(HidParseError::UnexpectedReportId(bytes[0]));
    }
    let expected = crc32_with_seed(0xA1, &bytes[..BT_LEN - 4]);
    let actual = u32::from_le_bytes(bytes[BT_LEN - 4..BT_LEN].try_into().unwrap());
    if expected != actual {
        return Err(HidParseError::InvalidChecksum);
    }
    // Payload is the USB layout shifted by one byte (BT header).
    Ok(decode(&bytes[1..]))
}

fn byte(v: f32) -> u8 {
    if v.is_finite() {
        (v.clamp(0.0, 1.0) * 255.0).round() as u8
    } else {
        0
    }
}

pub fn encode_trigger_effect(profile: TriggerProfile) -> [u8; 11] {
    let mut o = [0u8; 11];
    match profile {
        TriggerProfile::Off => o[0] = 0x05,
        TriggerProfile::Spring { start, force } => {
            o[0] = 0x01;
            o[1] = byte(start);
            o[2] = byte(force);
        }
        TriggerProfile::Detent { start, end, force } => {
            o[0] = 0x02;
            o[1] = byte(start);
            o[2] = byte(end);
            o[3] = byte(force);
        }
        TriggerProfile::Buzz {
            start,
            frequency_hz,
            force,
        } => {
            o[0] = 0x06;
            o[1] = frequency_hz;
            o[2] = byte(force);
            o[3] = byte(start);
        }
    }
    o
}

pub fn build_usb_output_02(cmd: &OutputCommand) -> [u8; 48] {
    let mut o = [0u8; 48];
    o[0] = 0x02;
    // flag0: compat vibration, haptics select, right/left trigger effects.
    o[1] = 0x01 | 0x02 | 0x04 | 0x08;
    // flag1: mute led, lightbar, release leds, player leds.
    o[2] = 0x01 | 0x04 | 0x08 | 0x10;
    o[3] = byte(cmd.rumble_high);
    o[4] = byte(cmd.rumble_low);
    o[9] = u8::from(cmd.mute_led);
    o[11..22].copy_from_slice(&encode_trigger_effect(cmd.right_trigger));
    o[22..33].copy_from_slice(&encode_trigger_effect(cmd.left_trigger));
    o[39] = 0x02; // lightbar setup
    o[44] = cmd.player_leds & 0x1F;
    o[45..48].copy_from_slice(&cmd.lightbar_rgb);
    o
}

pub fn build_bt_output_31(cmd: &OutputCommand, seq: u8) -> [u8; 78] {
    let usb = build_usb_output_02(cmd);
    let mut o = [0u8; 78];
    o[0] = 0x31;
    o[1] = (seq & 0x0F) << 4;
    o[2] = 0x10;
    o[3..50].copy_from_slice(&usb[1..]);
    let crc = crc32_with_seed(0xA2, &o[..74]);
    o[74..78].copy_from_slice(&crc.to_le_bytes());
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_usb_report_01_sticks_triggers_buttons_touchpad() {
        let mut buf = [0u8; 64];
        buf[0] = 0x01;
        buf[1] = 255;
        buf[2] = 0;
        buf[5] = 128;
        buf[6] = 255;
        buf[8] = 0x20;
        buf[33] = 0x01;
        buf[34] = 0xC0;
        buf[35] = 0xC3;
        buf[36] = 0x21;
        let raw = parse_usb_report_01(&buf).expect("valid usb report");
        assert!((raw.lx - 1.0).abs() < 0.01);
        assert!((raw.ly - 1.0).abs() < 0.01);
        assert!((raw.r2 - 1.0).abs() < 0.005);
        assert!(raw.touch[0].active);
        assert!((raw.touch[0].x - 0.5).abs() < 0.01);
        assert!((raw.touch[0].y - 0.5).abs() < 0.01);
        let mut s = pulsepad_core::ControllerSnapshot::default();
        s.buttons = raw.buttons;
        assert!(s.button(ControlId::Cross));
    }

    #[test]
    fn rejects_truncated_and_corrupted_hid_reports_without_nan() {
        assert!(matches!(
            parse_usb_report_01(&[0x01; 12]),
            Err(HidParseError::TooShort { .. })
        ));
        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[77] = 0xFF;
        assert!(matches!(
            parse_bt_report_31(&bt),
            Err(HidParseError::InvalidChecksum)
        ));
    }

    #[test]
    fn rejects_unexpected_report_id() {
        let mut buf = [0u8; 64];
        buf[0] = 0x05;
        assert_eq!(
            parse_usb_report_01(&buf),
            Err(HidParseError::UnexpectedReportId(0x05))
        );
        let mut bt = [0u8; 78];
        bt[0] = 0x01;
        assert_eq!(
            parse_bt_report_31(&bt),
            Err(HidParseError::UnexpectedReportId(0x01))
        );
    }

    #[test]
    fn valid_bt_input_packet_parses() {
        let mut bt = [0u8; 78];
        bt[0] = 0x31;
        bt[2] = 255; // LX
        bt[7] = 255; // R2
        bt[9] = 0x20; // cross
        let crc = crc32_with_seed(0xA1, &bt[..74]);
        bt[74..78].copy_from_slice(&crc.to_le_bytes());
        let raw = parse_bt_report_31(&bt).expect("valid bt");
        assert!((raw.lx - 1.0).abs() < 0.01);
        assert!((raw.r2 - 1.0).abs() < 0.005);
        let mut s = pulsepad_core::ControllerSnapshot::default();
        s.buttons = raw.buttons;
        assert!(s.button(ControlId::Cross));
    }

    #[test]
    fn bt_output_report_31_has_valid_a2_crc32_and_trigger_mode() {
        let cmd = OutputCommand {
            left_trigger: TriggerProfile::Spring {
                start: 0.2,
                force: 0.8,
            },
            lightbar_rgb: [0xCF, 0x92, 0x4C],
            ..Default::default()
        };
        let pkt = build_bt_output_31(&cmd, 1);
        assert_eq!(pkt[0], 0x31);
        assert_eq!(pkt[2], 0x10);
        let expected = crc32_with_seed(0xA2, &pkt[..74]);
        let actual = u32::from_le_bytes(pkt[74..78].try_into().unwrap());
        assert_eq!(actual, expected);
        assert_eq!(pkt[24], 0x01); // left trigger spring mode (usb 22 + 2)
        assert_eq!(pkt[13], 0x05); // right trigger off
    }

    #[test]
    fn mute_led_is_sent_over_usb_and_bluetooth() {
        let on = OutputCommand {
            mute_led: true,
            ..Default::default()
        };
        let usb = build_usb_output_02(&on);
        assert_eq!((usb[2] & 0x01, usb[9]), (0x01, 1));
        assert_eq!(build_usb_output_02(&OutputCommand::default())[9], 0);
        let bt = build_bt_output_31(&on, 0);
        assert_eq!(bt[11], 1, "usb byte 9 is byte 11 of report 0x31");
    }

    #[test]
    fn gyro_is_converted_to_rad_per_s() {
        let mut buf = [0u8; 64];
        buf[0] = 0x01;
        buf[16..18].copy_from_slice(&1024i16.to_le_bytes()); // 1 deg/s
        let raw = parse_usb_report_01(&buf).unwrap();
        assert!((raw.gyro[0] - 0.017453).abs() < 1e-4);
    }

    #[test]
    fn trigger_modes() {
        assert_eq!(encode_trigger_effect(TriggerProfile::Off)[0], 0x05);
        assert_eq!(
            encode_trigger_effect(TriggerProfile::Detent {
                start: 0.0,
                end: 1.0,
                force: 0.5
            })[0],
            0x02
        );
        assert_eq!(
            encode_trigger_effect(TriggerProfile::Buzz {
                start: 0.0,
                frequency_hz: 30,
                force: 1.0
            })[0],
            0x06
        );
    }
}
