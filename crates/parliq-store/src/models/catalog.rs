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
];

/// `source.export_repo` of a model converted on the developer's machine (tools/convert):
/// no download URL, installed with `cargo xtask model import` (04 §6.3).
pub const LOCAL_EXPORT: &str = "parliq-local-convert";

/// Adapters some build implements (AC-15.5): imports for other adapters are refused.
pub const KNOWN_ADAPTERS: &[&str] = &[
    "coreml-nemotron-en-v2",
    "ort-nemotron-en-sherpa",
    super::gguf::ADAPTER_ID,
];

/// Every compiled-in manifest (the GGUF list from `catalog_gguf.rs` after these). A
/// malformed one is a build bug, caught by the tests.
pub fn all() -> impl Iterator<Item = Manifest> {
    MANIFESTS
        .iter()
        .chain(super::catalog_gguf::MANIFESTS)
        .filter_map(|t| Manifest::parse(t).ok())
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
        let texts: Vec<&str> = MANIFESTS
            .iter()
            .chain(super::super::catalog_gguf::MANIFESTS)
            .copied()
            .collect();
        assert_eq!(all().count(), texts.len());
        let mut ids: Vec<String> = all().map(|m| m.id.to_string()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), texts.len(), "catalog ids are unique");
        for t in texts {
            let m = Manifest::parse(t).unwrap();
            assert!(KNOWN_ADAPTERS.contains(&m.adapter_id.as_str()), "{}", m.id);
            let local = m.source.export_repo.as_deref() == Some(LOCAL_EXPORT);
            assert_eq!(m.download.is_some(), !local, "{}", m.id);
            if m.adapter_id == super::super::gguf::ADAPTER_ID {
                // ADR-111: every GGUF entry meets the transcribe.cpp contract and names the
                // source of its license and figures.
                super::super::gguf::validate(&m).unwrap_or_else(|e| panic!("{}: {e}", m.id));
                assert!(m.card.as_ref().is_some_and(|c| c.source_url.is_some()));
                assert!(!m.license.upstream.trim().is_empty());
            }
        }
        let d = get(&default_model()).unwrap();
        assert_eq!(d.audio.lead_in_ms, 160);
        // Onboarding fetches the default (13 §2.10), so it must have pinned URLs.
        assert!(d.download.is_some());
    }
}
