//! Gain-riding limiter for live playing plus looper playback: transparent while the sum stays
//! under the ceiling, smooth gain reduction above it, and a hard ceiling at [`LIMIT`].
use crate::fx::LIMIT;

/// Peak hold before release: longer than one period of anything above 50 Hz, so a steady
/// tone gets a steady gain (no ripple, no distortion).
const HOLD_S: f32 = 0.02;
const ATTACK_S: f32 = 0.001;
const RELEASE_S: f32 = 0.15;

/// Stereo-linked gain rider. Allocation-free.
pub struct SumLimiter {
    hold_frames: u32,
    attack: f32,
    release: f32,
    /// Held peak and frames left before it starts to fall.
    held: f32,
    hold_left: u32,
    /// Smoothed envelope the gain is computed from.
    env: f32,
}

impl SumLimiter {
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 1000.0 {
            sample_rate.min(384_000.0)
        } else {
            48_000.0
        };
        Self {
            hold_frames: (HOLD_S * sr) as u32,
            attack: 1.0 - (-1.0 / (ATTACK_S * sr)).exp(),
            release: (-1.0 / (RELEASE_S * sr)).exp(),
            held: 0.0,
            hold_left: 0,
            env: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.held = 0.0;
        self.hold_left = 0;
        self.env = 0.0;
    }

    /// One stereo frame. Untouched while no gain reduction is needed; never above `LIMIT`.
    /// Non-finite samples are treated as silence.
    pub fn process(&mut self, l: f32, r: f32) -> (f32, f32) {
        let l = if l.is_finite() { l } else { 0.0 };
        let r = if r.is_finite() { r } else { 0.0 };
        let peak = l.abs().max(r.abs());
        if peak >= self.held {
            self.held = peak;
            self.hold_left = self.hold_frames;
        } else if self.hold_left > 0 {
            self.hold_left -= 1;
        } else {
            self.held = (self.held * self.release).max(peak);
        }
        if self.held > self.env {
            self.env += self.attack * (self.held - self.env);
        } else {
            self.env = self.held;
        }
        if self.env <= LIMIT && peak <= LIMIT {
            return (l, r);
        }
        let g = if self.env > LIMIT {
            LIMIT / self.env
        } else {
            1.0
        };
        ((l * g).clamp(-LIMIT, LIMIT), (r * g).clamp(-LIMIT, LIMIT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const SR: f32 = 48_000.0;

    fn sine(hz: f32, amp: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (i as f32 * TAU * hz / SR).sin())
            .collect()
    }

    /// THD of `x` (a whole number of periods of `hz`): harmonics and noise over fundamental.
    fn thd(x: &[f32], hz: f32) -> f32 {
        let (mut s, mut c, mut total) = (0.0f64, 0.0f64, 0.0f64);
        for (i, &v) in x.iter().enumerate() {
            let w = i as f64 * std::f64::consts::TAU * hz as f64 / SR as f64;
            s += v as f64 * w.sin();
            c += v as f64 * w.cos();
            total += (v as f64).powi(2);
        }
        let n = x.len() as f64;
        let fund = 2.0 * (s * s + c * c) / (n * n); // mean power of the fundamental
        let mean_total = total / n;
        (((mean_total - fund).max(0.0)) / fund).sqrt() as f32
    }

    #[test]
    fn transparent_up_to_the_ceiling() {
        let mut lim = SumLimiter::new(SR);
        let x = sine(330.0, LIMIT, 48_000);
        for (i, &v) in x.iter().enumerate() {
            let y = lim.process(v, -0.5 * v);
            assert_eq!(y, (v, -0.5 * v), "sample {i}");
        }
    }

    #[test]
    fn five_full_level_sources_stay_clean() {
        let mut lim = SumLimiter::new(SR);
        let x = sine(200.0, 4.5, 96_000);
        let y: Vec<f32> = x.iter().map(|&v| lim.process(v, v).0).collect();
        assert!(y.iter().all(|v| v.abs() <= LIMIT), "ceiling");
        let t = thd(&y[2_400..], 200.0);
        assert!(t < 0.01, "THD {:.3} %", t * 100.0);
    }

    #[test]
    fn gain_recovers() {
        let mut lim = SumLimiter::new(SR);
        for v in sine(200.0, 4.5, 48_000) {
            lim.process(v, v);
        }
        let x = sine(200.0, 0.5, 28_800); // 600 ms
        let y: Vec<f32> = x.iter().map(|&v| lim.process(v, v).0).collect();
        let rms = |a: &[f32]| (a.iter().map(|v| v * v).sum::<f32>() / a.len() as f32).sqrt();
        let (a, b) = (&x[24_000..], &y[24_000..]); // 500..600 ms
        let db = 20.0 * (rms(b) / rms(a)).log10();
        assert!(db.abs() < 0.1, "{db} dB");
    }

    #[test]
    fn non_finite_input_gives_zero() {
        let mut lim = SumLimiter::new(SR);
        for x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(lim.process(x, x), (0.0, 0.0));
        }
        // The state was not poisoned.
        assert_eq!(lim.process(0.5, 0.5), (0.5, 0.5));
    }

    #[test]
    fn reset_forgets_gain_reduction() {
        let mut lim = SumLimiter::new(SR);
        for v in sine(200.0, 4.5, 4_800) {
            lim.process(v, v);
        }
        lim.reset();
        assert_eq!(lim.process(0.5, 0.5), (0.5, 0.5));
    }
}
