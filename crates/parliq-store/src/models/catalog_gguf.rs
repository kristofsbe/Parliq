//! The GGUF models of Hex's general-purpose list (anomalyco/hex@4c07a74,
//! `src/transcription/definitions.rs` and `artifacts.rs`), pinned to the same Hugging Face
//! commits, files, sizes and SHA-256s (checked against the Hugging Face API on 2026-11-27).
//! All run through the transcribe.cpp adapter ([`super::gguf::ADAPTER_ID`]); Apple Speech is
//! left out. Each manifest's `card` records its license and published figures with their
//! source. Order: the order Settings › Model lists them in.

pub(super) const MANIFESTS: &[&str] = &[
    include_str!("../../catalog/parakeet-unified-en-q8.json"),
    include_str!("../../catalog/parakeet-v2-q8.json"),
    include_str!("../../catalog/parakeet-v3-q8.json"),
    include_str!("../../catalog/parakeet-ultra-q8.json"),
    include_str!("../../catalog/orukeet-q8.json"),
    include_str!("../../catalog/fluid-speech-pro-q8.json"),
    include_str!("../../catalog/underdog-bark-3-pro-q8.json"),
    include_str!("../../catalog/underdog-bark-3-clean-q8.json"),
    include_str!("../../catalog/nemotron-3.5-asr-q8.json"),
    include_str!("../../catalog/whisper-large-v3-turbo-q8.json"),
    include_str!("../../catalog/cohere-transcribe-q8.json"),
    include_str!("../../catalog/qwen3-asr-0.6b-q8.json"),
    include_str!("../../catalog/sensevoice-small-q8.json"),
    include_str!("../../catalog/granite-speech-5-q8.json"),
    include_str!("../../catalog/gigaam-v3-q8.json"),
    include_str!("../../catalog/nb-whisper-medium-q5.json"),
    include_str!("../../catalog/kb-whisper-medium-q5.json"),
    include_str!("../../catalog/ivrit-whisper-large-v3-turbo-q8.json"),
    include_str!("../../catalog/qwencleo-asr-1.7b-q8.json"),
];
