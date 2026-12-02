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
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModSlot {
    pub enabled: bool,
    pub source: ModSource,
    pub target: ModTarget,
    pub depth: f32,
}
