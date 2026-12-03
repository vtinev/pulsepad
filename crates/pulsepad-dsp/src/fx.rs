//! Master FX chain: tanh drive -> Cytomic SVF (LP/BP/HP, 12/24 dB) -> bit/rate crusher ->
//! stereo delay -> Freeverb-style stereo reverb -> soft-knee brickwall limiter at -0.3 dBFS.
//!
//! All buffers are allocated in `MasterFx::new`; `process_stereo` performs no allocation,
//! locking or I/O. Non-finite input/parameters are sanitized and filter state that goes
//! non-finite is reset, so NaN/Inf can never reach the output.
use pulsepad_core::{FilterMode, FilterParams, FxParams};
use std::f32::consts::PI;

/// -0.3 dBFS ceiling.
pub const LIMIT: f32 = 0.966;
const KNEE: f32 = 0.8;
pub const MAX_DELAY_S: f32 = 1.9;
const MAX_FEEDBACK: f32 = 0.95;
const SMOOTH_TAU_S: f32 = 0.005;

fn finite_or(v: f32, d: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        d
    }
}

/// Soft-knee brickwall: linear below `KNEE`, tanh-saturating towards `LIMIT` above it.
/// Output magnitude never exceeds `LIMIT`; non-finite input -> 0.
pub fn soft_limit(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = x.abs();
    let y = if a <= KNEE {
        a
    } else {
        KNEE + (LIMIT - KNEE) * ((a - KNEE) / (LIMIT - KNEE)).tanh()
    };
    y.min(LIMIT).copysign(x)
}

#[derive(Copy, Clone, Default)]
struct Svf {
    ic1: f32,
    ic2: f32,
}

impl Svf {
    fn tick(&mut self, x: f32, g: f32, k: f32, mode: FilterMode) -> f32 {
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;
        let v3 = x - self.ic2;
        let v1 = a1 * self.ic1 + a2 * v3;
        let v2 = self.ic2 + a2 * self.ic1 + a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        let y = match mode {
            FilterMode::LowPass => v2,
            FilterMode::BandPass => k * v1,
            FilterMode::HighPass => x - k * v1 - v2,
        };
        if !(y.is_finite() && self.ic1.abs() < 1e4 && self.ic2.abs() < 1e4) {
            *self = Svf::default();
            return 0.0;
        }
        y
    }
}

#[derive(Copy, Clone, Default)]
struct Crusher {
    phase: f32,
    held: f32,
}

impl Crusher {
    fn tick(&mut self, x: f32, bits: f32, rate: f32) -> f32 {
        self.phase += rate;
        if self.phase >= 1.0 {
            self.phase -= self.phase.floor();
            self.held = if bits >= 15.99 {
                x
            } else {
                let levels = (bits - 1.0).exp2();
                (x * levels).round() / levels
            };
        }
        self.held
    }
}

struct DelayLine {
    buf: Vec<f32>,
    w: usize,
    damp: f32,
}

impl DelayLine {
    fn new(len: usize) -> Self {
        Self {
            buf: vec![0.0; len],
            w: 0,
            damp: 0.0,
        }
    }
    fn read(&self, delay: f32) -> f32 {
        let n = self.buf.len();
        let d = delay.clamp(1.0, (n - 2) as f32);
        let mut rp = self.w as f32 - d;
        if rp < 0.0 {
            rp += n as f32;
        }
        let i0 = (rp as usize).min(n - 1);
        let i1 = if i0 + 1 >= n { 0 } else { i0 + 1 };
        let f = rp - i0 as f32;
        self.buf[i0] * (1.0 - f) + self.buf[i1] * f
    }
    fn write(&mut self, x: f32) {
        self.buf[self.w] = x;
        self.w += 1;
        if self.w >= self.buf.len() {
            self.w = 0;
        }
    }
    fn clear(&mut self) {
        self.buf.iter_mut().for_each(|s| *s = 0.0);
        self.damp = 0.0;
        self.w = 0;
    }
}

struct Comb {
    buf: Vec<f32>,
    i: usize,
    store: f32,
}
impl Comb {
    fn new(n: usize) -> Self {
        Self {
            buf: vec![0.0; n.max(2)],
            i: 0,
            store: 0.0,
        }
    }
    fn tick(&mut self, x: f32, fb: f32, damp: f32) -> f32 {
        let out = self.buf[self.i];
        self.store = out * (1.0 - damp) + self.store * damp;
        self.buf[self.i] = x + self.store * fb;
        self.i += 1;
        if self.i >= self.buf.len() {
            self.i = 0;
        }
        out
    }
    fn clear(&mut self) {
        self.buf.iter_mut().for_each(|s| *s = 0.0);
        self.store = 0.0;
    }
}

