//! Compiled-in catalog manifests: the pinned digests downloads and migrations are
//! checked against (04 §6.3). Bumping a pin is a code change.

use super::manifest::Manifest;
use parliq_core::ModelId;

/// The default English engine's model (04 §1.4, S1): FluidInference's `encoder-v2`
/// 1120 ms export, decoded with the split Core ML predictor and joint (ADR-044).
pub const DEFAULT_MODEL: &str = "nemotron-en-v2-1120ms";

const MANIFESTS: &[&str] = &[
    include_str!("../../catalog/nemotron-en-v2-1120ms.json"),
    // The same model through ONNX Runtime: the worker's Labs backend on macOS and the
    // Windows/Linux daily engine candidate (M5, M7 P1).
    include_str!("../../catalog/nemotron-en-ort-1120ms-int8.json"),
    // The same export unquantized: the CUDA EP candidate on Linux (M8), because the INT8
    // graph's quantize/integer-matmul nodes stay on the CPU under CUDA (ADR-0XX).
    include_str!("../../catalog/nemotron-en-ort-1120ms-fp32.json"),
];

/// Adapters some build implements (AC-15.5): imports for other adapters are refused.
pub const KNOWN_ADAPTERS: &[&str] = &["coreml-nemotron-en-v2", "ort-nemotron-en-sherpa"];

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

    // AC-18.2: every compiled-in pin set parses, validates and is downloadable over HTTPS.
    #[test]
    fn catalog_is_valid() {
        assert_eq!(all().count(), MANIFESTS.len());
        for t in MANIFESTS {
            let m = Manifest::parse(t).unwrap();
            assert!(KNOWN_ADAPTERS.contains(&m.adapter_id.as_str()), "{}", m.id);
            assert!(m.download.is_some(), "{}", m.id);
        }
        let d = get(&default_model()).unwrap();
        assert_eq!(d.audio.lead_in_ms, 160);
    }
}
