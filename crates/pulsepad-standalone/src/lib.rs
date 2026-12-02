//! PulsePad standalone host: eframe window + cpal audio + midir MIDI around the shared engine.
//!
//! Everything OS-facing sits behind cargo features (`gui`, `audio`, `midi`, `hid`, `gilrs`);
//! the whole wiring also builds and is tested with `--no-default-features` using fake backends.
pub mod app;
pub mod audio_host;
pub mod bridge;
#[cfg(feature = "gui")]
pub mod gui;
pub mod midi_host;
pub mod sample_library;
pub mod settings;
pub mod wav_loader;
pub mod worker;