struct Allpass {
    buf: Vec<f32>,
    i: usize,
}
impl Allpass {
    fn new(n: usize) -> Self {
        Self {
            buf: vec![0.0; n.max(2)],
            i: 0,
        }
    }
    fn tick(&mut self, x: f32) -> f32 {
        let b = self.buf[self.i];
        self.buf[self.i] = x + b * 0.5;
        self.i += 1;
        if self.i >= self.buf.len() {
            self.i = 0;
        }
        b - x
    }
    fn clear(&mut self) {
        self.buf.iter_mut().for_each(|s| *s = 0.0);
    }
}

struct ReverbChannel {
    combs: [Comb; 4],
    allpass: [Allpass; 2],
}
impl ReverbChannel {
    fn new(sr: f32, spread: usize) -> Self {
        let s = sr / 44_100.0;
        let len = |n: usize| (((n + spread) as f32) * s) as usize;
        Self {
            combs: [1116, 1188, 1277, 1356].map(|n| Comb::new(len(n))),
            allpass: [556, 441].map(|n| Allpass::new(len(n))),
        }
    }
    fn tick(&mut self, x: f32, feedback: f32) -> f32 {
        let mut acc = 0.0;
        for c in self.combs.iter_mut() {
            acc += c.tick(x, feedback, 0.2);
        }
        for a in self.allpass.iter_mut() {
            acc = a.tick(acc);
        }
        if acc.abs() < 1e-20 || !acc.is_finite() {
            0.0
        } else {
            acc
        }
    }
    fn clear(&mut self) {
        self.combs.iter_mut().for_each(Comb::clear);
        self.allpass.iter_mut().for_each(Allpass::clear);
    }
}

/// One-pole parameter smoother state.
#[derive(Copy, Clone, Default)]
struct Smoothed {
    cutoff: f32,
    res: f32,
    drive: f32,
    delay_t: f32,
    delay_wet: f32,
    reverb_wet: f32,
    reverb_size: f32,
    tape: f32,
}

pub struct MasterFx {
    sr: f32,
    alpha: f32,
    primed: bool,
    sm: Smoothed,
    svf: [[Svf; 2]; 2],
    crush: [Crusher; 2],
    delay: [DelayLine; 2],
    reverb: [ReverbChannel; 2],
    tape: crate::tape::Tape,
}

