use pulsepad_controller::ControllerHub;
use pulsepad_standalone::app::{default_preset_dir, HostApp};
use pulsepad_standalone::audio_host::AudioBackend;
use pulsepad_standalone::midi_host::MidiOutHost;
use pulsepad_standalone::sample_library::{default_library_dir, SampleLibrary};

#[cfg(feature = "audio")]
fn audio_backend() -> Box<dyn AudioBackend> {
    Box::new(pulsepad_standalone::audio_host::CpalBackend::new())
}

#[cfg(not(feature = "audio"))]
fn audio_backend() -> Box<dyn AudioBackend> {
    eprintln!("pulsepad: built without the `audio` feature; audio output is disabled");
    Box::new(pulsepad_standalone::audio_host::NullBackend::new().0)
}

fn main() {
    let (host, fft_rx) = HostApp::new(
        ControllerHub::global(),
        audio_backend(),
        Box::new(MidiOutHost::new()),
        default_preset_dir(),
        pulsepad_standalone::settings::default_settings_path(),
        SampleLibrary::new(default_library_dir()),
        pulsepad_standalone::export::default_export_dir(),
    );
    #[cfg(feature = "gui")]
    if let Err(e) = pulsepad_standalone::gui::run(host, fft_rx) {
        eprintln!("pulsepad: {e}");
        std::process::exit(1);
    }
    #[cfg(not(feature = "gui"))]
    {
        let _ = (host, fft_rx);
        eprintln!("pulsepad: built without the `gui` feature; nothing to show");
    }
}
