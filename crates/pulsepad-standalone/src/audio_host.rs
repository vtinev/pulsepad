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
use pulsepad_dsp::{AudioEngine, EngineCommand, EngineTelemetry, MidiEvent, Reclaimed};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::atomic::{AtomicU32, Ordering};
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

/// Non-audio-thread ends of an engine instance, owned by the app.
pub struct EngineHandles {
    pub sample_rate: u32,
    /// Master output level for this engine's stream.
    pub gain: Arc<OutputGain>,
    pub cmd_tx: Producer<EngineCommand>,
    pub telemetry_rx: Consumer<EngineTelemetry>,
    pub meters: Arc<Meters>,
    pub feed: WorkerFeed,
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
    };
    (core, handles)
}

impl AudioCore {
    /// Fill `out` (interleaved, `channels` per frame) with engine audio. Allocation-free.
    /// Stereo: L,R; mono: (L+R)/2; wider: L,R then silence. Non-finite samples become 0.
    pub fn render(&mut self, out: &mut [f32], channels: usize) {
        let ch = channels.max(1);
        let frames = out.len() / ch;
        let snap = self.client.snapshot();
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(MAX_BLOCK);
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
            let (mut pl, mut pr) = (0.0f32, 0.0f32);
            // Master level, ramped across the block from the last applied value.
            let (g0, g1) = (self.applied_gain, self.gain.get());
            self.applied_gain = g1;
            let step = (g1 - g0) / n.max(1) as f32;
            for i in 0..n {
                let g = g0 + step * (i + 1) as f32;
                self.l[i] *= g;
                self.r[i] *= g;
                let l = if self.l[i].is_finite() {
                    self.l[i]
                } else {
                    0.0
                };
                let r = if self.r[i].is_finite() {
                    self.r[i]
                } else {
                    0.0
                };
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
            device
                .build_output_stream::<f32, _, _>(
                    config,
                    move |data: &mut [f32], _| core.render(data, ch),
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
            let mut scratch = vec![0.0f32; 4096 * ch];
            device
                .build_output_stream::<T, _, _>(
                    config,
                    move |data: &mut [T], _| {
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
