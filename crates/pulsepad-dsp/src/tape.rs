//! Lo-fi tape character: slow pitch wobble (wow and flutter), hiss and a dulled top end, all
//! scaled by one `amount` in `0..=1`. At 0 the input passes through untouched.
//! Allocation-free after `new`.
use std::f32::consts::TAU;

/// Wow (slow drift) and flutter (fast shake) rates, Hz.
const WOW_HZ: f32 = 0.6;
const FLUTTER_HZ: f32 = 6.0;
/// Delay offsets at full amount, seconds: centre, wow depth, flutter depth.
const BASE_S: f32 = 0.003;
const WOW_S: f32 = 0.0025;
const FLUTTER_S: f32 = 0.0003;
/// Low-pass cutoff at full amount (20 kHz at 0).
const DULL_HZ: f32 = 4000.0;
/// Hiss level at full amount (uniform noise peak).
const HISS: f32 = 0.003;

pub struct Tape {
    sr: f32,
    buf: [Box<[f32]>; 2],
    pos: usize,
    wow: f32,
    flutter: f32,
    lp: [f32; 2],
    seed: u32,
}

fn clean(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-16.0, 16.0)
    } else {
        0.0
    }
}

impl Tape {
    pub fn new(sample_rate: f32) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 1000.0 {
            sample_rate.min(384_000.0)
        } else {
            48_000.0
        };
        let len = ((BASE_S + WOW_S + FLUTTER_S) * sr) as usize + 4;
        Self {
            sr,
            buf: [vec![0.0; len].into(), vec![0.0; len].into()],
            pos: 0,
            wow: 0.0,
            flutter: 0.0,
            lp: [0.0; 2],
            seed: 0x9e37_79b9,
        }
    }

    pub fn reset(&mut self) {
        self.buf.iter_mut().for_each(|b| b.fill(0.0));
        self.lp = [0.0; 2];
        self.wow = 0.0;
        self.flutter = 0.0;
    }

    fn noise(&mut self) -> f32 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        self.seed as f32 / u32::MAX as f32 * 2.0 - 1.0
    }

    /// One stereo frame. `amount <= 0` (or not finite) returns the input untouched.
    pub fn process(&mut self, l: f32, r: f32, amount: f32) -> (f32, f32) {
        let len = self.buf[0].len();
        // The line and filter follow the input even when off, so turning tape on never
        // replays stale audio or starts the filter from silence.
        self.buf[0][self.pos] = clean(l);
        self.buf[1][self.pos] = clean(r);
        if !(amount > 0.0) {
            self.lp = [clean(l), clean(r)];
            self.pos = (self.pos + 1) % len;
            return (l, r);
        }
        let a = amount.min(1.0);
        self.wow = (self.wow + TAU * WOW_HZ / self.sr) % TAU;
        self.flutter = (self.flutter + TAU * FLUTTER_HZ / self.sr) % TAU;
        let d = a * (BASE_S + WOW_S * self.wow.sin() + FLUTTER_S * self.flutter.sin()) * self.sr;
        let d = d.clamp(0.0, (len - 2) as f32);
        let (i, f) = (d.floor() as usize, d.fract());
        let at = |k: usize| (self.pos + len - k) % len;
        let lp_a = 1.0
            - (-TAU * 20_000f32.min(self.sr * 0.45) * (DULL_HZ / 20_000.0).powf(a) / self.sr).exp();
        let mut out = [0.0f32; 2];
        for c in 0..2 {
            let b = &self.buf[c];
            let x = b[at(i)] * (1.0 - f) + b[at(i + 1)] * f;
            self.lp[c] += lp_a * (x - self.lp[c]);
            out[c] = self.lp[c];
        }
        self.pos = (self.pos + 1) % len;
        let h = a * HISS;
        (out[0] + h * self.noise(), out[1] + h * self.noise())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const SR: f32 = 48_000.0;

    fn sine(hz: f32, n: usize, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| amp * (i as f32 * hz * TAU / SR).sin())
            .collect()
    }

    fn run(t: &mut Tape, x: &[f32], amount: f32) -> Vec<f32> {
        x.iter().map(|&s| t.process(s, s, amount).0).collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn zero_amount_is_bit_identical() {
        let mut t = Tape::new(SR);
        let mut seed = 1u32;
        let noise: Vec<f32> = (0..48_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as f32 / u32::MAX as f32 - 0.5
            })
            .collect();
        for x in [sine(440.0, 48_000, 0.8), noise] {
            for &s in &x {
                let (l, r) = t.process(s, -s, 0.0);
                assert_eq!((l, r), (s, -s));
            }
        }
    }

    #[test]
    fn full_amount_wobbles_pitch_adds_hiss_and_dulls_the_top() {
        // Pitch wobble: zero-crossing intervals of a 1 kHz sine vary.
        let mut t = Tape::new(SR);
        let y = run(&mut t, &sine(1000.0, 96_000, 0.5), 1.0);
        let mut cross = Vec::new();
        for i in 1..y.len() {
            if y[i - 1] < 0.0 && y[i] >= 0.0 {
                let f = y[i - 1] / (y[i - 1] - y[i]);
                cross.push(i as f32 - 1.0 + f);
            }
        }
        let periods: Vec<f32> = cross[10..].windows(2).map(|w| w[1] - w[0]).collect();
        let (lo, hi) = periods
            .iter()
            .fold((f32::MAX, f32::MIN), |a, &p| (a.0.min(p), a.1.max(p)));
        assert!((hi - lo) / 48.0 > 0.002, "period spread {lo}..{hi}");

        // Hiss on silence.
        let mut t = Tape::new(SR);
        let h = run(&mut t, &vec![0.0; 48_000], 1.0);
        let db = 20.0 * rms(&h[4800..]).log10();
        assert!((-70.0..=-40.0).contains(&db), "hiss {db} dBFS");

        // Dull top: 10 kHz at least 6 dB down.
        let mut t = Tape::new(SR);
        let x = sine(10_000.0, 48_000, 0.5);
        let y = run(&mut t, &x, 1.0);
        let drop = 20.0 * (rms(&y[4800..]) / rms(&x[4800..])).log10();
        assert!(drop <= -6.0, "10 kHz drop {drop} dB");
    }

    #[test]
    fn output_is_finite_for_non_finite_input() {
        let mut t = Tape::new(SR);
        for i in 0..10_000 {
            let x = [f32::NAN, f32::INFINITY, 0.5, f32::NEG_INFINITY][i % 4];
            let (l, r) = t.process(x, x, 1.0);
            assert!(l.is_finite() && r.is_finite());
        }
        let (l, r) = t.process(0.1, 0.1, f32::NAN);
        assert!(l.is_finite() && r.is_finite());
    }
}
