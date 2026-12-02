use pulsepad_core::{CurveKind, ScaleKind as CoreScale};

/// Scales and diatonic chord voicings. `Chord7th`/`Chord9th` stack thirds on the
/// major-scale degree selected by the pad index.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ScaleKind {
    Chromatic,
    #[default]
    Major,
    NaturalMinor,
    Dorian,
    Phrygian,
    PentatonicMajor,
    PentatonicMinor,
    Chord7th,
    Chord9th,
}

impl From<CoreScale> for ScaleKind {
    fn from(s: CoreScale) -> Self {
        match s {
            CoreScale::Chromatic => ScaleKind::Chromatic,
            CoreScale::Major => ScaleKind::Major,
            CoreScale::Minor => ScaleKind::NaturalMinor,
            CoreScale::PentatonicMajor => ScaleKind::PentatonicMajor,
            CoreScale::PentatonicMinor => ScaleKind::PentatonicMinor,
        }
    }
}

const CHROMATIC: &[u8] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const MAJOR: &[u8] = &[0, 2, 4, 5, 7, 9, 11];
const MINOR: &[u8] = &[0, 2, 3, 5, 7, 8, 10];
const DORIAN: &[u8] = &[0, 2, 3, 5, 7, 9, 10];
const PHRYGIAN: &[u8] = &[0, 1, 3, 5, 7, 8, 10];
const PENT_MAJ: &[u8] = &[0, 2, 4, 7, 9];
const PENT_MIN: &[u8] = &[0, 3, 5, 7, 10];

impl ScaleKind {
    /// Semitone offsets within one octave (chords use the major scale).
    pub fn intervals(self) -> &'static [u8] {
        match self {
            ScaleKind::Chromatic => CHROMATIC,
            ScaleKind::Major | ScaleKind::Chord7th | ScaleKind::Chord9th => MAJOR,
            ScaleKind::NaturalMinor => MINOR,
            ScaleKind::Dorian => DORIAN,
            ScaleKind::Phrygian => PHRYGIAN,
            ScaleKind::PentatonicMajor => PENT_MAJ,
            ScaleKind::PentatonicMinor => PENT_MIN,
        }
    }

    /// Snap `note` to the nearest scale tone (ties go down); result clamped to 0..=127.
    pub fn snap(self, root: u8, note: u8) -> u8 {
        let iv = self.intervals();
        let in_scale = |n: i32| {
            let pc = (n - root as i32).rem_euclid(12) as u8;
            iv.contains(&pc)
        };
        let n = note.min(127) as i32;
        for d in 0..=6 {
            for cand in [n - d, n + d] {
                if (0..=127).contains(&cand) && in_scale(cand) {
                    return cand as u8;
                }
            }
        }
        n as u8
    }
}

/// Up to four MIDI notes, stack-allocated.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SmallNoteSet {
    pub notes: [u8; 4],
    pub len: u8,
}

impl SmallNoteSet {
    pub fn as_slice(&self) -> &[u8] {
        &self.notes[..(self.len as usize).min(4)]
    }
    fn push(&mut self, n: u8) {
        if (self.len as usize) < 4 {
            self.notes[self.len as usize] = n;
            self.len += 1;
        }
    }
}

pub struct ScaleQuantizer;

impl ScaleQuantizer {
    fn degree_note(root: u8, iv: &[u8], octave: i8, degree: usize) -> u8 {
        let n = iv.len();
        let v = root as i32 + 12 * octave as i32 + 12 * (degree / n) as i32 + iv[degree % n] as i32;
        v.clamp(0, 127) as u8
    }

