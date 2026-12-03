//! OS-independent application core: owns the audio host, MIDI worker, controller clients and
//! preset state, turns [`UiAction`]s into engine commands and publishes a [`UiViewState`].
//! Everything here is driven through traits ([`AudioBackend`], [`MidiBackend`]) so the whole
//! bridge is testable without devices.
use crate::audio_host::{
    build_engine, AudioBackend, AudioConfig, AudioHost, EngineHandles, ExportBuf, LoopShared,
    Meters,
};
use crate::bridge::apply_param;
use crate::midi_host::{select_midi_port, MidiBackend, NO_MIDI_LABEL};
use crate::sample_library::SampleLibrary;
use crate::settings::{AppSettings, MIDI_OFF};
use crate::wav_loader::WavLoader;
use crate::worker::{MidiStatus, WorkerHandle};
use pulsepad_controller::{ControllerHub, HubClient};
use pulsepad_core::{KitKind, PadSampleRef, Preset, PAD_COUNT};
use pulsepad_dsp::{
    factory_presets, generate_factory_kit, generate_lofi_kit, EngineCommand, EngineTelemetry,
    LayerState, LooperCommand, PresetStore, Transport, MAX_LOOP_SECONDS,
};
use pulsepad_ui::{
    AudioSettingsChange, ControllerEntry, LoopAction, LoopLayer, LoopTransport, LoopView,
    ParamChange, UiAction, UiViewState,
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

const UI_FFT_RING: usize = 32_768;

fn missing(name: &str) -> String {
    format!("saved device \"{name}\" not found, using default")
}

/// A user sample on a pad: the file it is decoded from and, once saved, its library hash.
#[derive(Clone, Debug, PartialEq)]
struct PadSample {
    path: PathBuf,
    name: String,
    sha256: Option<String>,
}

/// A finished background save (see [`HostApp::save_preset`]).
struct SaveDone {
    preset: Preset,
    /// `preset_gen` when Save was pressed.
    gen: u64,
    result: Result<PathBuf, String>,
}

/// Off the UI thread: import the pads' samples, then write the preset (never if an import
/// failed).
fn save_job(
    p: &mut Preset,
    pads: &[(usize, PadSample)],
    library: &SampleLibrary,
    dir: &std::path::Path,
) -> Result<PathBuf, String> {
    let mut refs = Vec::with_capacity(pads.len());
    for (pad, s) in pads {
        let sha256 = match &s.sha256 {
            Some(h) => h.clone(),
            None => library
                .import(&s.path)
                .map_err(|e| format!("sample on pad {}: {e}", pad + 1))?,
        };
        refs.push(PadSampleRef {
            pad: *pad as u8,
            name: s.name.clone(),
            sha256,
        });
    }
    p.pad_samples = refs;
    PresetStore::save_preset(p, dir).map_err(|e| e.to_string())
}

/// `<data_dir>/pulsepad/presets`.
pub fn default_preset_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("pulsepad")
        .join("presets")
}

/// Hold time that turns a Create / Options press into Clear / Undo.
const LOOP_HOLD: std::time::Duration = std::time::Duration::from_millis(600);

/// One Create or Options press: when it started, and whether it has already acted (a hold
/// fired) or must not act (the panic chord was down during it).
#[derive(Copy, Clone, Debug, Default)]
struct Press {
    since: Option<std::time::Instant>,
    spent: bool,
}

