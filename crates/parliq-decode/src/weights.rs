//! `decoder.parliq-bin`: the FP32 predictor + joint tensor pack (04 §4.1).
//!
//! Written by `tools/convert/decoder_bin.py` (format documented in `tools/convert/README.md`).
//! Little-endian throughout:
//!
//! ```text
//! 0   [u8; 8]  magic "PQDECBIN"
//! 8   u32      version (1)
//! 12  u32      dtype (1 = f32)
//! 16  u32      vocab_size (non-blank pieces)
//! 20  u32      blank_id
//! 24  u32      enc_dim
//! 28  u32      pred_dim (LSTM hidden = predictor output)
//! 32  u32      joint_dim
//! 36  u32      lstm_layers
//! 40  u32      tensor_count
//! 44  u32      joint activation (1 = relu)
//! 48  u64      provenance JSON offset
//! 56  u64      provenance JSON length
//! 64  tensor_count × 64-byte entries: name [u8; 40] (ASCII, NUL-padded), rows u32, cols u32,
//!     offset u64 (from file start, 64-byte aligned), byte length u64
//! ```
//!
//! Tensors (row-major, PyTorch gate order i, f, g, o): `lstm.0.in` [vocab+1, 4·pred] = layer 0's
//! input gates per token (`embed·W_ih0ᵀ + b_ih0 + b_hh0`), `lstm.0.w` [4·pred, pred] = `W_hh0`;
//! per later layer `lstm.<l>.w` [4·pred, 2·pred] = `[W_ih | W_hh]` and `lstm.<l>.b` [1, 4·pred] =
//! `b_ih + b_hh`; `joint.enc.{w,b}` [joint, enc]; `joint.pred.{w,b}` [joint, pred];
//! `joint.out.{w,b}` [vocab+1, joint].

use crate::{DecodeError, DecoderSpec};
use std::path::Path;

const MAGIC: &[u8; 8] = b"PQDECBIN";
const VERSION: u32 = 1;
const DTYPE_F32: u32 = 1;
const ACT_RELU: u32 = 1;
const HEADER: usize = 64;
const ENTRY: usize = 64;

/// An LSTM layer after the first: `w` is `[4·hidden, 2·hidden]` (`[W_ih | W_hh]`), `b` is
/// `[4·hidden]`.
#[derive(Clone, Debug)]
pub struct LstmLayer {
    pub w: Vec<f32>,
    pub b: Vec<f32>,
}

/// The loaded pack. Immutable; runners share it.
#[derive(Clone, Debug)]
pub struct DecoderWeights {
    pub spec: DecoderSpec,
    pub joint_dim: usize,
    /// `[vocab + 1, 4·pred_dim]`: layer 0's input gates for each token, biases included. The
    /// blank row is the zero-input row (NeMo `blank_as_pad`), so the blank prime is NeMo's start.
    pub token_gates: Vec<f32>,
    /// `[4·pred_dim, pred_dim]`: layer 0's recurrent weights.
    pub lstm0_w: Vec<f32>,
    /// Layers 1 and up.
    pub lstm: Vec<LstmLayer>,
    pub enc_w: Vec<f32>,
    pub enc_b: Vec<f32>,
    pub pred_w: Vec<f32>,
    pub pred_b: Vec<f32>,
    pub out_w: Vec<f32>,
    pub out_b: Vec<f32>,
    /// Provenance JSON written by the converter (source repo, commit, SHA-256).
    pub provenance: String,
}

fn err(msg: impl Into<String>) -> DecodeError {
    DecodeError::Weights(msg.into())
}

fn u32_at(b: &[u8], off: usize) -> Result<u32, DecodeError> {
    b.get(off..off + 4)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| err("truncated header"))
}

fn u64_at(b: &[u8], off: usize) -> Result<usize, DecodeError> {
    b.get(off..off + 8)
        .and_then(|s| s.try_into().ok())
        .map(u64::from_le_bytes)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| err("truncated header"))
}

fn dim(b: &[u8], off: usize, what: &str) -> Result<usize, DecodeError> {
    let v = u32_at(b, off)? as usize;
    if v == 0 {
        return Err(err(format!("{what} is zero")));
    }
    Ok(v)
}

