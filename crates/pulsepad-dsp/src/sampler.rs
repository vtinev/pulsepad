//! WAV sample loading (off-thread), procedural factory kit and the 8-pad sample bank.
use pulsepad_core::{SamplerParams, PAD_COUNT};
use std::f32::consts::TAU;
use std::path::Path;
use std::sync::Arc;

pub const MAX_WAV_BYTES: u64 = 10 * 1024 * 1024;
const SAMPLE_VOICES: usize = 8;
/// Accepted source sample-rate range (a corrupt header rate must not drive resampling).
pub const MIN_WAV_RATE: u32 = 8_000;
pub const MAX_WAV_RATE: u32 = 384_000;
/// Cap on decoded output size (f32 values, i.e. frames * channels) after resampling.
pub const MAX_OUT_SAMPLES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct SampleBuffer {
    /// Mono, or interleaved stereo.
    pub data: Arc<[f32]>,
    pub sample_rate: u32,
    pub channels: u16,
    pub name: String,
}

impl SampleBuffer {
    pub fn new(data: Vec<f32>, sample_rate: u32, channels: u16, name: impl Into<String>) -> Self {
        Self {
            data: data.into(),
            sample_rate,
            channels,
            name: name.into(),
        }
    }
    pub fn empty() -> Self {
        Self::new(Vec::new(), 48_000, 1, "")
    }
    pub fn frames(&self) -> usize {
        self.data.len() / self.channels.max(1) as usize
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SampleLoadError {
    TooLarge { bytes: u64, max_bytes: u64 },
    UnsupportedFormat(String),
    Io(String),
}

impl std::fmt::Display for SampleLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge { bytes, max_bytes } => {
                write!(f, "file too large: {bytes} > {max_bytes} bytes")
            }
            Self::UnsupportedFormat(s) => write!(f, "unsupported WAV: {s}"),
            Self::Io(s) => write!(f, "io error: {s}"),
        }
    }
}
impl std::error::Error for SampleLoadError {}

/// Load a WAV (16/24-bit int or 32-bit float, mono/stereo), enforcing the size cap before
/// decoding, and resample to `target_sr`. Not real-time safe: call from a loader thread.
pub fn load_wav_for_host(path: &Path, target_sr: u32) -> Result<SampleBuffer, SampleLoadError> {
    let bytes = std::fs::metadata(path)
        .map_err(|e| SampleLoadError::Io(e.to_string()))?
        .len();
    if bytes > MAX_WAV_BYTES {
        return Err(SampleLoadError::TooLarge {
            bytes,
            max_bytes: MAX_WAV_BYTES,
        });
    }
    let data = std::fs::read(path).map_err(|e| SampleLoadError::Io(e.to_string()))?;
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    load_wav_from_bytes(&data, target_sr, name)
}

