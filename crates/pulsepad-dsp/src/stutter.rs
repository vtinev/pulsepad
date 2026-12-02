//! Stutter: freezes the latest slice of audio and repeats it. Allocation-free after `new`.
//!
//! Turns on when `amount` rises above 0.5 and off when it falls below 0.3 (after at least
//! 0.25 s). While on, recording stops and the last `loop_s` seconds loop. Entering, leaving and
//! every loop wrap are 3 ms crossfades, so the output never jumps.

const HISTORY_S: f32 = 1.5;
const ON_ABOVE: f32 = 0.5;
const OFF_BELOW: f32 = 0.3;
const MIN_ON_S: f32 = 0.25;
const XFADE_S: f32 = 0.003;
pub const STUTTER_MIN_LOOP_S: f32 = 0.02;
pub const STUTTER_MAX_LOOP_S: f32 = 1.4;

pub struct Stutter {
    sr: f32,
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    /// Next write position.
    w: usize,
    on: bool,
    /// Samples since turning on.
    on_for: usize,
    min_on: usize,
    xf: usize,
    /// Wet mix, ramps 0..1 over `xf` samples.
    g: f32,
    /// Loop start (buffer index) and length in samples, fixed while looping.
    start: usize,
    len: usize,
    /// Play position within the loop.
    p: usize,
}

impl Stutter {
    pub fn new(sr: f32) -> Self {
        let sr = if sr.is_finite() && sr > 1000.0 {
            sr
        } else {
            48_000.0
        };
        let cap = (HISTORY_S * sr) as usize + 1;
        Self {
            sr,
            buf_l: vec![0.0; cap],
            buf_r: vec![0.0; cap],
            w: 0,
            on: false,
            on_for: 0,
            min_on: (MIN_ON_S * sr) as usize,
            xf: ((XFADE_S * sr) as usize).max(1),
            g: 0.0,
            start: 0,
            len: 1,
            p: 0,
        }
    }

    pub fn active(&self) -> bool {
        self.on || self.g > 0.0
    }

    /// Stop at once and forget the recorded history.
    pub fn reset(&mut self) {
        self.on = false;
        self.g = 0.0;
        self.on_for = 0;
        self.p = 0;
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
    }

    pub fn tick(&mut self, l: f32, r: f32, amount: f32, loop_s: f32) -> (f32, f32) {
        let amount = if amount.is_finite() { amount } else { 0.0 };
        if !self.on && amount > ON_ABOVE && self.g == 0.0 {
            self.enter(loop_s);
        } else if self.on && amount < OFF_BELOW && self.on_for >= self.min_on {
            self.on = false;
        }
        if !self.on && self.g == 0.0 {
            self.record(l, r);
            return (l, r);
        }
        let step = 1.0 / self.xf as f32;
        self.g = if self.on {
            (self.g + step).min(1.0)
        } else {
            (self.g - step).max(0.0)
        };
        self.on_for = self.on_for.saturating_add(1);
        let (wl, wr) = self.wet();
        self.p += 1;
        if self.p >= self.len {
            self.p = 0;
        }
        let g = self.g;
        (l + (wl - l) * g, r + (wr - r) * g)
    }

    fn record(&mut self, l: f32, r: f32) {
        self.buf_l[self.w] = l;
        self.buf_r[self.w] = r;
        self.w += 1;
        if self.w == self.buf_l.len() {
            self.w = 0;
        }
    }

    fn enter(&mut self, loop_s: f32) {
        let loop_s = if loop_s.is_finite() {
            loop_s
        } else {
            STUTTER_MAX_LOOP_S
        };
        let len = (loop_s.clamp(STUTTER_MIN_LOOP_S, STUTTER_MAX_LOOP_S) * self.sr) as usize;
        let cap = self.buf_l.len();
        // Room for the loop plus the crossfade lead-in before it.
        self.len = len.clamp(1, cap - self.xf - 1);
        self.start = (self.w + cap - self.len) % cap;
        self.p = 0;
        self.on = true;
        self.on_for = 0;
    }

