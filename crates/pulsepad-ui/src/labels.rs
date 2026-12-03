//! What each control does in the current preset, as short labels for the drawing.
use pulsepad_core::{ModSource, ModTarget, Preset};

/// Plain name of a mod target, as a player would say it.
pub fn target_label(t: ModTarget) -> &'static str {
    use ModTarget::*;
    match t {
        None => "",
        Pitch => "Bend",
        Volume => "Loudness",
        FilterCutoff => "Filter",
        FilterResonance => "Resonance",
        FilterDrive => "Drive",
        Bitcrush => "Crush",
        DelayFeedback => "Echo repeats",
        DelayWet => "Echo",
        ReverbWet => "Reverb",
        SamplerStart => "Sample start",
        SamplerPitch => "Sample pitch",
        DelayTime => "Echo time",
        Pan => "Pan",
        Stutter => "Stutter",
        ReverbSize => "Room",
        Tape => "Tape",
        Vibrato => "Vibrato",
    }
}

/// A labelled place on the drawing; one or more controls.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LabelGroup {
    L2,
    R2,
    LeftStick,
    RightStick,
    Tilt,
    Shake,
    Touchpad,
    Bumpers,
}

const GROUPS: [LabelGroup; 8] = [
    LabelGroup::L2,
    LabelGroup::R2,
    LabelGroup::LeftStick,
    LabelGroup::RightStick,
    LabelGroup::Tilt,
    LabelGroup::Shake,
    LabelGroup::Touchpad,
    LabelGroup::Bumpers,
];

fn group_of(s: ModSource) -> Option<LabelGroup> {
    use ModSource::*;
    Some(match s {
        None => return Option::None,
        L2 => LabelGroup::L2,
        R2 => LabelGroup::R2,
        LeftStickX | LeftStickY => LabelGroup::LeftStick,
        RightStickX | RightStickY => LabelGroup::RightStick,
        GyroPitch | GyroRoll | GyroYaw => LabelGroup::Tilt,
        Shake => LabelGroup::Shake,
        Touch1X | Touch1Y | Touch2X | Touch2Y => LabelGroup::Touchpad,
    })
}

/// One label per group that does something in `p`, in [`LabelGroup`] order. Targets come
/// from enabled slots, each once, at most two named and the rest counted (`" +N"`). The
/// touchpad always ends with its press role; the bumpers show octave shift when it is on.
pub fn control_labels(p: &Preset) -> Vec<(LabelGroup, String)> {
    let mut out = Vec::new();
    for g in GROUPS {
        let mut targets: Vec<ModTarget> = Vec::new();
        for slot in p.mod_slots.iter().filter(|s| s.enabled) {
            if group_of(slot.source) == Some(g)
                && slot.target != ModTarget::None
                && !targets.contains(&slot.target)
            {
                targets.push(slot.target);
            }
        }
        let mut text = targets
            .iter()
            .take(2)
            .map(|t| target_label(*t))
            .collect::<Vec<_>>()
            .join(" · ");
        if targets.len() > 2 {
            text.push_str(&format!(" +{}", targets.len() - 2));
        }
        match g {
            LabelGroup::Touchpad => {
                if !text.is_empty() {
                    text.push_str(" · ");
                }
                text.push_str("press: Stutter");
            }
            LabelGroup::Bumpers if p.octave_shift => text = "Octave − / +".into(),
            _ => {}
        }
        if !text.is_empty() {
            out.push((g, text));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pulsepad_core::{ModSlot, ModSource, ModTarget, Preset};

    fn slot(source: ModSource, target: ModTarget, enabled: bool) -> ModSlot {
        ModSlot {
            enabled,
            source,
            target,
            depth: 0.5,
        }
    }

    fn with(slots: &[ModSlot]) -> Preset {
        let mut p = Preset::default();
        p.mod_slots = slots.to_vec();
        p
    }

    fn get(labels: &[(LabelGroup, String)], g: LabelGroup) -> Option<&str> {
        labels
            .iter()
            .find(|(x, _)| *x == g)
            .map(|(_, s)| s.as_str())
    }

    #[test]
    fn labels_come_from_enabled_slots() {
        let p = with(&[
            slot(ModSource::L2, ModTarget::FilterCutoff, true),
            slot(ModSource::L2, ModTarget::ReverbWet, true),
            slot(ModSource::L2, ModTarget::Pan, true),
            slot(ModSource::R2, ModTarget::Volume, false),
            slot(ModSource::GyroRoll, ModTarget::Pan, true),
        ]);
        let l = control_labels(&p);
        assert_eq!(get(&l, LabelGroup::L2), Some("Filter · Reverb +1"));
        assert_eq!(get(&l, LabelGroup::Tilt), Some("Pan"));
        assert_eq!(get(&l, LabelGroup::R2), None);
    }

    #[test]
    fn stick_axes_merge_into_one_label() {
        let p = with(&[
            slot(ModSource::RightStickX, ModTarget::Pitch, true),
            slot(ModSource::RightStickY, ModTarget::Vibrato, true),
        ]);
        assert_eq!(
            get(&control_labels(&p), LabelGroup::RightStick),
            Some("Bend · Vibrato")
        );
    }

    #[test]
    fn fixed_roles_are_labelled() {
        let mut p = with(&[]);
        p.octave_shift = true;
        assert_eq!(
            get(&control_labels(&p), LabelGroup::Bumpers),
            Some("Octave − / +")
        );
        p.octave_shift = false;
        assert_eq!(get(&control_labels(&p), LabelGroup::Bumpers), None);
        let touch = with(&[
            slot(ModSource::Touch1X, ModTarget::DelayTime, true),
            slot(ModSource::Touch1Y, ModTarget::DelayFeedback, true),
        ]);
        for preset in [with(&[]), touch] {
            let l = control_labels(&preset);
            let t = get(&l, LabelGroup::Touchpad).expect("touchpad label");
            assert!(t.contains("press: Stutter"), "{t}");
        }
    }

    #[test]
    fn groups_come_in_enum_order_and_repeat_targets_once() {
        let p = with(&[
            slot(ModSource::Shake, ModTarget::Stutter, true),
            slot(ModSource::L2, ModTarget::Tape, true),
            slot(ModSource::L2, ModTarget::Tape, true),
        ]);
        let l = control_labels(&p);
        let groups: Vec<LabelGroup> = l.iter().map(|(g, _)| *g).collect();
        assert_eq!(
            groups,
            [LabelGroup::L2, LabelGroup::Shake, LabelGroup::Touchpad]
        );
        assert_eq!(get(&l, LabelGroup::L2), Some("Tape"));
    }
}
