//! eframe window around [`PulsePadUi`] and [`HostApp`] (feature `gui`).
use crate::app::HostApp;
use pulsepad_ui::theme::{DEFAULT_WINDOW, MIN_WINDOW};
use pulsepad_ui::{PulsePadUi, UiAction};

struct StandaloneApp {
    host: HostApp,
    ui: PulsePadUi,
    actions: Vec<UiAction>,
    sample_rate: u32,
}

impl eframe::App for StandaloneApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let state = self.host.tick();
        self.ui.show_ui(ui, state, &mut self.actions);
        let sr = self.host.sample_rate();
        if sr != self.sample_rate {
            self.sample_rate = sr;
            self.ui.set_sample_rate(sr as f32);
        }
        let actions = std::mem::take(&mut self.actions);
        self.host.handle_actions(actions);
    }
}

/// Native window options: 1120x700 default, 960x600 minimum.
pub fn native_options() -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("PulsePad")
            .with_inner_size(DEFAULT_WINDOW)
            .with_min_inner_size(MIN_WINDOW),
        ..Default::default()
    }
}

pub fn run(host: HostApp, fft_rx: rtrb::Consumer<f32>) -> eframe::Result {
    let mut ui = PulsePadUi::new(true, fft_rx);
    let sample_rate = host.sample_rate();
    ui.set_sample_rate(sample_rate as f32);
    eframe::run_native(
        "PulsePad",
        native_options(),
        Box::new(move |_cc| {
            Ok(Box::new(StandaloneApp {
                host,
                ui,
                actions: Vec::new(),
                sample_rate,
            }))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_sizes_match_the_ui_constants() {
        let o = native_options();
        assert_eq!(o.viewport.inner_size, Some(egui::vec2(1120.0, 700.0)));
        assert_eq!(o.viewport.min_inner_size, Some(egui::vec2(960.0, 600.0)));
    }
}
