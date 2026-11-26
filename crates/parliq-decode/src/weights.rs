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
//! 28  u32      pred_dim (LSTM hidden = embedding width = predictor output)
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
//! Tensors (row-major): `embed` [vocab+1, pred]; per layer `lstm.<l>.w` [4·pred, 2·pred] =
//! `[W_ih | W_hh]` with PyTorch gate order i, f, g, o and `lstm.<l>.b` [1, 4·pred] = `b_ih + b_hh`;
//! `joint.enc.{w,b}` [joint, enc]; `joint.pred.{w,b}` [joint, pred]; `joint.out.{w,b}` [vocab+1, joint].

use crate::{DecodeError, DecoderSpec};
use std::path::Path;

const MAGIC: &[u8; 8] = b"PQDECBIN";
const VERSION: u32 = 1;
const DTYPE_F32: u32 = 1;
const ACT_RELU: u32 = 1;
const HEADER: usize = 64;
const ENTRY: usize = 64;

/// One LSTM layer: `w` is `[4·hidden, in + hidden]`, `b` is `[4·hidden]`.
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
    /// `[vocab + 1, pred_dim]`; the blank row is zero (NeMo `blank_as_pad`).
    pub embed: Vec<f32>,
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

impl DecoderWeights {
    pub fn load(path: &Path) -> Result<Self, DecodeError> {
        let bytes = std::fs::read(path).map_err(|e| err(format!("{}: {e}", path.display())))?;
        Self::from_bytes(&bytes)
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, DecodeError> {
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
        let provenance = b
            .get(meta_off..meta_off.saturating_add(meta_len))
            .and_then(|s| std::str::from_utf8(s).ok())
            .ok_or_else(|| err("provenance out of bounds"))?
            .to_owned();

        let mut table = Vec::with_capacity(count);
        for i in 0..count {
            let e = HEADER + ENTRY * i;
            let raw = b
                .get(e..e + 40)
                .ok_or_else(|| err("truncated tensor table"))?;
            let name = std::str::from_utf8(raw)
                .map_err(|_| err("tensor name is not ASCII"))?
                .trim_end_matches('\0')
                .to_owned();
            let rows = u32_at(b, e + 40)? as usize;
            let cols = u32_at(b, e + 44)? as usize;
            let off = u64_at(b, e + 48)?;
            let len = u64_at(b, e + 56)?;
            table.push((name, rows, cols, off, len));
        }
        let take = |name: &str, rows: usize, cols: usize| -> Result<Vec<f32>, DecodeError> {
            let (_, r, c, off, len) = table
                .iter()
                .find(|t| t.0 == name)
                .ok_or_else(|| err(format!("missing tensor `{name}`")))?;
            if (*r, *c) != (rows, cols) || *len != rows * cols * 4 {
                return Err(err(format!(
                    "`{name}` is [{r}, {c}] ({len} bytes), expected [{rows}, {cols}]"
                )));
            }
            let raw = b
                .get(*off..off.saturating_add(*len))
                .ok_or_else(|| err(format!("`{name}` out of bounds")))?;
            Ok(raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|q| f32::from_le_bytes(*q))
                .collect())
        };

        let embed = take("embed", vocab + 1, pred)?;
        if embed[vocab * pred..].iter().any(|&x| x != 0.0) {
            return Err(err("blank embedding row is not zero"));
        }
        let lstm = (0..layers)
            .map(|l| {
                Ok(LstmLayer {
                    w: take(&format!("lstm.{l}.w"), 4 * pred, 2 * pred)?,
                    b: take(&format!("lstm.{l}.b"), 1, 4 * pred)?,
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
            embed,
            lstm,
            enc_w: take("joint.enc.w", joint, enc)?,
            enc_b: take("joint.enc.b", 1, joint)?,
            pred_w: take("joint.pred.w", joint, pred)?,
            pred_b: take("joint.pred.b", 1, joint)?,
            out_w: take("joint.out.w", vocab + 1, joint)?,
            out_b: take("joint.out.b", 1, vocab + 1)?,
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

    /// A tiny valid network (vocab 3 + blank, enc 3, pred 2, joint 2, 1 layer) with
    /// deterministic weights.
    pub(crate) fn tiny() -> Vec<u8> {
        let (v, e, p, j) = (3u32, 3u32, 2u32, 2u32);
        let fill = |n: u32, seed: f32| -> Vec<f32> {
            (0..n)
                .map(|i| ((i as f32 + seed) * 0.37).sin() * 0.5)
                .collect()
        };
        let mut embed = fill((v + 1) * p, 1.0);
        for x in &mut embed[(v * p) as usize..] {
            *x = 0.0;
        }
        let t = |n: &str, r: u32, c: u32, d: Vec<f32>| (n.to_owned(), r, c, d);
        pack(
            [v, v, e, p, j, 1],
            &[
                t("embed", v + 1, p, embed),
                t("lstm.0.w", 4 * p, 2 * p, fill(8 * p * p, 2.0)),
                t("lstm.0.b", 1, 4 * p, fill(4 * p, 3.0)),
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
            ("wrong shape", |b| b[64 + 44] = 3), // embed cols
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
        // A non-zero blank embedding breaks the blank-prime == zero-input start.
        let mut b = good.clone();
        let w0 = DecoderWeights::from_bytes(&good).unwrap();
        let off = u64_at(&good, 64 + 48).unwrap() + w0.spec.vocab_size * w0.spec.pred_dim * 4;
        b[off..off + 4].copy_from_slice(&1.0f32.to_le_bytes());
        assert!(DecoderWeights::from_bytes(&b).is_err());
    }
}