/// Decode in-memory WAV bytes (same formats, 10 MB cap, validation and resampling as
/// [`load_wav_for_host`]; used to restore WAVs embedded in plugin state). Not real-time safe.
pub fn load_wav_from_bytes(
    data: &[u8],
    target_sr: u32,
    name: impl Into<String>,
) -> Result<SampleBuffer, SampleLoadError> {
    if data.len() as u64 > MAX_WAV_BYTES {
        return Err(SampleLoadError::TooLarge {
            bytes: data.len() as u64,
            max_bytes: MAX_WAV_BYTES,
        });
    }
    if target_sr == 0 {
        return Err(SampleLoadError::UnsupportedFormat(
            "target sample rate is 0".into(),
        ));
    }
    let bad = |e: hound::Error| match e {
        hound::Error::IoError(io) if io.kind() != std::io::ErrorKind::UnexpectedEof => {
            SampleLoadError::Io(io.to_string())
        }
        other => SampleLoadError::UnsupportedFormat(other.to_string()),
    };
    let mut reader = hound::WavReader::new(std::io::Cursor::new(data)).map_err(bad)?;
    let spec = reader.spec();
    if spec.channels == 0 || spec.channels > 2 {
        return Err(SampleLoadError::UnsupportedFormat(format!(
            "{} channels",
            spec.channels
        )));
    }
    if !(MIN_WAV_RATE..=MAX_WAV_RATE).contains(&spec.sample_rate) {
        return Err(SampleLoadError::UnsupportedFormat(format!(
            "sample rate {} Hz outside {MIN_WAV_RATE}..={MAX_WAV_RATE}",
            spec.sample_rate
        )));
    }
    let total = reader.len() as u64;
    if total / spec.channels as u64 == 0 {
        return Err(SampleLoadError::UnsupportedFormat("empty".into()));
    }
    // Checked BEFORE any allocation: resampled size from the header's frame count.
    let out_samples = (total / spec.channels as u64)
        .saturating_mul(target_sr as u64)
        .saturating_div(spec.sample_rate as u64)
        .saturating_mul(spec.channels as u64);
    if out_samples > MAX_OUT_SAMPLES {
        return Err(SampleLoadError::TooLarge {
            bytes: out_samples.saturating_mul(4),
            max_bytes: MAX_OUT_SAMPLES * 4,
        });
    }
    let samples: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Int, 16) => reader
            .samples::<i16>()
            .map(|s| s.map(|v| v as f32 / 32_768.0))
            .collect::<Result<_, _>>()
            .map_err(bad)?,
        (hound::SampleFormat::Int, 24) => reader
            .samples::<i32>()
            .map(|s| s.map(|v| v as f32 / 8_388_608.0))
            .collect::<Result<_, _>>()
            .map_err(bad)?,
        (hound::SampleFormat::Float, 32) => reader
            .samples::<f32>()
            .collect::<Result<_, _>>()
            .map_err(bad)?,
        (f, b) => return Err(SampleLoadError::UnsupportedFormat(format!("{f:?} {b}-bit"))),
    };
    let samples: Vec<f32> = samples
        .into_iter()
        .map(|s| {
            if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        })
        .collect();
    let ch = spec.channels as usize;
    if samples.len() / ch == 0 {
        return Err(SampleLoadError::UnsupportedFormat("empty".into()));
    }
    let data = if spec.sample_rate == target_sr {
        samples
    } else {
        resample_linear(&samples, ch, spec.sample_rate, target_sr)
    };
    Ok(SampleBuffer::new(data, target_sr, spec.channels, name))
}

/// Linear interpolation: cheap and adequate for pads; no anti-alias filter, so large
/// downsampling ratios may alias slightly.
fn resample_linear(src: &[f32], ch: usize, from: u32, to: u32) -> Vec<f32> {
    let in_frames = src.len() / ch;
    if in_frames == 0 {
        return Vec::new();
    }
    let out_frames = ((in_frames as u64 * to as u64) / from as u64) as usize;
    let step = from as f64 / to as f64;
    let mut out = Vec::with_capacity(out_frames * ch);
    for i in 0..out_frames {
        let pos = i as f64 * step;
        let i0 = (pos as usize).min(in_frames - 1);
        let i1 = (i0 + 1).min(in_frames - 1);
        let f = (pos - i0 as f64) as f32;
        for c in 0..ch {
            out.push(src[i0 * ch + c] * (1.0 - f) + src[i1 * ch + c] * f);
        }
    }
    out
}

