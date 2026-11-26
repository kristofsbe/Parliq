//! On-disk format v1 (03 · Spool layout and durability): `audio.pcm` is headerless
//! little-endian s16; `blocks.idx` is the `PQIX` header followed by 16-byte block records
//! `start:u64, frames:u32, crc32:u32` (LE). CRC-32/ISO-HDLC covers the block's PCM bytes at
//! offset `start · 2`.

pub const PCM_FILE: &str = "audio.pcm";
pub const INDEX_FILE: &str = "blocks.idx";
pub const META_FILE: &str = "capture.json";
pub const INDEX_MAGIC: &[u8; 4] = b"PQIX";
pub const INDEX_VERSION: u16 = 1;
pub const HEADER_LEN: usize = 8;
pub const RECORD_LEN: usize = 16;

pub fn header() -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[..4].copy_from_slice(INDEX_MAGIC);
    h[4..6].copy_from_slice(&INDEX_VERSION.to_le_bytes());
    h
}

/// Header check: magic, version 1, reserved zero.
pub fn header_ok(b: &[u8]) -> bool {
    b.len() >= HEADER_LEN
        && &b[..4] == INDEX_MAGIC
        && b[4..6] == INDEX_VERSION.to_le_bytes()
        && b[6..8] == [0, 0]
}

/// One indexed block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub start: u64,
    pub frames: u32,
    pub crc: u32,
}

impl Record {
    pub fn encode(&self) -> [u8; RECORD_LEN] {
        let mut b = [0u8; RECORD_LEN];
        b[..8].copy_from_slice(&self.start.to_le_bytes());
        b[8..12].copy_from_slice(&self.frames.to_le_bytes());
        b[12..].copy_from_slice(&self.crc.to_le_bytes());
        b
    }

    pub fn decode(b: &[u8; RECORD_LEN]) -> Self {
        let mut s = [0u8; 8];
        s.copy_from_slice(&b[..8]);
        let mut f = [0u8; 4];
        f.copy_from_slice(&b[8..12]);
        let mut c = [0u8; 4];
        c.copy_from_slice(&b[12..]);
        Self {
            start: u64::from_le_bytes(s),
            frames: u32::from_le_bytes(f),
            crc: u32::from_le_bytes(c),
        }
    }

    /// Exclusive end sample; `None` on a zero length or arithmetic overflow (rejected).
    pub fn end(&self) -> Option<u64> {
        if self.frames == 0 {
            return None;
        }
        let end = self.start.checked_add(u64::from(self.frames))?;
        end.checked_mul(2)?;
        Some(end)
    }
}

/// Little-endian bytes of `pcm`, appended to `out`.
pub fn pcm_bytes(pcm: &[i16], out: &mut Vec<u8>) {
    out.reserve(pcm.len() * 2);
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
}

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static CRC_TABLE: [u32; 256] = crc_table();

/// CRC-32/ISO-HDLC (the zlib/PNG CRC).
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in bytes {
        c = CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 03 spool format: CRC-32/ISO-HDLC check value and the v1 record layout.
    #[test]
    fn crc_and_record_layout() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        let r = Record {
            start: 0x0102_0304_0506_0708,
            frames: 1_600,
            crc: 0xDEAD_BEEF,
        };
        let b = r.encode();
        assert_eq!(&b[..8], &[8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(Record::decode(&b), r);
        assert_eq!(header(), *b"PQIX\x01\x00\x00\x00");
        assert!(header_ok(&header()));
        assert_eq!(
            Record {
                start: 0,
                frames: 0,
                crc: 0
            }
            .end(),
            None,
            "zero length is rejected"
        );
        assert_eq!(
            Record {
                start: u64::MAX - 1,
                frames: 4,
                crc: 0
            }
            .end(),
            None,
            "overflow is rejected"
        );
    }
}
