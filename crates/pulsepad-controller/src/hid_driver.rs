use crate::dualsense_codec::RawDualSenseInput;
use pulsepad_core::{ConnectionKind, ControllerKind, ControllerSnapshot, ImuState};

pub const SONY_VID: u16 = 0x054C;
pub const DUALSENSE_PID: u16 = 0x0CE6;
pub const DUALSENSE_EDGE_PID: u16 = 0x0DF2;

pub fn is_dualsense(vid: u16, pid: u16) -> bool {
    vid == SONY_VID && (pid == DUALSENSE_PID || pid == DUALSENSE_EDGE_PID)
}

/// Pure conversion of a decoded report plus fused IMU into a hub snapshot.
pub fn raw_to_snapshot(
    raw: &RawDualSenseInput,
    imu: ImuState,
    pid: u16,
    connection: ConnectionKind,
) -> ControllerSnapshot {
    ControllerSnapshot {
        lx: raw.lx,
        ly: raw.ly,
        rx: raw.rx,
        ry: raw.ry,
        l2: raw.l2,
        r2: raw.r2,
        buttons: raw.buttons,
        touch: raw.touch,
        imu,
        battery_pct: raw.battery_pct,
        connected: true,
        kind: if pid == DUALSENSE_EDGE_PID {
            ControllerKind::DualSenseEdge
        } else {
            ControllerKind::DualSense
        },
        connection,
        poll_hz: 1000,
    }
}

#[cfg(feature = "hid")]
pub use driver::DualSenseHidDriver;

#[cfg(feature = "hid")]
mod driver {
    use super::*;
    use crate::claimed::ClaimedSlots;
    use crate::dualsense_codec::{
        build_bt_output_31, build_usb_output_02, parse_bt_report_31, parse_usb_report_01,
    };
    use crate::hub::{classify_hid_open_error, ControllerDriver};
    use crate::imu::ImuFusion;
    use hidapi::{HidApi, HidDevice};
    use pulsepad_core::{OutputCommand, PermissionHint};
    use std::time::{Duration, Instant};

    const SCAN_INTERVAL: Duration = Duration::from_millis(500);

    struct Open {
        dev: HidDevice,
        pid: u16,
        connection: ConnectionKind,
    }

    pub struct DualSenseHidDriver {
        api: HidApi,
        open: Option<Open>,
        claimed: ClaimedSlots,
        imu: ImuFusion,
        hint: PermissionHint,
        last_scan: Option<Instant>,
        last: Option<ControllerSnapshot>,
        bt_seq: u8,
        id: String,
    }

    impl DualSenseHidDriver {
        /// `None` when hidapi cannot initialise (the hub then falls through to gilrs instead
        /// of panicking on its thread).
        pub fn new(claimed: ClaimedSlots) -> Option<Self> {
            let api = match HidApi::new() {
                Ok(api) => api,
                Err(e) => {
                    eprintln!("pulsepad: hidapi init failed ({e}); DualSense raw HID disabled, falling back to gilrs");
                    return None;
                }
            };
            Some(Self {
                api,
                open: None,
                claimed,
                imu: ImuFusion::new(),
                hint: PermissionHint::None,
                last_scan: None,
                last: None,
                bt_seq: 0,
                id: String::new(),
            })
        }

        fn scan(&mut self) {
            let _ = self.api.refresh_devices();
            let found = self
                .api
                .device_list()
                .find(|d| is_dualsense(d.vendor_id(), d.product_id()))
                .cloned();
            let Some(info) = found else { return };
            match info.open_device(&self.api) {
                Ok(dev) => {
                    let _ = dev.set_blocking_mode(false);
                    // Reading feature report 0x05 switches a BT pad to full (0x31) reports.
                    let mut cal = [0u8; 41];
                    cal[0] = 0x05;
                    let _ = dev.get_feature_report(&mut cal);
                    self.claimed.claim(info.vendor_id(), info.product_id());
                    self.id = format!("dualsense:{}", info.serial_number().unwrap_or("unknown"));
                    self.hint = PermissionHint::None;
                    self.imu = ImuFusion::new();
                    // Real connection kind is fixed by the first report id.
                    self.open = Some(Open {
                        dev,
                        pid: info.product_id(),
                        connection: ConnectionKind::Usb,
                    });
                }
                Err(e) => self.hint = classify_hid_open_error(&e.to_string()),
            }
        }

        fn close(&mut self) {
            if let Some(o) = self.open.take() {
                self.claimed.release(SONY_VID, o.pid);
            }
            self.last = None;
        }
    }

    impl ControllerDriver for DualSenseHidDriver {
        fn poll(&mut self, dt_s: f32) -> Option<ControllerSnapshot> {
            if self.open.is_none() {
                if self.last_scan.is_none_or(|t| t.elapsed() >= SCAN_INTERVAL) {
                    self.last_scan = Some(Instant::now());
                    self.scan();
                }
                if self.open.is_none() {
                    return None;
                }
            }
            let mut buf = [0u8; 128];
            let mut failed = false;
            let open = self.open.as_mut()?;
            loop {
                match open.dev.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let parsed = match buf[0] {
                            0x01 => {
                                open.connection = ConnectionKind::Usb;
                                parse_usb_report_01(&buf[..n])
                            }
                            0x31 => {
                                open.connection = ConnectionKind::Bluetooth;
                                parse_bt_report_31(&buf[..n])
                            }
                            _ => continue,
                        };
                        if let Ok(raw) = parsed {
                            let imu = self.imu.update(raw.gyro, raw.accel, dt_s);
                            self.last = Some(raw_to_snapshot(&raw, imu, open.pid, open.connection));
                        }
                    }
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed {
                self.close();
                return None;
            }
            self.last
        }

        fn send_output(&mut self, cmd: &OutputCommand) {
            let Some(open) = self.open.as_ref() else {
                return;
            };
            let res = match open.connection {
                ConnectionKind::Bluetooth => {
                    self.bt_seq = self.bt_seq.wrapping_add(1);
                    open.dev.write(&build_bt_output_31(cmd, self.bt_seq))
                }
                _ => open.dev.write(&build_usb_output_02(cmd)),
            };
            if res.is_err() {
                self.close();
            }
        }

        fn device_id(&self) -> &str {
            &self.id
        }

        fn recenter_imu(&mut self) {
            self.imu.recenter();
        }

        fn permission_hint(&self) -> PermissionHint {
            self.hint
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_pid_maps_to_edge_kind() {
        let s = raw_to_snapshot(
            &RawDualSenseInput::default(),
            ImuState::default(),
            DUALSENSE_EDGE_PID,
            ConnectionKind::Usb,
        );
        assert_eq!(s.kind, ControllerKind::DualSenseEdge);
        assert!(s.connected);
        assert!(is_dualsense(SONY_VID, DUALSENSE_PID));
        assert!(!is_dualsense(0x045E, DUALSENSE_PID));
    }
}
