//! Loop export: the looper's mix written as a 24-bit stereo WAV, limited to the master ceiling.
use pulsepad_dsp::{SumLimiter, LIMIT};
use std::path::{Path, PathBuf};

/// `<audio folder>/PulsePad` (else Documents, else the current folder).
pub fn default_export_dir() -> PathBuf {
    dirs::audio_dir()
        .or_else(dirs::document_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("PulsePad")
}

/// `loop-YYYYMMDD-HHMMSS.wav` for a Unix time, in UTC.
pub fn export_name(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs = unix_secs % 86_400;
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "loop-{year:04}{month:02}{day:02}-{:02}{:02}{:02}.wav",
        secs / 3_600,
        secs / 60 % 60,
        secs % 60
    )
}

/// `dir/name`, or `dir/<stem>-2.wav`, `-3`, ... if taken.
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let stem = name.strip_suffix(".wav").unwrap_or(name);
    (2..)
        .map(|k| dir.join(format!("{stem}-{k}.wav")))
        .find(|p| !p.exists())
        .expect("unbounded suffixes")
}

/// Write interleaved stereo `interleaved` to `dir/name` (a free variant of it) as 24-bit PCM,
/// every frame through a fresh [`SumLimiter`]. Writes `<file>.tmp` and renames it, so a
/// failure never leaves a half file. Returns the written path.
pub fn write_loop_wav(
    dir: &Path,
    name: &str,
    sample_rate: u32,
    interleaved: &[f32],
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = free_path(dir, name);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = write_wav(&tmp, sample_rate, interleaved)
        .and_then(|()| std::fs::rename(&tmp, &path).map_err(|e| e.to_string()));
    match result {
        Ok(()) => Ok(path),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("{}: {e}", path.display()))
        }
    }
}

fn write_wav(path: &Path, sample_rate: u32, interleaved: &[f32]) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate,
        bits_per_sample: 24,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| e.to_string())?;
    let mut lim = SumLimiter::new(sample_rate as f32);
    let full = (1i32 << 23) - 1;
    let q = |x: f32| ((x.clamp(-LIMIT, LIMIT) * full as f32).round() as i32).clamp(-full, full);
    for f in interleaved.chunks_exact(2) {
        let (l, r) = lim.process(f[0], f[1]);
        w.write_sample(q(l)).map_err(|e| e.to_string())?;
        w.write_sample(q(r)).map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pulsepad-export-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn read(path: &Path) -> (hound::WavSpec, Vec<f32>) {
        let mut r = hound::WavReader::open(path).unwrap();
        let spec = r.spec();
        let scale = (1i32 << 23) as f32;
        let s = r
            .samples::<i32>()
            .map(|x| x.unwrap() as f32 / scale)
            .collect();
        (spec, s)
    }

    #[test]
    fn export_name_formats_utc_time() {
        assert_eq!(export_name(1_796_173_261), "loop-20261202-010101.wav");
        assert_eq!(export_name(0), "loop-19700101-000000.wav");
        assert_eq!(export_name(951_782_400), "loop-20000229-000000.wav");
    }

    #[test]
    fn written_wav_reads_back() {
        let d = dir("rb");
        let data: Vec<f32> = (0..24_000)
            .flat_map(|i| {
                let x = 0.25 * (i as f32 * 0.01).sin();
                [x, -x]
            })
            .collect();
        let p = write_loop_wav(&d, "a.wav", 48_000, &data).unwrap();
        assert_eq!(p, d.join("a.wav"));
        let (spec, s) = read(&p);
        assert_eq!(
            (spec.channels, spec.sample_rate, spec.bits_per_sample),
            (2, 48_000, 24)
        );
        assert_eq!(spec.sample_format, hound::SampleFormat::Int);
        assert_eq!(s.len(), data.len());
        for (a, b) in s.iter().zip(&data) {
            assert!((a - b).abs() < 1e-4, "{a} vs {b}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn loud_input_is_limited() {
        let d = dir("loud");
        let data = vec![3.0f32; 2 * 4_800];
        let p = write_loop_wav(&d, "loud.wav", 48_000, &data).unwrap();
        let (_, s) = read(&p);
        assert!(s.iter().all(|x| x.abs() <= crate::export::LIMIT), "limited");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn existing_name_gets_a_suffix() {
        let d = dir("suffix");
        let data = vec![0.1f32; 200];
        let a = write_loop_wav(&d, "loop.wav", 48_000, &data).unwrap();
        let b = write_loop_wav(&d, "loop.wav", 48_000, &data).unwrap();
        let c = write_loop_wav(&d, "loop.wav", 48_000, &data).unwrap();
        assert_eq!(a, d.join("loop.wav"));
        assert_eq!(b, d.join("loop-2.wav"));
        assert_eq!(c, d.join("loop-3.wav"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unwritable_dir_is_an_error_and_leaves_no_tmp() {
        let d = dir("blocked");
        std::fs::create_dir_all(&d).unwrap();
        let blocker = d.join("out");
        std::fs::write(&blocker, b"a file, not a folder").unwrap();
        let e = write_loop_wav(&blocker, "x.wav", 48_000, &[0.0; 4]);
        assert!(e.is_err());
        let left: Vec<_> = std::fs::read_dir(&d).unwrap().collect();
        assert_eq!(left.len(), 1, "only the blocking file remains");
        let _ = std::fs::remove_dir_all(&d);
    }
}