struct Rng(u32);
impl Rng {
    /// xorshift32 white noise in -1..1, deterministic.
    fn next(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

fn finish(mut v: Vec<f32>, sr: u32, name: &str) -> SampleBuffer {
    let peak = v.iter().fold(0.0f32, |m, s| m.max(s.abs())).max(1e-9);
    let fade = ((sr as f32 * 0.005) as usize).clamp(1, v.len());
    let n = v.len();
    for (i, s) in v.iter_mut().enumerate() {
        *s = *s / peak * 0.9;
        if i >= n - fade {
            *s *= (n - 1 - i) as f32 / fade as f32;
        }
    }
    SampleBuffer::new(v, sr, 1, name)
}

/// Eight original, procedurally synthesized one-shots (deterministic; CC0 by construction).
pub fn generate_factory_kit(sample_rate: u32) -> [SampleBuffer; PAD_COUNT] {
    let sr = sample_rate.max(8_000);
    let srf = sr as f32;
    let gen = |secs: f32, f: &mut dyn FnMut(f32, usize) -> f32| -> Vec<f32> {
        (0..(secs * srf) as usize)
            .map(|i| f(i as f32 / srf, i))
            .collect()
    };
    let mut rng = Rng(0x1234_5678);
    // Sub Kick: exponential pitch drop sine.
    let mut ph = 0.0f32;
    let kick = gen(0.5, &mut |t, _| {
        ph += (45.0 + 110.0 * (-t * 30.0).exp()) / srf;
        (ph * TAU).sin() * (-t * 7.0).exp()
    });
    // Rim Snare: 190Hz body + noise.
    let mut p = 0.0f32;
    let snare = gen(0.3, &mut |t, _| {
        p += 190.0 / srf;
        (p * TAU).sin() * (-t * 25.0).exp() * 0.6 + rng.next() * (-t * 18.0).exp()
    });
    // Metallic Hat: inharmonic square cluster + noise.
    let freqs = [205.3f32, 304.4, 369.6, 522.7, 540.0, 800.0];
    let mut hp = [0.0f32; 6];
    let mut hn = Rng(0x9E37_79B9);
    let hat = gen(0.15, &mut |t, _| {
        let mut s = 0.0;
        for (k, f) in freqs.iter().enumerate() {
            hp[k] = (hp[k] + f * 7.0 / srf).fract();
            s += if hp[k] < 0.5 { 1.0 } else { -1.0 };
        }
        (s / 6.0 * 0.6 + hn.next() * 0.4) * (-t * 35.0).exp()
    });
    // Clap: three noise bursts then a tail.
    let mut cn = Rng(0xDEAD_BEEF);
    let clap = gen(0.35, &mut |t, _| {
        let burst = [0.0f32, 0.012, 0.024]
            .iter()
            .map(|&o| {
                if t >= o {
                    (-(t - o) * 250.0).exp()
                } else {
                    0.0
                }
            })
            .sum::<f32>()
            * 0.5;
        cn.next() * (burst + (-t * 14.0).exp() * 0.5)
    });
    // Foley Click: very short noise + high tick.
    let mut fnz = Rng(0x0BAD_F00D);
    let click = gen(0.06, &mut |t, _| {
        (fnz.next() * 0.5 + (t * 2_800.0 * TAU).sin() * 0.5) * (-t * 120.0).exp()
    });
    // Tom: 120Hz w/ pitch drop.
    let mut tp = 0.0f32;
    let tom = gen(0.45, &mut |t, _| {
        tp += (110.0 + 90.0 * (-t * 18.0).exp()) / srf;
        (tp * TAU).sin() * (-t * 8.0).exp()
    });
    // Acid Zap: fast downward saw sweep.
    let mut zp = 0.0f32;
    let zap = gen(0.3, &mut |t, _| {
        zp = (zp + (150.0 + 3_000.0 * (-t * 22.0).exp()) / srf).fract();
        (zp * 2.0 - 1.0) * (-t * 9.0).exp()
    });
    // Sub Drop: slow descending sine with soft attack.
    let mut sp = 0.0f32;
    let drop = gen(1.0, &mut |t, _| {
        sp += (90.0 * (-t * 2.2).exp() + 28.0) / srf;
        (sp * TAU).sin() * (1.0 - (-t * 200.0).exp()) * (-t * 2.5).exp()
    });
    [
        finish(kick, sr, "Sub Kick"),
        finish(snare, sr, "Rim Snare"),
        finish(hat, sr, "Metallic Hat"),
        finish(clap, sr, "Clap"),
        finish(click, sr, "Foley Click"),
        finish(tom, sr, "Tom"),
        finish(zap, sr, "Acid Zap"),
        finish(drop, sr, "Sub Drop"),
    ]
}

#[derive(Copy, Clone)]
struct SVoice {
    active: bool,
    pad: usize,
    pos: f64,
    gain: f32,
    age: u64,
    /// `exp(-t / 15 ms)` since the voice started (drives punch).
    punch_env: f32,
}

pub struct SampleBank {
    sr: f32,
    pads: [SampleBuffer; PAD_COUNT],
    voices: [SVoice; SAMPLE_VOICES],
    counter: u64,
    fading: bool,
    fade_gain: f32,
    /// Per-sample decay of `SVoice::punch_env`.
    punch_decay: f32,
}

/// Sample start fraction made safe: NaN/inf become 0, then clamp to `0..=0.99`.
fn sanitize_start(start: f32) -> f32 {
    if start.is_finite() {
        start.clamp(0.0, 0.99)
    } else {
        0.0
    }
}

/// One-pole low-pass state for dulled noise.
struct Lp(f32, f32);
impl Lp {
    fn new(hz: f32, sr: f32) -> Self {
        Lp(1.0 - (-TAU * hz / sr).exp(), 0.0)
    }
    fn tick(&mut self, x: f32) -> f32 {
        self.1 += self.0 * (x - self.1);
        self.1
    }
}

/// Eight soft, dusty one-shots for lo-fi beats: rounded transients, low-passed noise and a
/// slight pitch droop. Deterministic; CC0 by construction.
pub fn generate_lofi_kit(sample_rate: u32) -> [SampleBuffer; PAD_COUNT] {
    let sr = sample_rate.max(8_000);
    let srf = sr as f32;
    let gen = |secs: f32, f: &mut dyn FnMut(f32) -> f32| -> Vec<f32> {
        (0..(secs * srf) as usize)
            .map(|i| f(i as f32 / srf))
            .collect()
    };
    // Rounded attack (~3 ms) instead of a hard click.
    let soft = |t: f32| 1.0 - (-t * 330.0).exp();
    let mut rng = Rng(0x5EED_1234);
    // Dusty Kick: rounder, lower than the classic kick, with a little noise.
    let (mut ph, mut lp) = (0.0f32, Lp::new(900.0, srf));
    let kick = gen(0.45, &mut |t| {
        ph += (48.0 + 70.0 * (-t * 22.0).exp()) / srf;
        let body = (ph * TAU).sin() * (-t * 8.0).exp();
        soft(t) * (body + lp.tick(rng.next()) * 0.08 * (-t * 30.0).exp())
    });
    // Soft Snare: dulled noise and a drooping body.
    let (mut p, mut lp) = (0.0f32, Lp::new(3_200.0, srf));
    let snare = gen(0.35, &mut |t| {
        p += (200.0 - 30.0 * t) / srf;
        let body = (p * TAU).sin() * (-t * 20.0).exp() * 0.5;
        soft(t) * (body + lp.tick(rng.next()) * (-t * 14.0).exp() * 0.8)
    });
    // Closed Hat: noise low-passed well under the classic metallic hat.
    let mut lp = Lp::new(4_500.0, srf);
    let mut hp = 0.0f32;
    let closed = gen(0.12, &mut |t| {
        let x = lp.tick(rng.next());
        let hi = x - hp;
        hp += 0.15 * (x - hp);
        soft(t) * hi * (-t * 45.0).exp()
    });
    // Open Hat: same colour, longer tail.
    let mut lp = Lp::new(5_000.0, srf);
    let mut hp2 = 0.0f32;
    let open = gen(0.6, &mut |t| {
        let x = lp.tick(rng.next());
        let hi = x - hp2;
        hp2 += 0.15 * (x - hp2);
        soft(t) * hi * (-t * 6.0).exp()
    });
    // Rim: short wooden knock.
    let mut rp = 0.0f32;
    let rim = gen(0.12, &mut |t| {
        rp += (820.0 - 120.0 * t) / srf;
        soft(t) * (rp * TAU).sin() * (-t * 55.0).exp()
    });
    // Shaker: swelling, dulled noise.
    let mut lp = Lp::new(6_000.0, srf);
    let shaker = gen(0.22, &mut |t| {
        let env = (t * 30.0).min(1.0) * (-t * 18.0).exp();
        lp.tick(rng.next()) * env
    });
    // Low Tom: warm, drooping sine.
    let mut tp = 0.0f32;
    let tom = gen(0.5, &mut |t| {
        tp += (85.0 + 40.0 * (-t * 12.0).exp()) / srf;
        soft(t) * (tp * TAU).sin() * (-t * 7.0).exp()
    });
    // Vinyl Tick: a tiny crackle pop.
    let mut lp = Lp::new(2_500.0, srf);
    let tick = gen(0.05, &mut |t| lp.tick(rng.next()) * (-t * 160.0).exp());
    [
        finish(kick, sr, "Dusty Kick"),
        finish(snare, sr, "Soft Snare"),
        finish(closed, sr, "Closed Hat"),
        finish(open, sr, "Open Hat"),
        finish(rim, sr, "Rim"),
        finish(shaker, sr, "Shaker"),
        finish(tom, sr, "Low Tom"),
        finish(tick, sr, "Vinyl Tick"),
    ]
}

impl SampleBank {
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 1000.0 {
            sample_rate
        } else {
            48_000.0
        };
        Self {
            sr,
            pads: std::array::from_fn(|_| SampleBuffer::empty()),
            voices: [SVoice {
                active: false,
                pad: 0,
                pos: 0.0,
                gain: 0.0,
                age: 0,
                punch_env: 0.0,
            }; SAMPLE_VOICES],
            counter: 0,
            fading: false,
            fade_gain: 1.0,
            punch_decay: (-1.0 / (0.015 * sr)).exp(),
        }
    }

    /// Replace a pad's buffer and hand back the old one so the caller can drop it off the audio
    /// thread. Voices playing that pad are stopped. An invalid pad returns `buf` untouched.
    pub fn swap_pad(&mut self, pad: usize, buf: SampleBuffer) -> SampleBuffer {
        if pad >= PAD_COUNT {
            return buf;
        }
        for v in self.voices.iter_mut().filter(|v| v.pad == pad) {
            v.active = false;
        }
        std::mem::replace(&mut self.pads[pad], buf)
    }

    /// Exchange all eight pads with `other` and stop every voice. No allocation.
    pub fn swap_kit(&mut self, other: &mut [SampleBuffer; PAD_COUNT]) {
        for v in self.voices.iter_mut() {
            v.active = false;
        }
        std::mem::swap(&mut self.pads, other);
    }

    /// Ramp all playing voices to silence over ~4 ms (no click); triggers are ignored
    /// until the ramp completes.
    pub fn silence(&mut self) {
        if self.voices.iter().any(|v| v.active) {
            self.fading = true;
        }
    }

    /// Hard stop (only when output is muted).
    pub fn reset(&mut self) {
        for v in self.voices.iter_mut() {
            v.active = false;
        }
        self.fading = false;
        self.fade_gain = 1.0;
    }

    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|v| v.active).count()
    }

    /// Start a voice at `start` (fraction of the sample, see `SamplerParams::start`).
    /// Voices read pads by index (no `Arc` clone/drop on the audio thread).
    pub fn trigger(&mut self, pad: usize, vel: f32, start: f32) {
        if self.fading || pad >= PAD_COUNT || self.pads[pad].frames() == 0 {
            return;
        }
        let vel = if vel.is_finite() {
            vel.clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.counter += 1;
        let mut idx = 0;
        for i in 0..SAMPLE_VOICES {
            if !self.voices[i].active {
                idx = i;
                break;
            }
            if self.voices[i].age < self.voices[idx].age {
                idx = i;
            }
        }
        let frames = self.pads[pad].frames();
        self.voices[idx] = SVoice {
            active: true,
            pad,
            pos: (sanitize_start(start) as f64 * frames as f64).floor(),
            gain: vel,
            age: self.counter,
            punch_env: 1.0,
        };
    }

    pub fn next_stereo(&mut self, params: &SamplerParams) -> (f32, f32) {
        let semis = if params.pitch_semitones.is_finite() {
            params.pitch_semitones.clamp(-48.0, 48.0)
        } else {
            0.0
        };
        let pitch = 2f64.powf(semis as f64 / 12.0);
        let punch = if params.punch.is_finite() {
            2.0 * params.punch.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let decay = self.punch_decay;
        let (mut l, mut r) = (0.0f32, 0.0f32);
        for v in self.voices.iter_mut().filter(|v| v.active) {
            let buf = &self.pads[v.pad];
            let frames = buf.frames();
            let i0 = v.pos as usize;
            if i0 >= frames {
                v.active = false;
                continue;
            }
            let i1 = (i0 + 1).min(frames - 1);
            let f = (v.pos - i0 as f64) as f32;
            let d = &buf.data;
            let (a, b) = if buf.channels >= 2 {
                (
                    d[i0 * 2] * (1.0 - f) + d[i1 * 2] * f,
                    d[i0 * 2 + 1] * (1.0 - f) + d[i1 * 2 + 1] * f,
                )
            } else {
                let m = d[i0] * (1.0 - f) + d[i1] * f;
                (m, m)
            };
            let g = v.gain * (1.0 + punch * v.punch_env);
            v.punch_env *= decay;
            l += a * g;
            r += b * g;
            v.pos += buf.sample_rate as f64 / self.sr as f64 * pitch;
        }
        if self.fading {
            l *= self.fade_gain;
            r *= self.fade_gain;
            self.fade_gain -= 1.0 / (0.004 * self.sr);
            if self.fade_gain <= 0.0 {
                self.reset();
            }
        }
        let fin = |x: f32| {
            if x.is_finite() {
                x.clamp(-4.0, 4.0)
            } else {
                0.0
            }
        };
        (fin(l), fin(r))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsepad_core::SamplerParams;
    use std::path::Path;

    /// RMS frequency estimate (a spectral-centroid stand-in): rms(diff) / rms(x).
    fn brightness(x: &[f32]) -> f32 {
        let e: f32 = x.iter().map(|v| v * v).sum();
        let d: f32 = x.windows(2).map(|w| (w[1] - w[0]).powi(2)).sum();
        (d / e.max(1e-12)).sqrt()
    }

    #[test]
    fn lofi_kit_is_eight_finite_soft_sounds() {
        let kit = generate_lofi_kit(48_000);
        let names: Vec<&str> = kit.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Dusty Kick",
                "Soft Snare",
                "Closed Hat",
                "Open Hat",
                "Rim",
                "Shaker",
                "Low Tom",
                "Vinyl Tick"
            ]
        );
        for b in &kit {
            assert!(b.frames() > 0, "{}", b.name);
            assert!(b.frames() as f32 <= 1.5 * 48_000.0, "{}", b.name);
            assert!(
                b.data.iter().all(|v| v.is_finite() && v.abs() <= 1.0),
                "{}",
                b.name
            );
        }
        let classic = generate_factory_kit(48_000);
        assert!(brightness(&kit[2].data) < brightness(&classic[2].data));
    }

    #[test]
    fn swap_kit_exchanges_all_pads_and_stops_voices() {
        let mut bank = SampleBank::new(48_000.0);
        for (i, b) in generate_factory_kit(48_000).into_iter().enumerate() {
            bank.swap_pad(i, b);
        }
        bank.trigger(0, 1.0, 0.0);
        assert!(bank.active_voices() > 0);
        let mut other = generate_lofi_kit(48_000);
        bank.swap_kit(&mut other);
        assert_eq!(bank.active_voices(), 0);
        assert_eq!(other[0].name, "Sub Kick");
        assert_eq!(bank.pads[0].name, "Dusty Kick");
    }

    fn write_test_wav(path: &Path, sr: u32, frames: usize, channels: u16) {
        let spec = hound::WavSpec {
            channels,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..frames {
            let s = ((i as f32 * 0.05).sin() * 12_000.0) as i16;
            for _ in 0..channels {
                w.write_sample(s).unwrap();
            }
        }
        w.finalize().unwrap();
    }

    fn wav_bytes(sr: u32, frames: usize, channels: u16) -> Vec<u8> {
        let spec = hound::WavSpec {
            channels,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut c = std::io::Cursor::new(Vec::new());
        {
            let mut w = hound::WavWriter::new(&mut c, spec).unwrap();
            for i in 0..frames * channels as usize {
                w.write_sample((i % 100) as i16).unwrap();
            }
            w.finalize().unwrap();
        }
        c.into_inner()
    }

    #[test]
    fn punch_boosts_only_the_attack() {
        let render = |punch: f32| -> Vec<f32> {
            let mut b = SampleBank::new(48_000.0);
            b.swap_pad(0, SampleBuffer::new(vec![0.3; 48_000], 48_000, 1, "flat"));
            b.trigger(0, 1.0, 0.0);
            let p = SamplerParams {
                punch,
                ..Default::default()
            };
            (0..24_000).map(|_| b.next_stereo(&p).0).collect()
        };
        let rms = |v: &[f32]| (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt();
        let (a, b) = (render(0.0), render(1.0));
        let head = rms(&b[..480]) / rms(&a[..480]);
        assert!(head >= 1.8, "first 10 ms: {head}x");
        let tail = rms(&b[7_200..]) / rms(&a[7_200..]);
        assert!((tail - 1.0).abs() < 0.01, "after 150 ms: {tail}x");
        let nan = {
            let mut b = SampleBank::new(48_000.0);
            b.swap_pad(0, SampleBuffer::new(vec![0.3; 4_800], 48_000, 1, "flat"));
            b.trigger(0, 1.0, 0.0);
            let p = SamplerParams {
                punch: f32::NAN,
                ..Default::default()
            };
            b.next_stereo(&p).0
        };
        assert_eq!(nan, 0.3, "NaN punch acts as 0");
    }

    #[test]
    fn corrupt_header_rates_empty_and_huge_output_are_rejected_before_allocating() {
        for sr in [1u32, 7_999, 384_001] {
            let b = wav_bytes(sr, 1000, 1);
            assert!(
                matches!(
                    load_wav_from_bytes(&b, 48_000, "x"),
                    Err(SampleLoadError::UnsupportedFormat(_))
                ),
                "rate {sr}"
            );
            let p = tmp(&format!("rate{sr}.wav"));
            std::fs::write(&p, &b).unwrap();
            assert!(load_wav_for_host(&p, 48_000).is_err());
        }
        assert!(load_wav_from_bytes(&wav_bytes(8_000, 1000, 1), 48_000, "x").is_ok());
        assert!(load_wav_from_bytes(&wav_bytes(384_000, 1000, 1), 48_000, "x").is_ok());
        // zero frames
        let e = wav_bytes(44_100, 0, 1);
        assert!(matches!(
            load_wav_from_bytes(&e, 48_000, "x"),
            Err(SampleLoadError::UnsupportedFormat(m)) if m == "empty"
        ));
        let p = tmp("empty.wav");
        std::fs::write(&p, &e).unwrap();
        assert!(matches!(
            load_wav_for_host(&p, 48_000),
            Err(SampleLoadError::UnsupportedFormat(_))
        ));
        // ~5M mono frames at 8 kHz to a 384 kHz target = 240M samples > cap
        let big = wav_bytes(8_000, 5_000_000, 1);
        assert!(big.len() as u64 <= MAX_WAV_BYTES);
        assert!(matches!(
            load_wav_from_bytes(&big, 384_000, "x"),
            Err(SampleLoadError::TooLarge { .. })
        ));
        let p = tmp("big.wav");
        std::fs::write(&p, &big).unwrap();
        assert!(matches!(
            load_wav_for_host(&p, 384_000),
            Err(SampleLoadError::TooLarge { .. })
        ));
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("pulsepad_{}_{name}", std::process::id()))
    }

    #[test]
    fn wav_loader_rejects_oversized_or_corrupt_and_resamples_44100_to_48000() {
        let bad = tmp("corrupt.wav");
        std::fs::write(&bad, b"not a wav file").unwrap();
        assert!(matches!(
            load_wav_for_host(&bad, 48_000),
            Err(SampleLoadError::UnsupportedFormat(_))
        ));

        let good = tmp("44k.wav");
        write_test_wav(&good, 44_100, 4410, 1);
        let buf = load_wav_for_host(&good, 48_000).expect("valid 44.1k wav");
        assert_eq!(buf.sample_rate, 48_000);
        assert!((buf.frames() as i32 - 4800).abs() <= 4);
    }

    #[test]
    fn load_wav_from_bytes_decodes_resamples_and_validates() {
        let f = tmp("bytes.wav");
        write_test_wav(&f, 44_100, 4410, 2);
        let bytes = std::fs::read(&f).unwrap();
        let b = load_wav_from_bytes(&bytes, 48_000, "mem").expect("decodes");
        assert_eq!(
            (b.sample_rate, b.channels, b.name.as_str()),
            (48_000, 2, "mem")
        );
        assert!((b.frames() as i32 - 4800).abs() <= 4);
        // same result as the file path
        let via_file = load_wav_for_host(&f, 48_000).unwrap();
        assert_eq!(via_file.data.len(), b.data.len());
        // corrupt / truncated / empty never panic
        assert!(matches!(
            load_wav_from_bytes(b"garbage", 48_000, "x"),
            Err(SampleLoadError::UnsupportedFormat(_))
        ));
        let _ = load_wav_from_bytes(&bytes[..bytes.len() / 2], 48_000, "x"); // must not panic
        assert!(load_wav_from_bytes(&[], 48_000, "x").is_err());
        // size cap applies to byte input too
        let big = vec![0u8; MAX_WAV_BYTES as usize + 1];
        assert!(matches!(
            load_wav_from_bytes(&big, 48_000, "x"),
            Err(SampleLoadError::TooLarge { .. })
        ));
        assert!(load_wav_from_bytes(&bytes, 0, "x").is_err());
    }

    #[test]
    fn wav_loader_rejects_oversized_before_decoding() {
        let big = tmp("big.wav");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(10 * 1024 * 1024 + 1).unwrap();
        drop(f);
        assert!(matches!(
            load_wav_for_host(&big, 48_000),
            Err(SampleLoadError::TooLarge { .. })
        ));
        let missing = tmp("missing.wav");
        assert!(matches!(
            load_wav_for_host(&missing, 48_000),
            Err(SampleLoadError::Io(_))
        ));
    }

    #[test]
    fn wav_loader_handles_96k_mono_and_stereo() {
        let m = tmp("96k.wav");
        write_test_wav(&m, 96_000, 9600, 1);
        let b = load_wav_for_host(&m, 48_000).unwrap();
        assert_eq!((b.sample_rate, b.channels), (48_000, 1));
        assert!((b.frames() as i32 - 4800).abs() <= 4);

        let s = tmp("stereo.wav");
        write_test_wav(&s, 44_100, 4410, 2);
        let b = load_wav_for_host(&s, 48_000).unwrap();
        assert_eq!((b.sample_rate, b.channels), (48_000, 2));
        assert!((b.frames() as i32 - 4800).abs() <= 4);
        assert_eq!(b.data.len(), b.frames() * 2);
        assert!(b.data.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
    }

    #[test]
    fn factory_kit_has_8_distinct_finite_nonsilent_buffers() {
        let kit = generate_factory_kit(48_000);
        assert_eq!(kit.len(), 8);
        for (i, b) in kit.iter().enumerate() {
            assert_eq!(b.sample_rate, 48_000);
            assert!(!b.data.is_empty());
            assert!(
                b.data.iter().all(|x| x.is_finite() && x.abs() <= 1.0),
                "pad {i}"
            );
            let rms = (b.data.iter().map(|x| x * x).sum::<f32>() / b.data.len() as f32).sqrt();
            assert!(rms > 0.01, "pad {i} rms {rms}");
            assert!(b.data.last().unwrap().abs() < 1e-3, "pad {i} tail click");
            for j in 0..i {
                assert!(kit[j].data != b.data, "pads {j} and {i} identical");
            }
        }
        let again = generate_factory_kit(48_000);
        assert!(kit.iter().zip(again.iter()).all(|(a, b)| a.data == b.data));
    }

    #[test]
    fn sample_bank_plays_swaps_and_returns_old_buffer() {
        let mut bank = SampleBank::new(48_000.0);
        let params = SamplerParams::default();
        assert_eq!(bank.next_stereo(&params), (0.0, 0.0));
        let kit = generate_factory_kit(48_000);
        let old = bank.swap_pad(0, kit[0].clone());
        assert_eq!(old.frames(), 0);
        bank.trigger(0, 1.0, 0.0);
        let mut peak = 0.0f32;
        for _ in 0..4800 {
            let (l, r) = bank.next_stereo(&params);
            assert!(l.is_finite() && r.is_finite());
            peak = peak.max(l.abs());
        }
        assert!(peak > 0.05);
        // out-of-range pad is ignored; swap of invalid pad hands the buffer back
        bank.trigger(99, 1.0, 0.0);
        let back = bank.swap_pad(99, kit[1].clone());
        assert_eq!(back.name, kit[1].name);
        // swap while playing is safe
        bank.trigger(0, 1.0, 0.0);
        bank.next_stereo(&params);
        let _ = bank.swap_pad(0, kit[2].clone());
        for _ in 0..100 {
            let (l, r) = bank.next_stereo(&params);
            assert!(l.is_finite() && r.is_finite());
        }
    }

    #[test]
    fn silence_ramps_to_zero_then_accepts_triggers() {
        let mut bank = SampleBank::new(48_000.0);
        let kit = generate_factory_kit(48_000);
        for (i, b) in kit.into_iter().enumerate() {
            bank.swap_pad(i, b);
        }
        let p = SamplerParams::default();
        bank.trigger(7, 1.0, 0.0); // smooth sub drop
        for _ in 0..2000 {
            bank.next_stereo(&p);
        }
        bank.silence();
        bank.trigger(0, 1.0, 0.0); // ignored while fading
        let mut prev = bank.next_stereo(&p).0;
        let mut max_jump = 0.0f32;
        for _ in 0..400 {
            let l = bank.next_stereo(&p).0;
            max_jump = max_jump.max((l - prev).abs());
            prev = l;
        }
        assert!(max_jump < 0.1, "click {max_jump}");
        assert_eq!(bank.active_voices(), 0);
        assert_eq!(bank.next_stereo(&p), (0.0, 0.0));
        bank.trigger(0, 1.0, 0.0);
        assert_eq!(bank.active_voices(), 1);
    }
}
