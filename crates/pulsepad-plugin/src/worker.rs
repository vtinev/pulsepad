//! Non-real-time housekeeping for one plugin instance (runs on its own thread, or is ticked
//! directly by tests).
//!
//! * Detects parameter / persisted-preset changes (host automation, editor edits) and sends the
//!   rebuilt preset to the audio thread: `UpdateParams` for live edits (no note flush),
//!   `LoadPreset` only on explicit preset switches / engine (re)start / panic.
//! * Owns the engine command producer, so building boxed presets (allocation) never happens on
//!   the audio thread.
//! * Drops everything the audio thread reclaims (old presets / sample buffers) and forwards the
//!   engine FFT tap to the editor's long-lived FFT ring.
//! * Decodes dropped / restored WAVs off-thread ([`WavLoader`]) and queues `SwapPad`.
//! * Owns the hub client used for haptic focus/output and publishes the editor view.
use crate::params::{fnv1a, PadSample};
use crate::shared::{EngineLink, Msg, Shared};
use base64::Engine;
use pulsepad_controller::HubClient;
use pulsepad_core::{OutputCommand, PAD_COUNT};
use pulsepad_dsp::wav_loader::WavLoader;
use pulsepad_dsp::{load_wav_from_bytes, MAX_WAV_BYTES};
use pulsepad_dsp::{EngineCommand, EngineTelemetry, PresetStore};
use pulsepad_ui::ControllerEntry;
use rtrb::Producer;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;

pub fn default_preset_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("pulsepad")
        .join("presets")
}

/// Source bytes of a freshly dropped WAV, sent from the decode thread to the worker.
struct Meta {
    pad: usize,
    path: PathBuf,
    bytes: Vec<u8>,
}

fn file_stem(p: &std::path::Path) -> String {
    p.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Read a WAV file, refusing anything over the loader's size cap before reading it.
fn read_capped(p: &std::path::Path) -> Result<Vec<u8>, pulsepad_dsp::SampleLoadError> {
    use pulsepad_dsp::SampleLoadError as E;
    let len = std::fs::metadata(p)
        .map_err(|e| E::Io(e.to_string()))?
        .len();
    if len > MAX_WAV_BYTES {
        return Err(E::TooLarge {
            bytes: len,
            max_bytes: MAX_WAV_BYTES,
        });
    }
    std::fs::read(p).map_err(|e| E::Io(e.to_string()))
}

/// Decode a saved pad sample on a loader thread: embedded bytes first, otherwise (or if they
/// are corrupt) the file at `path`, which must still match the saved hash.
fn restore_sample(s: &PadSample, sr: u32) -> Result<pulsepad_dsp::SampleBuffer, String> {
    let name = file_stem(std::path::Path::new(&s.path));
    if let Some(b64) = &s.embedded {
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
            if let Ok(buf) = load_wav_from_bytes(&bytes, sr, name.clone()) {
                return Ok(buf);
            }
        }
    }
    let path = std::path::Path::new(&s.path);
    let bytes = read_capped(path).map_err(|e| format!("missing WAV {}: {e}", s.path))?;
    if s.hash != 0 && fnv1a(&bytes) != s.hash {
        return Err(format!("missing WAV {}: file changed", s.path));
    }
    load_wav_from_bytes(&bytes, sr, name).map_err(|e| format!("missing WAV {}: {e}", s.path))
}

pub struct Worker {
    shared: Arc<Shared>,
    client: HubClient,
    link: Option<EngineLink>,
    fft_out: Producer<f32>,
    pending: VecDeque<EngineCommand>,
    last_sent: Option<pulsepad_core::Preset>,
    last_tel: EngineTelemetry,
    forwarded_output: Option<OutputCommand>,
    loader: WavLoader,
    meta_tx: Sender<Meta>,
    meta_rx: Receiver<Meta>,
    metas: HashMap<(usize, PathBuf), Vec<u8>>,
    preset_dir: PathBuf,
    #[cfg(test)]
    sent: (usize, usize),
    #[cfg(test)]
    panics_sent: usize,
}

impl Worker {
    pub fn new(
        shared: Arc<Shared>,
        client: HubClient,
        fft_out: Producer<f32>,
        preset_dir: PathBuf,
    ) -> Self {
        let (meta_tx, meta_rx) = std::sync::mpsc::channel();
        let user = PresetStore::load_user_presets(&preset_dir);
        shared.view().presets.extend(user);
        Self {
            shared,
            client,
            link: None,
            fft_out,
            pending: VecDeque::new(),
            last_sent: None,
            last_tel: EngineTelemetry::default(),
            forwarded_output: None,
            loader: WavLoader::default(),
            meta_tx,
            meta_rx,
            metas: HashMap::new(),
            preset_dir,
            #[cfg(test)]
            sent: (0, 0),
            #[cfg(test)]
            panics_sent: 0,
        }
    }