/// Random-access bytes: the file when loading, a slice in tests.
trait Source {
    fn len(&self) -> usize;
    fn read_at(&mut self, off: usize, buf: &mut [u8]) -> Result<(), DecodeError>;

    fn bytes(&mut self, off: usize, len: usize, what: &str) -> Result<Vec<u8>, DecodeError> {
        if off.checked_add(len).is_none_or(|end| end > self.len()) {
            return Err(err(format!("{what} out of bounds")));
        }
        let mut b = vec![0u8; len];
        self.read_at(off, &mut b)?;
        Ok(b)
    }
}

impl Source for &[u8] {
    fn len(&self) -> usize {
        <[u8]>::len(self)
    }

    fn read_at(&mut self, off: usize, buf: &mut [u8]) -> Result<(), DecodeError> {
        let src = self
            .get(off..off + buf.len())
            .ok_or_else(|| err("read out of bounds"))?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

struct FileSource {
    file: std::fs::File,
    len: usize,
}

impl Source for FileSource {
    fn len(&self) -> usize {
        self.len
    }

    fn read_at(&mut self, off: usize, buf: &mut [u8]) -> Result<(), DecodeError> {
        use std::io::{Read, Seek, SeekFrom};
        self.file
            .seek(SeekFrom::Start(off as u64))
            .and_then(|_| self.file.read_exact(buf))
            .map_err(|e| err(format!("read at {off}: {e}")))
    }
}

/// `(name, rows, cols, offset, bytes)` per tensor.
type Table = Vec<(String, usize, usize, usize, usize)>;

/// Reads one tensor straight into its `Vec<f32>` through a small buffer, so loading never
/// holds a second copy of the pack (it would stay billed to `phys_footprint`).
fn tensor(
    src: &mut dyn Source,
    table: &Table,
    name: &str,
    rows: usize,
    cols: usize,
) -> Result<Vec<f32>, DecodeError> {
    const CHUNK: usize = 64 * 1024;
    let (_, r, c, off, len) = table
        .iter()
        .find(|t| t.0 == name)
        .ok_or_else(|| err(format!("missing tensor `{name}`")))?;
    // Checked: the dimensions come from the file (review 2026-11-28 A10).
    let want = rows.checked_mul(cols).and_then(|n| n.checked_mul(4));
    if (*r, *c) != (rows, cols) || want != Some(*len) {
        return Err(err(format!(
            "`{name}` is [{r}, {c}] ({len} bytes), expected [{rows}, {cols}]"
        )));
    }
    if off.checked_add(*len).is_none_or(|end| end > src.len()) {
        return Err(err(format!("`{name}` out of bounds")));
    }
    let mut out = Vec::with_capacity(rows * cols);
    let mut buf = vec![0u8; CHUNK.min(*len)];
    let mut pos = 0;
    while pos < *len {
        let n = CHUNK.min(len - pos);
        src.read_at(off + pos, &mut buf[..n])?;
        out.extend(
            buf[..n]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|q| f32::from_le_bytes(*q)),
        );
        pos += n;
    }
    Ok(out)
}

impl DecoderWeights {
    pub fn load(path: &Path) -> Result<Self, DecodeError> {
        let file =
            std::fs::File::open(path).map_err(|e| err(format!("{}: {e}", path.display())))?;
        let len = file
            .metadata()
            .map_err(|e| err(format!("{}: {e}", path.display())))?
            .len();
        let len = usize::try_from(len).map_err(|_| err("file too large"))?;
        Self::parse(&mut FileSource { file, len })
    }

    pub fn from_bytes(mut b: &[u8]) -> Result<Self, DecodeError> {
        Self::parse(&mut b)
    }

