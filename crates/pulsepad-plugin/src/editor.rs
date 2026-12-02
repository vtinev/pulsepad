//! egui editor (`nice-plug-egui`): mounts `PulsePadUi::new(false, fft_rx)` at 1120x700.
//!
//! The editor never touches the engine. Each frame it copies the worker's published view into a
//! `UiViewState`, draws the UI and turns the resulting `UiAction`s into host-visible parameter
//! gestures / worker messages ([`crate::actions`]). Interacting with the window claims haptic
//! output focus for this plugin instance (the hub only lets the focus holder drive hardware).
use crate::actions::handle_action;
use crate::shared::Shared;
use nice_plug::prelude::{Editor, ParamSetter};
use nice_plug_egui::{create_egui_editor, EguiSettings, EguiState};
use pulsepad_ui::{PulsePadUi, UiAction, UiViewState};
use rtrb::Consumer;
use std::sync::Arc;

struct EditorUi {
    ui: PulsePadUi,
    view: UiViewState,
    actions: Vec<UiAction>,
}

pub fn create(
    shared: Arc<Shared>,
    fft_rx: Consumer<f32>,
    state: Arc<EguiState>,
) -> Option<Box<dyn Editor>> {
    let user = EditorUi {
        ui: PulsePadUi::new(false, fft_rx),
        view: UiViewState::default(),
        actions: Vec::new(),
    };
    create_egui_editor(
        state,
        user,
        EguiSettings::default(),
        |_ctx, _queue, _user| {},
        move |ui, setter: &ParamSetter, _queue, user| {
            {
                let v = shared.view();
                let s = &mut user.view;
                s.snapshot = v.snapshot;
                s.preset_names = v.presets.iter().map(|p| p.name.clone()).collect();
                s.preset_index = v.preset_index;
                s.controllers.clone_from(&v.controllers);
                s.selected_controller.clone_from(&v.selected_controller);
                s.focus_claimed = v.focus_claimed;
                s.permission_hint = v.permission_hint;
                s.visual.peak_l = v.peak;
                s.visual.peak_r = v.peak;
                s.visual.active_voices = v.active_voices;
                s.quantize_latch = v.quantize_latch;
                s.status.clone_from(&v.status);
                s.pad_sample_names.clone_from(&v.pad_sample_names);
                user.ui.set_sample_rate(v.sample_rate);
            }
            user.view.preset = shared.params.effective_preset();
            user.view.midi_out_label = "Host MIDI".to_string();

            user.ui.show_ui(ui, &user.view, &mut user.actions);

            if !user.view.focus_claimed && ui.input(|i| i.pointer.any_pressed()) {
                user.actions.push(UiAction::ClaimFocus);
            }
            let mut w = setter;
            for a in user.actions.drain(..) {
                handle_action(&shared, &mut w, a);
            }
            ui.ctx().request_repaint(); // live meters / visualizer
        },
    )
}