impl MasterFx {
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 1000.0 {
            sample_rate.min(384_000.0)
        } else {
            48_000.0
        };
        // Up to 2.0 s per channel (1.9 s * 1.05 stereo offset fits).
        let dl = (2.0 * sr) as usize + 8;
        Self {
            sr,
            alpha: 1.0 - (-1.0 / (SMOOTH_TAU_S * sr)).exp(),
            primed: false,
            sm: Smoothed::default(),
            svf: [[Svf::default(); 2]; 2],
            crush: [Crusher::default(); 2],
            delay: [DelayLine::new(dl), DelayLine::new(dl)],
            reverb: [ReverbChannel::new(sr, 0), ReverbChannel::new(sr, 23)],
            tape: crate::tape::Tape::new(sr),
        }
    }

    pub fn reset(&mut self) {
        self.primed = false;
        self.svf = [[Svf::default(); 2]; 2];
        self.crush = [Crusher::default(); 2];
        self.delay.iter_mut().for_each(DelayLine::clear);
        self.reverb.iter_mut().for_each(ReverbChannel::clear);
        self.tape.reset();
    }

    pub fn process_stereo(
        &mut self,
        l: f32,
        r: f32,
        filter: &FilterParams,
        fx: &FxParams,
    ) -> (f32, f32) {
        let nyq = (self.sr * 0.45).min(20_000.0);
        let cutoff = finite_or(filter.cutoff_hz, 4000.0).clamp(20.0, nyq);
        let res = finite_or(filter.resonance, 0.0).clamp(0.0, 0.99);
        let drive = finite_or(filter.drive, 0.0).clamp(0.0, 1.0);
        let bits = finite_or(fx.bitcrush_bits, 16.0).clamp(1.0, 16.0);
        let rate = finite_or(fx.bitcrush_rate, 1.0).clamp(0.01, 1.0);
        let dtime = finite_or(fx.delay_time_s, 0.3).clamp(0.001, MAX_DELAY_S) * self.sr;
        let fb = finite_or(fx.delay_feedback, 0.0).clamp(0.0, MAX_FEEDBACK);
        let dwet = finite_or(fx.delay_wet, 0.0).clamp(0.0, 1.0);
        let rwet = finite_or(fx.reverb_wet, 0.0).clamp(0.0, 1.0);
        let rsize = finite_or(fx.reverb_size, 0.5).clamp(0.0, 1.0);
        let tape = finite_or(fx.tape, 0.0).clamp(0.0, 1.0);

        if !self.primed {
            self.sm = Smoothed {
                cutoff,
                res,
                drive,
                delay_t: dtime,
                delay_wet: dwet,
                reverb_wet: rwet,
                reverb_size: rsize,
                tape,
            };
            self.primed = true;
        }
        let a = self.alpha;
        let s = &mut self.sm;
        s.cutoff += a * (cutoff - s.cutoff);
        s.res += a * (res - s.res);
        s.drive += a * (drive - s.drive);
        s.delay_t += a * 0.1 * (dtime - s.delay_t);
        s.delay_wet += a * (dwet - s.delay_wet);
        s.reverb_wet += a * (rwet - s.reverb_wet);
        s.reverb_size += a * (rsize - s.reverb_size);
        s.tape += a * (tape - s.tape);
        if s.tape < 1e-4 && tape == 0.0 {
            s.tape = 0.0; // settle to exactly off: the tape stage then passes audio through
        }
        let s = self.sm;

        let g = (PI * s.cutoff / self.sr).tan();
        let k = 2.0 - 1.95 * s.res;
        let kd = 1.0 + 5.0 * s.drive;
        let mode = filter.mode;
        let two_pole = filter.slope_24db;

        let input = [
            finite_or(l, 0.0).clamp(-16.0, 16.0),
            finite_or(r, 0.0).clamp(-16.0, 16.0),
        ];
        let mut y = [0.0f32; 2];
        for c in 0..2 {
            let mut x = input[c];
            x = x * (1.0 - s.drive) + (x * kd).tanh() * s.drive;
            x = self.svf[c][0].tick(x, g, k, mode);
            if two_pole {
                x = self.svf[c][1].tick(x, g, k, mode);
            }
            if bits < 15.99 || rate < 0.999 {
                x = self.crush[c].tick(x, bits, rate);
            }
            y[c] = x;
        }

        // Stereo delay (right channel slightly longer for width). Feedback is soft-clipped.
        let dt = [s.delay_t, s.delay_t * 1.05];
        for c in 0..2 {
            let d = self.delay[c].read(dt[c]);
            let line = &mut self.delay[c];
            line.damp += 0.35 * (d - line.damp);
            let fed = (line.damp * fb).tanh();
            line.write(y[c].clamp(-4.0, 4.0) + fed);
            y[c] += d * s.delay_wet;
        }

        // Reverb.
        let rin = (y[0] + y[1]) * 0.015;
        let rfb = 0.70 + 0.28 * s.reverb_size;
        let rev = [self.reverb[0].tick(rin, rfb), self.reverb[1].tick(rin, rfb)];
        y[0] += rev[0] * 3.0 * s.reverb_wet;
        y[1] += rev[1] * 3.0 * s.reverb_wet;

        let (tl, tr) = self.tape.process(y[0], y[1], s.tape);
        (soft_limit(tl), soft_limit(tr))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsepad_core::{FilterMode, FilterParams, FxParams};

    #[test]
    fn master_fx_and_limiter_never_exceed_minus_0_3_dbfs_or_emit_nan() {
        let mut fx = MasterFx::new(48_000.0);
        let filter = FilterParams {
            cutoff_hz: 18_000.0,
            resonance: 0.99,
            drive: 1.0,
            ..Default::default()
        };
        let fx_p = FxParams {
            bitcrush_bits: 3.0,
            delay_feedback: 0.98,
            delay_wet: 0.9,
            reverb_wet: 0.9,
            ..Default::default()
        };
        for i in 0..4096 {
            let x = if i % 7 == 0 { 12.0 } else { -8.5 };
            let (l, r) = fx.process_stereo(x, -x, &filter, &fx_p);
            assert!(l.is_finite() && r.is_finite());
            assert!(l.abs() <= 0.97 && r.abs() <= 0.97);
        }
    }

    fn run(filter: &FilterParams, fxp: &FxParams, n: usize, f: impl Fn(usize) -> f32) -> Vec<f32> {
        let mut fx = MasterFx::new(48_000.0);
        (0..n)
            .map(|i| fx.process_stereo(f(i), f(i), filter, fxp).0)
            .collect()
    }
    fn dry() -> FxParams {
        FxParams {
            delay_wet: 0.0,
            reverb_wet: 0.0,
            ..Default::default()
        }
    }
    fn rms(v: &[f32]) -> f32 {
        (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt()
    }
    fn sine(hz: f32) -> impl Fn(usize) -> f32 {
        move |i| 0.3 * (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin()
    }

    #[test]
    fn soft_limit_is_bounded_monotonic_and_transparent_below_knee() {
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(f32::NAN), 0.0);
        let mut prev = 0.0;
        for i in 0..2000 {
            let y = soft_limit(i as f32 * 0.01);
            assert!(y >= prev && y <= LIMIT);
            prev = y;
        }
        assert_eq!(soft_limit(f32::INFINITY), 0.0);
        assert!(soft_limit(-1e30) >= -LIMIT);
    }

    #[test]
    fn filter_modes_and_slope_shape_the_spectrum() {
        let lp = FilterParams {
            cutoff_hz: 500.0,
            resonance: 0.1,
            ..Default::default()
        };
        let hi = run(&lp, &dry(), 4800, sine(8000.0));
        let lo = run(&lp, &dry(), 4800, sine(100.0));
        assert!(rms(&hi[2400..]) < rms(&lo[2400..]) * 0.1);
        let hp = FilterParams {
            mode: FilterMode::HighPass,
            ..lp.clone()
        };
        assert!(rms(&run(&hp, &dry(), 4800, sine(100.0))[2400..]) < rms(&lo[2400..]) * 0.2);
        let lp24 = FilterParams {
            slope_24db: true,
            ..lp.clone()
        };
        let steep = run(&lp24, &dry(), 4800, sine(2000.0));
        let shallow = run(&lp, &dry(), 4800, sine(2000.0));
        assert!(rms(&steep[2400..]) < rms(&shallow[2400..]) * 0.5);
        let bp = FilterParams {
            mode: FilterMode::BandPass,
            cutoff_hz: 1000.0,
            ..lp
        };
        let at = rms(&run(&bp, &dry(), 4800, sine(1000.0))[2400..]);
        let off = rms(&run(&bp, &dry(), 4800, sine(60.0))[2400..]);
        assert!(at > off * 3.0);
    }

    #[test]
    fn bitcrush_quantizes_and_delay_echoes_and_reverb_tails() {
        let open = FilterParams {
            cutoff_hz: 20_000.0,
            resonance: 0.0,
            ..Default::default()
        };
        let crushed = FxParams {
            bitcrush_bits: 3.0,
            ..dry()
        };
        let out = run(&open, &crushed, 2000, sine(220.0));
        let mut levels: Vec<i32> = out.iter().map(|x| (x * 1000.0).round() as i32).collect();
        levels.sort_unstable();
        levels.dedup();
        assert!(levels.len() < 40, "{}", levels.len());
        // delay: impulse reappears ~0.1 s later
        let d = FxParams {
            delay_time_s: 0.1,
            delay_feedback: 0.0,
            delay_wet: 1.0,
            reverb_wet: 0.0,
            ..Default::default()
        };
        let imp = run(&open, &d, 6000, |i| if i == 0 { 0.5 } else { 0.0 });
        let peak_i = (1000..6000)
            .max_by(|&a, &b| imp[a].abs().total_cmp(&imp[b].abs()))
            .unwrap();
        assert!((peak_i as i32 - 4800).abs() < 40, "{peak_i}");
        // reverb tail
        let rv = FxParams {
            delay_wet: 0.0,
            reverb_wet: 1.0,
            ..Default::default()
        };
        let tail = run(&open, &rv, 20_000, |i| if i == 0 { 0.5 } else { 0.0 });
        assert!(rms(&tail[10_000..]) > 1e-5);
    }

    #[test]
    fn nan_inf_inputs_and_params_never_reach_output_and_reset_clears() {
        let mut fx = MasterFx::new(44_100.0);
        let bad = FilterParams {
            cutoff_hz: f32::NAN,
            resonance: f32::INFINITY,
            drive: f32::NAN,
            ..Default::default()
        };
        let badfx = FxParams {
            bitcrush_bits: f32::NAN,
            bitcrush_rate: f32::NAN,
            delay_time_s: f32::INFINITY,
            delay_feedback: f32::NAN,
            delay_wet: f32::NAN,
            reverb_wet: f32::INFINITY,
            reverb_size: f32::NAN,
            tape: f32::NAN,
            ..FxParams::default()
        };
        for i in 0..5000 {
            let x = [f32::NAN, f32::INFINITY, 1.0, f32::NEG_INFINITY][i % 4];
            let (l, r) = fx.process_stereo(x, x, &bad, &badfx);
            assert!(l.is_finite() && r.is_finite() && l.abs() <= LIMIT && r.abs() <= LIMIT);
        }
        fx.reset();
        let (l, r) = fx.process_stereo(0.0, 0.0, &FilterParams::default(), &FxParams::default());
        assert_eq!((l, r), (0.0, 0.0));
    }

    #[test]
    fn long_extreme_run_with_modulated_params_stays_bounded() {
        let mut fx = MasterFx::new(48_000.0);
        let mut seed = 1u32;
        for i in 0..200_000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let n = (seed >> 8) as f32 / 8_388_608.0 - 1.0;
            let filter = FilterParams {
                cutoff_hz: 20.0 + (i % 997) as f32 * 20.0,
                resonance: 0.99,
                drive: (i % 13) as f32 / 12.0,
                mode: [
                    FilterMode::LowPass,
                    FilterMode::BandPass,
                    FilterMode::HighPass,
                ][(i / 5000) % 3],
                slope_24db: i % 2000 < 1000,
            };
            let p = FxParams {
                bitcrush_bits: 1.0 + (i % 16) as f32,
                bitcrush_rate: 0.05 + (i % 7) as f32 / 8.0,
                delay_time_s: 0.001 + (i % 1900) as f32 / 1000.0,
                delay_feedback: 5.0,
                delay_wet: 1.0,
                reverb_wet: 1.0,
                reverb_size: [0.0, 1.0, 5.0, f32::NAN][i % 4],
                ..FxParams::default()
            };
            let (l, r) = fx.process_stereo(n * 30.0, n * -30.0, &filter, &p);
            assert!(l.is_finite() && r.is_finite() && l.abs() <= 0.97 && r.abs() <= 0.97);
        }
    }
}
#[cfg(test)]
mod reverb_size_tests {
    use super::*;