impl Press {
    /// Advance by one tick; returns `Some(true)` for a hold that just reached LOOP_HOLD,
    /// `Some(false)` for a tap that was just released, `None` otherwise.
    fn step(&mut self, down: bool, chord: bool, now: std::time::Instant) -> Option<bool> {
        if chord {
            self.spent = true;
        }
        match (down, self.since) {
            (true, None) => {
                self.since = Some(now);
                self.spent = chord;
                None
            }
            (true, Some(t)) if !self.spent && now.duration_since(t) >= LOOP_HOLD => {
                self.spent = true;
                Some(true)
            }
            (false, Some(_)) => {
                self.since = None;
                (!std::mem::take(&mut self.spent)).then_some(false)
            }
            _ => None,
        }
    }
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
    gain: Option<Arc<crate::audio_host::OutputGain>>,
    sample_rate: u32,
    pending: VecDeque<EngineCommand>,
    presets: Vec<Preset>,
    preset_index: usize,
    preset: Preset,
    preset_dirty: bool,
    preset_dir: PathBuf,
    loader: WavLoader,
    library: SampleLibrary,
    /// Newest load asked for per pad (`None`: the factory sound); becomes `pads[i]` on arrival.
    requested: Vec<Option<PadSample>>,
    /// What each pad of the running engine plays (`None`: the factory sound).
    pads: Vec<Option<PadSample>>,
    save_tx: Sender<SaveDone>,
    save_rx: Receiver<SaveDone>,
    /// Bumped on every preset selection: a save that finishes later only adds to the list.
    preset_gen: u64,
    /// The drum kit the engine holds on its pads (it swaps kits on a preset load).
    kit: KitKind,
    /// Controller buttons at the last tick (for L3 / R3 / PS presses).
    prev_buttons: u32,
    /// Create / Options presses in progress (tap vs hold for the looper).
    create_press: Press,
    options_press: Press,
    loop_tx: Option<Producer<LooperCommand>>,
    loop_state: Option<Arc<LoopShared>>,
    /// Metronome choice made this session (`None`: the looper's default).
    loop_metronome: Option<bool>,
    /// Status note set when an audio restart threw a loop away.
    loop_note: String,
    export_dir: PathBuf,
    export_tx: Option<Producer<ExportBuf>>,
    export_rx: Option<Consumer<ExportBuf>>,
    /// An export is in flight (audio thread copying, or the WAV being written).
    exporting: bool,
    export_done_tx: Sender<Result<PathBuf, String>>,
    export_done_rx: Receiver<Result<PathBuf, String>>,
    /// Added to `Instant::now()` so tests can hold buttons without sleeping.
    #[cfg(test)]
    time_shift: std::time::Duration,
    /// Every command sent to the looper, in order.
    #[cfg(test)]
    loop_sent: Vec<LooperCommand>,
    /// Every sample sent to the engine (pad, source file; empty for the factory sound).
    #[cfg(test)]
    swaps: Vec<(usize, PathBuf)>,
    /// Names of the buffers sent to the engine, in order (pad, buffer name).
    #[cfg(test)]
    swap_names: Vec<(usize, String)>,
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
        library: SampleLibrary,
        export_dir: PathBuf,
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
        let (save_tx, save_rx) = mpsc::channel();
        let (export_done_tx, export_done_rx) = mpsc::channel();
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
            gain: None,
            sample_rate: crate::audio_host::PREFERRED_SAMPLE_RATE,
            pending: VecDeque::new(),
            presets,
            preset_index,
            preset,
            preset_dirty: false,
            preset_dir,
            loader: WavLoader::default(),
            library,
            requested: vec![None; PAD_COUNT],
            pads: vec![None; PAD_COUNT],
            save_tx,
            save_rx,
            preset_gen: 0,
            kit: KitKind::Classic,
            prev_buttons: 0,
            create_press: Press::default(),
            options_press: Press::default(),
            loop_tx: None,
            loop_state: None,
            loop_metronome: None,
            loop_note: String::new(),
            export_dir,
            export_tx: None,
            export_rx: None,
            exporting: false,
            export_done_tx,
            export_done_rx,
            #[cfg(test)]
            time_shift: std::time::Duration::ZERO,
            #[cfg(test)]
            loop_sent: Vec::new(),
            #[cfg(test)]
            swaps: Vec::new(),
            #[cfg(test)]
            swap_names: Vec::new(),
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
        app.kit = app.preset.kit; // the engine was built with this preset's kit
        notes.extend(app.load_preset_samples());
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
    /// Pads playing a user sample, and the file it was decoded from.
    pub fn loaded_pads(&self) -> Vec<(usize, PathBuf)> {
        self.pads
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((i, s.as_ref()?.path.clone())))
            .collect()
    }

    /// Ask for `s` on `pad` (`None`: the factory sound), decoded off-thread.
    fn request_pad(&mut self, pad: usize, s: Option<PadSample>) {
        match &s {
            Some(s) => self.loader.request(pad, s.path.clone(), self.sample_rate),
            None => {
                let sr = self.sample_rate;
                let kit = self.preset.kit;
                self.loader.request_with(pad, PathBuf::new(), move || {
                    match kit {
                        KitKind::Classic => generate_factory_kit(sr),
                        KitKind::LoFi => generate_lofi_kit(sr),
                    }
                    .into_iter()
                    .nth(pad)
                    .ok_or_else(|| "no factory sample".to_string())
                });
            }
        }
        self.requested[pad] = s;
    }

    /// Put the current preset's saved samples on the pads (factory sound elsewhere). Loads still
    /// in flight from before are cancelled. Returns a note per sample whose file is gone.
    fn load_preset_samples(&mut self) -> Vec<String> {
        let mut notes = Vec::new();
        // A kit change swapped every engine pad (user samples went to the spare kit): send
        // each pad again, the saved sample or the new kit's sound.
        let kit_changed = self.preset.kit != self.kit;
        self.kit = self.preset.kit;
        for pad in 0..PAD_COUNT {
            self.loader.cancel(pad);
            let saved = self
                .preset
                .pad_samples
                .iter()
                .find(|r| r.pad as usize == pad)
                .cloned();
            let want =
                saved.and_then(
                    |r| match self.library.path(&r.sha256).filter(|p| p.is_file()) {
                        Some(path) => Some(PadSample {
                            path,
                            name: r.name,
                            sha256: Some(r.sha256),
                        }),
                        None => {
                            notes.push(format!(
                                "missing sample {} on pad {}: drop the WAV again",
                                r.name,
                                pad + 1
                            ));
                            None
                        }
                    },
                );
            if kit_changed {
                self.request_pad(pad, want);
            } else if want.is_some() && want == self.pads[pad] {
                self.requested[pad] = want; // already playing
            } else if want.is_some() || self.pads[pad].is_some() || self.requested[pad].is_some() {
                self.request_pad(pad, want);
            }
        }
        notes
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
                if self.loop_has_layers() {
                    self.loop_note = "loop cleared (audio restarted)".into();
                }
                self.loop_tx = Some(h.loop_tx);
                self.loop_state = Some(h.loop_state);
                self.export_tx = Some(h.export_tx);
                self.export_rx = Some(h.export_rx);
                self.exporting = false; // a buffer in flight went with the old engine
                self.send_loop_setup();
                h.gain.set(self.settings.master_volume);
                self.gain = Some(h.gain);
                self.worker.attach(h.feed);
                // The new engine starts with the factory kit: drop in-flight loads and reload
                // every user sample at the new rate.
                self.loader.invalidate_all();
                self.pads = vec![None; PAD_COUNT];
                for pad in 0..PAD_COUNT {
                    if let Some(s) = self.requested[pad].clone() {
                        self.request_pad(pad, Some(s));
                    }
                }
            }
            None => {
                if self.loop_has_layers() {
                    self.loop_note = "loop cleared (audio stopped)".into();
                }
                self.cmd_tx = None;
                self.telemetry_rx = None;
                self.meters = None;
                self.gain = None;
                self.loop_tx = None;
                self.loop_state = None;
                self.export_tx = None;
                self.export_rx = None;
                self.exporting = false;
            }
        }
    }

    fn loop_has_layers(&self) -> bool {
        self.loop_state
            .as_ref()
            .is_some_and(|s| s.get().layers.iter().any(|l| *l != LayerState::Empty))
    }

    /// Re-apply the remembered looper setup to a fresh looper.
    fn send_loop_setup(&mut self) {
        let s = &self.settings;
        let mut cmds = vec![
            LooperCommand::SetBpm(s.loop_bpm),
            LooperCommand::SetBeatsPerBar(s.loop_beats),
            LooperCommand::SetOffsetMs(s.loop_offset_ms),
        ];
        if let Some(on) = self.loop_metronome {
            cmds.push(LooperCommand::SetMetronome(on));
        }
        for c in cmds {
            self.send_loop(c);
        }
    }

    /// Queue one looper command; a full queue drops it and says so (never blocks).
    fn send_loop(&mut self, c: LooperCommand) {
        #[cfg(test)]
        self.loop_sent.push(c);
        if let Some(tx) = self.loop_tx.as_mut() {
            if tx.push(c).is_err() {
                self.status = "looper busy: command dropped".into();
            }
        }
    }

    /// The looper only accepts tempo / meter while it is idle; remember only what it takes.
    fn loop_idle(&self) -> bool {
        self.loop_state
            .as_ref()
            .is_none_or(|s| s.get().transport == Transport::Idle)
    }

    fn loop_action(&mut self, a: LoopAction) {
        let cmd = match a {
            LoopAction::Record => LooperCommand::Record,
            LoopAction::PlayStop => LooperCommand::PlayStop,
            LoopAction::Undo => LooperCommand::Undo,
            LoopAction::Clear => LooperCommand::Clear,
            LoopAction::SetBpm(v) => {
                if self.loop_idle() {
                    self.settings.loop_bpm = v;
                    self.settings = std::mem::take(&mut self.settings).normalized();
                    self.save_settings();
                }
                LooperCommand::SetBpm(v)
            }
            LoopAction::SetBeatsPerBar(v) => {
                if self.loop_idle() {
                    self.settings.loop_beats = v;
                    self.settings = std::mem::take(&mut self.settings).normalized();
                    self.save_settings();
                }
                LooperCommand::SetBeatsPerBar(v)
            }
            LoopAction::SetMetronome(on) => {
                self.loop_metronome = Some(on);
                LooperCommand::SetMetronome(on)
            }
            LoopAction::SetLayerMuted { layer, muted } => LooperCommand::SetLayerMuted {
                layer: layer.min(u8::MAX as usize) as u8,
                muted,
            },
            LoopAction::SetOffsetMs(v) => {
                self.settings.loop_offset_ms = v;
                self.settings = std::mem::take(&mut self.settings).normalized();
                self.save_settings();
                LooperCommand::SetOffsetMs(self.settings.loop_offset_ms)
            }
            LoopAction::Export => {
                self.start_export();
                return;
            }
        };
        self.send_loop(cmd);
    }

    /// Hand the audio thread a buffer to fill with one pass of the loop mix.
    fn start_export(&mut self) {
        if self.exporting {
            return;
        }
        if !self.loop_has_layers() {
            self.status = "nothing to export: record a loop first".into();
            return;
        }
        let frames = (MAX_LOOP_SECONDS * self.sample_rate as f32).ceil() as usize;
        let buf = ExportBuf {
            data: vec![0.0; 2 * frames],
            frames: 0,
        };
        match self.export_tx.as_mut().map(|tx| tx.push(buf)) {
            Some(Ok(())) => self.exporting = true,
            _ => self.status = "export: audio is not running".into(),
        }
    }

    /// Take a filled export buffer back and write it off the UI thread; report the result.
    fn poll_export(&mut self) {
        if let Some(buf) = self.export_rx.as_mut().and_then(|rx| rx.pop().ok()) {
            let n = (2 * buf.frames).min(buf.data.len());
            if buf.data[..n].iter().all(|&x| x == 0.0) {
                self.status = "nothing to export: the loop is silent".into();
                self.exporting = false;
            } else {
                let (dir, sr, tx) = (
                    self.export_dir.clone(),
                    self.sample_rate,
                    self.export_done_tx.clone(),
                );
                let secs = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                std::thread::spawn(move || {
                    let name = crate::export::export_name(secs);
                    let r = crate::export::write_loop_wav(&dir, &name, sr, &buf.data[..n]);
                    let _ = tx.send(r);
                });
            }
        }
        while let Ok(r) = self.export_done_rx.try_recv() {
            self.exporting = false;
            self.status = match r {
                Ok(p) => format!("exported {}", p.display()),
                Err(e) => format!("export: {e}"),
            };
        }
    }

    fn now(&self) -> std::time::Instant {
        #[cfg(test)]
        return std::time::Instant::now() + self.time_shift;
        #[cfg(not(test))]
        std::time::Instant::now()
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
                    self.preset_gen += 1;
                    self.settings.preset_name = Some(self.preset.name.clone());
                    self.save_settings();
                    let notes = self.load_preset_samples();
                    if !notes.is_empty() {
                        self.status = notes.join("; ");
                    }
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
                    let name = path
                        .file_stem()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let s = PadSample {
                        path,
                        name,
                        sha256: None,
                    };
                    self.request_pad(pad, Some(s));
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
            UiAction::Loop(a) => self.loop_action(a),
            UiAction::SetMasterVolume(v) => {
                self.settings.master_volume = v;
                self.settings = std::mem::take(&mut self.settings).normalized();
                if let Some(g) = &self.gain {
                    g.set(self.settings.master_volume);
                }
                self.save_settings();
            }
        }
    }

    fn save_preset(&mut self, name: String) {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        // The preset as it is now; samples are copied into the library on a worker thread
        // and the preset is written only once every copy succeeded.
        let mut p = self.preset.clone();
        p.name = name;
        let pads: Vec<(usize, PadSample)> = self
            .pads
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((i, s.clone()?)))
            .collect();
        let (library, dir) = (self.library.clone(), self.preset_dir.clone());
        let (tx, gen) = (self.save_tx.clone(), self.preset_gen);
        self.status = format!("saving {}", p.name);
        std::thread::spawn(move || {
            let result = save_job(&mut p, &pads, &library, &dir);
            let _ = tx.send(SaveDone {
                preset: p,
                gen,
                result,
            });
        });
    }

    fn finish_save(&mut self, done: SaveDone) {
        let path = match done.result {
            Ok(path) => path,
            Err(e) => {
                self.status = format!("save failed: {e}");
                return;
            }
        };
        self.status = format!("saved {}", path.display());
        let p = done.preset;
        let name = p.name.clone();
        let idx = match self.presets.iter().position(|x| x.name == name) {
            Some(i) => {
                self.presets[i] = p.clone();
                i
            }
            None => {
                self.presets.push(p.clone());
                self.presets.len() - 1
            }
        };
        // Still on the preset that was saved: it now is that saved preset.
        if done.gen == self.preset_gen {
            self.preset.name = name.clone();
            self.preset.pad_samples = p.pad_samples;
            self.preset_index = idx;
            self.settings.preset_name = Some(name);
            self.save_settings();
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
                    std::mem::take(&mut self.loop_note)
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
        while let Ok(done) = self.save_rx.try_recv() {
            self.finish_save(done);
        }
        for done in self.loader.poll() {
            let pad = done.pad;
            match done.result {
                Ok(buf) => {
                    // Only the newest request for the pad may reach the engine.
                    let fits = match &self.requested[pad] {
                        Some(s) => s.path == done.path,
                        None => done.path.as_os_str().is_empty(),
                    };
                    if fits {
                        self.pads[pad] = self.requested[pad].clone();
                        #[cfg(test)]
                        {
                            self.swaps.push((pad, done.path));
                            self.swap_names.push((pad, buf.name.clone()));
                        }
                        self.queue(EngineCommand::SwapPad { pad, buf });
                    }
                }
                Err(e) => {
                    self.status = format!("wav: {e}");
                    // A broken library file: the factory sound, not the last preset's sample.
                    if self.requested[pad]
                        .as_ref()
                        .is_some_and(|s| s.sha256.is_some())
                    {
                        self.request_pad(pad, None);
                    } else {
                        self.requested[pad] = self.pads[pad].clone();
                    }
                }
            }
        }
        let snap = self.ui_client.snapshot();
        self.controller_buttons(&snap);
        self.poll_export();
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

    /// App-level controller buttons, on press: L3 latch, R3 arpeggiator, PS next preset
    /// (previous with L1 held). Looper: Create tap = Record, hold = Clear; Options tap =
    /// Play/Stop, hold = Undo; never while both are down (the engine's panic chord).
    /// (Mute and the touchpad click are handled by the engine.)
    fn controller_buttons(&mut self, snap: &pulsepad_core::ControllerSnapshot) {
        use pulsepad_core::ControlId;
        let now = if snap.connected { snap.buttons } else { 0 };
        let prev = std::mem::replace(&mut self.prev_buttons, now);
        if !snap.connected {
            // A lost controller is not a release.
            self.create_press = Press::default();
            self.options_press = Press::default();
        } else {
            let (c, o) = (
                snap.button(ControlId::Create),
                snap.button(ControlId::Options),
            );
            let t = self.now();
            match self.create_press.step(c, c && o, t) {
                Some(true) => self.loop_action(LoopAction::Clear),
                Some(false) => self.loop_action(LoopAction::Record),
                None => {}
            }
            match self.options_press.step(o, c && o, t) {
                Some(true) => self.loop_action(LoopAction::Undo),
                Some(false) => self.loop_action(LoopAction::PlayStop),
                None => {}
            }
        }
        let pressed = |id: ControlId| {
            id.button_bit()
                .is_some_and(|b| now & !prev & (1u32 << b) != 0)
        };
        if pressed(ControlId::L3) {
            let on = !self.preset.latch;
            self.handle_action(UiAction::UpdateParam(ParamChange::QuantizeLatch(on)));
        }
        if pressed(ControlId::R3) {
            let on = !self.preset.arp.enabled;
            self.handle_action(UiAction::UpdateParam(ParamChange::ArpEnabled(on)));
        }
        if pressed(ControlId::Ps) && !self.presets.is_empty() {
            // PS steps forward; with L1 held it steps back.
            let n = self.presets.len();
            let step = if snap.button(ControlId::L1) { n - 1 } else { 1 };
            let next = (self.preset_index + step) % n;
            self.handle_action(UiAction::SelectPreset(next));
        }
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
            .pads
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((i, s.as_ref()?.name.clone())))
            .collect();
        v.focus_claimed = self.ui_client.has_focus();
        v.permission_hint = self.ui_client.permission_hint();
        v.visual.peak_l = self.peak.0;
        v.visual.peak_r = self.peak.1;
        v.visual.active_voices = self.last_telemetry.active_voices;
        v.visual.muted = self.last_telemetry.output.mute_led;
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
        v.master_volume = Some(self.settings.master_volume);
        let (offset_ms, exporting) = (self.settings.loop_offset_ms, self.exporting);
        v.looper = self.loop_state.as_ref().map(|s| {
            let t = s.get();
            LoopView {
                transport: match t.transport {
                    Transport::Idle => LoopTransport::Idle,
                    Transport::CountIn => LoopTransport::CountIn,
                    Transport::Recording => LoopTransport::Recording,
                    Transport::Playing => LoopTransport::Playing,
                    Transport::Stopped => LoopTransport::Stopped,
                },
                layers: t.layers.map(|l| match l {
                    LayerState::Empty => LoopLayer::Empty,
                    LayerState::Armed => LoopLayer::Armed,
                    LayerState::Recording => LoopLayer::Recording,
                    LayerState::Playing => LoopLayer::Playing,
                    LayerState::Muted => LoopLayer::Muted,
                }),
                bpm: t.bpm,
                beats_per_bar: t.beats_per_bar,
                metronome: t.metronome,
                bars: t.bars,
                beat_pos: t.beat_pos,
                offset_ms,
                exporting,
            }
        });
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
    use pulsepad_core::PadSampleRef;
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
            SampleLibrary::new(dir.join("samples")),
            dir.join("exports"),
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
        wait_for("preset saved", || r.app.tick().status.starts_with("saved"));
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
        let path = write_wav(&r.dir, "kick", 0.05);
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
        assert_eq!(r.app.loaded_pads(), vec![(2, path)]);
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

    #[test]
    fn master_volume_scales_output_and_survives_restart() {
        let fresh = |n: &str| {
            let d = std::env::temp_dir().join(format!("pulsepad-test-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            d
        };
        let (da, db) = (fresh("vol-a"), fresh("vol-b"));
        let mut a = rig_with(da.clone(), pressed(&[ControlId::Cross]), &["Fake A"]);
        let mut b = rig_with(db.clone(), pressed(&[ControlId::Cross]), &["Fake A"]);
        b.app.handle_action(UiAction::SetMasterVolume(0.5));
        // Skip the first block: the gain ramps to its new value across it.
        let skip = 128 * 2;
        let check = |x: &[f32], y: &[f32]| {
            assert!(
                x[skip..].iter().any(|s| s.abs() > 1e-3),
                "a held pad sounds"
            );
            for (p, q) in x[skip..].iter().zip(&y[skip..]) {
                assert!((q - 0.5 * p).abs() < 1e-5, "{q} vs half of {p}");
            }
        };
        check(&render_blocks(&a, 30), &render_blocks(&b, 30));
        assert_eq!(b.app.tick().master_volume, Some(0.5));
        // The gain survives an audio restart...
        for r in [&mut a, &mut b] {
            r.app
                .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                    buffer_size: Some(256),
                    ..Default::default()
                }));
        }
        check(&render_blocks(&a, 30), &render_blocks(&b, 30));
        // ...and a new run of the app.
        drop(b);
        let mut b2 = rig_with(db.clone(), ControllerSnapshot::default(), &["Fake A"]);
        assert_eq!(b2.app.tick().master_volume, Some(0.5));
        let _ = std::fs::remove_dir_all(&da);
        let _ = std::fs::remove_dir_all(&db);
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
            ..AppSettings::default()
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

    /// A short mono 44.1 kHz sine WAV at `<dir>/<name>.wav`.
    fn write_wav(dir: &std::path::Path, name: &str, step: f32) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(format!("{name}.wav"));
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..4410 {
            w.write_sample(((i as f32 * step).sin() * 12_000.0) as i16)
                .unwrap();
        }
        w.finalize().unwrap();
        path
    }

    fn has_samples(r: &mut Rig) -> bool {
        r.app.tick();
        !r.app.loaded_pads().is_empty()
    }

    fn names(r: &mut Rig) -> Vec<(usize, String)> {
        r.app.tick().pad_sample_names.clone()
    }

    fn fresh(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pulsepad-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn dropped_samples_survive_save_restart_and_deleting_the_original() {
        let dir = fresh("keep");
        let src = dir.join("dropped");
        let kick = write_wav(&src, "kick", 0.05);
        let bytes = std::fs::read(&kick).unwrap();
        let mut r = rig_with(dir.clone(), ControllerSnapshot::default(), &["Fake A"]);
        r.app.handle_action(UiAction::DropWav {
            pad: 2,
            path: kick.clone(),
        });
        wait_for("dropped wav loaded", || has_samples(&mut r));
        r.app
            .handle_action(UiAction::SavePreset("With Kick".into()));
        wait_for("saved", || r.app.tick().status.starts_with("saved"));
        let saved = r.app.tick().preset.pad_samples.clone();
        assert_eq!(saved.len(), 1);
        assert_eq!((saved[0].pad, saved[0].name.as_str()), (2, "kick"));
        drop(r);
        std::fs::remove_dir_all(&src).unwrap();

        // Restart: the remembered preset comes back with its sample from the library.
        let mut r = rig_with(dir.clone(), ControllerSnapshot::default(), &["Fake A"]);
        assert_eq!(r.app.tick().preset.name, "With Kick");
        wait_for("library sample loaded", || has_samples(&mut r));
        let (pad, path) = r.app.loaded_pads()[0].clone();
        assert_eq!(pad, 2);
        assert!(path.starts_with(dir.join("samples")));
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "same sample");
        assert_eq!(names(&mut r), vec![(2, "kick".to_string())]);

        // A preset without samples restores the factory kit ...
        r.app.handle_action(UiAction::SelectPreset(0));
        wait_for("factory kit back", || {
            r.app.tick();
            r.app.loaded_pads().is_empty()
        });
        assert!(names(&mut r).is_empty());
        // ... and selecting the saved preset again brings the sample back.
        let idx = r
            .app
            .tick()
            .preset_names
            .iter()
            .position(|n| n == "With Kick");
        r.app.handle_action(UiAction::SelectPreset(idx.unwrap()));
        wait_for("sample back", || has_samples(&mut r));

        // Audio restart: the new engine gets the sample again.
        r.app
            .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                buffer_size: Some(256),
                ..Default::default()
            }));
        assert!(
            r.app.loaded_pads().is_empty(),
            "new engine starts on factory"
        );
        wait_for("reloaded after restart", || {
            r.app.tick();
            r.app.loaded_pads() == vec![(2, path.clone())]
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_kit_change_restores_pads_from_the_new_kit() {
        let dir = fresh("kit");
        let lo = Preset {
            name: "Lo".into(),
            kit: pulsepad_core::KitKind::LoFi,
            ..Preset::default()
        };
        PresetStore::save_preset(&lo, &dir.join("presets")).unwrap();
        let kick = write_wav(&dir.join("in"), "kick", 0.05);
        let mut r = rig_with(dir.clone(), ControllerSnapshot::default(), &["Fake A"]);
        r.app.handle_action(UiAction::DropWav {
            pad: 2,
            path: kick.clone(),
        });
        wait_for("kick", || has_samples(&mut r));
        let idx = |r: &mut Rig, n: &str| {
            r.app
                .tick()
                .preset_names
                .iter()
                .position(|x| x == n)
                .unwrap()
        };
        let lo_i = idx(&mut r, "Lo");
        r.app.swap_names.clear();
        r.app.handle_action(UiAction::SelectPreset(lo_i));
        wait_for("lo-fi hat on pad 2", || {
            r.app.tick();
            r.app.swap_names.contains(&(2, "Closed Hat".to_string()))
        });
        assert!(r.app.loaded_pads().is_empty());

        // A user sample on a lo-fi preset, then back to a classic preset: pad 2 gets the
        // classic hat again, not the user sample left in the engine's spare kit.
        r.app
            .handle_action(UiAction::DropWav { pad: 2, path: kick });
        wait_for("kick on lo-fi", || has_samples(&mut r));
        r.app.swap_names.clear();
        r.app.handle_action(UiAction::SelectPreset(0));
        wait_for("classic hat on pad 2", || {
            r.app.tick();
            r.app.swap_names.contains(&(2, "Metallic Hat".to_string()))
        });
        // Back to the lo-fi preset: every pad is sent again, so the kick left in the spare
        // kit cannot come back.
        r.app.swap_names.clear();
        r.app.handle_action(UiAction::SelectPreset(lo_i));
        wait_for("all eight lo-fi pads", || {
            r.app.tick();
            r.app.swap_names.len() >= PAD_COUNT
        });
        let pad2: Vec<_> = r.app.swap_names.iter().filter(|(p, _)| *p == 2).collect();
        assert_eq!(pad2, [&(2, "Closed Hat".to_string())]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slow_load_from_before_a_preset_change_cannot_land() {
        let dir = fresh("slow");
        let wav = write_wav(&dir.join("in"), "snare", 0.09);
        let mut r = rig_with(dir.clone(), ControllerSnapshot::default(), &["Fake A"]);
        // Dropped and never saved, then a preset change before the decode is collected.
        r.app.handle_action(UiAction::DropWav { pad: 4, path: wav });
        r.app.handle_action(UiAction::SelectPreset(1));
        std::thread::sleep(Duration::from_millis(200));
        for _ in 0..5 {
            r.app.tick();
        }
        assert!(r.app.loaded_pads().is_empty());
        assert!(names(&mut r).is_empty());

        // The selected preset's sample already plays on that pad (no new load is needed):
        // a drop still decoding must not land on top of it either.
        let kick = write_wav(&dir.join("in"), "kick", 0.05);
        r.app
            .handle_action(UiAction::DropWav { pad: 4, path: kick });
        wait_for("kick", || has_samples(&mut r));
        r.app.handle_action(UiAction::SavePreset("K".into()));
        wait_for("saved", || r.app.tick().status.starts_with("saved"));
        let k = r.app.tick().preset_index;
        r.app.handle_action(UiAction::SelectPreset(k));
        wait_for("kick from the library", || {
            r.app.tick();
            r.app.loaded_pads()[0].1.starts_with(dir.join("samples"))
        });
        let playing = r.app.loaded_pads();
        let snare = write_wav(&dir.join("in"), "snare2", 0.11);
        r.app.handle_action(UiAction::DropWav {
            pad: 4,
            path: snare.clone(),
        });
        r.app.handle_action(UiAction::SelectPreset(k));
        std::thread::sleep(Duration::from_millis(200));
        for _ in 0..5 {
            r.app.tick();
        }
        assert_eq!(r.app.loaded_pads(), playing);
        assert_eq!(names(&mut r), vec![(4, "kick".to_string())]);
        assert!(
            !r.app.swaps.iter().any(|(_, p)| *p == snare),
            "the snare never reached the engine"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_library_file_names_the_pad_and_uses_the_factory_sound() {
        let dir = fresh("missing");
        let mut p = Preset {
            name: "Lost Snare".into(),
            ..Preset::default()
        };
        p.pad_samples = vec![PadSampleRef {
            pad: 3,
            name: "snare".into(),
            sha256: "ab".repeat(32),
        }];
        PresetStore::save_preset(&p, &dir.join("presets")).unwrap();
        let mut r = rig_with(dir.clone(), ControllerSnapshot::default(), &["Fake A"]);
        let idx = r
            .app
            .tick()
            .preset_names
            .iter()
            .position(|n| n == "Lost Snare");
        r.app.handle_action(UiAction::SelectPreset(idx.unwrap()));
        assert_eq!(
            r.app.tick().status,
            "missing sample snare on pad 4: drop the WAV again"
        );
        std::thread::sleep(Duration::from_millis(100));
        r.app.tick();
        assert!(r.app.loaded_pads().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_import_saves_nothing_and_says_why() {
        let dir = fresh("noimport");
        let wav = write_wav(&dir.join("in"), "hat", 0.2);
        let mut r = rig_with(dir.clone(), ControllerSnapshot::default(), &["Fake A"]);
        r.app.handle_action(UiAction::DropWav {
            pad: 0,
            path: wav.clone(),
        });
        wait_for("loaded", || has_samples(&mut r));
        std::fs::remove_file(&wav).unwrap();
        r.app.handle_action(UiAction::SavePreset("Broken".into()));
        wait_for("save result", || {
            r.app.tick().status.starts_with("save failed")
        });
        assert!(
            r.app.status().contains("sample on pad 1"),
            "{}",
            r.app.status()
        );
        assert!(!dir.join("presets").join("Broken.ron").exists());
        assert!(!r.app.tick().preset_names.iter().any(|n| n == "Broken"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn l3_r3_and_ps_toggle_latch_arp_and_step_presets() {
        let mut r = rig("buttons", ControllerSnapshot::default());
        let press = |r: &mut Rig, id: ControlId| {
            let mut s = pressed(&[id]);
            r.app.controller_buttons(&s);
            r.app.controller_buttons(&s); // held: no repeat
            s.set_button(id, false);
            r.app.controller_buttons(&s);
        };
        let v = r.app.tick().clone();
        let (latch, arp, n) = (v.preset.latch, v.preset.arp.enabled, v.preset_names.len());
        press(&mut r, ControlId::L3);
        assert_eq!(r.app.tick().preset.latch, !latch);
        press(&mut r, ControlId::R3);
        assert_eq!(r.app.tick().preset.arp.enabled, !arp);
        press(&mut r, ControlId::L3);
        assert_eq!(r.app.tick().preset.latch, latch);
        press(&mut r, ControlId::Ps);
        assert_eq!(r.app.tick().preset_index, 1);
        for _ in 1..n {
            press(&mut r, ControlId::Ps);
        }
        assert_eq!(r.app.tick().preset_index, 0, "wraps around");
        // L1 held + PS steps back (wrapping to the last preset); PS alone steps forward.
        let mut back = pressed(&[ControlId::L1, ControlId::Ps]);
        r.app.controller_buttons(&back);
        back.set_button(ControlId::Ps, false);
        r.app.controller_buttons(&back);
        back.set_button(ControlId::L1, false);
        r.app.controller_buttons(&back);
        assert_eq!(r.app.tick().preset_index, n - 1, "L1 + PS: previous");
        press(&mut r, ControlId::Ps);
        assert_eq!(r.app.tick().preset_index, 0, "PS alone: next");
        // A disconnected controller presses nothing.
        let mut gone = pressed(&[ControlId::Ps]);
        gone.connected = false;
        r.app.controller_buttons(&gone);
        assert_eq!(r.app.tick().preset_index, 0);
        let _ = std::fs::remove_dir_all(&r.dir);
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
            SampleLibrary::new(dir.join("samples")),
            dir.join("exports"),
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

    // ----- looper -----

    const LOOP_BAR: usize = 96_000; // one 4/4 bar at 120 BPM, 48 kHz

    fn buttons(r: &mut Rig, ids: &[ControlId]) {
        let snap = pressed(ids);
        r.app.controller_buttons(&snap);
    }

    fn tap(r: &mut Rig, id: ControlId) {
        buttons(r, &[id]);
        buttons(r, &[]);
    }

    fn hold(r: &mut Rig, id: ControlId) {
        buttons(r, &[id]);
        r.app.time_shift += Duration::from_millis(600);
        buttons(r, &[id]);
        buttons(r, &[]);
    }

    fn render_frames(r: &Rig, frames: usize) {
        for _ in 0..frames.div_ceil(128) {
            r.null.render(128).expect("stream open");
        }
    }

    fn loop_view(r: &mut Rig) -> LoopView {
        render_frames(r, 128);
        r.app
            .tick()
            .looper
            .clone()
            .expect("standalone has a looper")
    }

    /// 120 BPM; count-in, one bar, closed. Leaves the loop playing.
    fn record_layer(r: &mut Rig) {
        r.app
            .handle_action(UiAction::Loop(LoopAction::SetBpm(120.0)));
        tap(r, ControlId::Create);
        render_frames(r, 2 * LOOP_BAR);
        tap(r, ControlId::Create);
        let v = loop_view(r);
        assert_eq!(v.transport, LoopTransport::Playing);
    }

    #[test]
    fn create_and_options_drive_the_looper() {
        let mut r = rig("looper-buttons", pressed(&[]));
        r.app
            .handle_action(UiAction::Loop(LoopAction::SetBpm(120.0)));
        tap(&mut r, ControlId::Create);
        assert_eq!(loop_view(&mut r).transport, LoopTransport::CountIn);
        render_frames(&r, 2 * LOOP_BAR);
        tap(&mut r, ControlId::Create);
        assert_eq!(loop_view(&mut r).transport, LoopTransport::Playing);
        // Overdub one pass, then stop.
        tap(&mut r, ControlId::Create);
        render_frames(&r, 2 * LOOP_BAR + 1024);
        assert_eq!(loop_view(&mut r).layers[1], LoopLayer::Playing);
        tap(&mut r, ControlId::Options);
        assert_eq!(loop_view(&mut r).transport, LoopTransport::Stopped);
        hold(&mut r, ControlId::Options);
        let v = loop_view(&mut r);
        assert_eq!(
            v.layers[1],
            LoopLayer::Empty,
            "undo removed the newest layer"
        );
        assert_eq!(v.layers[0], LoopLayer::Playing);
        hold(&mut r, ControlId::Create);
        let v = loop_view(&mut r);
        assert_eq!(v.transport, LoopTransport::Idle);
        assert_eq!(v.layers, [LoopLayer::Empty; 4]);
        assert_eq!(
            r.app.loop_sent.last(),
            Some(&LooperCommand::Clear),
            "a hold fires once; its release does nothing"
        );
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn panic_chord_never_reaches_the_looper() {
        let mut r = rig("looper-chord", pressed(&[]));
        let before = r.app.loop_sent.len();
        let (c, o) = (ControlId::Create, ControlId::Options);
        for (first, second, release_first) in
            [(c, o, true), (c, o, false), (o, c, true), (o, c, false)]
        {
            buttons(&mut r, &[first]);
            buttons(&mut r, &[first, second]);
            r.app.time_shift += Duration::from_millis(700);
            buttons(&mut r, &[first, second]);
            buttons(&mut r, &[if release_first { second } else { first }]);
            buttons(&mut r, &[]);
        }
        assert_eq!(r.app.loop_sent.len(), before, "{:?}", r.app.loop_sent);
        assert_eq!(loop_view(&mut r).transport, LoopTransport::Idle);
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn two_quick_create_taps_cancel_the_count_in() {
        let mut r = rig("looper-cancel", pressed(&[]));
        tap(&mut r, ControlId::Create);
        render_frames(&r, 4_800);
        tap(&mut r, ControlId::Create);
        assert_eq!(loop_view(&mut r).transport, LoopTransport::Idle);
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn loop_settings_survive_restart() {
        let dir =
            std::env::temp_dir().join(format!("pulsepad-test-loopset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut r = rig_with(dir.clone(), pressed(&[]), &["Fake A"]);
        r.app
            .handle_action(UiAction::Loop(LoopAction::SetBpm(92.0)));
        r.app
            .handle_action(UiAction::Loop(LoopAction::SetBeatsPerBar(10)));
        r.app
            .handle_action(UiAction::Loop(LoopAction::SetOffsetMs(25.0)));
        drop(r);
        let mut r = rig_with(dir.clone(), pressed(&[]), &["Fake A"]);
        let v = loop_view(&mut r);
        assert_eq!((v.bpm, v.beats_per_bar, v.offset_ms), (92.0, 10, 25.0));
        drop(r);
        std::fs::write(
            dir.join("settings.ron"),
            "(loop_bpm: 500.0, loop_beats: 30, loop_offset_ms: -999.0)",
        )
        .unwrap();
        let mut r = rig_with(dir.clone(), pressed(&[]), &["Fake A"]);
        let v = loop_view(&mut r);
        assert_eq!((v.bpm, v.beats_per_bar, v.offset_ms), (180.0, 12, -100.0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn audio_restart_clears_the_loop_and_says_so() {
        let mut r = rig("looper-restart", pressed(&[]));
        r.app
            .handle_action(UiAction::Loop(LoopAction::SetMetronome(false)));
        r.app
            .handle_action(UiAction::Loop(LoopAction::SetOffsetMs(-20.0)));
        record_layer(&mut r);
        let restart = |r: &mut Rig, b: u32| {
            r.app
                .handle_action(UiAction::OpenAudioSettings(AudioSettingsChange {
                    buffer_size: Some(b),
                    ..Default::default()
                }));
        };
        restart(&mut r, 256);
        let v = loop_view(&mut r);
        assert_eq!(v.layers, [LoopLayer::Empty; 4]);
        assert!(
            r.app.status().contains("loop cleared"),
            "{}",
            r.app.status()
        );
        assert_eq!(
            (v.bpm, v.beats_per_bar, v.metronome, v.offset_ms),
            (120.0, 4, false, -20.0)
        );
        assert!(r.app.loop_sent.contains(&LooperCommand::SetOffsetMs(-20.0)));
        restart(&mut r, 128);
        loop_view(&mut r);
        assert!(
            !r.app.status().contains("loop cleared"),
            "{}",
            r.app.status()
        );
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    // ----- export -----

    fn wavs(dir: &std::path::Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|d| {
                d.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "wav"))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Render and tick until the export finishes (or panic after 10 s).
    fn finish_export(r: &mut Rig) -> Vec<bool> {
        let mut seen = Vec::new();
        let t = Instant::now();
        loop {
            render_frames(r, 1024);
            let v = r.app.tick().looper.clone().unwrap();
            seen.push(v.exporting);
            if !v.exporting && seen.contains(&true) {
                return seen;
            }
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "export never finished"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn export_writes_one_pass_and_reports_the_path() {
        let mut r = rig("export", pressed(&[]));
        r.app
            .handle_action(UiAction::AuditionPad { pad: 4, down: true });
        r.app.tick(); // deliver the pad press before recording
        record_layer(&mut r);
        r.app.handle_action(UiAction::AuditionPad {
            pad: 4,
            down: false,
        });
        r.app.handle_action(UiAction::Loop(LoopAction::Export));
        assert!(r.app.tick().looper.clone().unwrap().exporting);
        finish_export(&mut r);
        let files = wavs(&r.dir.join("exports"));
        assert_eq!(files.len(), 1, "{files:?}");
        let path = files[0].display().to_string();
        assert!(r.app.status().contains(&path), "{}", r.app.status());
        let wav = hound::WavReader::open(&files[0]).unwrap();
        assert_eq!(wav.duration() as usize, LOOP_BAR, "one pass of the loop");
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn export_with_nothing_to_write_only_shows_a_status() {
        let mut r = rig("export-none", pressed(&[]));
        r.app.handle_action(UiAction::Loop(LoopAction::Export));
        render_frames(&r, 1024);
        r.app.tick();
        assert!(
            r.app.status().contains("nothing to export"),
            "{}",
            r.app.status()
        );
        // A recorded but fully muted loop is silent: nothing to export either.
        r.app
            .handle_action(UiAction::AuditionPad { pad: 4, down: true });
        r.app.tick(); // deliver the pad press before recording
        record_layer(&mut r);
        r.app
            .handle_action(UiAction::Loop(LoopAction::SetLayerMuted {
                layer: 0,
                muted: true,
            }));
        render_frames(&r, 1024);
        r.app.status.clear();
        r.app.handle_action(UiAction::Loop(LoopAction::Export));
        let t = Instant::now();
        while !r.app.status().contains("nothing to export") {
            assert!(t.elapsed() < Duration::from_secs(10), "{}", r.app.status());
            render_frames(&r, 1024);
            r.app.tick();
        }
        assert!(wavs(&r.dir.join("exports")).is_empty());
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn export_to_an_unwritable_folder_shows_the_error() {
        let mut r = rig("export-blocked", pressed(&[]));
        std::fs::create_dir_all(&r.dir).unwrap();
        std::fs::write(r.dir.join("exports"), b"a file, not a folder").unwrap();
        r.app
            .handle_action(UiAction::AuditionPad { pad: 4, down: true });
        r.app.tick(); // deliver the pad press before recording
        record_layer(&mut r);
        r.app.handle_action(UiAction::Loop(LoopAction::Export));
        finish_export(&mut r);
        assert!(r.app.status().starts_with("export: "), "{}", r.app.status());
        let _ = std::fs::remove_dir_all(&r.dir);
    }

    #[test]
    fn a_second_export_while_one_runs_is_ignored() {
        let mut r = rig("export-twice", pressed(&[]));
        r.app
            .handle_action(UiAction::AuditionPad { pad: 4, down: true });
        r.app.tick(); // deliver the pad press before recording
        record_layer(&mut r);
        r.app.handle_action(UiAction::Loop(LoopAction::Export));
        r.app.handle_action(UiAction::Loop(LoopAction::Export));
        finish_export(&mut r);
        render_frames(&r, 4096);
        r.app.tick();
        std::thread::sleep(Duration::from_millis(100));
        r.app.tick();
        assert_eq!(wavs(&r.dir.join("exports")).len(), 1);
        let _ = std::fs::remove_dir_all(&r.dir);
    }
}
