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
use crate::shared::{EngineLink, Msg, Shared};
use pulsepad_controller::HubClient;
use pulsepad_core::{OutputCommand, PAD_COUNT};
use pulsepad_dsp::wav_loader::WavLoader;
use pulsepad_dsp::{EngineCommand, EngineTelemetry, PresetStore};
use pulsepad_ui::ControllerEntry;
use rtrb::Producer;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

pub fn default_preset_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("pulsepad")
        .join("presets")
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
    preset_dir: PathBuf,
    #[cfg(test)]
    sent: (usize, usize),
}

impl Worker {
    pub fn new(
        shared: Arc<Shared>,
        client: HubClient,
        fft_out: Producer<f32>,
        preset_dir: PathBuf,
    ) -> Self {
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
            preset_dir,
            #[cfg(test)]
            sent: (0, 0),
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

    fn request_pad_loads(&mut self) {
        let sr = self.link.as_ref().map_or(48_000, |l| l.sample_rate);
        let paths = self.shared.params.lock_state().pad_paths.clone();
        for (pad, path) in paths {
            self.loader.request(pad, PathBuf::from(path), sr);
        }
    }

    pub fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Attach(link) => {
                self.link = Some(link);
                self.pending.clear();
                self.loader.invalidate_all();
                self.send_effective(true);
                self.request_pad_loads();
            }
            Msg::PresetLoaded => self.send_effective(true),
            Msg::Panic => {
                self.shared.panic_flag.store(true, Ordering::Release);
                self.send_effective(true); // flushes router, synth, sampler
            }
            Msg::DropWav { pad, path } => {
                if pad < PAD_COUNT {
                    let sr = self.link.as_ref().map_or(48_000, |l| l.sample_rate);
                    self.loader.request(pad, path, sr);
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
        for done in self.loader.poll() {
            match done.result {
                Ok(buf) => {
                    {
                        let mut st = self.shared.params.lock_state();
                        st.pad_paths.retain(|(p, _)| *p != done.pad);
                        st.pad_paths
                            .push((done.pad, done.path.to_string_lossy().into_owned()));
                    }
                    self.queue(EngineCommand::SwapPad { pad: done.pad, buf });
                }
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
    }

    /// Test hook: (UpdateParams, LoadPreset) counts sent to the engine so far.
    #[cfg(test)]
    pub(crate) fn sent_counts(&self) -> (usize, usize) {
        self.sent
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