    /// 2 s of output after a short click (delay off, reverb wet 0.8).
    fn click(size: f32, secs: f32) -> Vec<(f32, f32)> {
        let mut fx = MasterFx::new(48_000.0);
        let f = FilterParams {
            cutoff_hz: 20_000.0,
            ..FilterParams::default()
        };
        let p = FxParams {
            delay_wet: 0.0,
            reverb_wet: 0.8,
            reverb_size: size,
            ..FxParams::default()
        };
        (0..(secs * 48_000.0) as usize)
            .map(|i| {
                let x = if i < 64 { 0.9 } else { 0.0 };
                fx.process_stereo(x, -0.5 * x, &f, &p)
            })
            .collect()
    }

    #[test]
    fn size_half_matches_the_original_room() {
        // Recorded from the fixed-feedback (0.84) reverb before reverb size existed.
        let gold: [(usize, f32, f32); 8] = [
            (100, 6.854985202e-8, -3.427492601e-8),
            (1000, 0.0, 0.0),
            (5000, 2.165369131e-2, 2.233289182e-3),
            (12345, -3.974499647e-3, 7.607661188e-3),
            (30000, -3.427176562e-4, 1.802096231e-4),
            (47999, -2.282844616e-5, -2.899707215e-5),
            (70000, -8.164922292e-6, 6.726596098e-7),
            (95999, 1.834297763e-7, 7.884502651e-8),
        ];
        let out = click(0.5, 2.0);
        for (i, l, r) in gold {
            let tol = |g: f32| 1e-4f32.min(1e-3 * g.abs() + 1e-9);
            assert!((out[i].0 - l).abs() <= tol(l), "L[{i}] {} vs {l}", out[i].0);
            assert!((out[i].1 - r).abs() <= tol(r), "R[{i}] {} vs {r}", out[i].1);
        }
        assert_eq!(FxParams::default().reverb_size, 0.5);
    }

    #[test]
    fn bigger_room_rings_longer_and_stays_finite() {
        let tail = |size: f32| -> f32 {
            click(size, 2.0)[48_000..96_000]
                .iter()
                .map(|(l, r)| l * l + r * r)
                .sum()
        };
        let (a, b, c) = (tail(0.0), tail(0.5), tail(1.0));
        assert!(a < b && b < c, "tail energy {a} {b} {c}");
        let long = click(1.0, 30.0);
        assert!(long.iter().all(|(l, r)| l.is_finite() && r.is_finite()));
        assert!(long
            .iter()
            .all(|(l, r)| l.abs() <= 0.966 && r.abs() <= 0.966));
    }
}
