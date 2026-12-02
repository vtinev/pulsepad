//! Off-thread WAV decoding for `UiAction::DropWav` (uses the engine's `load_wav_for_host`).
//!
//! Every request is stamped with (audio epoch, per-pad sequence). A result is only delivered if
//! it is still the newest request for its pad *and* no audio restart happened since (the buffer
//! would have been resampled for the old engine).
use crate::{load_wav_for_host, SampleBuffer};
use pulsepad_core::PAD_COUNT;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

pub struct Loaded {
    pub pad: usize,
    pub path: PathBuf,
    pub result: Result<SampleBuffer, String>,
}

struct Tagged {
    epoch: u64,
    seq: u64,
    loaded: Loaded,
}

pub struct WavLoader {
    tx: Sender<Tagged>,
    rx: Receiver<Tagged>,
    epoch: u64,
    seq: [u64; PAD_COUNT],
}

impl Default for WavLoader {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            epoch: 0,
            seq: [0; PAD_COUNT],
        }
    }
}

impl WavLoader {
    /// Decode + resample to `target_sr` on a short-lived worker thread.
    pub fn request(&mut self, pad: usize, path: PathBuf, target_sr: u32) {
        let p = path.clone();
        self.request_with(pad, path, move || {
            load_wav_for_host(&p, target_sr).map_err(|e| e.to_string())
        });
    }

    /// Like [`Self::request`] with a custom decode job (tests gate it to force orderings).
    pub fn request_with(
        &mut self,
        pad: usize,
        path: PathBuf,
        job: impl FnOnce() -> Result<SampleBuffer, String> + Send + 'static,
    ) {
        let Some(seq) = self.seq.get_mut(pad) else {
            return;
        };
        *seq += 1;
        let (epoch, seq, tx) = (self.epoch, *seq, self.tx.clone());
        std::thread::spawn(move || {
            let result = job();
            let _ = tx.send(Tagged {
                epoch,
                seq,
                loaded: Loaded { pad, path, result },
            });
        });
    }

    /// Make any in-flight load for `pad` stale (its result will never be delivered).
    pub fn cancel(&mut self, pad: usize) {
        if let Some(s) = self.seq.get_mut(pad) {
            *s += 1;
        }
    }

    /// Mark every in-flight request stale (call when the audio engine / sample rate changes).
    pub fn invalidate_all(&mut self) {
        self.epoch += 1;
    }

    /// Finished, still-current loads since the last call (non-blocking).
    pub fn poll(&mut self) -> Vec<Loaded> {
        let (epoch, seqs) = (self.epoch, self.seq);
        self.rx
            .try_iter()
            .filter(|t| t.epoch == epoch && seqs.get(t.loaded.pad) == Some(&t.seq))
            .map(|t| t.loaded)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn buf(name: &str) -> Result<SampleBuffer, String> {
        Ok(SampleBuffer::new(vec![0.0; 4], 48_000, 1, name))
    }

    fn drain_until(l: &mut WavLoader, n: usize) -> Vec<Loaded> {
        let t = Instant::now();
        let mut got = Vec::new();
        while got.len() < n && t.elapsed() < Duration::from_secs(3) {
            got.extend(l.poll());
            std::thread::sleep(Duration::from_millis(2));
        }
        got
    }

    #[test]
    fn older_drop_on_same_pad_finishing_last_is_discarded() {
        let mut l = WavLoader::default();
        let (release, gate) = mpsc::channel::<()>();
        l.request_with(3, "old.wav".into(), move || {
            let _ = gate.recv();
            buf("old")
        });
        l.request_with(3, "new.wav".into(), || buf("new"));
        let got = drain_until(&mut l, 1);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].result.as_ref().unwrap().name, "new");
        release.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            l.poll().is_empty(),
            "stale result for the same pad must be dropped"
        );
    }

    #[test]
    fn a_cancelled_load_is_never_delivered() {
        let mut l = WavLoader::default();
        let (release, gate) = mpsc::channel::<()>();
        l.request_with(5, "slow.wav".into(), move || {
            let _ = gate.recv();
            buf("slow")
        });
        l.request_with(6, "other.wav".into(), || buf("other"));
        l.cancel(5);
        l.cancel(99); // out of range: ignored
        release.send(()).unwrap();
        let got = drain_until(&mut l, 2);
        std::thread::sleep(Duration::from_millis(100));
        let mut pads: Vec<_> = got.iter().map(|g| g.pad).collect();
        pads.extend(l.poll().iter().map(|g| g.pad));
        assert_eq!(pads, vec![6]);
    }

    #[test]
    fn results_from_before_an_audio_restart_are_discarded() {
        let mut l = WavLoader::default();
        let (release, gate) = mpsc::channel::<()>();
        l.request_with(0, "a.wav".into(), move || {
            let _ = gate.recv();
            buf("old-rate")
        });
        l.invalidate_all(); // audio restarted at another sample rate
        l.request_with(1, "b.wav".into(), || buf("fresh"));
        release.send(()).unwrap();
        let got = drain_until(&mut l, 2);
        std::thread::sleep(Duration::from_millis(100));
        let mut all: Vec<_> = got.iter().map(|g| g.pad).collect();
        all.extend(l.poll().iter().map(|g| g.pad));
        assert_eq!(all, vec![1], "only the post-restart request survives");
    }
}
