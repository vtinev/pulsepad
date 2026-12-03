//! Remembered user choices: audio device, buffer size, MIDI output, preset and looper setup.
//!
//! Stored as RON in `<config_dir>/pulsepad/settings.ron`. A missing, empty or damaged file gives
//! the defaults; every value read is cleaned. Saving writes `settings.ron.tmp` and renames it, so
//! a crash never leaves half a file.
use crate::audio_host::PREFERRED_BUFFER;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// `midi_out` value that means "MIDI off" (`None` means "choose automatically").
pub const MIDI_OFF: &str = "none";
/// Longest device, port or preset name kept from the file.
const MAX_NAME: usize = 256;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    /// `None`: the system default output.
    pub output_device: Option<String>,
    pub buffer_size: u32,
    /// `None`: choose automatically; `Some("none")`: off.
    pub midi_out: Option<String>,
    pub preset_name: Option<String>,
    /// Output level `0..=1` applied after everything else (1 = unchanged).
    pub master_volume: f32,
    /// Looper recording offset in ms, `-100..=100` (on top of the reported latency).
    pub loop_offset_ms: f32,
    /// Looper tempo, `60..=180`.
    pub loop_bpm: f32,
    /// Looper beats per bar, `2..=12`.
    pub loop_beats: u8,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            output_device: None,
            buffer_size: PREFERRED_BUFFER,
            midi_out: None,
            preset_name: None,
            master_volume: 1.0,
            loop_offset_ms: 0.0,
            loop_bpm: 80.0,
            loop_beats: 4,
        }
    }
}

/// `<config_dir>/pulsepad/settings.ron`.
pub fn default_settings_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("pulsepad")
        .join("settings.ron")
}

fn clean_name(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().chars().take(MAX_NAME).collect::<String>())
        .filter(|s| !s.is_empty())
}

impl AppSettings {
    /// Read `path`; anything unreadable gives the defaults.
    pub fn load(path: &Path) -> AppSettings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| ron::from_str::<AppSettings>(&s).ok())
            .unwrap_or_default()
            .normalized()
    }

    pub fn normalized(self) -> AppSettings {
        AppSettings {
            output_device: clean_name(self.output_device),
            buffer_size: self.buffer_size.clamp(16, 4096),
            midi_out: clean_name(self.midi_out),
            preset_name: clean_name(self.preset_name),
            master_volume: if self.master_volume.is_finite() {
                self.master_volume.clamp(0.0, 1.0)
            } else {
                1.0
            },
            loop_offset_ms: if self.loop_offset_ms.is_finite() {
                self.loop_offset_ms.clamp(-100.0, 100.0)
            } else {
                0.0
            },
            loop_bpm: if self.loop_bpm.is_finite() {
                self.loop_bpm.clamp(60.0, 180.0)
            } else {
                80.0
            },
            loop_beats: self.loop_beats.clamp(2, 12),
        }
    }

    /// Write to `<path>.tmp`, then rename over `path`.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let text = ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default())
            .map_err(|e| e.to_string())?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("pulsepad-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn round_trip_without_leftover_tmp() {
        let d = dir("rt");
        let path = d.join("pulsepad").join("settings.ron");
        let s = AppSettings {
            output_device: Some("Speakers (Realtek)".into()),
            buffer_size: 256,
            midi_out: Some(MIDI_OFF.into()),
            preset_name: Some("02 · Warm Lo-Fi Chords + Kit".into()),
            master_volume: 0.8,
            loop_offset_ms: -12.5,
            loop_bpm: 92.0,
            loop_beats: 7,
        };
        s.save(&path).unwrap();
        assert_eq!(AppSettings::load(&path), s);
        assert!(!d.join("pulsepad").join("settings.ron.tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_empty_or_damaged_files_give_defaults() {
        let d = dir("bad");
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(
            AppSettings::load(&d.join("nope.ron")),
            AppSettings::default()
        );
        for (i, text) in ["", "(((", "\u{0}\u{1}garbage", "[1, 2, 3]"]
            .iter()
            .enumerate()
        {
            let p = d.join(format!("s{i}.ron"));
            std::fs::write(&p, text).unwrap();
            assert_eq!(AppSettings::load(&p), AppSettings::default(), "{text:?}");
        }
        // Old or partial files keep the fields they have.
        let p = d.join("partial.ron");
        std::fs::write(&p, r#"(midi_out: Some("Port 1"))"#).unwrap();
        let s = AppSettings::load(&p);
        assert_eq!(s.midi_out.as_deref(), Some("Port 1"));
        assert_eq!(s.buffer_size, PREFERRED_BUFFER);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn values_are_cleaned() {
        let d = dir("clean");
        std::fs::create_dir_all(&d).unwrap();
        for (raw, want) in [(0u32, 16u32), (8, 16), (100_000, 4096), (512, 512)] {
            let p = d.join("b.ron");
            std::fs::write(&p, format!("(buffer_size: {raw})")).unwrap();
            assert_eq!(AppSettings::load(&p).buffer_size, want);
        }
        let p = d.join("names.ron");
        let long = "x".repeat(1000);
        std::fs::write(
            &p,
            format!(r#"(output_device: Some("  "), preset_name: Some("{long}"))"#),
        )
        .unwrap();
        let s = AppSettings::load(&p);
        assert_eq!(s.output_device, None);
        assert_eq!(s.preset_name.unwrap().len(), MAX_NAME);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn loop_setup_defaults_and_is_cleaned() {
        let d = dir("loop");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("l.ron");
        for (raw, want) in [
            ("", (0.0f32, 80.0f32, 4u8)),
            (
                "(loop_offset_ms: 250, loop_bpm: 20, loop_beats: 1)",
                (100.0, 60.0, 2),
            ),
            (
                "(loop_offset_ms: -250, loop_bpm: 900, loop_beats: 99)",
                (-100.0, 180.0, 12),
            ),
            ("(loop_offset_ms: NaN, loop_bpm: NaN)", (0.0, 80.0, 4)),
        ] {
            std::fs::write(&p, raw).unwrap();
            let s = AppSettings::load(&p);
            assert_eq!(
                (s.loop_offset_ms, s.loop_bpm, s.loop_beats),
                want,
                "{raw:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn master_volume_defaults_to_one_and_is_cleaned() {
        let d = dir("vol");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("v.ron");
        for (raw, want) in [
            ("", 1.0f32),
            ("(master_volume: 7)", 1.0),
            ("(master_volume: -1)", 0.0),
        ] {
            std::fs::write(&p, raw).unwrap();
            assert_eq!(AppSettings::load(&p).master_volume, want, "{raw:?}");
        }
        let s = AppSettings {
            master_volume: 0.5,
            ..AppSettings::default()
        };
        s.save(&p).unwrap();
        assert_eq!(AppSettings::load(&p).master_volume, 0.5);
        assert_eq!(
            AppSettings {
                master_volume: f32::NAN,
                ..AppSettings::default()
            }
            .normalized()
            .master_volume,
            1.0
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn save_reports_an_unwritable_path() {
        let d = dir("ro");
        std::fs::create_dir_all(&d).unwrap();
        // A file where the parent directory should be.
        std::fs::write(d.join("blocker"), "").unwrap();
        assert!(AppSettings::default()
            .save(&d.join("blocker").join("settings.ron"))
            .is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
