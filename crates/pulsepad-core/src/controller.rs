use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControllerKind {
    #[default]
    Generic,
    DualSense,
    DualSenseEdge,
    DualShock4,
    SwitchPro,
    Xbox,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionKind {
    #[default]
    Usb,
    Bluetooth,
    StandardGamepad,
}

/// Every physical control / sensor axis usable as a mapping source.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ControlId {
    Cross,
    Circle,
    Square,
    Triangle,
    DpadUp,
    DpadDown,
    DpadLeft,
    DpadRight,
    L1,
    R1,
    L3,
    R3,
    Create,
    Options,
    Ps,
    Mute,
    TouchClick,
    Touch1X,
    Touch1Y,
    Touch2X,
    Touch2Y,
    LeftStickX,
    LeftStickY,
    RightStickX,
    RightStickY,
    L2,
    R2,
    GyroPitch,
    GyroRoll,
    GyroYaw,
    Shake,
}

impl ControlId {
    /// Bit index in `ControllerSnapshot::buttons`, or `None` for analog controls.
    pub fn button_bit(self) -> Option<u32> {
        use ControlId::*;
        let bit = match self {
            Cross => 0,
            Circle => 1,
            Square => 2,
            Triangle => 3,
            DpadUp => 4,
            DpadDown => 5,
            DpadLeft => 6,
            DpadRight => 7,
            L1 => 8,
            R1 => 9,
            L3 => 10,
            R3 => 11,
            Create => 12,
            Options => 13,
            Ps => 14,
            Mute => 15,
            TouchClick => 16,
            _ => return None,
        };
        Some(bit)
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct TouchPoint {
    pub active: bool,
    /// Normalized `0..1`.
    pub x: f32,
    /// Normalized `0..1`.
    pub y: f32,
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ImuState {
    /// Orientation / angular rates, normalized `-1..1`.
    pub pitch: f32,
    pub roll: f32,
    pub yaw: f32,
    /// Accelerometer-derived shake energy `0..1`.
    pub shake: f32,
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct ControllerSnapshot {
    /// Sticks normalized `-1..1`.
    pub lx: f32,
    pub ly: f32,
    pub rx: f32,
    pub ry: f32,
    /// Triggers normalized `0..1`.
    pub l2: f32,
    pub r2: f32,
    pub buttons: u32,
    pub touch: [TouchPoint; 2],
    pub imu: ImuState,
    pub battery_pct: u8,
    pub connected: bool,
    pub kind: ControllerKind,
    pub connection: ConnectionKind,
    pub poll_hz: u16,
}

impl ControllerSnapshot {
    pub fn set_button(&mut self, id: ControlId, down: bool) {
        if let Some(bit) = id.button_bit() {
            if down {
                self.buttons |= 1 << bit;
            } else {
                self.buttons &= !(1 << bit);
            }
        }
    }

    pub fn button(&self, id: ControlId) -> bool {
        id.button_bit()
            .is_some_and(|b| self.buttons & (1 << b) != 0)
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum TriggerProfile {
    #[default]
    Off,
    Spring {
        start: f32,
        force: f32,
    },
    Detent {
        start: f32,
        end: f32,
        force: f32,
    },
    Buzz {
        start: f32,
        frequency_hz: u8,
        force: f32,
    },
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct OutputCommand {
    pub left_trigger: TriggerProfile,
    pub right_trigger: TriggerProfile,
    pub rumble_low: f32,
    pub rumble_high: f32,
    pub lightbar_rgb: [u8; 3],
    pub player_leds: u8,
    /// The light on the DualSense mute button (on: the app's own audio is off).
    pub mute_led: bool,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum PermissionHint {
    #[default]
    None,
    UdevRequired {
        udev_command: &'static str,
    },
}
