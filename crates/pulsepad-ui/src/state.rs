//! Data crossing the UI boundary: view state in, [`UiAction`]s out. The UI never mutates the
//! engine directly; Task 8/9 bridges translate actions into engine / `nih-plug` param writes.
use pulsepad_core::{
    ArpDivision, ArpPattern, ControlId, ControllerSnapshot, CurveKind, HapticMode, ModSource,
    ModTarget, PermissionHint, Preset, ScaleKind, TriggerProfile, VisualState,
};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControllerEntry {
    /// Stable id handed back in `UiAction::SelectController(Some(id))`.
    pub id: String,
    /// Short label, e.g. `DS5 #1`.
    pub label: String,
}

/// Everything the UI renders; rebuilt/updated by the host each frame (cheap clone-free borrow).
#[derive(Clone, Debug, Default)]
pub struct UiViewState {
    pub snapshot: ControllerSnapshot,
    pub preset: Preset,
    pub preset_names: Vec<String>,
    pub preset_index: usize,
    pub controllers: Vec<ControllerEntry>,
    pub selected_controller: Option<String>,
    /// This instance currently holds haptic focus / claim.
    pub focus_claimed: bool,
    pub permission_hint: PermissionHint,
    pub visual: VisualState,
    pub midi_out_label: String,
    pub audio_output_devices: Vec<String>,
    pub current_output_device: Option<String>,
    pub buffer_size: u32,
    pub midi_outputs: Vec<String>,
    pub current_midi_out: Option<String>,
    /// Host status / error line (empty = nothing to show). Shown as a neutral, auto-fading,
    /// dismissible line under the header.
    pub status: String,
    /// File stems of user WAVs loaded onto pads, `(pad, name)`; shown on the pad labels.
    pub pad_sample_names: Vec<(usize, String)>,
    /// Output level `0..=1`; `None` hides the control (plugin: the host owns the level).
    pub master_volume: Option<f32>,
    /// The audio looper (standalone only; `None` in the plugin).
    pub looper: Option<LoopView>,
}

/// Looper transport, as shown in the UI (mirrors the engine's).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum LoopTransport {
    #[default]
    Idle,
    CountIn,
    Recording,
    Playing,
    Stopped,
}

/// One looper layer, as shown in the UI (mirrors the engine's).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum LoopLayer {
    #[default]
    Empty,
    Armed,
    Recording,
    Playing,
    Muted,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoopView {
    pub transport: LoopTransport,
    pub layers: [LoopLayer; 4],
    pub bpm: f32,
    pub beats_per_bar: u8,
    pub metronome: bool,
    /// Loop length in bars (0 before the first layer closes).
    pub bars: u16,
    /// Position in the loop (or count-in) in beats.
    pub beat_pos: f32,
    pub offset_ms: f32,
    pub exporting: bool,
}

/// Looper requests from the UI or the controller.
#[derive(Clone, Debug, PartialEq)]
pub enum LoopAction {
    Record,
    PlayStop,
    Undo,
    Clear,
    SetBpm(f32),
    SetBeatsPerBar(u8),
    SetMetronome(bool),
    SetLayerMuted { layer: usize, muted: bool },
    SetOffsetMs(f32),
    Export,
}

/// Preset / control edits. One variant per editable value so a plugin bridge can map each to a param.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamChange {
    Scale(ScaleKind),
    RootNote(u8),
    /// Sets `Preset::latch`.
    QuantizeLatch(bool),
    ArpEnabled(bool),
    ArpBpm(f32),
    ArpDivision(ArpDivision),
    ArpPattern(ArpPattern),
    ArpGate(f32),
    ArpOctaves(u8),
    WaveMorph(f32),
    UnisonDetune(f32),
    Attack(f32),
    Release(f32),
    Decay(f32),
    Sustain(f32),
    SubLevel(f32),
    FilterCutoff(f32),
    FilterResonance(f32),
    FilterDrive(f32),
    FilterSlope24(bool),
    SamplerStart(f32),
    SamplerPitch(f32),
    SamplerPunch(f32),
    SamplerBalance(f32),
    BitcrushBits(f32),
    BitcrushRate(f32),
    DelayTime(f32),
    DelayWet(f32),
    ReverbWet(f32),
    ReverbSize(f32),
    Tape(f32),
    Haptics(HapticMode),
    ModEnabled {
        slot: usize,
        enabled: bool,
    },
    /// Bipolar depth `-1.0..=1.0`.
    ModDepth {
        slot: usize,
        depth: f32,
    },
    ModSource {
        slot: usize,
        source: ModSource,
    },
    ModTarget {
        slot: usize,
        target: ModTarget,
    },
    PadCurve {
        pad: usize,
        curve: CurveKind,
    },
    PadNote {
        pad: usize,
        note: u8,
    },
    ControlCurve {
        control: ControlId,
        curve: CurveKind,
    },
    ControlDeadzone {
        control: ControlId,
        value: f32,
    },
    ControlSmoothingMs {
        control: ControlId,
        ms: f32,
    },
    TriggerProfile {
        left: bool,
        profile: TriggerProfile,
    },
}

/// MIDI output label meaning "send MIDI nowhere".
pub const NO_MIDI_LABEL: &str = "none";

/// Standalone audio/MIDI device edits (`None` = unchanged).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioSettingsChange {
    pub output_device: Option<String>,
    pub buffer_size: Option<u32>,
    pub midi_out: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UiAction {
    SelectPreset(usize),
    SavePreset(String),
    Panic,
    RecenterImu,
    DropWav {
        pad: usize,
        path: PathBuf,
    },
    UpdateParam(ParamChange),
    SelectController(Option<String>),
    ClaimFocus,
    OpenAudioSettings(AudioSettingsChange),
    /// Mouse audition of a pad: `down` when the pointer presses it, `!down` on release.
    AuditionPad {
        pad: usize,
        down: bool,
    },
    /// Standalone output level `0..=1`.
    SetMasterVolume(f32),
    /// Standalone looper.
    Loop(LoopAction),
}
