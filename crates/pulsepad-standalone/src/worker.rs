//! Non-real-time housekeeping thread: writes queued MIDI to the sink, drops objects the audio
//! thread reclaimed (old presets / sample buffers) and forwards the engine FFT tap to the
//! UI's long-lived FFT ring. [`Worker::pump`] is pure queue plumbing so tests drive it directly.
use crate::audio_host::WorkerFeed;
use crate::midi_host::{MidiSink, SinkFactory};
use rtrb::Producer;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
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

    /// CC123 (All Notes Off) on all 16 channels to the current sink, if any.
    pub fn send_all_notes_off(&mut self) {
        if let Some(sink) = self.sink.as_mut() {
            for ch in 0..16u8 {
                let _ = sink.send(&[0xB0 | ch, 123, 0]);
            }
        }
    }

    /// Replace the engine feed. Whatever the outgoing engine still queued is flushed first, then
    /// the sink gets All Notes Off so no note survives the old engine.
    pub fn attach(&mut self, feed: WorkerFeed) {
        self.pump();
        self.send_all_notes_off();
        self.feed = Some(feed);
    }

    /// Replace (or clear) the sink. The *outgoing* sink receives All Notes Off on all 16
    /// channels first. The factory runs on this thread; if it fails the sink is cleared and
    /// the error text is stored in the status.
    /// With no outgoing sink, MIDI still queued is kept for the new one (startup).
    pub fn set_sink(&mut self, factory: Option<SinkFactory>) {
        if self.sink.is_some() {
            self.pump();
            self.send_all_notes_off();
        }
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

    /// Final flush, then All Notes Off on the sink.
    pub fn shutdown(&mut self) {
        self.pump();
        self.send_all_notes_off();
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

impl Worker {
    /// Wait up to `wait` for a message, apply it and every message already queued behind it,
    /// then pump. Applying the whole backlog first means a sink sent right after a feed is in
    /// place before that feed's first MIDI is drained. Returns false to stop.
    fn step(&mut self, rx: &Receiver<Msg>, wait: Duration) -> bool {
        match rx.recv_timeout(wait) {
            Ok(m) => {
                if !self.apply(m) {
                    return false;
                }
                while let Ok(m) = rx.try_recv() {
                    if !self.apply(m) {
                        return false;
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => {}
        }
        self.pump();
        true
    }

    fn apply(&mut self, m: Msg) -> bool {
        match m {
            Msg::Attach(f) => self.attach(f),
            Msg::SetSink(f) => self.set_sink(f),
            Msg::AllNotesOff => self.send_all_notes_off(),
            Msg::Stop => return false,
        }
        true
    }
}

enum Msg {
    Attach(WorkerFeed),
    SetSink(Option<SinkFactory>),
    /// Panic button: All Notes Off on every channel of the current sink.
    AllNotesOff,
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
                while w.step(&rx, Duration::from_millis(1)) {}
                w.shutdown();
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

    pub fn all_notes_off(&self) {
        let _ = self.tx.send(Msg::AllNotesOff);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::midi_host::{MidiSink, SinkFactory};
    use rtrb::RingBuffer;

    type Log = Arc<Mutex<Vec<Vec<u8>>>>;
    struct Rec(Log);
    impl MidiSink for Rec {
        fn send(&mut self, b: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push(b.to_vec());
            Ok(())
        }
    }
    fn factory(log: &Log) -> SinkFactory {
        let l = log.clone();
        Box::new(move || Ok(Box::new(Rec(l)) as Box<dyn MidiSink>))
    }
    fn feed() -> WorkerFeed {
        WorkerFeed {
            midi_rx: RingBuffer::new(8).1,
            reclaim_rx: RingBuffer::new(8).1,
            fft_rx: RingBuffer::new(8).1,
        }
    }
    fn worker() -> Worker {
        Worker::new(RingBuffer::new(8).0, MidiStatus::default())
    }
    fn assert_all_notes_off(log: &Log) {
        let g = log.lock().unwrap();
        for ch in 0..16u8 {
            assert!(
                g.iter().any(|m| m[..] == [0xB0 | ch, 123, 0]),
                "missing CC123 on ch {ch}: {g:?}"
            );
        }
    }

    #[test]
    fn a_sink_queued_behind_the_feed_gets_the_first_notes() {
        // Startup sends Attach then SetSink; MIDI rendered in between must not be dropped.
        let log = Log::default();
        let (mut tx, rx_midi) = RingBuffer::new(8);
        let f = WorkerFeed {
            midi_rx: rx_midi,
            ..feed()
        };
        let (mtx, mrx) = mpsc::channel();
        mtx.send(Msg::Attach(f)).unwrap();
        tx.push(crate::midi_host::MidiMsg {
            bytes: [0x90, 60, 100],
            len: 3,
        })
        .unwrap();
        mtx.send(Msg::SetSink(Some(factory(&log)))).unwrap();
        let mut w = worker();
        for _ in 0..3 {
            w.step(&mrx, Duration::from_millis(1));
        }
        assert!(
            log.lock().unwrap().iter().any(|m| m[..] == [0x90, 60, 100]),
            "{:?}",
            log.lock().unwrap()
        );
    }

    #[test]
    fn feed_swap_sends_all_notes_off_to_the_outgoing_sink() {
        let (mut w, log) = (worker(), Log::default());
        w.attach(feed());
        w.set_sink(Some(factory(&log)));
        assert!(log.lock().unwrap().is_empty());
        w.attach(feed());
        assert_all_notes_off(&log);
    }

    #[test]
    fn sink_change_sends_all_notes_off_to_the_old_sink_only() {
        let (mut w, old, new) = (worker(), Log::default(), Log::default());
        w.set_sink(Some(factory(&old)));
        w.set_sink(Some(factory(&new)));
        assert_all_notes_off(&old);
        assert!(new.lock().unwrap().is_empty());
        w.set_sink(None);
        assert_all_notes_off(&new);
    }

    #[test]
    fn shutdown_sends_all_notes_off() {
        let (mut w, log) = (worker(), Log::default());
        w.set_sink(Some(factory(&log)));
        w.shutdown();
        assert_all_notes_off(&log);
    }

    #[test]
    fn dropping_the_handle_silences_the_sink() {
        let log = Log::default();
        let h = WorkerHandle::spawn(RingBuffer::new(8).0, MidiStatus::default());
        h.set_sink(Some(factory(&log)));
        drop(h);
        assert_all_notes_off(&log);
    }
}
