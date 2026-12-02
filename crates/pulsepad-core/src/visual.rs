/// Lightweight state published by the audio/engine side for the UI.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct VisualState {
    pub peak_l: f32,
    pub peak_r: f32,
    pub active_voices: u8,
    /// Spectrum bands `0..1`.
    pub spectrum: [f32; 16],
}
