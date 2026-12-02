use crate::claimed::{should_skip_gilrs_device, ClaimedSlots};
use crate::hub::ControllerDriver;
use gilrs::{Axis, Button, Gilrs, PowerInfo};
use pulsepad_core::{ConnectionKind, ControlId, ControllerKind, ControllerSnapshot, OutputCommand};

pub struct GilrsFallbackDriver {
    gilrs: Gilrs,
    claimed: ClaimedSlots,
    id: String,
}

impl GilrsFallbackDriver {
    pub fn new(claimed: ClaimedSlots) -> Option<Self> {
        Some(Self {
            gilrs: Gilrs::new().ok()?,
            claimed,
            id: String::new(),
        })
    }
}

const BUTTONS: [(Button, ControlId); 16] = [
    (Button::South, ControlId::Cross),
    (Button::East, ControlId::Circle),
    (Button::West, ControlId::Square),
    (Button::North, ControlId::Triangle),
    (Button::DPadUp, ControlId::DpadUp),
    (Button::DPadDown, ControlId::DpadDown),
    (Button::DPadLeft, ControlId::DpadLeft),
    (Button::DPadRight, ControlId::DpadRight),
    (Button::LeftTrigger, ControlId::L1),
    (Button::RightTrigger, ControlId::R1),
    (Button::LeftThumb, ControlId::L3),
    (Button::RightThumb, ControlId::R3),
    (Button::Select, ControlId::Create),
    (Button::Start, ControlId::Options),
    (Button::Mode, ControlId::Ps),
    (Button::Unknown, ControlId::Mute), // no standard mapping; never pressed
];

impl ControllerDriver for GilrsFallbackDriver {
    fn poll(&mut self, _dt_s: f32) -> Option<ControllerSnapshot> {
        // Drain events so gilrs updates its cached gamepad state.
        while self.gilrs.next_event().is_some() {}
        let claimed = self.claimed.snapshot();
        let (_, pad) = self.gilrs.gamepads().find(|(_, g)| {
            g.is_connected() && !should_skip_gilrs_device(g.vendor_id(), g.product_id(), &claimed)
        })?;
        self.id = format!("gilrs:{}", pad.name());
        let mut s = ControllerSnapshot {
            lx: pad.value(Axis::LeftStickX),
            ly: pad.value(Axis::LeftStickY),
            rx: pad.value(Axis::RightStickX),
            ry: pad.value(Axis::RightStickY),
            l2: if pad.is_pressed(Button::LeftTrigger2) {
                1.0
            } else {
                0.0
            },
            r2: if pad.is_pressed(Button::RightTrigger2) {
                1.0
            } else {
                0.0
            },
            connected: true,
            kind: ControllerKind::Generic,
            connection: ConnectionKind::StandardGamepad,
            poll_hz: 250,
            battery_pct: match pad.power_info() {
                PowerInfo::Discharging(p) | PowerInfo::Charging(p) => p,
                PowerInfo::Charged => 100,
                _ => 0,
            },
            ..Default::default()
        };
        for (b, id) in BUTTONS {
            if pad.is_pressed(b) {
                s.set_button(id, true);
            }
        }
        Some(s)
    }

    fn send_output(&mut self, _cmd: &OutputCommand) {}

    fn device_id(&self) -> &str {
        &self.id
    }
}
