//! Audio output: device/stream-config selection (pure), the real-time [`AudioCore`], the
//! [`AudioBackend`] seam, a [`NullBackend`] for tests/headless builds and the `cpal` backend
//! (feature `audio`).
//!
//! Real-time rules (callback == [`AudioCore::render`]): no allocation, no locks, no I/O. The core
//! owns pre-allocated block buffers, reads the controller snapshot from its *own* `HubClient`,
//! pushes encoded MIDI into an `rtrb` queue (the worker thread talks to `midir`), publishes
//! telemetry through another `rtrb` queue and peak meters through atomics.
//!
//! Stream-config policy: prefer 48 kHz stereo with a fixed 128-frame buffer. If the device
//! cannot do 48 kHz the device default rate is used (the engine is built for whatever rate is
//! chosen); if it has no stereo config the smallest wider layout is used (extra channels
//! silent), then mono (L+R mixed); requested buffer sizes are clamped to the device range, and
//! devices that do not report a range fall back to `BufferSize::Default`. If the backend rejects
//! a fixed buffer it retries with the default buffer.
use crate::midi_host::{encode_msg, MidiMsg};
use pulsepad_controller::HubClient;
use pulsepad_core::Preset;
use pulsepad_dsp::{
    AudioEngine, EngineCommand, EngineTelemetry, LayerState, Looper, LooperCommand,
    LooperTelemetry, MidiEvent, Reclaimed, SumLimiter, Transport, LOOP_LAYERS,
};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub const PREFERRED_SAMPLE_RATE: u32 = 48_000;
pub const PREFERRED_BUFFER: u32 = 128;
/// Buffer sizes offered by the UI.
pub const BUFFER_CHOICES: [u32; 5] = [64, 128, 256, 512, 1024];
/// Largest block handed to the engine at once; bigger device callbacks are processed in chunks.
pub const MAX_BLOCK: usize = 1024;
const MIDI_BLOCK_CAP: usize = 256;
const MIDI_QUEUE_CAP: usize = 2048;
const TELEMETRY_QUEUE_CAP: usize = 256;
const FFT_RING_CAP: usize = 16_384;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioConfig {
    /// `None` = system default output.
    pub device: Option<String>,
    pub buffer_size: u32,
    pub sample_rate: u32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            device: None,
            buffer_size: PREFERRED_BUFFER,
            sample_rate: PREFERRED_SAMPLE_RATE,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SampleKind {
    /// Most preferred first (derived `Ord`: smaller == better).
    F32,
    I16,
    U16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigRange {
    pub channels: u16,
    pub min_sr: u32,
    pub max_sr: u32,
    /// `None` = device does not report a buffer range.
    pub buffer: Option<(u32, u32)>,
    pub format: SampleKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputCaps {
    pub name: String,
    pub ranges: Vec<ConfigRange>,
    pub default_sample_rate: u32,
    pub default_channels: u16,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BufferChoice {
    Fixed(u32),
    Default,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StreamChoice {
    pub sample_rate: u32,
    pub channels: u16,
    pub buffer: BufferChoice,
    pub format: SampleKind,
}

/// Make device names distinct by numbering repeats ("Speakers", "Speakers #2"), so that a label
/// always identifies exactly one device.
pub fn unique_labels(names: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        let mut label = name.clone();
        let mut n = 2;
        while out.contains(&label) {
            label = format!("{name} #{n}");
            n += 1;
        }
        out.push(label);
    }
    out
}

/// Index of the device to open: the requested one, else the system default, else the first.
pub fn choose_device(
    names: &[String],
    requested: Option<&str>,
    default_name: Option<&str>,
) -> Option<usize> {
    if names.is_empty() {
        return None;
    }
    let find = |n: &str| names.iter().position(|x| x == n);
    requested
        .and_then(find)
        .or_else(|| default_name.and_then(find))
        .or(Some(0))
}

/// Pick sample rate / channels / buffer / format for a device (see module docs for the policy).
pub fn choose_stream_config(caps: &OutputCaps, cfg: &AudioConfig) -> Option<StreamChoice> {
    let usable: Vec<&ConfigRange> = caps.ranges.iter().filter(|r| r.channels >= 1).collect();
    if usable.is_empty() {
        return None;
    }
    let supports = |r: &ConfigRange, sr: u32| r.min_sr <= sr && sr <= r.max_sr;
    let any_at = |sr: u32| usable.iter().any(|r| supports(r, sr));
    let sample_rate = [
        cfg.sample_rate,
        PREFERRED_SAMPLE_RATE,
        caps.default_sample_rate,
    ]
    .into_iter()
    .find(|&sr| sr > 0 && any_at(sr))
    .unwrap_or_else(|| {
        let r = usable[0];
        caps.default_sample_rate.clamp(r.min_sr, r.max_sr)
    });
    // Rank: stereo first, then wider (smallest), then mono; ties broken by sample format.
    let rank = |r: &ConfigRange| match r.channels {
        2 => (0u8, 2u16),
        c if c > 2 => (1, c),
        c => (2, c),
    };
    let best = usable
        .iter()
        .filter(|r| supports(r, sample_rate))
        .min_by_key(|r| (rank(r), r.format))?;
    let buffer = match best.buffer {
        Some((lo, hi)) if hi >= lo => {
            BufferChoice::Fixed(cfg.buffer_size.clamp(lo.max(1), hi.max(1)))
        }
        _ => BufferChoice::Default,
    };
    Some(StreamChoice {
        sample_rate,
        channels: best.channels,
        buffer,
        format: best.format,
    })
}

/// Runtime stream errors, reported from the backend's error callback without allocating:
/// a code in an atomic, turned into text by the host thread via [`ErrorFlag::take`].
#[derive(Clone, Default)]
pub struct ErrorFlag(Arc<AtomicU32>);

impl ErrorFlag {
    pub const DEVICE_LOST: u32 = 1;
    pub const STREAM_INVALIDATED: u32 = 2;
    pub const UNDERRUN: u32 = 3;
    pub const OTHER: u32 = 4;

    /// Lock-free and allocation-free; keeps the most severe (lowest) pending code.
    pub fn report(&self, code: u32) {
        let mut cur = self.0.load(Ordering::Relaxed);
        while cur == 0 || code < cur {
            match self
                .0
                .compare_exchange_weak(cur, code, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(c) => cur = c,
            }
        }
    }

    pub fn message(code: u32) -> &'static str {
        match code {
            Self::DEVICE_LOST => "audio: output device disconnected (pick another device)",
            Self::STREAM_INVALIDATED => "audio: stream invalidated (reselect the output device)",
            Self::UNDERRUN => "audio: buffer underrun (try a larger buffer size)",
            _ => "audio: stream error",
        }
    }

    /// Take (and clear) the pending error text.
    pub fn take(&self) -> Option<String> {
        match self.0.swap(0, Ordering::Relaxed) {
            0 => None,
            c => Some(Self::message(c).to_string()),
        }
    }
}

/// What a backend actually opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub device: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub buffer_frames: Option<u32>,
}

/// Peak meters shared with the UI (non-negative `f32` bit patterns order like `u32`, so
/// `fetch_max` is a lock-free peak-hold; the UI `swap(0)`s it each frame).
#[derive(Default)]
pub struct Meters {
    peak_l: AtomicU32,
    peak_r: AtomicU32,
}

impl Meters {
    fn push(&self, l: f32, r: f32) {
        self.peak_l.fetch_max(l.to_bits(), Ordering::Relaxed);
        self.peak_r.fetch_max(r.to_bits(), Ordering::Relaxed);
    }
    /// Take (and reset) the peak since the last call.
    pub fn take(&self) -> (f32, f32) {
        (
            f32::from_bits(self.peak_l.swap(0, Ordering::Relaxed)),
            f32::from_bits(self.peak_r.swap(0, Ordering::Relaxed)),
        )
    }
}

/// Output level shared with the audio thread (an `f32` stored as bits).
pub struct OutputGain(AtomicU32);

impl Default for OutputGain {
    fn default() -> Self {
        Self(AtomicU32::new(1.0f32.to_bits()))
    }
}

impl OutputGain {
    /// Store `v` cleaned to `0..=1` (non-finite: 1).
    pub fn set(&self, v: f32) {
        let v = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

const LOOP_QUEUE_CAP: usize = 64;
/// Most loop frames copied into an export buffer per callback.
const EXPORT_FRAMES_PER_CALLBACK: usize = 4 * MAX_BLOCK;

/// Latest looper telemetry, written by the audio thread and read by the UI. Fields are
/// stored separately, so a read can mix two consecutive blocks; fine for display.
#[derive(Default)]
pub struct LoopShared {
    /// transport, 4 layer states, beats per bar, flags (bit 0 metronome, bit 1 clock).
    packed: AtomicU64,
    bpm: AtomicU32,
    beat_pos: AtomicU32,
    bars: AtomicU32,
}

fn transport_code(t: Transport) -> u64 {
    match t {
        Transport::Idle => 0,
        Transport::CountIn => 1,
        Transport::Recording => 2,
        Transport::Playing => 3,
        Transport::Stopped => 4,
    }
}

fn transport_of(c: u64) -> Transport {
    match c {
        1 => Transport::CountIn,
        2 => Transport::Recording,
        3 => Transport::Playing,
        4 => Transport::Stopped,
        _ => Transport::Idle,
    }
}

fn layer_code(s: LayerState) -> u64 {
    match s {
        LayerState::Empty => 0,
        LayerState::Armed => 1,
        LayerState::Recording => 2,
        LayerState::Playing => 3,
        LayerState::Muted => 4,
    }
}

fn layer_of(c: u64) -> LayerState {
    match c {
        1 => LayerState::Armed,
        2 => LayerState::Recording,
        3 => LayerState::Playing,
        4 => LayerState::Muted,
        _ => LayerState::Empty,
    }
}

impl LoopShared {
    fn store(&self, t: &LooperTelemetry) {
        let mut p = transport_code(t.transport);
        for (k, s) in t.layers.iter().enumerate() {
            p |= layer_code(*s) << (8 * (k + 1));
        }
        p |= (t.beats_per_bar as u64) << 40;
        p |= (t.metronome as u64 | (t.clock_on as u64) << 1) << 48;
        self.packed.store(p, Ordering::Relaxed);
        self.bpm.store(t.bpm.to_bits(), Ordering::Relaxed);
        self.beat_pos.store(t.beat_pos.to_bits(), Ordering::Relaxed);
        self.bars.store(t.bars as u32, Ordering::Relaxed);
    }

    pub fn get(&self) -> LooperTelemetry {
        let p = self.packed.load(Ordering::Relaxed);
        let byte = |i: u32| (p >> (8 * i)) & 0xFF;
        LooperTelemetry {
            transport: transport_of(byte(0)),
            layers: std::array::from_fn(|k| layer_of(byte(k as u32 + 1))),
            beats_per_bar: byte(5) as u8,
            metronome: byte(6) & 1 != 0,
            clock_on: byte(6) & 2 != 0,
            bpm: f32::from_bits(self.bpm.load(Ordering::Relaxed)),
            beat_pos: f32::from_bits(self.beat_pos.load(Ordering::Relaxed)),
            bars: self.bars.load(Ordering::Relaxed) as u16,
        }
    }
}

const _: () = assert!(LOOP_LAYERS == 4, "LoopShared packs four layers");

/// A loop export buffer passed to the audio thread and back. `data` is interleaved stereo
/// and already sized (its `len`) by the sender; the audio thread never resizes it.
pub struct ExportBuf {
    pub data: Vec<f32>,
    /// Frames filled; 0 when there was no loop to export.
    pub frames: usize,
}

/// Non-audio-thread ends of an engine instance, owned by the app.
pub struct EngineHandles {
    pub sample_rate: u32,
    /// Master output level for this engine's stream.
    pub gain: Arc<OutputGain>,
    pub cmd_tx: Producer<EngineCommand>,
    pub telemetry_rx: Consumer<EngineTelemetry>,
    pub meters: Arc<Meters>,
    pub feed: WorkerFeed,
    pub loop_tx: Producer<LooperCommand>,
    pub loop_state: Arc<LoopShared>,
    /// Send an [`ExportBuf`] to fill with the loop mix ...
    pub export_tx: Producer<ExportBuf>,
    /// ... and receive it back filled.
    pub export_rx: Consumer<ExportBuf>,
}

/// Ends consumed by the worker thread (MIDI out, reclaim/drop, FFT forwarding).
pub struct WorkerFeed {
    pub midi_rx: Consumer<MidiMsg>,
    pub reclaim_rx: Consumer<Reclaimed>,
    pub fft_rx: Consumer<f32>,
}

/// The real-time side: everything `render` touches is owned and pre-allocated.
pub struct AudioCore {
    gain: Arc<OutputGain>,
    /// Gain reached at the end of the last block (ramp start for the next).
    applied_gain: f32,
    engine: AudioEngine,
    client: HubClient,
    l: Vec<f32>,
    r: Vec<f32>,
    midi: Vec<MidiEvent>,
    midi_tx: Producer<MidiMsg>,
    telemetry_tx: Producer<EngineTelemetry>,
    meters: Arc<Meters>,
    looper: Looper,
    limiter: SumLimiter,
    loop_l: Vec<f32>,
    loop_r: Vec<f32>,
    loop_rx: Consumer<LooperCommand>,
    loop_state: Arc<LoopShared>,
    /// Mute-button gain reached at the end of the last block.
    mute_gain: f32,
    export_in: Consumer<ExportBuf>,
    export_out: Producer<ExportBuf>,
    export: Option<ExportBuf>,
    export_pos: usize,
    export_done: bool,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<AudioCore>();
};

/// Build an engine for `sample_rate` with `initial` loaded, plus the handles for the app side.
pub fn build_engine(
    sample_rate: u32,
    client: HubClient,
    initial: &Preset,
) -> (AudioCore, EngineHandles) {
    let (fft_tx, fft_rx) = RingBuffer::<f32>::new(FFT_RING_CAP);
    let mut engine = AudioEngine::new(sample_rate as f32, fft_tx);
    let _old = engine.load_preset(initial.clone()); // built off the audio thread: dropped here
    let cmd_tx = engine
        .command_producer()
        .expect("fresh engine has a command producer");
    let reclaim_rx = engine
        .reclaim_consumer()
        .expect("fresh engine has a reclaim consumer");
    let (midi_tx, midi_rx) = RingBuffer::<MidiMsg>::new(MIDI_QUEUE_CAP);
    let (telemetry_tx, telemetry_rx) = RingBuffer::<EngineTelemetry>::new(TELEMETRY_QUEUE_CAP);
    let meters = Arc::new(Meters::default());
    let gain = Arc::new(OutputGain::default());
    let mut looper = Looper::new(sample_rate as f32);
    let loop_state = Arc::new(LoopShared::default());
    loop_state.store(&looper.process(&[], &[], &mut [], &mut []));
    let (loop_tx, loop_rx) = RingBuffer::<LooperCommand>::new(LOOP_QUEUE_CAP);
    let (export_tx, export_in) = RingBuffer::<ExportBuf>::new(1);
    let (export_out, export_rx) = RingBuffer::<ExportBuf>::new(1);
    let core = AudioCore {
        gain: gain.clone(),
        applied_gain: 1.0,
        engine,
        client,
        l: vec![0.0; MAX_BLOCK],
        r: vec![0.0; MAX_BLOCK],
        midi: vec![MidiEvent::AllNotesOff { ch: 0 }; MIDI_BLOCK_CAP],
        midi_tx,
        telemetry_tx,
        meters: meters.clone(),
        looper,
        limiter: SumLimiter::new(sample_rate as f32),
        loop_l: vec![0.0; MAX_BLOCK],
        loop_r: vec![0.0; MAX_BLOCK],
        loop_rx,
        loop_state: loop_state.clone(),
        mute_gain: 1.0,
        export_in,
        export_out,
        export: None,
        export_pos: 0,
        export_done: false,
    };
    let handles = EngineHandles {
        sample_rate,
        gain,
        cmd_tx,
        telemetry_rx,
        meters,
        feed: WorkerFeed {
            midi_rx,
            reclaim_rx,
            fft_rx,
        },
        loop_tx,
        loop_state,
        export_tx,
        export_rx,
    };
    (core, handles)
}

impl AudioCore {
    /// Output latency in frames; the looper shifts recordings earlier by this much.
    pub fn set_latency_frames(&mut self, frames: u32) {
        self.looper.set_latency_frames(frames);
    }

    /// Fill `out` (interleaved, `channels` per frame) with engine audio plus loop playback.
    /// Allocation-free. Order: engine, looper, live + loop, master gain, sum limiter, Mute.
    /// Stereo: L,R; mono: (L+R)/2; wider: L,R then silence. Non-finite samples become 0.
    pub fn render(&mut self, out: &mut [f32], channels: usize) {
        let ch = channels.max(1);
        let frames = out.len() / ch;
        let snap = self.client.snapshot();
        while let Ok(c) = self.loop_rx.pop() {
            self.looper.command(c);
        }
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(MAX_BLOCK);
            self.engine.set_host_tempo(self.looper.tempo());
            let t = self.engine.process_block(
                &snap,
                &mut self.l[..n],
                &mut self.r[..n],
                &mut self.midi,
            );
            for ev in &self.midi[..t.midi_count.min(self.midi.len())] {
                let _ = self.midi_tx.push(encode_msg(ev)); // full queue: drop
            }
            let _ = self.telemetry_tx.push(t);
            let lt = self.looper.process(
                &self.l[..n],
                &self.r[..n],
                &mut self.loop_l[..n],
                &mut self.loop_r[..n],
            );
            self.loop_state.store(&lt);
            // The Mute button silences everything (the loop keeps running).
            let (m0, m1) = (self.mute_gain, if t.user_muted { 0.0 } else { 1.0 });
            self.mute_gain = m1;
            let mstep = (m1 - m0) / n.max(1) as f32;
            let (mut pl, mut pr) = (0.0f32, 0.0f32);
            // Master level, ramped across the block from the last applied value.
            let (g0, g1) = (self.applied_gain, self.gain.get());
            self.applied_gain = g1;
            let step = (g1 - g0) / n.max(1) as f32;
            for i in 0..n {
                let g = g0 + step * (i + 1) as f32;
                let m = m0 + mstep * (i + 1) as f32;
                // The limiter passes in-range input untouched and zeroes non-finite input.
                let (l, r) = self.limiter.process(
                    (self.l[i] + self.loop_l[i]) * g,
                    (self.r[i] + self.loop_r[i]) * g,
                );
                let (l, r) = (l * m, r * m);
                pl = pl.max(l.abs());
                pr = pr.max(r.abs());
                let frame = &mut out[(done + i) * ch..(done + i + 1) * ch];
                match ch {
                    1 => frame[0] = (l + r) * 0.5,
                    _ => {
                        frame[0] = l;
                        frame[1] = r;
                        frame[2..].iter_mut().for_each(|s| *s = 0.0);
                    }
                }
            }
            self.meters.push(pl, pr);
            done += n;
        }
        out[frames * ch..].iter_mut().for_each(|s| *s = 0.0);
        self.pump_export();
    }

    /// Copy the next slice of the loop mix into the pending export buffer; send it back
    /// when the loop end (or the buffer end) is reached. Allocation-free.
    fn pump_export(&mut self) {
        if self.export.is_none() {
            match self.export_in.pop() {
                Ok(b) => {
                    self.export = Some(b);
                    self.export_pos = 0;
                    self.export_done = false;
                }
                Err(_) => return,
            }
        }
        let Some(buf) = self.export.as_mut() else {
            return;
        };
        if !self.export_done {
            let at = (2 * self.export_pos).min(buf.data.len());
            let n = self.looper.copy_mix(
                self.export_pos,
                EXPORT_FRAMES_PER_CALLBACK,
                &mut buf.data[at..],
            );
            self.export_pos += n;
            if n == 0 || self.export_pos >= self.looper.loop_frames() {
                buf.frames = self.export_pos;
                self.export_done = true;
            }
        }
        if self.export_done {
            if let Some(buf) = self.export.take() {
                if let Err(rtrb::PushError::Full(buf)) = self.export_out.push(buf) {
                    self.export = Some(buf); // the app has not taken the last one: retry
                }
            }
        }
    }
}

/// Builds the engine for the sample rate a backend settled on.
pub type CoreBuilder<'a> = &'a mut dyn FnMut(u32) -> AudioCore;

/// Output device seam: `cpal` in production, [`NullBackend`] in tests / headless builds.
pub trait AudioBackend {
    fn output_devices(&self) -> Vec<String>;
    /// Close any running stream, pick a config for `cfg`, build the core for the chosen sample
    /// rate and start streaming it.
    fn open(&mut self, cfg: &AudioConfig, build: CoreBuilder<'_>) -> Result<StreamInfo, String>;
    fn close(&mut self);
    /// Pending runtime stream error (device unplugged, underrun, ...), if any.
    fn take_error(&self) -> Option<String> {
        None
    }
}

/// Owns a backend and the active config; supports live restart on device / buffer changes.
pub struct AudioHost {
    backend: Box<dyn AudioBackend>,
    config: AudioConfig,
    info: Option<StreamInfo>,
}

impl AudioHost {
    /// Create the host without opening a stream (so a failed open can still be retried with
    /// another device).
    pub fn new(backend: Box<dyn AudioBackend>, config: AudioConfig) -> Self {
        Self {
            backend,
            config,
            info: None,
        }
    }

    /// Open the stream for the current config.
    pub fn open(&mut self, build: CoreBuilder<'_>) -> Result<StreamInfo, String> {
        let info = self.backend.open(&self.config, build)?;
        self.info = Some(info.clone());
        Ok(info)
    }

    pub fn start(
        backend: Box<dyn AudioBackend>,
        config: AudioConfig,
        build: CoreBuilder<'_>,
    ) -> Result<Self, String> {
        let mut host = Self::new(backend, config);
        host.open(build)?;
        Ok(host)
    }

    /// Apply a device / buffer change by restarting the stream. On failure the previous config
    /// is re-opened; if that fails too, audio stays stopped and the error is returned.
    pub fn restart(
        &mut self,
        new_cfg: AudioConfig,
        build: CoreBuilder<'_>,
    ) -> Result<StreamInfo, String> {
        self.backend.close();
        self.info = None;
        match self.backend.open(&new_cfg, build) {
            Ok(info) => {
                self.config = new_cfg;
                self.info = Some(info.clone());
                Ok(info)
            }
            Err(e) => {
                let old = self.config.clone();
                if let Ok(info) = self.backend.open(&old, build) {
                    self.info = Some(info);
                }
                Err(e)
            }
        }
    }

    pub fn devices(&self) -> Vec<String> {
        self.backend.output_devices()
    }
    pub fn take_error(&self) -> Option<String> {
        self.backend.take_error()
    }
    pub fn config(&self) -> &AudioConfig {
        &self.config
    }
    pub fn info(&self) -> Option<&StreamInfo> {
        self.info.as_ref()
    }
}

/// In-memory backend: "opens" a virtual 48 kHz stereo device and parks the core in a shared slot
/// that tests (or a headless run) pump manually through [`NullHandle::render`].
pub struct NullBackend {
    slot: Arc<Mutex<Option<(AudioCore, StreamInfo)>>>,
    caps: OutputCaps,
    errors: ErrorFlag,
}

#[derive(Clone)]
pub struct NullHandle {
    slot: Arc<Mutex<Option<(AudioCore, StreamInfo)>>>,
    errors: ErrorFlag,
}

impl NullHandle {
    /// Render `frames` frames of interleaved audio (`None` when no stream is open).
    pub fn render(&self, frames: usize) -> Option<Vec<f32>> {
        let mut g = self.slot.lock().ok()?;
        let (core, info) = g.as_mut()?;
        let ch = info.channels as usize;
        let mut out = vec![0.0; frames * ch];
        core.render(&mut out, ch);
        Some(out)
    }
    /// Simulate a runtime stream error (as a cpal error callback would).
    pub fn inject_error(&self, code: u32) {
        self.errors.report(code);
    }
    pub fn info(&self) -> Option<StreamInfo> {
        self.slot.lock().ok()?.as_ref().map(|(_, i)| i.clone())
    }
}

impl NullBackend {
    pub const DEVICE: &'static str = "Null Output";

    pub fn new() -> (Self, NullHandle) {
        let slot = Arc::new(Mutex::new(None));
        let caps = OutputCaps {
            name: Self::DEVICE.into(),
            ranges: vec![ConfigRange {
                channels: 2,
                min_sr: 8_000,
                max_sr: 192_000,
                buffer: Some((32, 4096)),
                format: SampleKind::F32,
            }],
            default_sample_rate: PREFERRED_SAMPLE_RATE,
            default_channels: 2,
        };
        let errors = ErrorFlag::default();
        (
            Self {
                slot: slot.clone(),
                caps,
                errors: errors.clone(),
            },
            NullHandle { slot, errors },
        )
    }
}

impl AudioBackend for NullBackend {
    fn output_devices(&self) -> Vec<String> {
        vec![Self::DEVICE.into()]
    }
    fn open(&mut self, cfg: &AudioConfig, build: CoreBuilder<'_>) -> Result<StreamInfo, String> {
        self.close();
        let choice = choose_stream_config(&self.caps, cfg).ok_or("no usable output config")?;
        let core = build(choice.sample_rate);
        let info = StreamInfo {
            device: Self::DEVICE.into(),
            sample_rate: choice.sample_rate,
            channels: choice.channels,
            buffer_frames: match choice.buffer {
                BufferChoice::Fixed(n) => Some(n),
                BufferChoice::Default => None,
            },
        };
        *self.slot.lock().map_err(|e| e.to_string())? = Some((core, info.clone()));
        Ok(info)
    }
    fn close(&mut self) {
        if let Ok(mut g) = self.slot.lock() {
            *g = None;
        }
    }
    fn take_error(&self) -> Option<String> {
        self.errors.take()
    }
}

#[cfg(feature = "audio")]
pub use cpal_backend::CpalBackend;

/// `cpal` backend. NOT compiled in the reference environment (no ALSA headers); written against
/// cpal 0.17.1.
#[cfg(feature = "audio")]
mod cpal_backend {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{
        BufferSize, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
        SupportedBufferSize,
    };

    pub struct CpalBackend {
        host: cpal::Host,
        stream: Option<Stream>,
        errors: ErrorFlag,
    }

    impl CpalBackend {
        pub fn new() -> Self {
            Self {
                host: cpal::default_host(),
                stream: None,
                errors: ErrorFlag::default(),
            }
        }

        /// On Windows the plain name is just "Speakers" for most devices; the hardware name
        /// (cpal's `driver`) tells them apart.
        fn name_of(d: &cpal::Device) -> String {
            match d.description() {
                Ok(d) => match d.driver() {
                    Some(hw) if cfg!(windows) => format!("{} ({hw})", d.name()),
                    _ => d.name().to_string(),
                },
                Err(_) => "Unknown device".into(),
            }
        }

        fn labels(devices: &[cpal::Device]) -> Vec<String> {
            unique_labels(devices.iter().map(Self::name_of).collect())
        }

        fn devices(&self) -> Vec<cpal::Device> {
            self.host
                .output_devices()
                .map(|i| i.collect())
                .unwrap_or_default()
        }

        fn caps_of(d: &cpal::Device) -> Option<OutputCaps> {
            let ranges = d
                .supported_output_configs()
                .ok()?
                .filter_map(|r| {
                    let format = match r.sample_format() {
                        SampleFormat::F32 => SampleKind::F32,
                        SampleFormat::I16 => SampleKind::I16,
                        SampleFormat::U16 => SampleKind::U16,
                        _ => return None,
                    };
                    Some(ConfigRange {
                        channels: r.channels(),
                        min_sr: r.min_sample_rate(),
                        max_sr: r.max_sample_rate(),
                        buffer: match r.buffer_size() {
                            SupportedBufferSize::Range { min, max } => Some((*min, *max)),
                            SupportedBufferSize::Unknown => None,
                        },
                        format,
                    })
                })
                .collect::<Vec<_>>();
            let (default_sample_rate, default_channels) = d
                .default_output_config()
                .map(|c| (c.sample_rate(), c.channels()))
                .unwrap_or((PREFERRED_SAMPLE_RATE, 2));
            Some(OutputCaps {
                name: Self::name_of(d),
                ranges,
                default_sample_rate,
                default_channels,
            })
        }

        fn error_code(e: &cpal::StreamError) -> u32 {
            match e {
                cpal::StreamError::DeviceNotAvailable => ErrorFlag::DEVICE_LOST,
                cpal::StreamError::StreamInvalidated => ErrorFlag::STREAM_INVALIDATED,
                cpal::StreamError::BufferUnderrun => ErrorFlag::UNDERRUN,
                _ => ErrorFlag::OTHER,
            }
        }

        /// Frames between this callback and its audio reaching the device; one buffer when
        /// the backend reports no usable timestamp. At most one second.
        fn latency_frames(info: &cpal::OutputCallbackInfo, sr: u32, buffer: usize) -> u32 {
            let ts = info.timestamp();
            ts.playback
                .duration_since(&ts.callback)
                .map(|d| (d.as_secs_f64() * sr as f64).round() as u32)
                .filter(|&f| f > 0)
                .unwrap_or(buffer as u32)
                .min(sr)
        }

        fn build_stream(
            device: &cpal::Device,
            choice: &StreamChoice,
            core: AudioCore,
            errors: ErrorFlag,
        ) -> Result<Stream, String> {
            let config = StreamConfig {
                channels: choice.channels,
                sample_rate: choice.sample_rate,
                buffer_size: match choice.buffer {
                    BufferChoice::Fixed(n) => BufferSize::Fixed(n),
                    BufferChoice::Default => BufferSize::Default,
                },
            };
            match choice.format {
                SampleKind::F32 => Self::build_f32(device, &config, core, errors),
                SampleKind::I16 => Self::build_converted::<i16>(device, &config, core, errors),
                SampleKind::U16 => Self::build_converted::<u16>(device, &config, core, errors),
            }
        }

        fn build_f32(
            device: &cpal::Device,
            config: &StreamConfig,
            mut core: AudioCore,
            errors: ErrorFlag,
        ) -> Result<Stream, String> {
            let ch = config.channels as usize;
            let sr = config.sample_rate;
            device
                .build_output_stream::<f32, _, _>(
                    config,
                    move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                        core.set_latency_frames(Self::latency_frames(info, sr, data.len() / ch));
                        core.render(data, ch)
                    },
                    move |e| errors.report(Self::error_code(&e)),
                    None,
                )
                .map_err(|e| e.to_string())
        }

        /// Non-f32 formats render into a pre-allocated f32 scratch (chunked) and convert.
        fn build_converted<T>(
            device: &cpal::Device,
            config: &StreamConfig,
            mut core: AudioCore,
            errors: ErrorFlag,
        ) -> Result<Stream, String>
        where
            T: SizedSample + FromSample<f32> + Send + 'static,
        {
            let ch = config.channels as usize;
            let sr = config.sample_rate;
            let mut scratch = vec![0.0f32; 4096 * ch];
            device
                .build_output_stream::<T, _, _>(
                    config,
                    move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                        core.set_latency_frames(Self::latency_frames(info, sr, data.len() / ch));
                        let mut off = 0;
                        while off < data.len() {
                            let k = ((data.len() - off).min(scratch.len()) / ch) * ch;
                            if k == 0 {
                                data[off..]
                                    .iter_mut()
                                    .for_each(|s| *s = T::from_sample(0.0));
                                break;
                            }
                            core.render(&mut scratch[..k], ch);
                            for (d, s) in data[off..off + k].iter_mut().zip(&scratch[..k]) {
                                *d = T::from_sample(*s);
                            }
                            off += k;
                        }
                    },
                    move |e| errors.report(Self::error_code(&e)),
                    None,
                )
                .map_err(|e| e.to_string())
        }
    }

    impl AudioBackend for CpalBackend {
        fn output_devices(&self) -> Vec<String> {
            Self::labels(&self.devices())
        }

        fn open(
            &mut self,
            cfg: &AudioConfig,
            build: CoreBuilder<'_>,
        ) -> Result<StreamInfo, String> {
            self.close();
            let devices = self.devices();
            let names = Self::labels(&devices);
            // Names can repeat, so the system default is located by its id.
            let default_id = self.host.default_output_device().and_then(|d| d.id().ok());
            let default_name = devices
                .iter()
                .position(|d| default_id.is_some() && d.id().ok() == default_id)
                .map(|i| names[i].clone());
            let idx = choose_device(&names, cfg.device.as_deref(), default_name.as_deref())
                .ok_or("no audio output devices found")?;
            let device = &devices[idx];
            let caps = Self::caps_of(device).ok_or("cannot query output configs")?;
            let choice = choose_stream_config(&caps, cfg)
                .ok_or("device has no usable f32/i16/u16 output config")?;
            let mut attempt = choice;
            let stream = loop {
                let core = build(attempt.sample_rate);
                match Self::build_stream(device, &attempt, core, self.errors.clone()) {
                    Ok(s) => break s,
                    Err(e) if attempt.buffer != BufferChoice::Default => {
                        eprintln!(
                            "[pulsepad] fixed buffer rejected ({e}); retrying with device default"
                        );
                        attempt.buffer = BufferChoice::Default;
                    }
                    Err(e) => return Err(e),
                }
            };
            stream.play().map_err(|e| e.to_string())?;
            self.stream = Some(stream);
            Ok(StreamInfo {
                device: names[idx].clone(),
                sample_rate: attempt.sample_rate,
                channels: attempt.channels,
                buffer_frames: match attempt.buffer {
                    BufferChoice::Fixed(n) => Some(n),
                    BufferChoice::Default => None,
                },
            })
        }

        fn close(&mut self) {
            self.stream = None;
        }

        fn take_error(&self) -> Option<String> {
            self.errors.take()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(ch: u16, lo: u32, hi: u32, buf: Option<(u32, u32)>, f: SampleKind) -> ConfigRange {
        ConfigRange {
            channels: ch,
            min_sr: lo,
            max_sr: hi,
            buffer: buf,
            format: f,
        }
    }
    fn caps(ranges: Vec<ConfigRange>, dsr: u32) -> OutputCaps {
        OutputCaps {
            name: "dev".into(),
            ranges,
            default_sample_rate: dsr,
            default_channels: 2,
        }
    }

    /// Regression: with two devices named "Speakers" the first was opened even when the second
    /// was the system default.
    #[test]
    fn devices_sharing_a_name_stay_distinguishable() {
        let l = unique_labels(vec!["Speakers".into(), "Speakers".into(), "HDMI".into()]);
        assert_eq!(l, ["Speakers", "Speakers #2", "HDMI"]);
        assert_eq!(choose_device(&l, None, Some(&l[1])), Some(1));
        assert_eq!(choose_device(&l, Some("Speakers #2"), Some(&l[0])), Some(1));
    }

    #[test]
    fn prefers_48k_stereo_128_frames() {
        let c = caps(
            vec![range(2, 44_100, 96_000, Some((16, 4096)), SampleKind::F32)],
            44_100,
        );
        let ch = choose_stream_config(&c, &AudioConfig::default()).unwrap();
        assert_eq!(
            ch,
            StreamChoice {
                sample_rate: 48_000,
                channels: 2,
                buffer: BufferChoice::Fixed(128),
                format: SampleKind::F32
            }
        );
    }

    #[test]
    fn falls_back_to_device_default_rate_and_clamps_buffer() {
        let c = caps(
            vec![range(2, 44_100, 44_100, Some((256, 2048)), SampleKind::F32)],
            44_100,
        );
        let ch = choose_stream_config(&c, &AudioConfig::default()).unwrap();
        assert_eq!(ch.sample_rate, 44_100);
        assert_eq!(ch.buffer, BufferChoice::Fixed(256));
    }

    #[test]
    fn unknown_buffer_range_uses_default_buffer() {
        let c = caps(
            vec![range(2, 48_000, 48_000, None, SampleKind::F32)],
            48_000,
        );
        assert_eq!(
            choose_stream_config(&c, &AudioConfig::default())
                .unwrap()
                .buffer,
            BufferChoice::Default
        );
    }

    #[test]
    fn channel_and_format_preference() {
        let c = caps(
            vec![
                range(8, 48_000, 48_000, None, SampleKind::F32),
                range(2, 48_000, 48_000, None, SampleKind::I16),
                range(2, 48_000, 48_000, None, SampleKind::F32),
            ],
            48_000,
        );
        let ch = choose_stream_config(&c, &AudioConfig::default()).unwrap();
        assert_eq!((ch.channels, ch.format), (2, SampleKind::F32));
        let wide = caps(
            vec![
                range(6, 48_000, 48_000, None, SampleKind::F32),
                range(8, 48_000, 48_000, None, SampleKind::F32),
            ],
            48_000,
        );
        assert_eq!(
            choose_stream_config(&wide, &AudioConfig::default())
                .unwrap()
                .channels,
            6
        );
        let mono = caps(
            vec![range(1, 48_000, 48_000, None, SampleKind::F32)],
            48_000,
        );
        assert_eq!(
            choose_stream_config(&mono, &AudioConfig::default())
                .unwrap()
                .channels,
            1
        );
        assert!(choose_stream_config(&caps(vec![], 48_000), &AudioConfig::default()).is_none());
    }

    #[test]
    fn device_selection_order() {
        let names = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(choose_device(&names, Some("c"), Some("b")), Some(2));
        assert_eq!(choose_device(&names, Some("zzz"), Some("b")), Some(1));
        assert_eq!(choose_device(&names, None, None), Some(0));
        assert_eq!(choose_device(&[], None, None), None);
    }

    #[test]
    fn meters_hold_peak_and_reset() {
        let m = Meters::default();
        m.push(0.2, 0.1);
        m.push(0.5, 0.05);
        assert_eq!(m.take(), (0.5, 0.1));
        assert_eq!(m.take(), (0.0, 0.0));
    }
}

#[cfg(test)]
mod loop_tests {
    use super::*;
    use crate::alloc_guard::{ALLOCS, COUNTING};
    use pulsepad_controller::{mock::MockDriver, ControllerHub};
    use pulsepad_core::{ControlId, ControllerSnapshot};
    use pulsepad_dsp::{
        factory_presets, LayerState, LooperCommand, Transport, LIMIT, MAX_LOOP_SECONDS,
    };
    use std::time::{Duration, Instant};

    const SR: u32 = 48_000;
    /// One render call (one callback); divides BAR exactly.
    const CHUNK: usize = 480;
    /// One 4/4 bar at 120 BPM.
    const BAR: usize = 96_000;
    /// A synth pad (held note) in presets 01 and 05.
    const SYNTH_PAD: usize = 4;

    struct Rig {
        core: AudioCore,
        h: EngineHandles,
        hubs: Vec<Arc<ControllerHub>>,
    }

    fn client(snap: ControllerSnapshot) -> (Arc<ControllerHub>, HubClient) {
        let hub = ControllerHub::new_for_test(MockDriver::new_dualsense().with_snapshot(snap));
        let c = hub.subscribe();
        let t = Instant::now();
        while c.snapshot() != snap {
            assert!(t.elapsed() < Duration::from_secs(5), "hub never polled");
            std::thread::sleep(Duration::from_millis(2));
        }
        (hub, c)
    }

    fn idle_snap() -> ControllerSnapshot {
        ControllerSnapshot {
            connected: true,
            ..Default::default()
        }
    }

    fn rig(preset_index: usize) -> Rig {
        let (hub, c) = client(idle_snap());
        let (core, h) = build_engine(SR, c, &factory_presets()[preset_index]);
        Rig {
            core,
            h,
            hubs: vec![hub],
        }
    }

    impl Rig {
        /// Render `frames` stereo frames in CHUNK callbacks; returns interleaved output.
        fn render(&mut self, frames: usize) -> Vec<f32> {
            let mut out = vec![0.0; 2 * frames];
            for c in out.chunks_mut(2 * CHUNK) {
                self.core.render(c, 2);
            }
            while self.h.telemetry_rx.pop().is_ok() {}
            out
        }
        fn cmd(&mut self, c: LooperCommand) {
            self.h.loop_tx.push(c).unwrap();
        }
        fn pad(&mut self, down: bool) {
            let _ = self.h.cmd_tx.push(EngineCommand::Audition {
                pad: SYNTH_PAD,
                down,
            });
        }
        /// Hold (or release) all four synth pads: a loud chord.
        fn chord(&mut self, down: bool) {
            for pad in SYNTH_PAD..SYNTH_PAD + 4 {
                let _ = self.h.cmd_tx.push(EngineCommand::Audition { pad, down });
            }
        }
        /// 120 BPM, no click; count-in, then one bar with a synth pad held; loop closed.
        fn record_one_bar(&mut self) {
            self.cmd(LooperCommand::SetBpm(120.0));
            self.cmd(LooperCommand::SetMetronome(false));
            self.pad(true);
            self.cmd(LooperCommand::Record);
            self.render(2 * BAR);
            self.cmd(LooperCommand::Record);
            self.render(CHUNK);
            self.pad(false);
            let t = self.h.loop_state.get();
            assert_eq!((t.transport, t.bars), (Transport::Playing, 1));
        }
    }

    fn rms_db(x: &[f32]) -> f32 {
        let ms = x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32;
        10.0 * ms.max(1e-20).log10()
    }

    #[test]
    fn loop_plays_back_through_render() {
        let mut r = rig(0);
        r.record_one_bar();
        r.render(4 * SR as usize); // live tail gone
        let out = r.render(BAR);
        assert!(rms_db(&out) > -40.0, "loop playback {} dB", rms_db(&out));
    }

    #[test]
    fn render_without_a_loop_is_unchanged() {
        let mut r = rig(0);
        let (_hub, c) = client(idle_snap());
        let (fft_tx, _fft_rx) = RingBuffer::<f32>::new(FFT_RING_CAP);
        let mut bare = AudioEngine::new(SR as f32, fft_tx);
        let _ = bare.load_preset(factory_presets()[0].clone());
        let mut bare_cmd = bare.command_producer().unwrap();
        let snap = c.snapshot();
        let (mut l, mut rr) = (vec![0.0; CHUNK], vec![0.0; CHUNK]);
        let mut midi = vec![MidiEvent::AllNotesOff { ch: 0 }; MIDI_BLOCK_CAP];
        r.pad(true);
        let _ = bare_cmd.push(EngineCommand::Audition {
            pad: SYNTH_PAD,
            down: true,
        });
        let mut loud = 0.0f32;
        for block in 0..400 {
            if block == 200 {
                r.pad(false);
                let _ = bare_cmd.push(EngineCommand::Audition {
                    pad: SYNTH_PAD,
                    down: false,
                });
            }
            let out = r.render(CHUNK);
            bare.process_block(&snap, &mut l, &mut rr, &mut midi);
            for i in 0..CHUNK {
                assert_eq!((out[2 * i], out[2 * i + 1]), (l[i], rr[i]), "block {block}");
                loud = loud.max(l[i].abs());
            }
        }
        assert!(loud > 0.01, "the comparison heard something");
    }

    fn note_ons(r: &mut Rig) -> usize {
        let mut n = 0;
        while let Ok(m) = r.h.feed.midi_rx.pop() {
            if m.len == 3 && m.bytes[0] & 0xF0 == 0x90 && m.bytes[2] > 0 {
                n += 1;
            }
        }
        n
    }

    #[test]
    fn loop_clock_drives_engine_tempo() {
        let mut r = rig(4);
        assert!(factory_presets()[4].name.starts_with("05"));
        r.pad(true);
        r.render(SR as usize / 2);
        note_ons(&mut r);
        let count = |r: &mut Rig| {
            let mut n = 0;
            for _ in 0..(6 * SR as usize / CHUNK) {
                r.render(CHUNK);
                n += note_ons(r);
            }
            n
        };
        let before = count(&mut r) as f32;
        r.cmd(LooperCommand::SetMetronome(false));
        r.cmd(LooperCommand::Record); // clock on at the looper's 80 BPM
        r.render(SR as usize / 2);
        note_ons(&mut r);
        let after = count(&mut r) as f32;
        assert!(before > 10.0, "arp ran: {before}");
        let ratio = before / after;
        assert!((ratio - 125.0 / 80.0).abs() < 0.1, "{before} vs {after}");
    }

    /// Regression: the MIDI-bridge preset (no internal sound) also silenced loop playback.
    #[test]
    fn loops_keep_playing_on_the_midi_bridge_preset() {
        let mut r = rig(0);
        r.record_one_bar();
        let bridge = factory_presets()[6].clone();
        assert!(bridge.mute_internal_audio);
        let _ = r.h.cmd_tx.push(EngineCommand::LoadPreset(Box::new(bridge)));
        r.render(4 * SR as usize);
        let out = r.render(BAR);
        assert!(
            rms_db(&out) > -40.0,
            "loop on preset 07: {} dB",
            rms_db(&out)
        );
    }

    #[test]
    fn mute_silences_loop_but_keeps_position() {
        let mut r = rig(0);
        r.record_one_bar();
        r.render(SR as usize);
        let mut muted = idle_snap();
        muted.set_button(ControlId::Mute, true);
        let (hub, c) = client(muted);
        r.hubs.push(hub);
        r.core.client = c;
        r.render(SR as usize / 2);
        let a = r.h.loop_state.get();
        let out = r.render(SR as usize / 4);
        let b = r.h.loop_state.get();
        assert!(out.iter().all(|&x| x == 0.0), "muted output is silent");
        assert_eq!(b.transport, Transport::Playing);
        let moved = (b.beat_pos - a.beat_pos).rem_euclid(4.0);
        assert!((moved - 0.5).abs() < 0.02, "loop kept running: {moved}");
    }

    #[test]
    fn four_layers_plus_live_never_exceed_the_limit() {
        let mut r = rig(0);
        let mut peak = 0.0f32;
        let mut watch = |out: Vec<f32>| {
            for x in out {
                assert!(x.abs() <= LIMIT, "{x}");
                peak = peak.max(x.abs());
            }
        };
        r.chord(true);
        r.record_one_bar();
        r.chord(true);
        for _ in 0..3 {
            r.cmd(LooperCommand::Record);
            watch(r.render(2 * BAR + CHUNK));
        }
        let t = r.h.loop_state.get();
        assert!(t.layers.iter().all(|s| *s == LayerState::Playing), "{t:?}");
        watch(r.render(2 * BAR));
        assert!(peak > 0.5, "loud enough to need limiting: {peak}");
    }

    fn export_buf() -> ExportBuf {
        ExportBuf {
            data: vec![0.0; 2 * (MAX_LOOP_SECONDS * SR as f32).ceil() as usize],
            frames: 99,
        }
    }

    #[test]
    fn export_fills_the_buffer_across_callbacks() {
        let mut r = rig(0);
        r.h.export_tx.push(export_buf()).unwrap();
        r.render(CHUNK);
        let empty = r.h.export_rx.pop().expect("answered at once");
        assert_eq!(empty.frames, 0);
        r.record_one_bar();
        r.h.export_tx.push(empty).unwrap();
        let mut callbacks = 0;
        let done = loop {
            r.render(CHUNK);
            callbacks += 1;
            if let Ok(b) = r.h.export_rx.pop() {
                break b;
            }
            assert!(callbacks < 100, "export never finished");
        };
        assert!(callbacks > 1, "spread across callbacks");
        assert_eq!(done.frames, BAR);
        assert!(done.data[..2 * BAR].iter().any(|&x| x.abs() > 1e-3));
    }

    #[test]
    fn a_new_core_starts_with_an_empty_loop() {
        let mut r = rig(0);
        r.record_one_bar();
        let fresh = rig(0);
        let t = fresh.h.loop_state.get();
        assert_eq!(t.transport, Transport::Idle);
        assert_eq!(t.layers, [LayerState::Empty; 4]);
    }

    #[test]
    fn loop_render_never_allocates() {
        let mut r = rig(0);
        r.cmd(LooperCommand::SetBpm(120.0));
        let mut out = vec![0.0f32; 2 * CHUNK];
        let mut buf = Some(export_buf());
        let cmds = [
            LooperCommand::Record,
            LooperCommand::SetMetronome(true),
            LooperCommand::Record,
            LooperCommand::Record,
            LooperCommand::PlayStop,
            LooperCommand::Undo,
            LooperCommand::Clear,
        ];
        COUNTING.with(|c| c.set(true));
        r.pad(true);
        for i in 0..1_000 {
            if i % 130 == 0 {
                let _ = r.h.loop_tx.push(cmds[(i / 130) % cmds.len()]);
            }
            if i == 500 {
                let _ = r.h.export_tx.push(buf.take().unwrap());
            }
            r.core.render(&mut out, 2);
            while r.h.telemetry_rx.pop().is_ok() {}
            if let Ok(b) = r.h.export_rx.pop() {
                buf = Some(b);
            }
        }
        COUNTING.with(|c| c.set(false));
        assert_eq!(ALLOCS.with(|a| a.get()), 0, "render allocated/freed");
        assert!(buf.is_some(), "export came back");
    }
}
