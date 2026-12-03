use crate::controller::ControlId;
use serde::{Deserialize, Serialize};

#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum CurveKind {
    #[default]
    Linear,
    Exp,
    Log,
    SCurve,
    Stepped(u8),
}

impl CurveKind {
    /// Map `x` in `0..1` through the curve.
    pub fn apply(self, x: f32) -> f32 {
        let x = x.clamp(0.0, 1.0);
        match self {
            CurveKind::Linear => x,
            CurveKind::Exp => x * x,
            CurveKind::Log => x.sqrt(),
            CurveKind::SCurve => x * x * (3.0 - 2.0 * x),
            CurveKind::Stepped(n) => {
                let n = n.max(1) as f32;
                (x * n).floor().min(n - 1.0) / (n - 1.0).max(1.0)
            }
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModSource {
    #[default]
    None,
    LeftStickX,
    LeftStickY,
    RightStickX,
    RightStickY,
    L2,
    R2,
    GyroPitch,
    GyroRoll,
    GyroYaw,
    Shake,
    Touch1X,
    Touch1Y,
    Touch2X,
    Touch2Y,
}

impl ModSource {
    /// Every source, in declaration order (index = `self as usize`).
    pub const ALL: [ModSource; 15] = [
        ModSource::None,
        ModSource::LeftStickX,
        ModSource::LeftStickY,
        ModSource::RightStickX,
        ModSource::RightStickY,
        ModSource::L2,
        ModSource::R2,
        ModSource::GyroPitch,
        ModSource::GyroRoll,
        ModSource::GyroYaw,
        ModSource::Shake,
        ModSource::Touch1X,
        ModSource::Touch1Y,
        ModSource::Touch2X,
        ModSource::Touch2Y,
    ];

    /// The physical control this source reads (`None` for `ModSource::None`).
    pub fn control(self) -> Option<ControlId> {
        use ControlId as C;
        Some(match self {
            ModSource::None => return None,
            ModSource::LeftStickX => C::LeftStickX,
            ModSource::LeftStickY => C::LeftStickY,
            ModSource::RightStickX => C::RightStickX,
            ModSource::RightStickY => C::RightStickY,
            ModSource::L2 => C::L2,
            ModSource::R2 => C::R2,
            ModSource::GyroPitch => C::GyroPitch,
            ModSource::GyroRoll => C::GyroRoll,
            ModSource::GyroYaw => C::GyroYaw,
            ModSource::Shake => C::Shake,
            ModSource::Touch1X => C::Touch1X,
            ModSource::Touch1Y => C::Touch1Y,
            ModSource::Touch2X => C::Touch2X,
            ModSource::Touch2Y => C::Touch2Y,
        })
    }
}

/// Per-control response: deadzone, then curve, then smoothing (applied by the router).
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControlShape {
    pub curve: CurveKind,
    /// Values with `|x| < deadzone` read as 0 (`0..=0.5`); the rest is rescaled to full range.
    pub deadzone: f32,
    /// One-pole smoothing time constant in ms (`0..=200`); 0 = none.
    pub smoothing_ms: f32,
}

impl Default for ControlShape {
    fn default() -> Self {
        Self {
            curve: CurveKind::Linear,
            deadzone: 0.0,
            smoothing_ms: 0.0,
        }
    }
}

fn finite_clamp(v: f32, lo: f32, hi: f32) -> f32 {
    if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        0.0
    }
}

impl ControlShape {
    /// Ranges enforced, NaN replaced by 0.
    pub fn normalized(self) -> Self {
        Self {
            curve: self.curve,
            deadzone: finite_clamp(self.deadzone, 0.0, 0.5),
            smoothing_ms: finite_clamp(self.smoothing_ms, 0.0, 200.0),
        }
    }

    /// Deadzone then curve on `x` in `-1..=1`, keeping the sign. No smoothing. NaN gives 0.
    pub fn shape(&self, x: f32) -> f32 {
        if !x.is_finite() {
            return 0.0;
        }
        let x = x.clamp(-1.0, 1.0);
        let dz = finite_clamp(self.deadzone, 0.0, 0.5);
        let a = x.abs();
        if a <= dz {
            return 0.0;
        }
        let y = self.curve.apply((a - dz) / (1.0 - dz));
        y.copysign(x)
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModTarget {
    #[default]
    None,
    Pitch,
    Volume,
    FilterCutoff,
    FilterResonance,
    FilterDrive,
    Bitcrush,
    DelayFeedback,
    DelayWet,
    ReverbWet,
    SamplerStart,
    SamplerPitch,
    DelayTime,
    Pan,
    Stutter,
    ReverbSize,
    /// Lo-fi tape character (wobble, hiss, dull top) added to `FxParams::tape`.
    Tape,
    /// Synth pitch wobble depth (about 5.5 Hz, up to ±50 cents).
    Vibrato,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModSlot {
    pub enabled: bool,
    pub source: ModSource,
    pub target: ModTarget,
    pub depth: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_target_order_is_stable() {
        assert_eq!(ModTarget::ReverbSize as usize, 15);
        assert_eq!(ModTarget::Tape as usize, 16);
        assert_eq!(ModTarget::Vibrato as usize, 17);
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn deadzone_rescales_and_curve_keeps_sign() {
        let dz = ControlShape {
            deadzone: 0.2,
            ..Default::default()
        };
        assert_eq!(dz.shape(0.2), 0.0);
        assert!(near(dz.shape(1.0), 1.0));
        assert!(near(dz.shape(0.6), 0.5));
        assert!(near(dz.shape(-0.6), -0.5));
        let exp = ControlShape {
            curve: CurveKind::Exp,
            ..Default::default()
        };
        assert!(near(exp.shape(-0.5), -0.25));
        assert_eq!(exp.shape(f32::NAN), 0.0);
        assert_eq!(ControlShape::default().shape(f32::NAN), 0.0);
    }

    #[test]
    fn every_source_but_none_has_a_control() {
        for (i, s) in ModSource::ALL.iter().enumerate() {
            assert_eq!(*s as usize, i);
            assert_eq!(s.control().is_none(), *s == ModSource::None);
        }
    }
}
