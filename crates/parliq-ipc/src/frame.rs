//! 02b framing: a 32-bit big-endian body length, then exactly one UTF-8 JSON value.
//! Identical on every transport (Unix socket, named pipe, inherited pipe).

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::io::{self, Read, Write};

/// Largest accepted body. Lengths of zero or above this are refused before allocating.
pub const MAX_FRAME: usize = 256 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The peer closed the stream cleanly between frames.
    #[error("end of stream")]
    Eof,
    #[error("zero-length frame")]
    Zero,
    #[error("frame of {0} bytes exceeds the 256 KiB limit")]
    TooLarge(usize),
    #[error("frame is not one UTF-8 JSON value: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("io: {0}")]
    Io(#[from] io::Error),
}

/// Reads one frame body. A clean close before the length prefix is [`FrameError::Eof`].
pub fn read_frame<R: Read>(r: &mut R) -> Result<Vec<u8>, FrameError> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut len[got..]) {
            Ok(0) if got == 0 => return Err(FrameError::Eof),
            Ok(0) => return Err(FrameError::Io(io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let n = u32::from_be_bytes(len) as usize;
    if n == 0 {
        return Err(FrameError::Zero);
    }
    if n > MAX_FRAME {
        return Err(FrameError::TooLarge(n));
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body)?;
    Ok(body)
}

/// Reads and decodes one frame. `serde_json` rejects invalid UTF-8 and trailing values.
pub fn read_json<T: DeserializeOwned, R: Read>(r: &mut R) -> Result<T, FrameError> {
    let body = read_frame(r)?;
    Ok(serde_json::from_slice(&body)?)
}

/// Encodes `value` as one frame. An encoding over the limit is refused unsent, so the
/// caller can answer with a smaller page.
pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(value)?;
    if body.is_empty() {
        return Err(FrameError::Zero);
    }
    if body.len() > MAX_FRAME {
        return Err(FrameError::TooLarge(body.len()));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Encodes and writes one frame with a single `write_all`.
pub fn write_json<T: Serialize, W: Write>(w: &mut W, value: &T) -> Result<(), FrameError> {
    let bytes = encode(value)?;
    w.write_all(&bytes)?;
    w.flush()?;
    Ok(())
}

/// The worker pipe's spelling of [`read_json`] (02b worker protocol).
pub fn read<R: Read, T: DeserializeOwned>(r: &mut R) -> Result<T, FrameError> {
    read_json(r)
}

/// The worker pipe's spelling of [`write_json`] (02b worker protocol).
pub fn write<W: Write, T: Serialize>(w: &mut W, value: &T) -> Result<(), FrameError> {
    write_json(w, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed(len: u32, body: &[u8]) -> Vec<u8> {
        let mut v = len.to_be_bytes().to_vec();
        v.extend_from_slice(body);
        v
    }

    // Protects 02b frame limits: zero and > 256 KiB lengths are refused from the prefix
    // alone (before allocating), invalid UTF-8 or trailing JSON is malformed, a clean close
    // is EOF and a cut-off prefix is an I/O error.
    #[test]
    fn frame_limits() {
        type Check = fn(&Result<serde_json::Value, FrameError>) -> bool;
        let cases: &[(&str, Vec<u8>, Check)] = &[
            ("zero", framed(0, b""), |r| {
                matches!(r, Err(FrameError::Zero))
            }),
            ("too large", framed(MAX_FRAME as u32 + 1, b""), |r| {
                matches!(r, Err(FrameError::TooLarge(_)))
            }),
            ("bad utf-8", framed(3, b"\"\xff\""), |r| {
                matches!(r, Err(FrameError::Malformed(_)))
            }),
            ("two values", framed(5, b"1 { }"), |r| {
                matches!(r, Err(FrameError::Malformed(_)))
            }),
            ("eof", Vec::new(), |r| matches!(r, Err(FrameError::Eof))),
            ("cut prefix", vec![0, 0], |r| {
                matches!(r, Err(FrameError::Io(_)))
            }),
            ("ok", framed(2, b"{}"), |r| r.is_ok()),
        ];
        for (name, bytes, ok) in cases {
            let r = read_json::<serde_json::Value, _>(&mut bytes.as_slice());
            assert!(ok(&r), "{name}: {r:?}");
        }
        let big = "x".repeat(MAX_FRAME);
        assert!(matches!(encode(&big), Err(FrameError::TooLarge(_))));
    }
}
