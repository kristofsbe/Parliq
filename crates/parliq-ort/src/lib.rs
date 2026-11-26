//! ONNX Runtime engine backend (04 §5).
//!
//! ORT executes only the encoder, prediction-network and joint graphs; the mel front end
//! (`parliq_audio::mel`), the tokenizer and the greedy transducer loop (`parliq_decode`)
//! are the same Rust code the Core ML engine uses. On macOS this crate links into
//! `parliq-worker` only (Labs, behind `backend-ort`); on Windows/Linux it becomes the
//! agent's daily engine (M7/M8).
//!
//! The first adapter is [`ADAPTER_ID`]: the sherpa-onnx export of Nemotron Speech
//! Streaming EN 0.6B at 1120 ms, the same model the macOS agent runs on Core ML.

mod manifest;
mod nemotron;
mod runner;

pub use manifest::{ManifestView, ModelFiles};
pub use nemotron::{ADAPTER_ID, OrtNemotronEngine, OrtNemotronSession};
pub use runner::OrtStepRunner;

use parliq_engine::EngineError;
use std::sync::OnceLock;

/// How ORT sessions are built.
#[derive(Clone, Debug, Default)]
pub struct OrtOptions {
    /// Intra-op threads for the encoder; `None` lets ORT pick (one per physical core).
    /// The predictor and joint always run on one thread: they are tiny, and a pool's
    /// wake-up costs more than they do.
    pub encoder_threads: Option<usize>,
    /// Skip ORT's weight prepacking. On desk-1 (INT8 Nemotron, CPU EP) prepacking costs
    /// ~440 MiB of resident memory (1.19 GiB vs 0.75 GiB peak) and buys ~20% encoder
    /// speed; speed outranks footprint, so it stays on by default (ADR in 15).
    pub no_prepacking: bool,
}

static ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();

/// The process-wide ORT environment (ORT allows one per process), with telemetry off
/// (AGENTS.md privacy rule: no telemetry; Microsoft builds enable it by default).
pub fn environment() -> Result<&'static ort::environment::Environment, EngineError> {
    ENV.get_or_init(|| {
        ort::init()
            .with_name("parliq")
            .with_telemetry(false)
            .build()
            .map_err(|e| e.to_string())
    })
    .as_ref()
    .map_err(|e| EngineError::Load(format!("ONNX Runtime environment: {e}")))
}

/// The ONNX Runtime build this binary links and the execution provider, for scorecards.
pub fn runtime_version() -> String {
    // "ORT Build Info: git-branch=rel-1.31.0, git-commit-id=402979a, …"
    let info = ort::info();
    let field = |k: &str| {
        info.split(", ")
            .find_map(|f| f.split_once(k).map(|(_, v)| v.to_owned()))
    };
    match (field("git-branch=rel-"), field("git-commit-id=")) {
        (Some(v), Some(c)) => format!("ONNX Runtime {v} ({c}), CPU EP"),
        _ => format!("{info}, CPU EP"),
    }
}

pub(crate) fn load_err(e: impl std::fmt::Display) -> EngineError {
    EngineError::Load(e.to_string())
}

pub(crate) fn infer_err(e: impl std::fmt::Display) -> EngineError {
    EngineError::Inference(e.to_string())
}