    fn queue(&mut self, cmd: EngineCommand) {
        if matches!(cmd, EngineCommand::UpdateParams(_)) {
            // Updates carry the whole preset, only the newest matters (never reorder a
            // LoadPreset behind it: replace only a trailing update).
            if let Some(EngineCommand::UpdateParams(_)) = self.pending.back() {
                self.pending.pop_back();
            }
        }
        self.pending.push_back(cmd);
    }

    fn send_effective(&mut self, load: bool) {
        let eff = self.shared.params.effective_preset();
        self.last_sent = Some(eff.clone());
        let b = Box::new(eff);
        self.queue(if load {
            EngineCommand::LoadPreset(b)
        } else {
            EngineCommand::UpdateParams(b)
        });
    }

    /// Restore the saved pad samples (embedded bytes first, then the path). The saved list is
    /// untrusted: at most one load per pad, so at most `PAD_COUNT` decode threads.
    fn request_pad_loads(&mut self) {
        let sr = self.link.as_ref().map_or(48_000, |l| l.sample_rate);
        let samples = self.shared.params.lock_state().sanitized_samples();
        for s in samples {
            let path = PathBuf::from(&s.path);
            self.loader
                .request_with(s.pad, path, move || restore_sample(&s, sr));
        }
    }

    fn request_drop(&mut self, pad: usize, path: PathBuf) {
        let sr = self.link.as_ref().map_or(48_000, |l| l.sample_rate);
        let tx = self.meta_tx.clone();
        let p = path.clone();
        self.loader.request_with(pad, path, move || {
            let bytes = read_capped(&p).map_err(|e| e.to_string())?;
            let buf = load_wav_from_bytes(&bytes, sr, file_stem(&p)).map_err(|e| e.to_string())?;
            let _ = tx.send(Meta {
                pad,
                path: p,
                bytes,
            });
            Ok(buf)
        });
    }

