//! Compiled-in catalog manifests: the pinned digests downloads and migrations are
//! checked against (04 §6.3). Bumping a pin is a code change.

use super::manifest::Manifest;
use parliq_core::ModelId;

/// The default English engine's model (04 §1.4, S1): FluidInference's `encoder-v2`
/// 1120 ms export, decoded with the split Core ML predictor and joint (ADR-044).
pub const DEFAULT_MODEL: &str = "nemotron-en-v2-1120ms";

const MANIFESTS: &[&str] = &[
    include_str!("../../catalog/nemotron-en-v2-1120ms.json"),
    // Not listed: the palettized `nemotron-en-v2-1120ms-lut46` (ADR-104, deferred). The owner
    // uses downloadable models only for now; its pinned manifest is kept in tools/convert/.
    // The same model through ONNX Runtime: the worker's Labs backend on macOS and the
    // Windows/Linux daily engine candidate (M5, M7 P1).
    include_str!("../../catalog/nemotron-en-ort-1120ms-int8.json"),
    // The same export unquantized: the CUDA EP candidate on Linux (M8), because the INT8
    // graph's quantize/integer-matmul nodes stay on the CPU under CUDA (ADR-094).
    include_str!("../../catalog/nemotron-en-ort-1120ms-fp32.json"),
    // transcribe.cpp GGUF models (04 §6.2 "GGUF models"): one file each, pinned like Hex's
    // `src/transcription/artifacts.rs` at 4c07a74. On macOS they run in the daily worker.
    include_str!("../../catalog/parakeet-v3-gguf-q8.json"),
    include_str!("../../catalog/whisper-large-v3-turbo-gguf-q8.json"),
    include_str!("../../catalog/qwen3-asr-0.6b-gguf-q8.json"),
];

/// `source.export_repo` of a model converted on the developer's machine (tools/convert):
/// no download URL, installed with `cargo xtask model import` (04 §6.3).
pub const LOCAL_EXPORT: &str = "parliq-local-convert";

/// Adapters some build implements (AC-15.5): imports for other adapters are refused.
pub const KNOWN_ADAPTERS: &[&str] = &[
    "coreml-nemotron-en-v2",
    "ort-nemotron-en-sherpa",
    "transcribe-cpp-gguf",
];

/// Every compiled-in manifest. A malformed one is a build bug, caught by the tests.
pub fn all() -> impl Iterator<Item = Manifest> {
    MANIFESTS.iter().filter_map(|t| Manifest::parse(t).ok())
}

pub fn get(id: &ModelId) -> Option<Manifest> {
    all().find(|m| &m.id == id)
}

pub fn default_model() -> ModelId {
    // Infallible: DEFAULT_MODEL is a valid slug (tested).
    ModelId::new(DEFAULT_MODEL).unwrap_or_else(|_| unreachable!())
}

#[cfg(test)]
mod tests {
    use super::*;

    // AC-18.2: every compiled-in pin set parses and validates, and every published export is
    // downloadable over HTTPS (a local conversion is installed with `model import`, ADR-104).
    #[test]
    fn catalog_is_valid() {
        assert_eq!(all().count(), MANIFESTS.len());
        for t in MANIFESTS {
            let m = Manifest::parse(t).unwrap();
            assert!(KNOWN_ADAPTERS.contains(&m.adapter_id.as_str()), "{}", m.id);
            let local = m.source.export_repo.as_deref() == Some(LOCAL_EXPORT);
            assert_eq!(m.download.is_some(), !local, "{}", m.id);
        }
        let d = get(&default_model()).unwrap();
        assert_eq!(d.audio.lead_in_ms, 160);
        // Onboarding fetches the default (13 §2.10), so it must have pinned URLs.
        assert!(d.download.is_some());
    }
}
