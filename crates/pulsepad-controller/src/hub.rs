use pulsepad_core::{ControllerKind, ControllerSnapshot, OutputCommand, PermissionHint};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use triple_buffer::{triple_buffer, Input, Output};

#[cfg(any(test, feature = "test-util"))]
pub use crate::mock::MockDriver;

pub const UDEV_INSTALL_COMMAND: &str = "sudo cp contrib/70-dualsense.rules /etc/udev/rules.d/ && sudo udevadm control --reload-rules && sudo udevadm trigger";

const OUTPUT_MIN_INTERVAL: Duration = Duration::from_micros(16_600);
const POLL_INTERVAL: Duration = Duration::from_millis(1);
const SCAN_INTERVAL: Duration = Duration::from_millis(500);

pub trait ControllerDriver: Send {
    fn poll(&mut self, dt_s: f32) -> Option<ControllerSnapshot>;
    fn send_output(&mut self, cmd: &OutputCommand);
    fn device_id(&self) -> &str;
    /// Re-zero IMU orientation (drivers without an IMU ignore this).
    fn recenter_imu(&mut self) {}
    /// Set when the driver failed to open a device for permission reasons.
    fn permission_hint(&self) -> PermissionHint {
        PermissionHint::None
    }
}

/// Maps a hidraw open error message to a permission hint.
pub fn classify_hid_open_error(msg: &str) -> PermissionHint {
    let m = msg.to_ascii_lowercase();
    if m.contains("permission denied") || m.contains("os error 13") || m.contains("eacces") {
        PermissionHint::UdevRequired {
            udev_command: UDEV_INSTALL_COMMAND,
        }
    } else {
        PermissionHint::None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSummary {
    pub id: String,
    pub kind: ControllerKind,
}

/// Decides when an output command may be written to the device:
/// at most once per 16.6 ms, except significant changes go out immediately.
#[derive(Debug, Default)]
pub struct OutputThrottle {
    last: Option<(Instant, OutputCommand)>,
}

fn significant_delta(a: &OutputCommand, b: &OutputCommand) -> bool {
    a.left_trigger != b.left_trigger
        || a.right_trigger != b.right_trigger
        || (a.rumble_low - b.rumble_low).abs() >= 0.25
        || (a.rumble_high - b.rumble_high).abs() >= 0.25
}

impl OutputThrottle {
    pub fn should_send(&mut self, now: Instant, cmd: &OutputCommand) -> bool {
        let send = match &self.last {
            None => true,
            Some((_, prev)) if prev == cmd => false,
            Some((_, prev)) if significant_delta(prev, cmd) => true,
            Some((at, _)) => now.saturating_duration_since(*at) >= OUTPUT_MIN_INTERVAL,
        };
        if send {
            self.last = Some((now, *cmd));
        }
        send
    }
}

struct ClientSlot {
    input: Input<ControllerSnapshot>,
    alive: Arc<()>,
}

struct Shared {
    next_client: AtomicU64,
    /// Client id holding output focus; 0 = nobody.
    focus: AtomicU64,
    output: Mutex<OutputCommand>,
    output_gen: AtomicU64,
    recenter: AtomicBool,
    stop: AtomicBool,
    hint: Mutex<PermissionHint>,
    devices: Mutex<Vec<DeviceSummary>>,
    selected: Mutex<Option<String>>,
    latest: Mutex<ControllerSnapshot>,
    clients: Mutex<Vec<ClientSlot>>,
}

pub struct ControllerHub {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

static GLOBAL: OnceLock<Arc<ControllerHub>> = OnceLock::new();

impl ControllerHub {
    /// Process-global hub shared by all plugin instances.
    pub fn global() -> Arc<ControllerHub> {
        GLOBAL
            .get_or_init(|| Self::spawn(default_driver, PermissionHint::None))
            .clone()
    }

    pub fn new_for_test(driver: impl ControllerDriver + 'static) -> Arc<ControllerHub> {
        Self::new_with_permission_hint(driver, PermissionHint::None)
    }

    pub fn new_with_permission_hint(
        driver: impl ControllerDriver + 'static,
        hint: PermissionHint,
    ) -> Arc<ControllerHub> {
        Self::spawn(move || Box::new(driver), hint)
    }

    /// The driver is built on the hub thread so non-`Send` OS handles never cross threads.
    fn spawn(
        factory: impl FnOnce() -> Box<dyn ControllerDriver> + Send + 'static,
        hint: PermissionHint,
    ) -> Arc<ControllerHub> {
        let shared = Arc::new(Shared {
            next_client: AtomicU64::new(1),
            focus: AtomicU64::new(0),
            output: Mutex::new(OutputCommand::default()),
            output_gen: AtomicU64::new(0),
            recenter: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            hint: Mutex::new(hint),
            devices: Mutex::new(Vec::new()),
            selected: Mutex::new(None),
            latest: Mutex::new(ControllerSnapshot::default()),
            clients: Mutex::new(Vec::new()),
        });
        let s = shared.clone();
        let handle = std::thread::Builder::new()
            .name("pulsepad-hid".into())
            .spawn(move || hub_loop(s, factory()))
            .expect("spawn pulsepad-hid thread");
        Arc::new(ControllerHub {
            shared,
            thread: Mutex::new(Some(handle)),
        })
    }

    pub fn subscribe(&self) -> HubClient {
        let id = self.shared.next_client.fetch_add(1, Ordering::Relaxed);
        let initial = *lock(&self.shared.latest);
        let (input, output) = triple_buffer(&initial);
        let alive = Arc::new(());
        lock(&self.shared.clients).push(ClientSlot {
            input,
            alive: alive.clone(),
        });
        HubClient {
            id,
            shared: self.shared.clone(),
            reader: RefCell::new(output),
            _alive: alive,
        }
    }
}

impl Drop for ControllerHub {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(h) = lock(&self.thread).take() {
            let _ = h.join();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn hub_loop(shared: Arc<Shared>, mut driver: Box<dyn ControllerDriver>) {
    let mut throttle = OutputThrottle::default();
    let mut pending = OutputCommand::default();
    let mut seen_gen = 0u64;
    let mut last_tick = Instant::now();
    while !shared.stop.load(Ordering::Acquire) {
        let now = Instant::now();
        let dt = now.duration_since(last_tick).as_secs_f32().min(0.1);
        last_tick = now;

        if shared.recenter.swap(false, Ordering::AcqRel) {
            driver.recenter_imu();
        }
        let polled = driver.poll(dt);
        let selected = lock(&shared.selected).clone();
        let snap = match polled {
            Some(s)
                if s.connected
                    && selected
                        .as_deref()
                        .is_none_or(|id| id == driver.device_id()) =>
            {
                s
            }
            _ => ControllerSnapshot::default(),
        };
        let connected = snap.connected;
        publish(&shared, snap);
        update_devices(&shared, &*driver, &snap);
        let hint = driver.permission_hint();
        if hint != PermissionHint::None {
            *lock(&shared.hint) = hint;
        }

        let g = shared.output_gen.load(Ordering::Acquire);
        if g != seen_gen {
            seen_gen = g;
            pending = *lock(&shared.output);
        }
        if connected && throttle.should_send(now, &pending) {
            driver.send_output(&pending);
        }
        std::thread::sleep(if connected {
            POLL_INTERVAL
        } else {
            SCAN_INTERVAL
        });
    }
}

fn publish(shared: &Shared, snap: ControllerSnapshot) {
    *lock(&shared.latest) = snap;
    let mut clients = lock(&shared.clients);
    clients.retain(|c| Arc::strong_count(&c.alive) > 1);
    for c in clients.iter_mut() {
        c.input.write(snap);
    }
}

fn update_devices(shared: &Shared, driver: &dyn ControllerDriver, snap: &ControllerSnapshot) {
    let mut devs = lock(&shared.devices);
    devs.clear();
    if snap.connected {
        devs.push(DeviceSummary {
            id: driver.device_id().to_string(),
            kind: snap.kind,
        });
    }
}

/// Handle held by one plugin instance. `snapshot()` is a lock-free read of a
/// triple buffer; the client is `Send` but not `Sync` (one reader thread).
pub struct HubClient {
    id: u64,
    shared: Arc<Shared>,
    reader: RefCell<Output<ControllerSnapshot>>,
    _alive: Arc<()>,
}

impl HubClient {
    pub fn snapshot(&self) -> ControllerSnapshot {
        *self.reader.borrow_mut().read()
    }

    /// Only the focus holder's output reaches the device.
    pub fn set_output(&self, cmd: OutputCommand) {
        if self.has_focus() {
            *lock(&self.shared.output) = cmd;
            self.shared.output_gen.fetch_add(1, Ordering::Release);
        }
    }

    pub fn claim_focus(&self) {
        self.shared.focus.store(self.id, Ordering::Release);
        self.shared.output_gen.fetch_add(1, Ordering::Release);
    }

    pub fn has_focus(&self) -> bool {
        self.shared.focus.load(Ordering::Acquire) == self.id
    }

    pub fn permission_hint(&self) -> PermissionHint {
        *lock(&self.shared.hint)
    }

    pub fn recenter_imu(&self) {
        self.shared.recenter.store(true, Ordering::Release);
    }

    pub fn connected_devices(&self) -> Vec<DeviceSummary> {
        lock(&self.shared.devices).clone()
    }

    pub fn select_device(&self, id: Option<String>) {
        *lock(&self.shared.selected) = id;
    }
}

impl Drop for HubClient {
    fn drop(&mut self) {
        let released = self
            .shared
            .focus
            .compare_exchange(self.id, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if released {
            *lock(&self.shared.output) = OutputCommand::default();
            self.shared.output_gen.fetch_add(1, Ordering::Release);
        }
    }
}

/// Tries each driver in priority order; the first connected one wins.
struct ChainDriver {
    drivers: Vec<Box<dyn ControllerDriver>>,
    active: usize,
}

impl ControllerDriver for ChainDriver {
    fn poll(&mut self, dt_s: f32) -> Option<ControllerSnapshot> {
        for (i, d) in self.drivers.iter_mut().enumerate() {
            if let Some(s) = d.poll(dt_s) {
                if s.connected {
                    self.active = i;
                    return Some(s);
                }
            }
        }
        None
    }
    fn send_output(&mut self, cmd: &OutputCommand) {
        if let Some(d) = self.drivers.get_mut(self.active) {
            d.send_output(cmd);
        }
    }
    fn device_id(&self) -> &str {
        self.drivers.get(self.active).map_or("", |d| d.device_id())
    }
    fn recenter_imu(&mut self) {
        for d in &mut self.drivers {
            d.recenter_imu();
        }
    }
    fn permission_hint(&self) -> PermissionHint {
        self.drivers
            .iter()
            .map(|d| d.permission_hint())
            .find(|h| *h != PermissionHint::None)
            .unwrap_or_default()
    }
}

#[allow(unused_mut, unused_variables)]
fn default_driver() -> Box<dyn ControllerDriver> {
    let claimed = crate::ClaimedSlots::new();
    let mut drivers: Vec<Box<dyn ControllerDriver>> = Vec::new();
    #[cfg(feature = "hid")]
    if let Some(d) = crate::hid_driver::DualSenseHidDriver::new(claimed.clone()) {
        drivers.push(Box::new(d));
    }
    #[cfg(feature = "gilrs")]
    if let Some(d) = crate::gilrs_driver::GilrsFallbackDriver::new(claimed.clone()) {
        drivers.push(Box::new(d));
    }
    Box::new(ChainDriver { drivers, active: 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_focus_arbitrates_between_two_plugin_instances() {
        let hub = ControllerHub::new_for_test(MockDriver::new_dualsense());
        let inst_a = hub.subscribe();
        let inst_b = hub.subscribe();
        inst_a.claim_focus();
        assert!(inst_a.has_focus());
        assert!(!inst_b.has_focus());
        inst_b.claim_focus();
        assert!(!inst_a.has_focus());
        assert!(inst_b.has_focus());
    }

    #[test]
    fn eacces_on_hidraw_sets_udev_permission_hint_and_allows_fallback() {
        let hint = classify_hid_open_error("Permission denied (os error 13)");
        assert!(matches!(hint, PermissionHint::UdevRequired { .. }));
        let hub = ControllerHub::new_with_permission_hint(MockDriver::new_gilrs(), hint);
        let client = hub.subscribe();
        assert!(matches!(
            client.permission_hint(),
            PermissionHint::UdevRequired { .. }
        ));
    }

    #[test]
    fn throttle_caps_small_changes_to_60hz_and_passes_significant_ones() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut th = OutputThrottle::default();
        let mut cmd = OutputCommand::default();
        assert!(th.should_send(ms(0), &cmd)); // first send
        assert!(!th.should_send(ms(1), &cmd)); // unchanged
        cmd.lightbar_rgb = [1, 2, 3];
        assert!(!th.should_send(ms(5), &cmd)); // small delta inside 16.6ms
        assert!(!th.should_send(ms(16), &cmd));
        assert!(th.should_send(ms(17), &cmd)); // interval elapsed
        cmd.rumble_low = 1.0; // significant: immediate
        assert!(th.should_send(ms(18), &cmd));
    }

    #[test]
    fn snapshot_reaches_client_and_output_needs_focus() {
        let drv = MockDriver::new_dualsense();
        let sent = drv.sent.clone();
        let hub = ControllerHub::new_for_test(drv);
        let a = hub.subscribe();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !a.snapshot().connected && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(a.snapshot().connected);
        assert_eq!(a.connected_devices().len(), 1);
        let cmd = OutputCommand {
            rumble_low: 0.5,
            ..Default::default()
        };
        a.set_output(cmd); // no focus: ignored
        std::thread::sleep(Duration::from_millis(30));
        assert!(!sent.lock().unwrap().contains(&cmd));
        a.claim_focus();
        a.set_output(cmd);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !sent.lock().unwrap().contains(&cmd) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(sent.lock().unwrap().contains(&cmd));
    }

    #[test]
    fn dropping_focus_holder_releases_focus_and_stops_output() {
        let drv = MockDriver::new_dualsense();
        let sent = drv.sent.clone();
        let hub = ControllerHub::new_for_test(drv);
        let a = hub.subscribe();
        let b = hub.subscribe();
        a.claim_focus();
        a.set_output(OutputCommand {
            rumble_low: 1.0,
            ..Default::default()
        });
        drop(a);
        assert!(!b.has_focus());
        assert_eq!(*lock(&hub.shared.output), OutputCommand::default());
        let deadline = Instant::now() + Duration::from_secs(2);
        while sent.lock().unwrap().last() != Some(&OutputCommand::default())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(sent.lock().unwrap().last(), Some(&OutputCommand::default()));
    }
}
