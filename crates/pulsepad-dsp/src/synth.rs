//! 8-voice polyphonic synth: PolyBLEP saw/pulse, sine, 2-op FM morph, sub osc,
//! 2-voice unison and ADSR. `next_stereo` performs no allocation, locking or I/O.
use pulsepad_core::SynthParams;
use std::f32::consts::TAU;

pub const VOICES: usize = 8;
const PANIC_RAMP_S: f32 = 0.004;
const VOICE_GAIN: f32 = 0.3;

#[derive(Copy, Clone, PartialEq)]
enum Stage {
    Idle,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Copy, Clone)]
struct Voice {
    stage: Stage,
    note: u8,
    vel: f32,
    age: u64,
    level: f32,
    release_step: f32,
    freq: f32,
    ph_a: f32,
    ph_b: f32,
    ph_sub: f32,
}

impl Voice {
    const IDLE: Voice = Voice {
        stage: Stage::Idle,
        note: 0,
        vel: 0.0,
        age: 0,
        level: 0.0,
        release_step: 0.0,
        freq: 0.0,
        ph_a: 0.0,
        ph_b: 0.0,
        ph_sub: 0.0,
    };
}

#[derive(Copy, Clone)]
enum Kind {
    Saw,
    Pulse,
    Sine,
    Fm,
}

fn poly_blep(t: f32, dt: f32) -> f32 {
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

fn osc(kind: Kind, t: f32, dt: f32) -> f32 {
    match kind {
        Kind::Saw => 2.0 * t - 1.0 - poly_blep(t, dt),
        Kind::Pulse => {
            let t2 = if t + 0.5 >= 1.0 { t - 0.5 } else { t + 0.5 };
            (if t < 0.5 { 1.0 } else { -1.0 }) + poly_blep(t, dt) - poly_blep(t2, dt)
        }
        Kind::Sine => (t * TAU).sin(),
        // 2-op FM, 2:1 modulator ratio.
        Kind::Fm => (t * TAU + 2.0 * (t * 2.0 * TAU).sin()).sin(),
    }
}

/// Blend over morph 0..3: saw -> pulse -> sine -> FM.
fn morph_osc(m: f32, t: f32, dt: f32) -> f32 {
    let (a, b, f) = if m < 1.0 {
        (Kind::Saw, Kind::Pulse, m)
    } else if m < 2.0 {
        (Kind::Pulse, Kind::Sine, m - 1.0)
    } else {
        (Kind::Sine, Kind::Fm, (m - 2.0).min(1.0))
    };
    if f <= 0.0 {
        osc(a, t, dt)
    } else {
        osc(a, t, dt) * (1.0 - f) + osc(b, t, dt) * f
    }
}

fn finite_or(v: f32, d: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        d
    }
}

pub struct PolySynth {
    sr: f32,
    voices: [Voice; VOICES],
    counter: u64,
    last_release_s: f32,
    pitch_ratio: f32,
    panic_gain: f32,
    panicking: bool,
}

