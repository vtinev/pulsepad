use crate::hub::ControllerDriver;
use pulsepad_core::{
    ConnectionKind, ControllerKind, ControllerSnapshot, OutputCommand, PermissionHint,
};
use std::sync::{Arc, Mutex};

/// Scripted driver for hub tests.
pub struct MockDriver {
    id: String,
    snapshot: ControllerSnapshot,
    pub sent: Arc<Mutex<Vec<OutputCommand>>>,
    hint: PermissionHint,
}

impl MockDriver {
    fn base(id: &str, kind: ControllerKind, connection: ConnectionKind) -> Self {
        Self {
            id: id.to_string(),
            snapshot: ControllerSnapshot {
                connected: true,
                kind,
                connection,
                poll_hz: 1000,
                ..Default::default()
            },
            sent: Arc::default(),
            hint: PermissionHint::None,
        }
    }

    pub fn new_dualsense() -> Self {
        Self::base(
            "mock-dualsense",
            ControllerKind::DualSense,
            ConnectionKind::Usb,
        )
    }

    pub fn new_gilrs() -> Self {
        Self::base(
            "mock-gilrs",
            ControllerKind::Generic,
            ConnectionKind::StandardGamepad,
        )
    }

    pub fn with_snapshot(mut self, s: ControllerSnapshot) -> Self {
        self.snapshot = s;
        self
    }
}

impl ControllerDriver for MockDriver {
    fn poll(&mut self, _dt_s: f32) -> Option<ControllerSnapshot> {
        Some(self.snapshot)
    }
    fn send_output(&mut self, cmd: &OutputCommand) {
        self.sent.lock().unwrap().push(*cmd);
    }
    fn device_id(&self) -> &str {
        &self.id
    }
    fn permission_hint(&self) -> PermissionHint {
        self.hint
    }
}
