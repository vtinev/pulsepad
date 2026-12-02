//! State shared between the audio thread, the worker thread and the editor.
//!
//! Audio thread: only atomics ([`Shared::panic_flag`]) and wait-free rings ([`EngineLink`]).
//! Worker + editor: [`ViewShared`] behind a `Mutex` (never touched by the audio thread).
use crate::params::PulsePadParams;
use pulsepad_core::{ControllerSnapshot, PermissionHint, Preset};
use pulsepad_dsp::{factory_presets, EngineCommand, EngineTelemetry, Reclaimed};
use pulsepad_ui::ControllerEntry;
use rtrb::{Consumer, Producer};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

/// The non-audio ends of one [`pulsepad_dsp::AudioEngine`].
pub struct EngineLink {
    pub sample_rate: u32,
    pub cmd_tx: Producer<EngineCommand>,
    pub reclaim_rx: Consumer<Reclaimed>,
    pub fft_rx: Consumer<f32>,
    pub tel_rx: Consumer<EngineTelemetry>,
}

pub enum Msg {
    /// A (new) engine exists: restore the effective preset and pad samples into it.
    Attach(EngineLink),
    /// The parameters + persisted preset were replaced wholesale (preset switch): send
    /// `LoadPreset` (flushing notes) instead of the non-flushing `UpdateParams`.
    PresetLoaded,
    Panic,
    DropWav {
        pad: usize,
        path: PathBuf,
    },
    SelectController(Option<String>),
    ClaimFocus,
    RecenterImu,
    SavePreset(String),
    /// Mouse audition of a pad (see `EngineCommand::Audition`).
    Audition {
        pad: usize,
        down: bool,
    },
    Stop,
}

/// Everything the editor shows that the worker produces.
pub struct ViewShared {
    pub snapshot: ControllerSnapshot,
    pub controllers: Vec<ControllerEntry>,
    pub selected_controller: Option<String>,
    pub focus_claimed: bool,
    pub permission_hint: PermissionHint,
    pub peak: f32,
    pub sample_rate: f32,
    pub active_voices: u8,
    pub presets: Vec<Preset>,
    pub preset_index: usize,
    pub quantize_latch: bool,
    pub status: String,
    pub pad_sample_names: Vec<(usize, String)>,
}

impl Default for ViewShared {
    fn default() -> Self {
        Self {
            snapshot: ControllerSnapshot::default(),
            controllers: Vec::new(),
            selected_controller: None,
            focus_claimed: false,
            permission_hint: PermissionHint::default(),
            peak: 0.0,
            sample_rate: 48_000.0,
            active_voices: 0,
            presets: factory_presets(),
            preset_index: 0,
            quantize_latch: false,
            status: String::new(),
            pad_sample_names: Vec::new(),
        }
    }
}

pub struct Shared {
    pub params: Arc<PulsePadParams>,
    pub tx: Sender<Msg>,
    pub view: Mutex<ViewShared>,
    /// Set by anything that must silence the instrument (panic button, `reset`, engine
    /// restart); the audio thread answers with CC123 on all 16 channels.
    pub panic_flag: AtomicBool,
}

impl Shared {
    pub fn new(params: Arc<PulsePadParams>, tx: Sender<Msg>) -> Self {
        Self {
            params,
            tx,
            view: Mutex::new(ViewShared::default()),
            panic_flag: AtomicBool::new(false),
        }
    }

    pub fn view(&self) -> MutexGuard<'_, ViewShared> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }
}