impl PolySynth {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            sr: if sample_rate.is_finite() && sample_rate > 1000.0 {
                sample_rate
            } else {
                48_000.0
            },
            voices: [Voice::IDLE; VOICES],
            counter: 0,
            last_release_s: 0.3,
            pitch_ratio: 1.0,
            panic_gain: 1.0,
            panicking: false,
        }
    }

    /// Global pitch multiplier (bend / pitch modulation), clamped to +-2 octaves.
    pub fn set_pitch_ratio(&mut self, ratio: f32) {
        self.pitch_ratio = finite_or(ratio, 1.0).clamp(0.25, 4.0);
    }

    pub fn is_panicking(&self) -> bool {
        self.panicking
    }

    /// Bitmask of non-idle voices.
    pub fn voice_mask(&self) -> u8 {
        let mut m = 0;
        for (i, v) in self.voices.iter().enumerate() {
            if v.stage != Stage::Idle {
                m |= 1 << i;
            }
        }
        m
    }

    /// Hard reset: all voices idle immediately (use only when output is muted/faded).
    pub fn reset(&mut self) {
        self.voices = [Voice::IDLE; VOICES];
        self.panic_gain = 1.0;
        self.panicking = false;
    }

    pub fn active_voices(&self) -> usize {
        self.voices
            .iter()
            .filter(|v| v.stage != Stage::Idle)
            .count()
    }

    pub fn note_on(&mut self, note: u8, vel: f32) {
        if self.panicking {
            return;
        }
        let vel = finite_or(vel, 0.0).clamp(0.0, 1.0);
        self.counter += 1;
        let idx = self
            .voices
            .iter()
            .position(|v| v.stage == Stage::Idle)
            .unwrap_or_else(|| {
                let mut best = 0;
                for i in 1..VOICES {
                    if self.voices[i].age < self.voices[best].age {
                        best = i;
                    }
                }
                best
            });
        let v = &mut self.voices[idx];
        // A stolen voice keeps its level/phase so the envelope restarts from where it is (no click).
        v.note = note;
        v.vel = vel;
        v.age = self.counter;
        v.freq = 440.0 * 2f32.powf((note as f32 - 69.0) / 12.0);
        v.stage = Stage::Attack;
    }

    pub fn note_off(&mut self, note: u8) {
        let rel = self.last_release_s;
        let sr = self.sr;
        for v in self.voices.iter_mut() {
            if v.note == note && matches!(v.stage, Stage::Attack | Stage::Decay | Stage::Sustain) {
                v.stage = Stage::Release;
                v.release_step = v.level / (rel * sr).max(1.0);
            }
        }
    }

    pub fn panic(&mut self) {
        // Nothing sounding: no ramp needed (and new notes must not be dropped).
        self.panicking = self.voices.iter().any(|v| v.stage != Stage::Idle);
    }

    pub fn next_stereo(&mut self, params: &SynthParams) -> (f32, f32) {
        let attack = finite_or(params.attack_s, 0.01).clamp(0.001, 10.0);
        let release = finite_or(params.release_s, 0.3).clamp(0.001, 20.0);
        let volume = finite_or(params.volume, 0.7).clamp(0.0, 1.0);
        self.last_release_s = release;
        let sr = self.sr;
        let morph = finite_or(params.wave_morph, 0.0).clamp(0.0, 3.0);
        let decay = finite_or(params.decay_s, 0.1).clamp(0.001, 10.0);
        let sustain = finite_or(params.sustain, 0.8).clamp(0.0, 1.0);
        let detune =
            2f32.powf(finite_or(params.unison_detune_cents, 0.0).clamp(0.0, 50.0) / 1200.0);
        let sub = finite_or(params.sub_level, 0.0).clamp(0.0, 1.0);
        let ratio = self.pitch_ratio;
        let (mut l, mut r) = (0.0f32, 0.0f32);

        for v in self.voices.iter_mut() {
            match v.stage {
                Stage::Idle => continue,
                Stage::Attack => {
                    v.level += 1.0 / (attack * sr);
                    if v.level >= 1.0 {
                        v.level = 1.0;
                        v.stage = Stage::Decay;
                    }
                }
                Stage::Decay => {
                    v.level -= (1.0 - sustain) / (decay * sr);
                    if v.level <= sustain {
                        v.level = sustain;
                        v.stage = Stage::Sustain;
                    }
                }
                Stage::Sustain => {}
                Stage::Release => {
                    v.level -= v.release_step;
                    if v.level <= 1e-5 {
                        *v = Voice::IDLE;
                        continue;
                    }
                }
            }
            let f0 = v.freq * ratio;
            let dt_a = (f0 * detune / sr).min(0.45);
            let dt_b = (f0 / detune / sr).min(0.45);
            let a = morph_osc(morph, v.ph_a, dt_a);
            let b = morph_osc(morph, v.ph_b, dt_b);
            let s = (v.ph_sub * TAU).sin() * sub;
            v.ph_a = (v.ph_a + dt_a).fract();
            v.ph_b = (v.ph_b + dt_b).fract();
            v.ph_sub = (v.ph_sub + f0 * 0.5 / sr).fract();
            let amp = v.level * v.vel * VOICE_GAIN;
            l += (a * 0.75 + b * 0.25 + s) * 0.5 * amp;
            r += (b * 0.75 + a * 0.25 + s) * 0.5 * amp;
        }

        if self.panicking {
            self.panic_gain -= 1.0 / (PANIC_RAMP_S * sr);
            if self.panic_gain <= 0.0 {
                self.voices = [Voice::IDLE; VOICES];
                self.panic_gain = 1.0;
                self.panicking = false;
                return (0.0, 0.0);
            }
        }
        let g = volume * self.panic_gain;
        let (l, r) = ((l * g).tanh(), (r * g).tanh());
        (finite_or(l, 0.0), finite_or(r, 0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poly_synth_plays_8_voices_and_silences_on_panic() {
        let mut synth = PolySynth::new(48_000.0);
        let params = SynthParams::default();
        for n in 60..68 {
            synth.note_on(n, 0.8);
        }
        let mut peak = 0.0f32;
        for _ in 0..512 {
            let (l, r) = synth.next_stereo(&params);
            peak = peak.max(l.abs()).max(r.abs());
        }
        assert!(peak > 0.05 && peak.is_finite());
        synth.panic();
        for _ in 0..256 {
            let _ = synth.next_stereo(&params);
        }
        let (l, r) = synth.next_stereo(&params);
        assert!(l.abs() < 1e-4 && r.abs() < 1e-4);
    }

    #[test]
    fn stealing_ninth_note_keeps_8_voices_finite() {
        let mut synth = PolySynth::new(48_000.0);
        let params = SynthParams::default();
        for n in 60..69 {
            synth.note_on(n, 1.0);
            for _ in 0..100 {
                let (l, r) = synth.next_stereo(&params);
                assert!(l.is_finite() && r.is_finite() && l.abs() <= 1.0 && r.abs() <= 1.0);
            }
        }
        assert_eq!(synth.active_voices(), 8);
        // oldest (note 60) was stolen
        assert!(!synth
            .voices
            .iter()
            .any(|v| v.stage != Stage::Idle && v.note == 60));
    }

    #[test]
    fn note_off_releases_to_silence_without_clicks() {
        let sr = 48_000.0;
        let mut synth = PolySynth::new(sr);
        let params = SynthParams {
            release_s: 0.05,
            wave_morph: 2.0, // sine: smooth, so jump bound is meaningful
            ..SynthParams::default()
        };
        synth.note_on(69, 1.0);
        for _ in 0..24_000 {
            synth.next_stereo(&params);
        }
        synth.note_off(69);
        let mut prev = synth.next_stereo(&params).0;
        let mut max_jump = 0.0f32;
        for _ in 0..(sr * 0.05) as usize + 200 {
            let l = synth.next_stereo(&params).0;
            max_jump = max_jump.max((l - prev).abs());
            prev = l;
        }
        assert!(max_jump < 0.1, "click: {max_jump}");
        for _ in 0..1000 {
            let (l, r) = synth.next_stereo(&params);
            assert!(l.abs() < 1e-3 && r.abs() < 1e-3);
        }
        assert_eq!(synth.active_voices(), 0);
    }

    #[test]
    fn morph_and_nan_params_stay_finite() {
        let mut synth = PolySynth::new(48_000.0);
        let mut params = SynthParams {
            attack_s: f32::NAN,
            release_s: f32::INFINITY,
            volume: f32::NAN,
            wave_morph: f32::NAN,
            sustain: f32::NAN,
            decay_s: f32::NAN,
            sub_level: f32::NAN,
            unison_detune_cents: f32::NAN,
            ..SynthParams::default()
        };
        for m in [f32::NAN, 0.0, 0.5, 1.5, 2.5, 3.0] {
            params.wave_morph = m;
            synth.note_on(72, f32::NAN);
            synth.note_on(40, 1.0);
            for _ in 0..2000 {
                let (l, r) = synth.next_stereo(&params);
                assert!(l.is_finite() && r.is_finite());
            }
        }
    }

    #[test]
    fn params_drive_sustain_sub_and_morph() {
        let sr = 48_000.0;
        let run = |p: &SynthParams| {
            let mut s = PolySynth::new(sr);
            s.note_on(57, 1.0);
            let mut rms = 0.0f32;
            for i in 0..(sr as usize) {
                let (l, _) = s.next_stereo(p);
                if i > (sr as usize) / 2 {
                    rms += l * l;
                }
            }
            rms
        };
        let base = SynthParams {
            sub_level: 0.0,
            sustain: 0.8,
            ..SynthParams::default()
        };
        let low_sustain = SynthParams {
            sustain: 0.1,
            ..base.clone()
        };
        assert!(run(&low_sustain) < run(&base) * 0.5);
        let sub = SynthParams {
            sub_level: 1.0,
            ..base.clone()
        };
        assert!((run(&sub) - run(&base)).abs() > 1e-3);
        let fm = SynthParams {
            wave_morph: 3.0,
            ..base.clone()
        };
        assert!((run(&fm) - run(&base)).abs() > 1e-3);
    }
}
