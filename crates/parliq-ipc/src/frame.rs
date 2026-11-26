//! The frame format shared by Studio and the worker (02b): a 32-bit big-endian body
//! length, then exactly one UTF-8 JSON value. Zero and over-limit lengths are rejected
//! before anything is allocated.

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::io::{self, Read, Write};

/// Largest accepted frame body (02b: 256 KiB).
pub const MAX_FRAME: u32 = 256 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The stream ended cleanly at a frame boundary.
    #[error("end of stream")]
    Eof,
    #[error("zero-length frame")]
    Empty,
    #[error("frame of {0} bytes exceeds the {MAX_FRAME}-byte limit")]
    TooLarge(u64),
    #[error("frame body: {0}")]
    Json(#[from] serde_json::Error),
    #[error("frame I/O: {0}")]
    Io(#[from] io::Error),
}

/// Encodes one value as a complete frame (length prefix included).
pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, FrameError> {
    let body = serde_json::to_vec(value)?;
    let len = body.len() as u64;
    if len == 0 {
        return Err(FrameError::Empty);
    }
    if len > u64::from(MAX_FRAME) {
        return Err(FrameError::TooLarge(len));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Writes one frame and flushes, so a pipe peer sees it at once.
pub fn write<W: Write, T: Serialize>(w: &mut W, value: &T) -> Result<(), FrameError> {
    w.write_all(&encode(value)?)?;
    w.flush()?;
    Ok(())
}

/// Reads one frame. A stream that ends before the first length byte is [`FrameError::Eof`];
/// one that ends inside a frame is an I/O error.
pub fn read<R: Read, T: DeserializeOwned>(r: &mut R) -> Result<T, FrameError> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match r.read(&mut len[got..]) {
            Ok(0) if got == 0 => return Err(FrameError::Eof),
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let len = u32::from_be_bytes(len);
    if len == 0 {
        return Err(FrameError::Empty);
    }
    if len > MAX_FRAME {
        return Err(FrameError::TooLarge(u64::from(len)));
    }
    let mut body = vec![0u8; len as usize];
    r.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // 02b framing limits: zero and over-limit lengths fail before allocation, a clean EOF
    // is distinguishable from a torn frame, and bodies round-trip.
    #[test]
    fn framing_limits() {
        let ok = encode(&serde_json::json!({"type": "shutdown"})).unwrap();
        let v: serde_json::Value = read(&mut ok.as_slice()).unwrap();
        assert_eq!(v["type"], "shutdown");

        let cases: [(&[u8], &str); 4] = [
            (&[], "eof"),
            (&[0, 0, 0, 0], "empty"),
            (&[0, 4, 0, 1], "too large"),
            (&[0, 0, 0, 9, b'{'], "torn"),
        ];
        for (bytes, want) in cases {
            let got = read::<_, serde_json::Value>(&mut &bytes[..]).unwrap_err();
            let kind = match got {
                FrameError::Eof => "eof",
                FrameError::Empty => "empty",
                FrameError::TooLarge(_) => "too large",
                FrameError::Io(_) => "torn",
                FrameError::Json(_) => "json",
            };
            assert_eq!(kind, want, "{bytes:?}");
        }
        let big = "x".repeat(MAX_FRAME as usize);
        assert!(matches!(encode(&big), Err(FrameError::TooLarge(_))));
    }
}