    pub fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Attach(link) => {
                self.link = Some(link);
                self.pending.clear();
                self.loader.invalidate_all();
                self.metas.clear();
                self.send_effective(true);
                self.request_pad_loads();
            }
            Msg::PresetLoaded => self.send_effective(true),
            Msg::Panic => {
                self.shared.panic_flag.store(true, Ordering::Release);
                // Same as the controller panic chord: release notes, ramp voices, flush FX tails,
                // drone stays off (a plain preset reload would restart the drone and keep tails).
                self.queue(EngineCommand::Panic);
            }
            Msg::DropWav { pad, path } => {
                if pad < PAD_COUNT {
                    self.request_drop(pad, path);
                }
            }
            Msg::SelectController(id) => {
                self.client.select_device(id.clone());
                self.shared.view().selected_controller = id;
            }
            Msg::ClaimFocus => {
                self.client.claim_focus();
                self.forwarded_output = None; // re-send output to the hub now that we own it
            }
            Msg::RecenterImu => self.client.recenter_imu(),
            Msg::SavePreset(name) => self.save_preset(name),
            Msg::Audition { pad, down } => self.queue(EngineCommand::Audition { pad, down }),
            Msg::Stop => {}
        }
    }

    fn save_preset(&mut self, name: String) {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let mut p = self.shared.params.effective_preset();
        p.name = name.clone();
        match PresetStore::save_preset(&p, &self.preset_dir) {
            Ok(path) => {
                let mut v = self.shared.view();
                v.status = format!("saved {}", path.display());
                let idx = match v.presets.iter().position(|x| x.name == name) {
                    Some(i) => {
                        v.presets[i] = p.clone();
                        i
                    }
                    None => {
                        v.presets.push(p.clone());
                        v.presets.len() - 1
                    }
                };
                v.preset_index = idx;
                drop(v);
                self.shared.params.lock_state().preset.name = name;
            }
            Err(e) => self.shared.view().status = format!("save failed: {e}"),
        }
    }

    /// One pass over every queue. Returns `true` if an `UpdateParams`/`LoadPreset` was newly
    /// built from changed parameters.
    pub fn tick(&mut self) -> bool {
        let mut built = false;
        while let Ok(m) = self.meta_rx.try_recv() {
            self.metas.insert((m.pad, m.path), m.bytes);
        }
        for done in self.loader.poll() {
            match done.result {
                Ok(buf) => {
                    // A fresh drop (not a state restore) carries the source bytes: remember the
                    // sample (embedded when small) in the persisted state.
                    if let Some(bytes) = self.metas.remove(&(done.pad, done.path.clone())) {
                        self.shared.params.lock_state().upsert_sample(
                            done.pad,
                            done.path.to_string_lossy().into_owned(),
                            &bytes,
                        );
                    }
                    {
                        let name = file_stem(&done.path);
                        let mut v = self.shared.view();
                        v.pad_sample_names.retain(|(p, _)| *p != done.pad);
                        v.pad_sample_names.push((done.pad, name));
                    }
                    self.queue(EngineCommand::SwapPad { pad: done.pad, buf });
                }
                Err(e) if e.starts_with("missing WAV") => self.shared.view().status = e,
                Err(e) => self.shared.view().status = format!("wav: {e}"),
            }
        }

        if self.link.is_some() {
            let eff = self.shared.params.effective_preset();
            if self.last_sent.as_ref() != Some(&eff) {
                self.shared.params.sync_into();
                self.send_effective(false);
                built = true;
            }
        }

        if let Some(link) = self.link.as_mut() {
            while let Some(cmd) = self.pending.pop_front() {
                #[cfg(test)]
                match &cmd {
                    EngineCommand::UpdateParams(_) => self.sent.0 += 1,
                    EngineCommand::LoadPreset(_) => self.sent.1 += 1,
                    EngineCommand::Panic => self.panics_sent += 1,
                    _ => {}
                }
                if let Err(rtrb::PushError::Full(c)) = link.cmd_tx.push(cmd) {
                    self.pending.push_front(c);
                    break;
                }
            }
            // Dropped here, never on the audio thread.
            while link.reclaim_rx.pop().is_ok() {}
            while let Ok(x) = link.fft_rx.pop() {
                let _ = self.fft_out.push(x);
            }
            while let Ok(t) = link.tel_rx.pop() {
                self.last_tel = t;
            }
        }

        if self.forwarded_output != Some(self.last_tel.output) {
            self.client.set_output(self.last_tel.output);
            self.forwarded_output = Some(self.last_tel.output);
        }
        self.publish();
        built
    }

    fn publish(&mut self) {
        let snapshot = self.client.snapshot();
        let focus = self.client.has_focus();
        let hint = self.client.permission_hint();
        let controllers: Vec<ControllerEntry> = self
            .client
            .connected_devices()
            .into_iter()
            .enumerate()
            .map(|(i, d)| ControllerEntry {
                label: format!("{:?} #{}", d.kind, i + 1),
                id: d.id,
            })
            .collect();
        let db = self.last_tel.master_peak_db;
        let mut v = self.shared.view();
        v.snapshot = snapshot;
        v.focus_claimed = focus;
        v.permission_hint = hint;
        v.controllers = controllers;
        v.peak = if db.is_finite() {
            10f32.powf(db / 20.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        v.active_voices = self.last_tel.active_voices;
        v.muted = self.last_tel.output.mute_led;
    }

    /// Test hook: (UpdateParams, LoadPreset) counts sent to the engine so far.
    #[cfg(test)]
    pub(crate) fn sent_counts(&self) -> (usize, usize) {
        self.sent
    }

    /// Test hook: number of `EngineCommand::Panic` sent to the engine.
    #[cfg(test)]
    pub(crate) fn panics_sent(&self) -> usize {
        self.panics_sent
    }

    /// Test hook: objects waiting in the reclaim ring.
    #[cfg(test)]
    pub(crate) fn reclaim_pending(&self) -> usize {
        self.link.as_ref().map_or(0, |l| l.reclaim_rx.slots())
    }

    /// Final state: nothing to flush; pending commands die with the engine.
    pub fn shutdown(&mut self) {
        self.pending.clear();
    }
}

/// Run `worker` until `Msg::Stop` / channel close (polls queues every 4 ms).
pub fn run(mut worker: Worker, rx: Receiver<Msg>) {
    loop {
        match rx.recv_timeout(Duration::from_millis(4)) {
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(m) => worker.handle(m),
            Err(RecvTimeoutError::Timeout) => {}
        }
        while let Ok(m) = rx.try_recv() {
            if matches!(m, Msg::Stop) {
                worker.shutdown();
                return;
            }
            worker.handle(m);
        }
        worker.tick();
    }
    worker.shutdown();
}
