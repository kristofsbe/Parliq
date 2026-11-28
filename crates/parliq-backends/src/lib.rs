//! Backend factories for `parliq-worker` (04 §5): each optional runtime sits behind a cargo
//! feature, and [`load`] builds an engine for an adapter id from a verified model root.
//!
//! [`synthetic`] is always present: a dependency-free stand-in that sleeps through each
//! backend call, so the worker's pause, hard-stop and credit handling can be exercised
//! (and timed) without a model or a native runtime.

#[cfg(feature = "backend-transcribe-cpp")]
pub mod gguf;
pub mod synthetic;

use parliq_engine::{EngineError, SpeechEngine};
use std::path::Path;
use std::rc::Rc;

/// Engine options the worker passes through from its `WorkerConfig`.
#[derive(Clone, Debug, Default)]
pub struct BackendOptions {
    pub engine_threads: Option<usize>,
}

/// Adapter ids this build can load.
pub fn adapters() -> Vec<&'static str> {
    #[allow(unused_mut)]
    let mut v = vec![synthetic::ADAPTER_ID];
    #[cfg(feature = "backend-ort")]
    v.push(parliq_ort::ADAPTER_ID);
    #[cfg(feature = "backend-transcribe-cpp")]
    v.push(gguf::ADAPTER_ID);
    #[cfg(all(feature = "backend-coreml", target_os = "macos"))]
    v.push(parliq_coreml::nemotron::ADAPTER_ID);
    v
}

/// The backend label recorded with bench attempts (09 `bench_attempts.backend`).
pub fn backend_of(adapter_id: &str) -> Option<&'static str> {
    match adapter_id {
        synthetic::ADAPTER_ID => Some("synthetic"),
        #[cfg(feature = "backend-ort")]
        parliq_ort::ADAPTER_ID => Some("ort"),
        #[cfg(feature = "backend-transcribe-cpp")]
        gguf::ADAPTER_ID => Some(gguf::BACKEND),
        #[cfg(all(feature = "backend-coreml", target_os = "macos"))]
        parliq_coreml::nemotron::ADAPTER_ID => Some("coreml-ane"),
        _ => None,
    }
}

/// Loads `adapter_id` from `root` (already verified by the registry).
pub fn load(
    adapter_id: &str,
    root: &Path,
    opts: &BackendOptions,
) -> Result<Rc<dyn SpeechEngine>, EngineError> {
    match adapter_id {
        synthetic::ADAPTER_ID => Ok(Rc::new(synthetic::SyntheticEngine::load(root)?)),
        #[cfg(feature = "backend-ort")]
        parliq_ort::ADAPTER_ID => Ok(Rc::new(parliq_ort::OrtNemotronEngine::load(
            root,
            &parliq_ort::OrtOptions {
                encoder_threads: opts.engine_threads,
                ..Default::default()
            },
        )?)),
        // Batch models decode pause-delimited segments (ADR-109) on every path.
        #[cfg(feature = "backend-transcribe-cpp")]
        gguf::ADAPTER_ID => {
            let d = gguf::GgufDecoder::load(root, opts.engine_threads)?;
            // Dev A/B only: `PARLIQ_PAUSE_SEGMENTATION=off` decodes whole takes at key-up.
            Ok(Rc::new(
                if std::env::var("PARLIQ_PAUSE_SEGMENTATION").as_deref() == Ok("off") {
                    tracing::info!("pause segmentation off: whole-take decode");
                    parliq_engine::SegmentedEngine::whole_take(d)
                } else {
                    parliq_engine::SegmentedEngine::new(d)
                },
            ))
        }
        #[cfg(all(feature = "backend-coreml", target_os = "macos"))]
        parliq_coreml::nemotron::ADAPTER_ID => Ok(Rc::new(
            parliq_coreml::nemotron::NemotronEngine::load(root, manifest_lead_in(root)?)?,
        )),
        other => {
            let _ = opts;
            Err(EngineError::Load(format!(
                "adapter {other} is not in this build ({:?})",
                adapters()
            )))
        }
    }
}

/// `audio.lead_in_ms` from the verified root's `manifest.json` (04: the manifest's
/// deterministic lead-in, the same the agent passes on every path).
#[cfg(all(feature = "backend-coreml", target_os = "macos"))]
fn manifest_lead_in(root: &Path) -> Result<u32, EngineError> {
    let text = std::fs::read_to_string(root.join("manifest.json"))
        .map_err(|e| EngineError::Load(format!("manifest.json: {e}")))?;
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| EngineError::Load(format!("manifest.json: {e}")))?;
    v["audio"]["lead_in_ms"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| EngineError::Load("manifest.json lacks audio.lead_in_ms".into()))
}

/// A short description of the runtime behind `adapter_id`, for scorecards.
pub fn runtime_info(adapter_id: &str) -> String {
    match adapter_id {
        #[cfg(feature = "backend-ort")]
        parliq_ort::ADAPTER_ID => parliq_ort::runtime_version(),
        #[cfg(feature = "backend-transcribe-cpp")]
        gguf::ADAPTER_ID => format!("transcribe.cpp {}", transcribe_cpp::version()),
        #[cfg(all(feature = "backend-coreml", target_os = "macos"))]
        parliq_coreml::nemotron::ADAPTER_ID => {
            "Core ML (ANE encoder, Core ML split decoder)".into()
        }
        _ => String::new(),
    }
}
