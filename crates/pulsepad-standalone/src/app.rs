//! OS-independent application core: owns the audio host, MIDI worker, controller clients and
//! preset state, turns [`UiAction`]s into engine commands and publishes a [`UiViewState`].
//! Everything here is driven through traits ([`AudioBackend`], [`MidiBackend`]) so the whole
//! bridge is testable without devices.
use crate::audio_host::{
    build_engine, AudioBackend, AudioConfig, AudioHost, EngineHandles, Meters,
};
use crate::bridge::apply_param;
use crate::midi_host::{select_midi_port, MidiBackend, NO_MIDI_LABEL};
use crate::settings::{AppSettings, MIDI_OFF};
use crate::wav_loader::WavLoader;
use crate::worker::{MidiStatus, WorkerHandle};
use pulsepad_controller::{ControllerHub, HubClient};
use pulsepad_core::{Preset, PAD_COUNT};
use pulsepad_dsp::{factory_presets, EngineCommand, EngineTelemetry, PresetStore};
use pulsepad_ui::{AudioSettingsChange, ControllerEntry, UiAction, UiViewState};
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

const UI_FFT_RING: usize = 32_768;

fn missing(name: &str) -> String {
    format!("saved device \"{name}\" not found, using default")
}

/// `<data_dir>/pulsepad/presets`.
pub fn default_preset_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("pulsepad")
        .join("presets")
}

pub struct HostApp {
    hub: Arc<ControllerHub>,
    ui_client: HubClient,
    audio: AudioHost,
    midi: Box<dyn MidiBackend>,
    worker: WorkerHandle,
    midi_status: MidiStatus,
    cmd_tx: Option<Producer<EngineCommand>>,
    telemetry_rx: Option<Consumer<EngineTelemetry>>,
    meters: Option<Arc<Meters>>,
    sample_rate: u32,
    pending: VecDeque<EngineCommand>,
    presets: Vec<Preset>,
    preset_index: usize,
    preset: Preset,
    preset_dirty: bool,
    preset_dir: PathBuf,
    loader: WavLoader,
    pad_paths: Vec<(usize, PathBuf)>,
    audio_devices: Vec<String>,
    midi_ports: Vec<String>,
    current_midi: Option<String>,
    selected_controller: Option<String>,
    last_telemetry: EngineTelemetry,
    forwarded_output: Option<pulsepad_core::OutputCommand>,
    peak: (f32, f32),
    status: String,
    last_midi_err: String,
    view: UiViewState,
    /// What is saved: the user's last choices, even ones not available right now.
    settings: AppSettings,
    settings_path: PathBuf,
}