    /// Loop sample at `p`; the last `xf` samples fade into the audio just before the loop
    /// start, which runs straight into the loop start at the wrap.
    fn wet(&self) -> (f32, f32) {
        let cap = self.buf_l.len();
        let i = (self.start + self.p) % cap;
        let (a_l, a_r) = (self.buf_l[i], self.buf_r[i]);
        let xf = self.xf.min(self.len);
        let fade_at = self.len - xf;
        if self.p < fade_at {
            return (a_l, a_r);
        }
        let k = (self.p - fade_at) as f32 / xf as f32;
        let j = (self.start + cap - xf + (self.p - fade_at)) % cap;
        (
            a_l + (self.buf_l[j] - a_l) * k,
            a_r + (self.buf_r[j] - a_r) * k,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    fn sine(i: usize) -> f32 {
        (std::f32::consts::TAU * 100.0 * i as f32 / SR).sin()
    }

    #[test]
    fn amount_zero_is_bit_exact() {
        let mut s = Stutter::new(SR);
        for i in 0..10_000 {
            let x = sine(i) * 0.7;
            assert_eq!(s.tick(x, -x, 0.0, 0.125), (x, -x));
        }
    }

    #[test]
    fn nan_amount_acts_as_zero() {
        let mut s = Stutter::new(SR);
        for i in 0..10_000 {
            let x = sine(i);
            assert_eq!(s.tick(x, x, f32::NAN, f32::NAN), (x, x));
        }
        assert!(!s.active());
    }

    #[test]
    fn amount_one_repeats_the_loop() {
        let mut s = Stutter::new(SR);
        // Non-periodic input so a repeat can only come from the loop.
        let input = |i: usize| (i as f32 * 0.37).sin() * (i as f32 * 0.0011).cos();
        for i in 0..SR as usize {
            s.tick(input(i), input(i), 0.0, 0.1);
        }
        let n = SR as usize;
        let out: Vec<f32> = (n..n + n)
            .map(|i| s.tick(input(i), input(i), 1.0, 0.1).0)
            .collect();
        let lp = (0.1 * SR) as usize;
        let xf = (XFADE_S * SR) as usize;
        let mut checked = 0;
        for t in xf + 10..out.len() - lp {
            let ph = t % lp;
            if ph + xf + 2 >= lp || ph < 2 {
                continue; // near a join
            }
            assert!((out[t] - out[t + lp]).abs() < 1e-3, "t={t}");
            checked += 1;
        }
        assert!(checked > 30_000);
    }

    #[test]
    fn no_jumps_entering_looping_leaving() {
        for loop_s in [0.02, 0.0137, 0.125, 1.4, 5.0] {
            let mut s = Stutter::new(SR);
            let mut prev = 0.0f32;
            let mut max_jump = 0.0f32;
            for i in 0..(3.0 * SR) as usize {
                let t = i as f32 / SR;
                let amount = if (1.0..2.0).contains(&t) { 1.0 } else { 0.0 };
                let (y, _) = s.tick(sine(i), sine(i), amount, loop_s);
                if i > 0 {
                    max_jump = max_jump.max((y - prev).abs());
                }
                prev = y;
            }
            assert!(max_jump < 0.1, "loop {loop_s}: jump {max_jump}");
            assert!(!s.active());
        }
    }

    #[test]
    fn hysteresis_and_minimum_on_time() {
        let mut s = Stutter::new(SR);
        s.tick(0.0, 0.0, 0.45, 0.1);
        assert!(!s.active(), "0.45 does not start it");
        s.tick(0.0, 0.0, 0.6, 0.1);
        assert!(s.active());
        for _ in 0..(0.1 * SR) as usize {
            s.tick(0.0, 0.0, 0.0, 0.1);
        }
        assert!(s.active(), "stays on for at least 0.25 s");
        for _ in 0..(0.2 * SR) as usize {
            s.tick(0.0, 0.0, 0.4, 0.1);
        }
        assert!(s.active(), "0.4 keeps it on");
        for _ in 0..(0.01 * SR) as usize {
            s.tick(0.0, 0.0, 0.2, 0.1);
        }
        assert!(!s.active());
    }

    #[test]
    fn reset_stops_it() {
        let mut s = Stutter::new(SR);
        for i in 0..1000 {
            s.tick(sine(i), sine(i), 1.0, 0.1);
        }
        assert!(s.active());
        s.reset();
        assert!(!s.active());
        assert_eq!(s.tick(0.25, 0.5, 0.0, 0.1), (0.25, 0.5));
    }
}
