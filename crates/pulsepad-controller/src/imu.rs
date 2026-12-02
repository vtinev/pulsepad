use pulsepad_core::ImuState;

const ALPHA: f32 = 0.98;

/// Complementary-filter 6-axis fusion. Angles are radians.
#[derive(Clone, Debug, Default)]
pub struct ImuFusion {
    pitch: f32,
    roll: f32,
    yaw: f32,
    pitch_offset: f32,
    roll_offset: f32,
    gravity: [f32; 3],
}

fn finite(v: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

impl ImuFusion {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, gyro_rad_s: [f32; 3], accel_g: [f32; 3], dt_s: f32) -> ImuState {
        let g = gyro_rad_s.map(finite);
        let a = accel_g.map(finite);
        let dt = if dt_s.is_finite() {
            dt_s.clamp(0.0, 0.1)
        } else {
            0.0
        };

        let acc_roll = a[0].atan2(a[2]);
        let acc_pitch = a[1].atan2((a[0] * a[0] + a[2] * a[2]).sqrt());

        self.pitch = ALPHA * (self.pitch + g[0] * dt) + (1.0 - ALPHA) * acc_pitch;
        self.roll = ALPHA * (self.roll + g[1] * dt) + (1.0 - ALPHA) * acc_roll;
        self.yaw += g[2] * dt;
        let pi = std::f32::consts::PI;
        if self.yaw > pi {
            self.yaw -= 2.0 * pi;
        } else if self.yaw < -pi {
            self.yaw += 2.0 * pi;
        }

        // High-pass: subtract slow-moving gravity estimate.
        for i in 0..3 {
            self.gravity[i] += 0.1 * (a[i] - self.gravity[i]);
        }
        let lin = (0..3)
            .map(|i| (a[i] - self.gravity[i]).powi(2))
            .sum::<f32>()
            .sqrt();

        ImuState {
            pitch: finite(self.pitch - self.pitch_offset),
            roll: finite(self.roll - self.roll_offset),
            yaw: finite(self.yaw),
            shake: finite((lin / 2.0).clamp(0.0, 1.0)),
        }
    }

    pub fn recenter(&mut self) {
        self.pitch_offset = self.pitch;
        self.roll_offset = self.roll;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imu_fusion_converges_pitch_roll_and_recenter_zeros_offset() {
        let mut imu = ImuFusion::new();
        let mut st = ImuState::default();
        for _ in 0..200 {
            st = imu.update([0.0, 0.0, 0.0], [0.5, 0.0, 0.866], 0.004);
        }
        assert!(st.pitch.is_finite() && st.roll.is_finite());
        assert!(st.roll.abs() > 0.2);
        imu.recenter();
        let zeroed = imu.update([0.0, 0.0, 0.0], [0.5, 0.0, 0.866], 0.004);
        assert!(zeroed.roll.abs() < 0.02);
    }

    #[test]
    fn gyro_about_y_drives_roll_not_pitch_or_yaw() {
        let mut imu = ImuFusion::new();
        let mut st = ImuState::default();
        for _ in 0..10 {
            st = imu.update([0.0, 1.0, 0.0], [0.0, 0.0, 1.0], 0.004);
        }
        assert!(st.roll > 0.02, "roll {}", st.roll);
        assert!(st.pitch.abs() < 1e-6);
        assert!(st.yaw.abs() < 1e-6);
    }

    #[test]
    fn non_finite_inputs_yield_finite_output() {
        let mut imu = ImuFusion::new();
        let st = imu.update(
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
            [f32::NAN, f32::INFINITY, 1.0],
            f32::NAN,
        );
        assert!(st.pitch.is_finite() && st.roll.is_finite() && st.yaw.is_finite());
        assert!(st.shake.is_finite());
    }
}
