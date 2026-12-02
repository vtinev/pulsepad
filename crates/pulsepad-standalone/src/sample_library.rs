//! Dropped WAVs kept for saved presets: each file is copied once to
//! `<data_dir>/pulsepad/samples/<sha256>.wav`, so a preset still plays after the original is
//! moved or deleted. Never used on the audio thread.
use pulsepad_core::is_sha256_hex;
use pulsepad_dsp::MAX_WAV_BYTES;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Debug)]
pub struct SampleLibrary {
    dir: PathBuf,
}

/// `<data_dir>/pulsepad/samples`.
pub fn default_library_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("pulsepad")
        .join("samples")
}

impl SampleLibrary {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Copy `src` into the library (once per content) and return its lowercase hex SHA-256.
    pub fn import(&self, src: &Path) -> Result<String, String> {
        let what = |e: std::io::Error| format!("{}: {e}", src.display());
        let file = std::fs::File::open(src).map_err(what)?;
        let mut bytes = Vec::new();
        // One byte past the limit is enough to know the file is too big.
        file.take(MAX_WAV_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(what)?;
        if bytes.len() as u64 > MAX_WAV_BYTES {
            return Err(format!(
                "{}: larger than {} MB",
                src.display(),
                MAX_WAV_BYTES / (1024 * 1024)
            ));
        }
        let sha: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let dest = self.dir.join(format!("{sha}.wav"));
        if dest.is_file() {
            return Ok(sha);
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        // Unique temporary name: two imports of the same file may run at once.
        static N: AtomicU64 = AtomicU64::new(0);
        let tmp = self.dir.join(format!(
            "{sha}.{}-{}.tmp",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let done = std::fs::write(&tmp, &bytes).and_then(|_| std::fs::rename(&tmp, &dest));
        if let Err(e) = done {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("{}: {e}", dest.display()));
        }
        Ok(sha)
    }

    /// Where the sample with this hash lives; `None` unless `sha256` is 64 hex digits.
    pub fn path(&self, sha256: &str) -> Option<PathBuf> {
        is_sha256_hex(sha256).then(|| {
            self.dir
                .join(format!("{}.wav", sha256.to_ascii_lowercase()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("pulsepad-library-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn wavs(lib: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(lib)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn importing_the_same_file_twice_keeps_one_copy() {
        let d = dir("twice");
        let lib = SampleLibrary::new(d.join("samples"));
        let (a, b) = (d.join("a.wav"), d.join("copy of a.wav"));
        std::fs::write(&a, b"RIFF fake wav bytes").unwrap();
        std::fs::copy(&a, &b).unwrap();
        let sha = lib.import(&a).unwrap();
        assert_eq!(sha.len(), 64);
        assert_eq!(lib.import(&b).unwrap(), sha);
        assert_eq!(wavs(&d.join("samples")), vec![format!("{sha}.wav")]);
        let kept = lib.path(&sha).unwrap();
        std::fs::remove_file(&a).unwrap();
        assert_eq!(std::fs::read(kept).unwrap(), b"RIFF fake wav bytes");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn known_hash() {
        let d = dir("hash");
        let lib = SampleLibrary::new(d.join("samples"));
        std::fs::write(d.join("abc"), b"abc").unwrap();
        assert_eq!(
            lib.import(&d.join("abc")).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn oversized_and_missing_files_are_refused() {
        let d = dir("big");
        let lib = SampleLibrary::new(d.join("samples"));
        let big = d.join("big.wav");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(MAX_WAV_BYTES + 1).unwrap();
        assert!(lib.import(&big).unwrap_err().contains("larger than"));
        assert!(lib.import(&d.join("nope.wav")).is_err());
        assert!(!d.join("samples").exists(), "nothing written");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn path_accepts_only_hashes() {
        let lib = SampleLibrary::new(PathBuf::from("/lib"));
        let h = "AB".repeat(32);
        assert_eq!(
            lib.path(&h),
            Some(PathBuf::from(format!("/lib/{}.wav", h.to_lowercase())))
        );
        for bad in [
            "../../x",
            "",
            &"a".repeat(63),
            &"a".repeat(65),
            &"g".repeat(64),
        ] {
            assert_eq!(lib.path(bad), None, "{bad:?}");
        }
        let traversal = format!("../{}", "a".repeat(61));
        assert_eq!(lib.path(&traversal), None);
    }
}
