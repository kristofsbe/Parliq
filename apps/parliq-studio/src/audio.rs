//! Playback of a take's sealed audio: a private WAV export view (03 · canonical PCM, WAV
//! is an export view) that Rune's `Player` plays, plus the waveform peaks.
//!
//! The export directory is per process, owner-only (0700, files 0600), and removed when
//! Studio quits. Nothing here touches the agent's store.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const SAMPLE_RATE: u32 = 16_000;

/// A per-process directory for WAV export views, deleted on drop.
pub struct ExportDir(PathBuf);

impl ExportDir {
    pub fn create() -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("parliq-studio-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&dir)?;
        Ok(Self(dir))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ExportDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// RIFF/WAVE, PCM s16le mono 16 kHz.
pub fn wav_bytes(pcm: &[i16]) -> Vec<u8> {
    let data = (pcm.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    b.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for s in pcm {
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

/// Writes `pcm` as `<dir>/<name>.wav` (0600) and returns the path.
pub fn export(dir: &Path, name: &str, pcm: &[i16]) -> std::io::Result<PathBuf> {
    let path = dir.join(format!("{name}.wav"));
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(&path)?.write_all(&wav_bytes(pcm))?;
    Ok(path)
}

/// Removes a cached playback WAV when its source take or audio is deleted (02b rule 2).
pub fn remove(dir: &Path, name: &str) {
    let _ = fs::remove_file(dir.join(format!("{name}.wav")));
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects the playback export (03: WAV is an export view of the canonical PCM): the
    // header says 16 kHz mono s16 and the data chunk is the samples, byte for byte.
    #[test]
    fn wav_header_and_samples() {
        let b = wav_bytes(&[1, -2, 300]);
        assert_eq!(&b[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes([b[4], b[5], b[6], b[7]]), 36 + 6);
        assert_eq!(u32::from_le_bytes([b[24], b[25], b[26], b[27]]), 16_000);
        assert_eq!(&b[36..40], b"data");
        assert_eq!(u32::from_le_bytes([b[40], b[41], b[42], b[43]]), 6);
        assert_eq!(&b[44..], &[1, 0, 0xFE, 0xFF, 0x2C, 0x01]);
    }
}