    /// Notes for a pad. Scales yield one note (pad index = scale degree, wrapping
    /// upward by octaves); chord kinds yield a 4-note diatonic voicing.
    /// 7th = degrees 0,2,4,6; 9th = degrees 0,2,6,8 (5th omitted to fit 4 notes).
    pub fn notes_for_pad(root: u8, scale: ScaleKind, octave: i8, pad_idx: usize) -> SmallNoteSet {
        let iv = scale.intervals();
        let mut set = SmallNoteSet::default();
        let offsets: &[usize] = match scale {
            ScaleKind::Chord7th => &[0, 2, 4, 6],
            ScaleKind::Chord9th => &[0, 2, 6, 8],
            _ => &[0],
        };
        for off in offsets {
            set.push(Self::degree_note(root, iv, octave, pad_idx + off));
        }
        set
    }
}

/// Deadzone + response curve. Sign-preserving (for sticks); non-finite input -> 0.
/// Output magnitude is `0..=1`.
pub fn apply_curve(raw: f32, deadzone: f32, curve: CurveKind) -> f32 {
    if !raw.is_finite() {
        return 0.0;
    }
    let dz = if deadzone.is_finite() {
        deadzone.clamp(0.0, 0.99)
    } else {
        0.0
    };
    let mag = raw.abs().min(1.0);
    if mag <= dz {
        return 0.0;
    }
    let scaled = (mag - dz) / (1.0 - dz);
    let out = curve.apply(scaled);
    if raw < 0.0 {
        -out
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadzone_and_curves_shape_inputs_cleanly() {
        assert_eq!(apply_curve(0.03, 0.05, CurveKind::Linear), 0.0);
        assert!((apply_curve(1.0, 0.05, CurveKind::Exp) - 1.0).abs() < 1e-5);
        assert!(apply_curve(0.5, 0.0, CurveKind::Exp) < 0.5);
        assert!(apply_curve(0.5, 0.0, CurveKind::Log) > 0.5);
    }

    #[test]
    fn curve_is_finite_and_sign_preserving() {
        assert_eq!(apply_curve(f32::NAN, 0.0, CurveKind::Linear), 0.0);
        assert_eq!(apply_curve(f32::INFINITY, 0.0, CurveKind::Linear), 0.0);
        assert!(apply_curve(-0.5, 0.0, CurveKind::Linear) < 0.0);
        assert!(apply_curve(5.0, 0.0, CurveKind::Linear) <= 1.0);
    }

    #[test]
    fn scale_quantizer_locks_phrygian_and_chord9th_without_out_of_range_midi() {
        let notes = ScaleQuantizer::notes_for_pad(66, ScaleKind::Chord9th, 0, 2); // F#
        assert!(notes.len >= 3);
        assert!(notes.as_slice().iter().all(|&n| n <= 127));
        let p = ScaleQuantizer::notes_for_pad(60, ScaleKind::Phrygian, 0, 1);
        assert_eq!(p.as_slice(), &[61]); // b2
    }

    #[test]
    fn extreme_inputs_never_exceed_127() {
        for scale in [ScaleKind::Chord9th, ScaleKind::Chord7th, ScaleKind::Major] {
            for pad in 0..64 {
                let s = ScaleQuantizer::notes_for_pad(127, scale, 5, pad);
                assert!(s.as_slice().iter().all(|&n| n <= 127));
                let s = ScaleQuantizer::notes_for_pad(0, scale, -10, pad);
                assert!(s.len >= 1);
            }
        }
    }

    #[test]
    fn chord7th_on_c_major_is_cmaj7() {
        let s = ScaleQuantizer::notes_for_pad(60, ScaleKind::Chord7th, 0, 0);
        assert_eq!(s.as_slice(), &[60, 64, 67, 71]);
    }

    #[test]
    fn snap_lands_on_scale_tones() {
        assert_eq!(ScaleKind::Major.snap(60, 61), 60); // tie goes down
        assert_eq!(ScaleKind::Major.snap(60, 62), 62);
        assert_eq!(ScaleKind::Chromatic.snap(60, 61), 61);
        assert_eq!(ScaleKind::Major.snap(60, 127), 127 - 0); // G9 is in C major
    }
}
