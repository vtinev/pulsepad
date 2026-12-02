//! Off-thread WAV decoding for `UiAction::DropWav` (uses the engine's `load_wav_for_host`).
use pulsepad_dsp::{load_wav_for_host, SampleBuffer};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

pub struct Loaded {
    pub pad: usize,
    pub path: PathBuf,
    pub result: Result<SampleBuffer, String>,
}

pub struct WavLoader {
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
}

impl Default for WavLoader {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx }
    }
}

impl WavLoader {
    /// Decode + resample to `target_sr` on a short-lived worker thread.
    pub fn request(&self, pad: usize, path: PathBuf, target_sr: u32) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = load_wav_for_host(&path, target_sr).map_err(|e| e.to_string());
            let _ = tx.send(Loaded { pad, path, result });
        });
    }

    /// Finished loads since the last call (non-blocking).
    pub fn poll(&self) -> Vec<Loaded> {
        self.rx.try_iter().collect()
    }
}
