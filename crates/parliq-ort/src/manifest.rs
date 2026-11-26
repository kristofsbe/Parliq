//! The parts of a registry `manifest.json` (04 §6.2) this adapter reads and validates.
//!
//! The registry (`parliq_store::models`) checks paths, digests and the root SHA-256; the
//! sections it keeps verbatim (`audio`, `decoder_config`) are the adapter's to validate,
//! so they are parsed here, without a dependency on the store.

use crate::load_err;
use parliq_engine::EngineError;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
pub struct ManifestView {
    pub id: String,
    pub adapter_id: String,
    pub backend: String,
    pub root_sha256: String,
    pub audio: AudioView,
    pub decoder_config: DecoderView,
    pub artifacts: Vec<ArtifactView>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AudioView {
    pub sample_rate: u32,
    pub n_mels: usize,
    pub n_fft: usize,
    pub win_length: usize,
    pub hop_length: usize,
    pub preemph: f64,
    pub log_guard: f64,
    pub feature_norm: String,
    pub pre_encode_cache_frames: usize,
    pub lead_in_ms: u32,
    /// Least synthetic silence appended at `finalize` (05 §5.2).
    #[serde(default)]
    pub trailing_silence_ms: u32,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DecoderView {
    pub kind: String,
    pub vocab_size: usize,
    pub blank_idx: usize,
    #[serde(default)]
    pub duration_bins: Vec<u8>,
    pub decoder_layers: usize,
    pub decoder_hidden: usize,
    pub encoder_dim: usize,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ArtifactView {
    pub role: String,
    pub path: String,
}

/// The adapter's graph and vocabulary files, resolved under the model root.
#[derive(Clone, Debug)]
pub struct ModelFiles {
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub joint: PathBuf,
    pub vocab: PathBuf,
}

impl ManifestView {
    pub fn read(dir: &Path) -> Result<Self, EngineError> {
        let text = std::fs::read_to_string(dir.join("manifest.json"))
            .map_err(|e| EngineError::Load(format!("{}/manifest.json: {e}", dir.display())))?;
        serde_json::from_str(&text).map_err(|e| EngineError::Load(format!("manifest.json: {e}")))
    }

    /// The single artifact with `role`.
    fn one(&self, dir: &Path, role: &str) -> Result<PathBuf, EngineError> {
        let mut it = self.artifacts.iter().filter(|a| a.role == role);
        match (it.next(), it.next()) {
            (Some(a), None) => Ok(dir.join(&a.path)),
            _ => Err(EngineError::Load(format!(
                "manifest needs exactly one `{role}` artifact"
            ))),
        }
    }

    pub fn files(&self, dir: &Path) -> Result<ModelFiles, EngineError> {
        Ok(ModelFiles {
            encoder: self.one(dir, "encoder")?,
            decoder: self.one(dir, "decoder")?,
            joint: self.one(dir, "joint")?,
            vocab: self.one(dir, "vocab")?,
        })
    }

    /// Checks the front-end settings against what `parliq_audio::mel` computes.
    pub fn check_audio(&self, mel: &parliq_audio::mel::MelConfig) -> Result<(), EngineError> {
        let a = &self.audio;
        let same = a.sample_rate == mel.sample_rate
            && a.n_mels == mel.n_mels
            && a.n_fft == mel.n_fft
            && a.win_length == mel.win_length
            && a.hop_length == mel.hop
            && (a.preemph - mel.preemph).abs() < 1e-9
            && (a.log_guard - mel.log_guard).abs() < 1e-12
            && a.feature_norm == "none";
        if same {
            Ok(())
        } else {
            Err(load_err(format!(
                "manifest front end {a:?} is not the NeMo 128-bin mel this adapter computes"
            )))
        }
    }
}

/// `tokens.txt` (sherpa-onnx): one `<piece> <id>` per line, ids dense from 0, blank last.
pub fn parse_tokens(text: &str, vocab_size: usize) -> Result<Vec<String>, EngineError> {
    let mut pieces = vec![None; vocab_size];
    for (n, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let (piece, id) = line
            .rsplit_once(' ')
            .ok_or_else(|| load_err(format!("tokens.txt line {}: no id", n + 1)))?;
        let id: usize = id
            .trim()
            .parse()
            .map_err(|_| load_err(format!("tokens.txt line {}: bad id", n + 1)))?;
        if id == vocab_size {
            continue; // the blank, `<blk>`
        }
        let slot = pieces
            .get_mut(id)
            .ok_or_else(|| load_err(format!("tokens.txt: id {id} past vocab {vocab_size}")))?;
        *slot = Some(piece.to_owned());
    }
    pieces
        .into_iter()
        .enumerate()
        .map(|(i, p)| p.ok_or_else(|| load_err(format!("tokens.txt: missing id {i}"))))
        .collect()
}