    fn parse(src: &mut dyn Source) -> Result<Self, DecodeError> {
        let b = &src.bytes(0, HEADER, "header")?;
        if b.get(..8) != Some(MAGIC.as_slice()) {
            return Err(err("not a decoder.parliq-bin (bad magic)"));
        }
        let version = u32_at(b, 8)?;
        if version != VERSION {
            return Err(err(format!("format version {version}, expected {VERSION}")));
        }
        if u32_at(b, 12)? != DTYPE_F32 {
            return Err(err("only f32 packs are supported"));
        }
        let vocab = dim(b, 16, "vocab_size")?;
        let blank = u32_at(b, 20)?;
        let enc = dim(b, 24, "enc_dim")?;
        let pred = dim(b, 28, "pred_dim")?;
        let joint = dim(b, 32, "joint_dim")?;
        let layers = dim(b, 36, "lstm_layers")?;
        let count = u32_at(b, 40)? as usize;
        if u32_at(b, 44)? != ACT_RELU {
            return Err(err("unsupported joint activation"));
        }
        if blank as usize != vocab {
            return Err(err("blank must be the last token (blank_id == vocab_size)"));
        }
        let (meta_off, meta_len) = (u64_at(b, 48)?, u64_at(b, 56)?);
        let provenance = String::from_utf8(src.bytes(meta_off, meta_len, "provenance")?)
            .map_err(|_| err("provenance is not UTF-8"))?;

        let raw = src.bytes(HEADER, ENTRY * count, "tensor table")?;
        let mut table = Table::with_capacity(count);
        for e in (0..count).map(|i| ENTRY * i) {
            let name = std::str::from_utf8(&raw[e..e + 40])
                .map_err(|_| err("tensor name is not ASCII"))?
                .trim_end_matches('\0')
                .to_owned();
            let rows = u32_at(&raw, e + 40)? as usize;
            let cols = u32_at(&raw, e + 44)? as usize;
            table.push((
                name,
                rows,
                cols,
                u64_at(&raw, e + 48)?,
                u64_at(&raw, e + 56)?,
            ));
        }
        let lstm = (1..layers)
            .map(|l| {
                Ok(LstmLayer {
                    w: tensor(src, &table, &format!("lstm.{l}.w"), 4 * pred, 2 * pred)?,
                    b: tensor(src, &table, &format!("lstm.{l}.b"), 1, 4 * pred)?,
                })
            })
            .collect::<Result<Vec<_>, DecodeError>>()?;
        Ok(Self {
            spec: DecoderSpec {
                blank_id: blank,
                vocab_size: vocab,
                enc_dim: enc,
                pred_dim: pred,
                lstm_layers: layers,
                duration_bins: Vec::new(),
            },
            joint_dim: joint,
            token_gates: tensor(src, &table, "lstm.0.in", vocab + 1, 4 * pred)?,
            lstm0_w: tensor(src, &table, "lstm.0.w", 4 * pred, pred)?,
            lstm,
            enc_w: tensor(src, &table, "joint.enc.w", joint, enc)?,
            enc_b: tensor(src, &table, "joint.enc.b", 1, joint)?,
            pred_w: tensor(src, &table, "joint.pred.w", joint, pred)?,
            pred_b: tensor(src, &table, "joint.pred.b", 1, joint)?,
            out_w: tensor(src, &table, "joint.out.w", vocab + 1, joint)?,
            out_b: tensor(src, &table, "joint.out.b", 1, vocab + 1)?,
            provenance,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Writes a pack like `tools/convert/decoder_bin.py` does, from `(name, rows, cols, data)`.
    pub(crate) fn pack(dims: [u32; 6], tensors: &[(String, u32, u32, Vec<f32>)]) -> Vec<u8> {
        let [vocab, blank, enc, pred, joint, layers] = dims;
        let align = |n: usize| n.div_ceil(64) * 64;
        let mut cur = align(HEADER + ENTRY * tensors.len());
        let mut offs = Vec::new();
        for t in tensors {
            offs.push(cur);
            cur = align(cur + t.3.len() * 4);
        }
        let meta = br#"{"converter":"test"}"#;
        let mut b = vec![0u8; cur + meta.len()];
        b[..8].copy_from_slice(MAGIC);
        for (i, v) in [VERSION, DTYPE_F32, vocab, blank, enc, pred, joint, layers]
            .into_iter()
            .chain([tensors.len() as u32, ACT_RELU])
            .enumerate()
        {
            b[8 + 4 * i..12 + 4 * i].copy_from_slice(&v.to_le_bytes());
        }
        b[48..56].copy_from_slice(&(cur as u64).to_le_bytes());
        b[56..64].copy_from_slice(&(meta.len() as u64).to_le_bytes());
        for (i, ((name, rows, cols, data), off)) in tensors.iter().zip(&offs).enumerate() {
            let e = HEADER + ENTRY * i;
            b[e..e + name.len()].copy_from_slice(name.as_bytes());
            b[e + 40..e + 44].copy_from_slice(&rows.to_le_bytes());
            b[e + 44..e + 48].copy_from_slice(&cols.to_le_bytes());
            b[e + 48..e + 56].copy_from_slice(&(*off as u64).to_le_bytes());
            b[e + 56..e + 64].copy_from_slice(&((data.len() * 4) as u64).to_le_bytes());
            for (j, x) in data.iter().enumerate() {
                b[off + 4 * j..off + 4 * j + 4].copy_from_slice(&x.to_le_bytes());
            }
        }
        b[cur..].copy_from_slice(meta);
        b
    }

    /// A tiny valid network (vocab 3 + blank, enc 3, pred 2, joint 2, 2 layers) with
    /// deterministic weights.
    pub(crate) fn tiny() -> Vec<u8> {
        let (v, e, p, j) = (3u32, 3u32, 2u32, 2u32);
        let fill = |n: u32, seed: f32| -> Vec<f32> {
            (0..n)
                .map(|i| ((i as f32 + seed) * 0.37).sin() * 0.5)
                .collect()
        };
        let t = |n: &str, r: u32, c: u32, d: Vec<f32>| (n.to_owned(), r, c, d);
        pack(
            [v, v, e, p, j, 2],
            &[
                t("lstm.0.in", v + 1, 4 * p, fill((v + 1) * 4 * p, 1.0)),
                t("lstm.0.w", 4 * p, p, fill(4 * p * p, 2.0)),
                t("lstm.1.w", 4 * p, 2 * p, fill(8 * p * p, 2.5)),
                t("lstm.1.b", 1, 4 * p, fill(4 * p, 3.0)),
                t("joint.enc.w", j, e, fill(j * e, 4.0)),
                t("joint.enc.b", 1, j, fill(j, 5.0)),
                t("joint.pred.w", j, p, fill(j * p, 6.0)),
                t("joint.pred.b", 1, j, fill(j, 7.0)),
                t("joint.out.w", v + 1, j, fill((v + 1) * j, 8.0)),
                t("joint.out.b", 1, v + 1, fill(v + 1, 9.0)),
            ],
        )
    }

    // Protects S2b: the loader accepts the converter's layout and rejects damaged packs instead
    // of decoding with misread weights.
    #[test]
    fn pack_loads_and_damage_is_rejected() {
        let good = tiny();
        let w = DecoderWeights::from_bytes(&good).unwrap();
        assert_eq!((w.spec.vocab_size, w.spec.pred_dim, w.joint_dim), (3, 2, 2));
        assert_eq!(w.provenance, r#"{"converter":"test"}"#);

        type Damage = fn(&mut Vec<u8>);
        let cases: [(&str, Damage); 6] = [
            ("bad magic", |b| b[0] = b'X'),
            ("future version", |b| b[8] = 2),
            ("truncated data", |b| b.truncate(b.len() - 40)),
            ("blank not last", |b| b[20] = 1),
            ("wrong shape", |b| b[64 + 44] = 3), // lstm.0.in cols
            ("missing tensor", |b| b[64] = b'X'),
        ];
        for (what, damage) in cases {
            let mut b = good.clone();
            damage(&mut b);
            assert!(
                DecoderWeights::from_bytes(&b).is_err(),
                "{what} was accepted"
            );
        }
    }

    // review 2026-11-28 A10: tensor dimensions from a damaged pack whose byte size
    // overflows are rejected, never wrapped into a passing length check.
    #[test]
    fn overflowing_tensor_dims_are_rejected() {
        let big = u32::MAX as usize;
        let table: Table = vec![("x".into(), big, big, 0, 16)];
        let bytes = [0u8; 64];
        let mut src: &[u8] = &bytes;
        assert!(tensor(&mut src, &table, "x", big, big).is_err());
    }
}