impl Drop for HostApp {
    /// Reset rumble / lightbar / trigger resistance: the hub thread outlives nothing once the
    /// last client is gone, so give it a moment to write the default output to the device.
    fn drop(&mut self) {
        self.ui_client.claim_focus();
        self.ui_client
            .set_output(pulsepad_core::OutputCommand::default());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

impl HostApp {
    /// Build the app and start audio + MIDI. Failures to open devices are not fatal: they are
    /// reported in [`Self::status`] and the user can pick another device in the UI.
    /// The returned consumer is the long-lived FFT ring for `PulsePadUi::new`.
    pub fn new(
        hub: Arc<ControllerHub>,
        backend: Box<dyn AudioBackend>,
        midi: Box<dyn MidiBackend>,
        preset_dir: PathBuf,
        settings_path: PathBuf,
    ) -> (Self, Consumer<f32>) {
        let (fft_out, fft_rx) = RingBuffer::<f32>::new(UI_FFT_RING);
        let midi_status = MidiStatus::default();
        let worker = WorkerHandle::spawn(fft_out, midi_status.clone());
        let settings = AppSettings::load(&settings_path);
        let mut notes = Vec::new();
        let mut presets = factory_presets();
        presets.extend(PresetStore::load_user_presets(&preset_dir));
        let preset_index = settings
            .preset_name
            .as_ref()
            .and_then(|n| presets.iter().position(|p| &p.name == n))
            .unwrap_or(0);
        let preset = presets.get(preset_index).cloned().unwrap_or_default();
        // Audio: the saved device if it is still there, else the system default.
        let device = match &settings.output_device {
            Some(d) if backend.output_devices().contains(d) => Some(d.clone()),
            Some(d) => {
                notes.push(missing(d));
                None
            }
            None => None,
        };
        let config = AudioConfig {
            device,
            buffer_size: settings.buffer_size,
            ..AudioConfig::default()
        };
        let ui_client = hub.subscribe();
        let mut app = Self {
            hub,
            ui_client,
            audio: AudioHost::new(backend, config),
            midi,
            worker,
            midi_status,
            cmd_tx: None,
            telemetry_rx: None,
            meters: None,
            sample_rate: crate::audio_host::PREFERRED_SAMPLE_RATE,
            pending: VecDeque::new(),
            presets,
            preset_index,
            preset,
            preset_dirty: false,
            preset_dir,
            loader: WavLoader::default(),
            pad_paths: Vec::new(),
            audio_devices: Vec::new(),
            midi_ports: Vec::new(),
            current_midi: None,
            selected_controller: None,
            last_telemetry: EngineTelemetry::default(),
            forwarded_output: None,
            peak: (0.0, 0.0),
            status: String::new(),
            last_midi_err: String::new(),
            view: UiViewState::default(),
            settings,
            settings_path,
        };
        if let Err(e) = app.open_audio() {
            notes.push(format!("audio: {e}"));
        }
        app.claim_focus();
        app.refresh_devices();
        // MIDI: "none" is off; a saved port that is gone falls back to the automatic choice
        // (which never picks the Windows built-in synth).
        let midi = match app.settings.midi_out.clone() {
            Some(m) if m == MIDI_OFF => None,
            saved => {
                if let Some(m) = saved.as_deref() {
                    if !app.midi_ports.iter().any(|p| p == m) {
                        notes.push(missing(m));
                    }
                }
                select_midi_port(&app.midi_ports, saved.as_deref())
                    .map(|i| app.midi_ports[i].clone())
            }
        };
        app.set_midi_out(midi);
        app.status = notes.join("; ");
        (app, fft_rx)
    }

    /// Persist the current choices; a failure only shows in the status line.
    fn save_settings(&mut self) {
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.status = format!("settings: {e}");
        }
    }

    pub fn status(&self) -> &str {
        &self.status
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn view(&self) -> &UiViewState {
        &self.view
    }
    pub fn loaded_pads(&self) -> &[(usize, PathBuf)] {
        &self.pad_paths
    }
    pub fn audio(&self) -> &AudioHost {
        &self.audio
    }

    fn open_audio(&mut self) -> Result<(), String> {
        let mut slot = None;
        let (hub, preset) = (&self.hub, &self.preset);
        let mut build = |sr: u32| {
            let (core, h) = build_engine(sr, hub.subscribe(), preset);
            slot = Some(h);
            core
        };
        let r = self.audio.open(&mut build).map(|_| ());
        self.install(slot, r.is_ok());
        r
    }

    fn restart_audio(&mut self, cfg: AudioConfig) -> Result<(), String> {
        let mut slot = None;
        let (hub, preset) = (&self.hub, &self.preset);
        let mut build = |sr: u32| {
            let (core, h) = build_engine(sr, hub.subscribe(), preset);
            slot = Some(h);
            core
        };
        let r = self.audio.restart(cfg, &mut build).map(|_| ());
        // On failure `restart` may have re-opened the previous config (slot holds that engine).
        let alive = self.audio.info().is_some();
        self.install(slot, alive);
        r
    }

    /// Adopt the handles of the engine that is now streaming (or drop everything if none is).
    fn install(&mut self, handles: Option<EngineHandles>, alive: bool) {
        self.pending.clear();
        match handles.filter(|_| alive) {
            Some(h) => {
                self.sample_rate = h.sample_rate;
                self.cmd_tx = Some(h.cmd_tx);
                self.telemetry_rx = Some(h.telemetry_rx);
                self.meters = Some(h.meters);
                self.worker.attach(h.feed);
                // Samples loaded earlier belong to the old engine: drop in-flight loads and
                // reload at the new rate.
                self.loader.invalidate_all();
                for (pad, path) in self.pad_paths.clone() {
                    self.loader.request(pad, path, self.sample_rate);
                }
            }
            None => {
                self.cmd_tx = None;
                self.telemetry_rx = None;
                self.meters = None;
            }
        }
    }

    fn refresh_devices(&mut self) {
        self.audio_devices = self.audio.devices();
        self.midi_ports = self.midi.list_ports();
    }

    fn set_midi_out(&mut self, label: Option<String>) {
        match &label {
            Some(l) => self.worker.set_sink(Some(self.midi.sink_factory(l))),
            None => self.worker.set_sink(None),
        }
        self.current_midi = label;
    }

    fn queue(&mut self, cmd: EngineCommand) {
        match cmd {
            // A full preset load carries every edit made so far: it supersedes anything pending.
            EngineCommand::LoadPreset(_) => self.pending.retain(|c| {
                !matches!(
                    c,
                    EngineCommand::LoadPreset(_) | EngineCommand::UpdateParams(_)
                )
            }),
            // Only the newest parameter set matters.
            EngineCommand::UpdateParams(_) => self
                .pending
                .retain(|c| !matches!(c, EngineCommand::UpdateParams(_))),
            _ => {}
        }
        self.pending.push_back(cmd);
    }

    /// Preset switch / panic flush path (flushes notes in the engine).
    fn queue_preset(&mut self) {
        let p = Box::new(self.preset.clone());
        self.queue(EngineCommand::LoadPreset(p));
        self.preset_dirty = false;
    }

    /// Take controller focus and re-send the engine's output (rumble/lightbar/triggers),
    /// which the hub ignores for clients without focus.
    fn claim_focus(&mut self) {
        self.ui_client.claim_focus();
        self.forwarded_output = None;
    }

    /// Live knob edit path: swaps parameter values without flushing notes.
    fn queue_params(&mut self) {
        let p = Box::new(self.preset.clone());
        self.queue(EngineCommand::UpdateParams(p));
        self.preset_dirty = false;
    }

    pub fn handle_actions(&mut self, actions: Vec<UiAction>) {
        for a in actions {
            self.handle_action(a);
        }
    }

    pub fn handle_action(&mut self, action: UiAction) {
        match action {
            UiAction::SelectPreset(i) => {
                if let Some(p) = self.presets.get(i) {
                    self.preset = p.clone();
                    self.preset_index = i;
                    self.queue_preset();
                    self.settings.preset_name = Some(self.preset.name.clone());
                    self.save_settings();
                }
            }
            UiAction::SavePreset(name) => self.save_preset(name),
            // Same engine effect as the controller panic chord (notes released, voices ramped
            // out, FX tails flushed, drone off). External synths are cleared with CC123 on all
            // 16 channels as well.
            UiAction::Panic => {
                self.queue(EngineCommand::Panic);
                self.worker.all_notes_off();
            }
            UiAction::RecenterImu => self.ui_client.recenter_imu(),
            UiAction::DropWav { pad, path } => {
                if pad < PAD_COUNT {
                    self.loader.request(pad, path, self.sample_rate);
                }
            }
            UiAction::UpdateParam(change) => {
                if apply_param(&mut self.preset, &change) {
                    self.preset_dirty = true;
                }
            }
            UiAction::SelectController(id) => {
                self.ui_client.select_device(id.clone());
                self.selected_controller = id;
            }
            UiAction::ClaimFocus => self.claim_focus(),
            UiAction::OpenAudioSettings(change) => self.audio_settings(change),
            UiAction::AuditionPad { pad, down } => {
                self.queue(EngineCommand::Audition { pad, down })
            }
        }
    }

    fn save_preset(&mut self, name: String) {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let mut p = self.preset.clone();
        p.name = name.clone();
        match PresetStore::save_preset(&p, &self.preset_dir) {
            Ok(path) => {
                self.status = format!("saved {}", path.display());
                self.preset.name = name.clone();
                let idx = match self.presets.iter().position(|x| x.name == name) {
                    Some(i) => {
                        self.presets[i] = p;
                        i
                    }
                    None => {
                        self.presets.push(p);
                        self.presets.len() - 1
                    }
                };
                self.preset_index = idx;
                self.settings.preset_name = Some(name);
                self.save_settings();
            }
            Err(e) => self.status = format!("save failed: {e}"),
        }
    }

    fn audio_settings(&mut self, change: AudioSettingsChange) {
        let mut chosen = false;
        if let Some(label) = change.midi_out {
            let on = label != NO_MIDI_LABEL;
            self.settings.midi_out = Some(if on { label.clone() } else { MIDI_OFF.into() });
            self.set_midi_out(on.then_some(label));
            chosen = true;
        }
        if change.output_device.is_some() || change.buffer_size.is_some() {
            let mut cfg = self.audio.config().clone();
            if let Some(d) = &change.output_device {
                cfg.device = Some(d.clone());
            }
            if let Some(b) = change.buffer_size {
                cfg.buffer_size = b.clamp(16, 4096);
            }
            let saved = cfg.clone();
            self.status = match self.restart_audio(cfg) {
                Ok(()) => {
                    // Only what the user changed; an untouched missing device stays saved.
                    if change.output_device.is_some() {
                        self.settings.output_device = saved.device;
                    }
                    if change.buffer_size.is_some() {
                        self.settings.buffer_size = saved.buffer_size;
                    }
                    chosen = true;
                    String::new()
                }
                Err(e) => format!("audio: {e}"),
            };
            self.refresh_devices();
        }
        if chosen {
            self.save_settings();
        }
    }

    /// Once per UI frame: move finished WAVs / preset edits to the engine, drain telemetry and
    /// meters, forward haptic output to the controller and refresh the [`UiViewState`].
    pub fn tick(&mut self) -> &UiViewState {
        if let Some(e) = self.audio.take_error() {
            self.status = e;
        }
        let midi_err = self
            .midi_status
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        if midi_err != self.last_midi_err {
            if !midi_err.is_empty() {
                self.status = format!("midi: {midi_err}");
            }
            self.last_midi_err = midi_err;
        }
        for done in self.loader.poll() {
            match done.result {
                Ok(buf) => {
                    self.pad_paths.retain(|(p, _)| *p != done.pad);
                    self.pad_paths.push((done.pad, done.path));
                    self.queue(EngineCommand::SwapPad { pad: done.pad, buf });
                }
                Err(e) => self.status = format!("wav: {e}"),
            }
        }
        if self.preset_dirty {
            self.queue_params();
        }
        if let Some(tx) = self.cmd_tx.as_mut() {
            while let Some(cmd) = self.pending.pop_front() {
                if let Err(rtrb::PushError::Full(c)) = tx.push(cmd) {
                    self.pending.push_front(c);
                    break;
                }
            }
        }
        if let Some(rx) = self.telemetry_rx.as_mut() {
            while let Ok(t) = rx.pop() {
                self.last_telemetry = t;
            }
        }
        if self.forwarded_output != Some(self.last_telemetry.output) {
            self.ui_client.set_output(self.last_telemetry.output);
            self.forwarded_output = Some(self.last_telemetry.output);
        }
        if let Some(m) = &self.meters {
            let (l, r) = m.take();
            self.peak = (l.max(self.peak.0 * 0.9), r.max(self.peak.1 * 0.9));
        }
        self.publish()
    }

    fn publish(&mut self) -> &UiViewState {
        let err = self
            .midi_status
            .lock()
            .map(|s| !s.is_empty())
            .unwrap_or(false);
        let v = &mut self.view;
        v.snapshot = self.ui_client.snapshot();
        v.preset.clone_from(&self.preset);
        v.preset_names = self.presets.iter().map(|p| p.name.clone()).collect();
        v.preset_index = self.preset_index;
        v.controllers = self
            .ui_client
            .connected_devices()
            .into_iter()
            .enumerate()
            .map(|(i, d)| ControllerEntry {
                label: format!("{:?} #{}", d.kind, i + 1),
                id: d.id,
            })
            .collect();
        v.selected_controller = self.selected_controller.clone();
        v.pad_sample_names = self
            .pad_paths
            .iter()
            .filter_map(|(p, path)| Some((*p, path.file_stem()?.to_string_lossy().into_owned())))
            .collect();
        v.focus_claimed = self.ui_client.has_focus();
        v.permission_hint = self.ui_client.permission_hint();
        v.visual.peak_l = self.peak.0;
        v.visual.peak_r = self.peak.1;
        v.visual.active_voices = self.last_telemetry.active_voices;
        let base = self.current_midi.as_deref().unwrap_or(NO_MIDI_LABEL);
        v.midi_out_label = if err {
            format!("{base} (error)")
        } else {
            base.to_string()
        };
        v.audio_output_devices = self.audio_devices.clone();
        v.current_output_device = self.audio.info().map(|i| i.device.clone());
        v.buffer_size = self.audio.config().buffer_size;
        v.midi_outputs = self.midi_ports.clone();
        v.status.clone_from(&self.status);
        v.current_midi_out = self.current_midi.clone();
        &self.view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_host::{NullBackend, NullHandle};
    use crate::midi_host::{MidiSink, SinkFactory};
    use crate::settings::MIDI_OFF;
    use pulsepad_controller::hub::MockDriver;
    use pulsepad_core::{ControlId, ControllerSnapshot};
    use pulsepad_ui::ParamChange;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    type Log = Arc<Mutex<Vec<Vec<u8>>>>;

    struct Recorder(Log);
    impl MidiSink for Recorder {
        fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push(bytes.to_vec());
            Ok(())
        }
    }

    struct FakeMidi {
        log: Log,
        opened: Arc<Mutex<Vec<String>>>,
        ports: Vec<String>,
    }
    impl MidiBackend for FakeMidi {
        fn list_ports(&self) -> Vec<String> {
            self.ports.clone()
        }
        fn sink_factory(&self, label: &str) -> SinkFactory {
            let (log, opened, label) = (self.log.clone(), self.opened.clone(), label.to_string());
            Box::new(move || {
                opened.lock().unwrap().push(label);
                Ok(Box::new(Recorder(log)) as Box<dyn MidiSink>)
            })
        }
    }

    struct Rig {
        app: HostApp,
        null: NullHandle,
        log: Log,
        opened: Arc<Mutex<Vec<String>>>,
        sent: Arc<Mutex<Vec<pulsepad_core::OutputCommand>>>,
        dir: PathBuf,
    }

    fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for {what}");
    }

    fn rig(name: &str, snap: ControllerSnapshot) -> Rig {
        let dir = std::env::temp_dir().join(format!("pulsepad-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        rig_with(dir, snap, &["Fake A", "Fake B"])
    }

    /// A rig on an existing folder (presets and settings survive between rigs).
    fn rig_with(dir: PathBuf, snap: ControllerSnapshot, ports: &[&str]) -> Rig {
        let driver = MockDriver::new_dualsense().with_snapshot(snap);
        let sent = driver.sent.clone();
        let hub = ControllerHub::new_for_test(driver);
        let probe = hub.subscribe();
        wait_for("controller snapshot", || {
            probe.snapshot().connected == snap.connected
        });
        let (backend, null) = NullBackend::new();
        let log = Log::default();
        let opened = Arc::new(Mutex::new(Vec::new()));
        let midi = FakeMidi {
            log: log.clone(),
            opened: opened.clone(),
            ports: ports.iter().map(|p| p.to_string()).collect(),
        };
        let (app, _fft_rx) = HostApp::new(
            hub,
            Box::new(backend),
            Box::new(midi),
            dir.join("presets"),
            dir.join("settings.ron"),
        );
        Rig {
            app,
            null,
            log,
            opened,
            sent,
            dir,
        }
    }

    fn pressed(ids: &[ControlId]) -> ControllerSnapshot {
        let mut s = ControllerSnapshot {
            connected: true,
            ..Default::default()
        };
        for id in ids {
            s.set_button(*id, true);
        }
        s
    }

    fn render_blocks(r: &Rig, n: usize) -> Vec<f32> {
        let mut all = Vec::new();
        for _ in 0..n {
            all.extend(r.null.render(128).expect("stream open"));
        }
        all
    }

    #[test]
    fn startup_prefers_128_frames_at_48k_and_opens_default_midi() {
        let r = rig("startup", ControllerSnapshot::default());
        let info = r.null.info().unwrap();
        assert_eq!(
            (info.sample_rate, info.channels, info.buffer_frames),
            (48_000, 2, Some(128))
        );
        wait_for("midi sink opened", || !r.opened.lock().unwrap().is_empty());
        assert_eq!(r.opened.lock().unwrap()[0], "Fake A");
        assert_eq!(r.app.status(), "");
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn engine_blocks_emit_midi_bytes_and_finite_audio_from_controller_snapshot() {
        let mut r = rig("e2e", pressed(&[ControlId::Cross]));
        let audio = render_blocks(&r, 40);
        assert!(audio.iter().all(|s| s.is_finite()), "audio must be finite");
        assert!(
            audio.iter().any(|s| s.abs() > 1e-4),
            "a held pad should be audible"
        );
        wait_for("note-on on the MIDI sink", || {
            r.log
                .lock()
                .unwrap()
                .iter()
                .any(|m| m.len() == 3 && m[0] == 0x90 && m[2] > 0)
        });
        let v = r.app.tick().clone();
        assert!(
            v.visual.peak_l > 0.0 || v.visual.peak_r > 0.0,
            "meters published"
        );
        assert!(v.snapshot.button(ControlId::Cross));
        assert_eq!(v.midi_out_label, "Fake A");
        assert_eq!(v.audio_output_devices, vec![NullBackend::DEVICE]);
        assert_eq!(v.midi_outputs, vec!["Fake A", "Fake B"]);
        assert!(v.preset_names.len() >= 7);
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn select_preset_reaches_engine_silent_preset_mutes_audio_but_midi_flows() {
        let mut r = rig("preset", pressed(&[ControlId::Cross]));
        render_blocks(&r, 4);
        r.app.handle_action(UiAction::SelectPreset(6)); // factory preset 7: mute_internal_audio
        r.app.tick();
        render_blocks(&r, 4); // delivers the command + 4 ms fade
        let tail = render_blocks(&r, 8);
        assert!(
            tail.iter().all(|s| *s == 0.0),
            "preset 7 must be exactly silent"
        );
        assert_eq!(r.app.tick().preset_index, 6);
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn update_param_is_coalesced_and_save_preset_writes_user_dir() {
        let mut r = rig(
            "params",
            ControllerSnapshot {
                connected: true,
                ..Default::default()
            },
        );
        r.app.handle_actions(vec![
            UiAction::UpdateParam(ParamChange::FilterCutoff(500.0)),
            UiAction::UpdateParam(ParamChange::FilterCutoff(900.0)),
            UiAction::UpdateParam(ParamChange::QuantizeLatch(true)),
        ]);
        let v = r.app.tick().clone();
        assert_eq!(v.preset.filter.cutoff_hz, 900.0);
        assert!(v.preset.latch);
        assert_eq!(r.app.pending.len(), 0, "pending commands were delivered");
        render_blocks(&r, 2);
        r.app.handle_action(UiAction::SavePreset("My Lead".into()));
        assert!(r.dir.join("presets").join("My_Lead.ron").exists());
        let v = r.app.tick().clone();
        assert_eq!(v.preset_names.last().unwrap(), "My Lead");
        assert_eq!(v.preset_index, v.preset_names.len() - 1);
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn drop_wav_decodes_off_thread_and_is_sent_via_command_queue() {
        let mut r = rig(
            "wav",
            ControllerSnapshot {
                connected: true,
                ..Default::default()
            },
        );
        std::fs::create_dir_all(&r.dir).unwrap();
        let path = r.dir.join("kick.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..4410 {
            w.write_sample(((i as f32 * 0.05).sin() * 12_000.0) as i16)
                .unwrap();
        }
        w.finalize().unwrap();
        r.app.handle_action(UiAction::DropWav {
            pad: 2,
            path: path.clone(),
        });
        r.app.handle_action(UiAction::DropWav {
            pad: 99,
            path: path.clone(),
        }); // ignored
        wait_for("wav loaded", || {
            r.app.tick();
            !r.app.loaded_pads().is_empty()
        });
        assert_eq!(r.app.loaded_pads(), &[(2, path)]);
        render_blocks(&r, 2); // engine drains the SwapPad and reclaims the old buffer
        r.app.handle_action(UiAction::DropWav {
            pad: 1,
            path: r.dir.join("missing.wav"),
        });
        wait_for("error reported", || {
            r.app.tick();
            r.app.status().starts_with("wav:")
        });
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn choosing_none_turns_midi_off() {
        let mut r = rig("midi-none", pressed(&[]));
        r.app
            .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                midi_out: Some(NO_MIDI_LABEL.into()),
                ..Default::default()
            }));
        assert_eq!(r.app.tick().current_midi_out, None);
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn audio_settings_restart_stream_and_switch_midi_port() {
        let mut r = rig("settings", pressed(&[ControlId::Cross]));
        r.app
            .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                buffer_size: Some(256),
                midi_out: Some("Fake B".into()),
                ..Default::default()
            }));
        assert_eq!(r.null.info().unwrap().buffer_frames, Some(256));
        let audio = render_blocks(&r, 8);
        assert!(audio.iter().all(|s| s.is_finite()));
        wait_for("second midi port opened", || {
            r.opened.lock().unwrap().contains(&"Fake B".to_string())
        });
        let v = r.app.tick().clone();
        assert_eq!(
            (v.buffer_size, v.current_midi_out.as_deref()),
            (256, Some("Fake B"))
        );
        // Only the restarted engine has rendered, so the held pad's note must come from it.
        render_blocks(&r, 40);
        wait_for("note from the restarted engine", || {
            let g = r.log.lock().unwrap();
            g.iter().any(|m| m[0] & 0xF0 == 0x90)
        });
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    fn settings_in(dir: &std::path::Path) -> AppSettings {
        AppSettings::load(&dir.join("settings.ron"))
    }

    #[test]
    fn audio_midi_and_preset_choices_survive_a_restart() {
        let dir =
            std::env::temp_dir().join(format!("pulsepad-test-remember-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut r = rig_with(
            dir.clone(),
            ControllerSnapshot::default(),
            &["Fake A", "Fake B"],
        );
        assert!(
            !dir.join("settings.ron").exists(),
            "nothing saved before a choice"
        );
        r.app
            .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                output_device: Some(NullBackend::DEVICE.into()),
                buffer_size: Some(256),
                midi_out: Some(NO_MIDI_LABEL.into()),
            }));
        r.app.handle_action(UiAction::SelectPreset(3));
        let name = r.app.tick().preset.name.clone();
        drop(r);
        let s = settings_in(&dir);
        assert_eq!(s.output_device.as_deref(), Some(NullBackend::DEVICE));
        assert_eq!(s.buffer_size, 256);
        assert_eq!(s.midi_out.as_deref(), Some(MIDI_OFF));
        assert_eq!(s.preset_name.as_deref(), Some(name.as_str()));

        let mut r = rig_with(
            dir.clone(),
            ControllerSnapshot::default(),
            &["Fake A", "Fake B"],
        );
        assert_eq!(r.null.info().unwrap().buffer_frames, Some(256));
        assert_eq!(
            r.app.audio().config().device.as_deref(),
            Some(NullBackend::DEVICE)
        );
        let v = r.app.tick().clone();
        assert_eq!(v.current_midi_out, None, "MIDI stays off");
        assert_eq!(v.preset_index, 3);
        assert_eq!(v.preset.name, name);
        assert_eq!(v.status, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_saved_device_or_port_that_is_gone_falls_back_but_stays_saved() {
        let dir = std::env::temp_dir().join(format!("pulsepad-test-gone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        AppSettings {
            output_device: Some("USB Interface".into()),
            buffer_size: 512,
            midi_out: Some("Old Port".into()),
            preset_name: Some("No Such Preset".into()),
        }
        .save(&dir.join("settings.ron"))
        .unwrap();
        // The only other port is the Windows synth: automatic choice must skip it.
        let mut r = rig_with(
            dir.clone(),
            ControllerSnapshot::default(),
            &["Microsoft GS Wavetable Synth", "Loop Port"],
        );
        assert_eq!(r.app.audio().config().device, None, "default output");
        assert_eq!(r.null.info().unwrap().buffer_frames, Some(512));
        let v = r.app.tick().clone();
        assert!(
            v.status
                .contains(r#"saved device "USB Interface" not found, using default"#),
            "{}",
            v.status
        );
        assert!(v
            .status
            .contains(r#"saved device "Old Port" not found, using default"#));
        assert_eq!(v.current_midi_out.as_deref(), Some("Loop Port"));
        assert_eq!(v.preset_index, 0);
        // An unrelated choice keeps the missing device in the file ...
        r.app
            .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                buffer_size: Some(128),
                ..Default::default()
            }));
        let s = settings_in(&dir);
        assert_eq!(s.buffer_size, 128);
        assert_eq!(s.output_device.as_deref(), Some("USB Interface"));
        assert_eq!(s.midi_out.as_deref(), Some("Old Port"));
        // ... until the user picks a new one.
        r.app
            .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                output_device: Some(NullBackend::DEVICE.into()),
                midi_out: Some("Loop Port".into()),
                ..Default::default()
            }));
        let s = settings_in(&dir);
        assert_eq!(s.output_device.as_deref(), Some(NullBackend::DEVICE));
        assert_eq!(s.midi_out.as_deref(), Some("Loop Port"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_settings_save_only_shows_a_status() {
        let dir = std::env::temp_dir().join(format!("pulsepad-test-nosave-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A folder where the settings file should be: the rename fails.
        std::fs::create_dir_all(dir.join("settings.ron").join("x")).unwrap();
        let mut r = rig_with(dir.clone(), ControllerSnapshot::default(), &["Fake A"]);
        r.app.handle_action(UiAction::SelectPreset(2));
        let v = r.app.tick().clone();
        assert_eq!(v.preset_index, 2, "the choice itself still applies");
        assert!(v.status.starts_with("settings: "), "{}", v.status);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn controller_actions_reach_the_hub_client() {
        let mut r = rig(
            "ctl",
            ControllerSnapshot {
                connected: true,
                ..Default::default()
            },
        );
        r.app.handle_action(UiAction::ClaimFocus);
        r.app
            .handle_action(UiAction::SelectController(Some("mock-dualsense".into())));
        r.app.handle_action(UiAction::RecenterImu);
        let v = r.app.tick().clone();
        assert!(v.focus_claimed);
        assert_eq!(v.selected_controller.as_deref(), Some("mock-dualsense"));
        wait_for("device listed", || !r.app.tick().controllers.is_empty());
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    fn all_notes_off_on_every_channel(log: &Log) -> bool {
        let g = log.lock().unwrap();
        (0..16u8).all(|ch| g.iter().any(|m| m[..] == [0xB0 | ch, 123, 0]))
    }

    #[test]
    fn update_param_while_pad_held_emits_no_note_off_and_keeps_pad_active() {
        let mut r = rig("live", pressed(&[ControlId::Cross]));
        render_blocks(&r, 40);
        wait_for("note on", || {
            r.log.lock().unwrap().iter().any(|m| m[0] == 0x90)
        });
        r.log.lock().unwrap().clear();
        for i in 0..20 {
            r.app
                .handle_action(UiAction::UpdateParam(ParamChange::FilterCutoff(
                    500.0 + i as f32 * 100.0,
                )));
            r.app.tick();
            let audio = render_blocks(&r, 4);
            assert!(
                audio.iter().any(|s| s.abs() > 1e-4),
                "still sounding while dragging a knob"
            );
        }
        std::thread::sleep(Duration::from_millis(50));
        let g = r.log.lock().unwrap();
        assert!(
            !g.iter()
                .any(|m| m[0] & 0xF0 == 0x80 || m[..] == [0xB0, 123, 0]),
            "param edits must not emit NoteOff/AllNotesOff: {g:?}"
        );
        drop(g);
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn corrupt_wav_drop_error_text_reaches_the_view_state() {
        let mut r = rig(
            "badwav",
            ControllerSnapshot {
                connected: true,
                ..Default::default()
            },
        );
        std::fs::create_dir_all(&r.dir).unwrap();
        let bad = r.dir.join("bad.wav");
        std::fs::write(&bad, b"this is not a wav file").unwrap();
        r.app.handle_action(UiAction::DropWav { pad: 0, path: bad });
        wait_for("wav error in view", || {
            r.app.tick().status.starts_with("wav:")
        });
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    struct NoDevice;
    impl AudioBackend for NoDevice {
        fn output_devices(&self) -> Vec<String> {
            Vec::new()
        }
        fn open(
            &mut self,
            _: &AudioConfig,
            _: crate::audio_host::CoreBuilder<'_>,
        ) -> Result<crate::audio_host::StreamInfo, String> {
            Err("no audio output devices found".into())
        }
        fn close(&mut self) {}
    }

    #[test]
    fn missing_audio_device_is_reported_in_the_view_state() {
        let hub = ControllerHub::new_for_test(MockDriver::new_dualsense());
        let midi = FakeMidi {
            log: Log::default(),
            opened: Default::default(),
            ports: vec!["Fake A".into()],
        };
        let dir = std::env::temp_dir().join(format!("pulsepad-test-nodev-{}", std::process::id()));
        let (mut app, _rx) = HostApp::new(
            hub,
            Box::new(NoDevice),
            Box::new(midi),
            dir.join("presets"),
            dir.join("settings.ron"),
        );
        assert_eq!(app.tick().status, "audio: no audio output devices found");
    }

    #[test]
    fn runtime_stream_errors_reach_the_view_state() {
        let mut r = rig(
            "rt-err",
            ControllerSnapshot {
                connected: true,
                ..Default::default()
            },
        );
        assert_eq!(r.app.tick().status, "");
        r.null
            .inject_error(crate::audio_host::ErrorFlag::DEVICE_LOST);
        assert!(
            r.app.tick().status.contains("device disconnected"),
            "{}",
            r.app.view().status
        );
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn audio_restart_midi_switch_and_shutdown_send_all_notes_off_to_outgoing_sink() {
        let mut r = rig("outgoing", pressed(&[ControlId::Cross]));
        render_blocks(&r, 40);
        wait_for("note on", || {
            r.log.lock().unwrap().iter().any(|m| m[0] == 0x90)
        });
        // restart audio while the pad is held
        r.log.lock().unwrap().clear();
        r.app
            .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                buffer_size: Some(256),
                ..Default::default()
            }));
        wait_for("CC123 after audio restart", || {
            all_notes_off_on_every_channel(&r.log)
        });
        // switch MIDI port: the outgoing sink is silenced
        r.log.lock().unwrap().clear();
        r.app
            .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                midi_out: Some("Fake B".into()),
                ..Default::default()
            }));
        wait_for("CC123 after port switch", || {
            all_notes_off_on_every_channel(&r.log)
        });
        // shutdown
        r.log.lock().unwrap().clear();
        let (log, dir) = (r.log.clone(), r.dir.clone());
        drop(r.app);
        assert!(
            all_notes_off_on_every_channel(&log),
            "shutdown must silence the sink"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn startup_claims_focus_so_engine_output_reaches_the_controller() {
        let mut r = rig("focus", pressed(&[ControlId::Cross]));
        assert!(r.app.tick().focus_claimed, "focus claimed at startup");
        render_blocks(&r, 40);
        wait_for("non-default output forwarded to the driver", || {
            r.app.tick();
            r.sent
                .lock()
                .unwrap()
                .iter()
                .any(|c| *c != pulsepad_core::OutputCommand::default())
        });
        let sent = r.sent.clone();
        let dir = r.dir.clone();
        drop(r.app);
        wait_for("default output on quit", || {
            sent.lock().unwrap().last() == Some(&pulsepad_core::OutputCommand::default())
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn panic_action_queues_engine_panic_not_load_preset() {
        let mut r = rig("panicq", ControllerSnapshot::default());
        r.app.handle_action(UiAction::Panic);
        assert!(r
            .app
            .pending
            .iter()
            .any(|c| matches!(c, EngineCommand::Panic)));
        assert!(!r
            .app
            .pending
            .iter()
            .any(|c| matches!(c, EngineCommand::LoadPreset(_))));
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn pad_audition_action_queues_engine_audition() {
        let mut r = rig("auditionq", ControllerSnapshot::default());
        r.app
            .handle_action(UiAction::AuditionPad { pad: 2, down: true });
        r.app.handle_action(UiAction::AuditionPad {
            pad: 2,
            down: false,
        });
        let got: Vec<_> = r
            .app
            .pending
            .iter()
            .filter_map(|c| match c {
                EngineCommand::Audition { pad, down } => Some((*pad, *down)),
                _ => None,
            })
            .collect();
        assert_eq!(got, vec![(2, true), (2, false)]);
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn panic_flushes_held_note_and_clears_every_channel() {
        let mut r = rig("panic", pressed(&[ControlId::Cross]));
        render_blocks(&r, 40);
        wait_for("note on", || {
            r.log.lock().unwrap().iter().any(|m| m[0] == 0x90)
        });
        let note = r.log.lock().unwrap().iter().find(|m| m[0] == 0x90).unwrap()[1];
        r.app.handle_action(UiAction::Panic);
        r.app.tick();
        render_blocks(&r, 8);
        wait_for("NoteOff for the held note", || {
            r.log
                .lock()
                .unwrap()
                .iter()
                .any(|m| m[0] & 0xF0 == 0x80 && m[1] == note)
        });
        wait_for("CC123 on all 16 channels", || {
            all_notes_off_on_every_channel(&r.log)
        });
        let _ = std::fs::remove_dir_all(&r.dir);
    }
}
