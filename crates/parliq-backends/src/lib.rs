//! Backend factories for `parliq-worker` (04 §5): each optional runtime sits behind a cargo
//! feature, and [`load`] builds an engine for an adapter id from a verified model root.
//!
//! [`synthetic`] is always present: a dependency-free stand-in that sleeps through each
//! backend call, so the worker's pause, hard-stop and credit handling can be exercised
//! (and timed) without a model or a native runtime.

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
    v
}

/// The backend label recorded with bench attempts (09 `bench_attempts.backend`).
pub fn backend_of(adapter_id: &str) -> Option<&'static str> {
    match adapter_id {
        synthetic::ADAPTER_ID => Some("synthetic"),
        #[cfg(feature = "backend-ort")]
        parliq_ort::ADAPTER_ID => Some("ort"),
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
                no_prepacking: false,
            },
        )?)),
        other => {
            let _ = opts;
            Err(EngineError::Load(format!(
                "adapter {other} is not in this build ({:?})",
                adapters()
            )))
        }
    }
}

/// A short description of the runtime behind `adapter_id`, for scorecards.
pub fn runtime_info(adapter_id: &str) -> String {
    match adapter_id {
        #[cfg(feature = "backend-ort")]
        parliq_ort::ADAPTER_ID => parliq_ort::runtime_version(),
        _ => String::new(),
    }
}
