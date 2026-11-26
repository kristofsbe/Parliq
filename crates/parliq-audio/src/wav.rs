//! 16 kHz mono WAV fixtures: read for tests and tools, write for debug dumps.

use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum WavError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("not a RIFF/WAVE file")]
    NotWav,
    #[error("truncated WAV chunk")]
    Truncated,
    #[error("need 16 kHz mono, got {rate} Hz x{channels}")]
    Layout { rate: u32, channels: u16 },
    #[error("unsupported WAV format {format}/{bits} bit")]
    Format { format: u16, bits: u16 },
    #[error("WAV has no data chunk")]
    NoData,
}

/// Reads 16 kHz mono PCM16 or float32 samples, normalised to [-1, 1].
pub fn read_mono_16k(path: &Path) -> Result<Vec<f32>, WavError> {
    parse_mono_16k(&std::fs::read(path)?)
}

pub fn parse_mono_16k(b: &[u8]) -> Result<Vec<f32>, WavError> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err(WavError::NotWav);
    }
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (mut format, mut channels, mut rate, mut bits) = (0u16, 0u16, 0u32, 0u16);
    let mut i = 12;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32_at(i + 4) as usize;
        let body = i + 8;
        if body + len > b.len() {
            return Err(WavError::Truncated);
        }
        if id == b"fmt " && len >= 16 {
            format = u16_at(body);
            channels = u16_at(body + 2);
            rate = u32_at(body + 4);
            bits = u16_at(body + 14);
        } else if id == b"data" {
            if channels != 1 || rate != parliq_core::CANONICAL_RATE_HZ {
                return Err(WavError::Layout { rate, channels });
            }
            let data = &b[body..body + len];
            return match (format, bits) {
                (1, 16) => Ok(data
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0)
                    .collect()),
                (3, 32) => Ok(data
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes(*c))
                    .collect()),
                _ => Err(WavError::Format { format, bits }),
            };
        }
        i = body + len + (len & 1);
    }
    Err(WavError::NoData)
}

/// Writes 16 kHz mono float32 samples.
pub fn write_mono_16k(path: &Path, samples: &[f32]) -> Result<(), WavError> {
    let data_len = u32::try_from(samples.len() * 4).map_err(|_| WavError::Truncated)?;
    let mut b = Vec::with_capacity(44 + samples.len() * 4);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&3u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&parliq_core::CANONICAL_RATE_HZ.to_le_bytes());
    b.extend_from_slice(&(parliq_core::CANONICAL_RATE_HZ * 4).to_le_bytes());
    b.extend_from_slice(&4u16.to_le_bytes());
    b.extend_from_slice(&32u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, b)?;
    Ok(())
}
