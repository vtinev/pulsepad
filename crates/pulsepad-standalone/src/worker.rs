//! Non-real-time housekeeping thread: writes queued MIDI to the sink, drops objects the audio
//! thread reclaimed (old presets / sample buffers) and forwards the engine FFT tap to the
//! UI's long-lived FFT ring. [`Worker::pump`] is pure queue plumbing so tests drive it directly.
use crate::audio_host::WorkerFeed;
use crate::midi_host::{MidiSink, SinkFactory};
use rtrb::Producer;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Last MIDI output error (empty = healthy), shared with the UI side.
pub type MidiStatus = Arc<Mutex<String>>;

pub struct Worker {
    feed: Option<WorkerFeed>,
    sink: Option<Box<dyn MidiSink>>,
    fft_out: Producer<f32>,
    status: MidiStatus,
}

impl Worker {
    pub fn new(fft_out: Producer<f32>, status: MidiStatus) -> Self {
        Self {
            feed: None,
            sink: None,
            fft_out,
            status,
        }
    }

    fn set_status(&self, s: &str) {
        if let Ok(mut g) = self.status.lock() {
            *g = s.to_string();
        }
    }

    pub fn attach(&mut self, feed: WorkerFeed) {
        self.feed = Some(feed);
    }

    /// Run the factory *on this thread*; keeps the old sink when it fails.
    pub fn set_sink(&mut self, factory: Option<SinkFactory>) {
        match factory {
            None => {
                self.sink = None;
                self.set_status("");
            }
            Some(f) => match f() {
                Ok(s) => {
                    self.sink = Some(s);
                    self.set_status("");
                }
                Err(e) => {
                    self.sink = None;
                    self.set_status(&e);
                }
            },
        }
    }

    /// Drain every queue once; returns the number of MIDI messages consumed.
    pub fn pump(&mut self) -> usize {
        let mut sent = 0;
        let mut err = None;
        if let Some(feed) = self.feed.as_mut() {
            while let Ok(msg) = feed.midi_rx.pop() {
                sent += 1;
                if let Some(sink) = self.sink.as_mut() {
                    if let Err(e) = sink.send(msg.as_slice()) {
                        err = Some(e);
                    }
                }
            }
            while feed.reclaim_rx.pop().is_ok() {} // dropped here, off the audio thread
            while let Ok(x) = feed.fft_rx.pop() {
                let _ = self.fft_out.push(x);
            }
        }
        if let Some(e) = err {
            self.set_status(&e);
        }
        sent
    }
}

enum Msg {
    Attach(WorkerFeed),
    SetSink(Option<SinkFactory>),
    Stop,
}

/// Owns the worker thread.
pub struct WorkerHandle {
    tx: Sender<Msg>,
    join: Option<JoinHandle<()>>,
}

impl WorkerHandle {
    pub fn spawn(fft_out: Producer<f32>, status: MidiStatus) -> Self {
        let (tx, rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("pulsepad-worker".into())
            .spawn(move || {
                let mut w = Worker::new(fft_out, status);
                loop {
                    match rx.recv_timeout(Duration::from_millis(1)) {
                        Ok(Msg::Attach(f)) => w.attach(f),
                        Ok(Msg::SetSink(f)) => w.set_sink(f),
                        Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    w.pump();
                }
                w.pump();
            })
            .expect("spawn pulsepad-worker");
        Self {
            tx,
            join: Some(join),
        }
    }

    pub fn attach(&self, feed: WorkerFeed) {
        let _ = self.tx.send(Msg::Attach(feed));
    }

    pub fn set_sink(&self, factory: Option<SinkFactory>) {
        let _ = self.tx.send(Msg::SetSink(factory));
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
