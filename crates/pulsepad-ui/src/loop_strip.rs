//! The looper strip under the header (standalone only): transport, tempo, metronome, the four
//! layers, the position and export.
use crate::state::{LoopAction, LoopLayer, LoopTransport, LoopView, UiAction};
use crate::theme::*;
use crate::widgets::chip;
use egui::{CornerRadius, RichText, Sense, Stroke, StrokeKind, Ui, Vec2};

const SLOT: Vec2 = Vec2::new(22.0, 18.0);

/// One row: LOOP, record, play/stop, Undo, Clear, tempo, meter, click, layers, position, Export.
pub fn loop_strip(ui: &mut Ui, v: &LoopView, out: &mut Vec<UiAction>) {
    let mut act = |a: LoopAction| out.push(UiAction::Loop(a));
    let any_layer = v.layers.iter().any(|l| *l != LoopLayer::Empty);
    let recording = matches!(
        v.transport,
        LoopTransport::CountIn | LoopTransport::Recording
    ) || v
        .layers
        .iter()
        .any(|l| matches!(l, LoopLayer::Recording | LoopLayer::Armed));
    let running = matches!(
        v.transport,
        LoopTransport::CountIn | LoopTransport::Recording | LoopTransport::Playing
    );
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new("LOOP").size(10.0).color(LABEL));
        let rec = egui::Button::new(RichText::new("\u{25CF}").color(if recording {
            DANGER
        } else {
            TEXT
        }))
        .stroke(Stroke::new(1.0, if recording { DANGER } else { BORDER }));
        if ui
            .add(rec)
            .on_hover_text("Record (Create) · count-in, close, overdub")
            .clicked()
        {
            act(LoopAction::Record);
        }
        let play = if running { "\u{25A0}" } else { "\u{25B6}" };
        if ui
            .button(play)
            .on_hover_text("Play / stop (Options)")
            .clicked()
        {
            act(LoopAction::PlayStop);
        }
        if ui
            .button("Undo")
            .on_hover_text("Remove the newest layer (hold Options)")
            .clicked()
        {
            act(LoopAction::Undo);
        }
        if ui
            .button("Clear")
            .on_hover_text("Clear the loop (hold Create)")
            .clicked()
        {
            act(LoopAction::Clear);
        }
        ui.add_enabled_ui(!any_layer, |ui| {
            let mut bpm = v.bpm;
            let r = ui
                .add(
                    egui::DragValue::new(&mut bpm)
                        .range(60.0..=180.0)
                        .speed(0.5)
                        .fixed_decimals(0)
                        .suffix(" bpm"),
                )
                .on_hover_text("Loop tempo (locked while the loop has layers)");
            if r.changed() {
                act(LoopAction::SetBpm(bpm));
            }
            let mut beats = v.beats_per_bar;
            let r = ui
                .add(
                    egui::DragValue::new(&mut beats)
                        .range(2..=12)
                        .speed(0.1)
                        .custom_formatter(|n, _| format!("{n}/4"))
                        .custom_parser(|s| s.split('/').next()?.trim().parse().ok()),
                )
                .on_hover_text("Beats per bar");
            if r.changed() {
                act(LoopAction::SetBeatsPerBar(beats));
            }
        });
        if chip(ui, "click", v.metronome)
            .on_hover_text("Metronome (never recorded)")
            .clicked()
        {
            act(LoopAction::SetMetronome(!v.metronome));
        }
        for (k, layer) in v.layers.iter().enumerate() {
            if layer_slot(ui, k, *layer).clicked() {
                match layer {
                    LoopLayer::Playing => act(LoopAction::SetLayerMuted {
                        layer: k,
                        muted: true,
                    }),
                    LoopLayer::Muted => act(LoopAction::SetLayerMuted {
                        layer: k,
                        muted: false,
                    }),
                    _ => {}
                }
            }
        }
        let bpb = v.beats_per_bar.max(1) as f32;
        let pos = v.beat_pos.max(0.0);
        let (bar, beat) = (
            (pos / bpb).floor() as u32 + 1,
            (pos % bpb).floor() as u32 + 1,
        );
        let total = if v.bars > 0 {
            v.bars.to_string()
        } else {
            "\u{2013}".into()
        };
        ui.label(
            RichText::new(format!("bar {bar}.{beat} / {total}"))
                .monospace()
                .size(10.0)
                .color(if running { AMBER } else { TEXT_DIM }),
        );
        let label = if v.exporting {
            "Exporting\u{2026}"
        } else {
            "Export"
        };
        if ui
            .add_enabled(any_layer && !v.exporting, egui::Button::new(label))
            .on_hover_text("Save the loop as a WAV file")
            .clicked()
        {
            act(LoopAction::Export);
        }
    });
}

/// A numbered layer square: amber playing, red recording, grey muted, graphite empty.
fn layer_slot(ui: &mut Ui, k: usize, layer: LoopLayer) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(SLOT, Sense::click());
    let (fill, stroke, text) = match layer {
        LoopLayer::Playing => (amber_alpha(0.25), AMBER, AMBER_BRIGHT),
        LoopLayer::Recording => (MODULE_B, DANGER, DANGER),
        LoopLayer::Armed => (MODULE_B, DANGER, TEXT),
        LoopLayer::Muted => (MODULE_B, TEXT_DIM, TEXT_DIM),
        LoopLayer::Empty => (MODULE_A, GRAPHITE, GRAPHITE),
    };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(2), fill);
    p.rect_stroke(
        rect,
        CornerRadius::same(2),
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        (k + 1).to_string(),
        egui::FontId::monospace(10.0),
        text,
    );
    let hint = match layer {
        LoopLayer::Playing => "Layer playing: click to mute",
        LoopLayer::Muted => "Layer muted: click to unmute",
        LoopLayer::Recording => "Layer recording",
        LoopLayer::Armed => "Layer starts recording at the loop start",
        LoopLayer::Empty => "Empty layer",
    };
    resp.on_hover_text(hint)
}
