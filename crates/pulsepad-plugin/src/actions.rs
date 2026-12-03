//! `UiAction` -> parameter writes / worker messages (editor thread; not real-time).
use crate::params::ParamWriter;
use crate::shared::{Msg, Shared};
use pulsepad_ui::{bridge::apply_param, UiAction};

/// Apply one editor action. Param-backed edits go through `w` (host-visible gestures); the rest
/// of the preset (pad curves, trigger profiles ...) is edited in the persisted state. The worker
/// notices either change on its next tick and sends `UpdateParams` (never `LoadPreset`).
pub fn handle_action(shared: &Shared, w: &mut impl ParamWriter, action: UiAction) {
    let params = &shared.params;
    match action {
        UiAction::SelectPreset(i) => {
            let Some(p) = shared.view().presets.get(i).cloned() else {
                return;
            };
            params.lock_state().preset = p.clone().normalized();
            params.write_preset(w, &p);
            shared.view().preset_index = i;
            let _ = shared.tx.send(Msg::PresetLoaded);
        }
        UiAction::SavePreset(name) => {
            let _ = shared.tx.send(Msg::SavePreset(name));
        }
        UiAction::Panic => {
            let _ = shared.tx.send(Msg::Panic);
        }
        UiAction::RecenterImu => {
            let _ = shared.tx.send(Msg::RecenterImu);
        }
        UiAction::DropWav { pad, path } => {
            let _ = shared.tx.send(Msg::DropWav { pad, path });
        }
        UiAction::UpdateParam(change) => {
            if !params.write_change(w, &change) {
                apply_param(&mut params.lock_state().preset, &change);
            }
        }
        UiAction::SelectController(id) => {
            let _ = shared.tx.send(Msg::SelectController(id));
        }
        UiAction::ClaimFocus => {
            let _ = shared.tx.send(Msg::ClaimFocus);
        }
        UiAction::AuditionPad { pad, down } => {
            let _ = shared.tx.send(Msg::Audition { pad, down });
        }
        // No audio-settings popover in a plugin (the host owns audio/MIDI routing).
        UiAction::OpenAudioSettings(_) => {}
        // The host owns the output level.
        UiAction::SetMasterVolume(_) => {}
        // No looper in the plugin (record in the host).
        UiAction::Loop(_) => {}
    }
}
