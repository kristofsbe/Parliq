//! Which engine runs the daily model (04 §5.2): a dispatch on the model's `adapter_id`.
//!
//! - `coreml-nemotron-en-v2`: in-process Core ML (the default English model).
//! - `transcribe-cpp-gguf` and `ort-*`: the daily worker ([`parliq_labs::daily`]), so the
//!   agent links no optional runtime (AGENTS.md "agent stays light").
//!
//! Both sit behind the same [`EngineHandle`]: the residency loader reads the current
//! selection at every load, so a model switch is "drop the old engine, the next press or
//! prewarm loads the new one" ([`DailyEngine::switch`]).

use parliq_engine::{EngineCapabilities, PunctuationSupport, StreamingMode, VocabularySupport};

/// The in-process adapter (Core ML on macOS).
pub const IN_PROCESS: &str = "coreml-nemotron-en-v2";
/// Adapters the daily worker runs.
pub const WORKER: &[&str] = &["transcribe-cpp-gguf", "ort-nemotron-en-sherpa"];
/// Every adapter a daily engine runs (Settings › Model's "runnable").
pub const DAILY_ADAPTERS: &[&str] = &[IN_PROCESS, "transcribe-cpp-gguf", "ort-nemotron-en-sherpa"];

/// The engine capabilities a manifest declares, for the agent-side handle of a worker model.
pub fn capabilities(m: &parliq_store::models::Manifest) -> EngineCapabilities {
    let c = &m.capabilities;
    let adapter_id = DAILY_ADAPTERS
        .iter()
        .copied()
        .find(|a| *a == m.adapter_id)
        .unwrap_or("worker");
    EngineCapabilities {
        model_id: m.id.to_string(),
        model_sha256: m.root_sha256.to_string(),
        adapter_id,
        backend: match m.backend.as_str() {
            "ort" => "ort",
            "transcribe-cpp" => "transcribe-cpp",
            _ => "worker",
        },
        streaming: match c["streaming"].as_str() {
            Some("cache_aware") => StreamingMode::CacheAware,
            Some("buffered" | "native") => StreamingMode::Buffered,
            _ => StreamingMode::None,
        },
        languages: c["languages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str().map(str::to_owned))
            .collect(),
        auto_language_detect: c["auto_language_detect"].as_bool().unwrap_or(false),
        vocabulary: VocabularySupport::None,
        emits_token_confidence: c["emits_token_confidence"].as_bool().unwrap_or(false),
        emits_alternates: false,
        emits_word_timestamps: c["emits_word_timestamps"].as_bool().unwrap_or(false),
        supports_cadence_switch: false,
        concurrent_sessions: 1,
        punctuation: match c["punctuation"].as_str() {
            Some("none") => PunctuationSupport::None,
            Some("terminal") => PunctuationSupport::Terminal,
            _ => PunctuationSupport::Full,
        },
        lead_in_ms: m.audio.lead_in_ms,
    }
}

#[cfg(target_os = "macos")]
pub use mac::*;

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use parliq_core::ModelId;
    use parliq_engine::{EngineError, EngineHandle, Loader, SpeechEngine};
    use parliq_store::models::InstalledModel;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    /// The selected daily model; the loader reads it at every load.
    struct Selection {
        id: ModelId,
        /// Resolved (verified) once, then reused until the selection changes.
        installed: Option<InstalledModel>,
    }

    /// The daily engine's model selection, shared by the loader and the switch.
    #[derive(Clone)]
    pub struct DailyEngine {
        selection: Arc<Mutex<Selection>>,
        /// Extra environment for every daily worker (dev A/B knobs).
        env: Vec<(String, String)>,
    }

    impl DailyEngine {
        pub fn new(id: ModelId, installed: Option<InstalledModel>) -> Self {
            Self {
                selection: Arc::new(Mutex::new(Selection { id, installed })),
                env: Vec::new(),
            }
        }

        /// Sets an environment variable for every daily worker spawned from now on.
        pub fn set_worker_env(&mut self, key: &str, value: &str) {
            self.env.push((key.to_owned(), value.to_owned()));
        }

        pub fn current(&self) -> Option<ModelId> {
            self.selection.lock().ok().map(|s| s.id.clone())
        }

        /// The daily model changed: verifies `id`, makes the loader use it and drops the old
        /// engine (a Warm model unloads now; an Active one when its take ends). The next
        /// press or prewarm loads the new one. Returns what History registers for it.
        /// Off the release path: called when settings apply (no gesture in flight).
        pub fn switch(
            &self,
            engine: &EngineHandle,
            id: &ModelId,
        ) -> anyhow::Result<(parliq_store::ModelRef, serde_json::Value)> {
            if self.current().as_ref() == Some(id) {
                anyhow::bail!("model {id} is already the daily model");
            }
            let m = crate::installed_model(id)?;
            let out = (m.model_ref(), m.manifest_json());
            if let Ok(mut s) = self.selection.lock() {
                s.id = id.clone();
                s.installed = Some(m);
            }
            engine.model_changed()?;
            tracing::info!(model = %id, "daily model switched; the next press loads it");
            Ok(out)
        }

        /// The residency loader: builds the selected model's engine (04 §7.1, called again
        /// after every park).
        pub fn loader(&self, worker_exe: PathBuf, before_load: Box<dyn Fn() + Send>) -> Loader {
            let selection = self.selection.clone();
            let env = self.env.clone();
            Box::new(move || {
                before_load();
                let (id, m) = {
                    let mut s = selection
                        .lock()
                        .map_err(|_| EngineError::Load("model selection poisoned".into()))?;
                    if s.installed.is_none() {
                        let m = crate::installed_model(&s.id)
                            .map_err(|e| EngineError::Load(format!("no verified model: {e}")))?;
                        s.installed = Some(m);
                    }
                    let m = s
                        .installed
                        .as_ref()
                        .ok_or_else(|| EngineError::Load("no verified model".into()))?;
                    (s.id.clone(), (m.dir.clone(), m.manifest.clone()))
                };
                let (dir, manifest) = m;
                load(&id, dir, &manifest, &worker_exe, &env)
            })
        }
    }

    fn load(
        id: &ModelId,
        dir: PathBuf,
        manifest: &parliq_store::models::Manifest,
        worker_exe: &std::path::Path,
        extra_env: &[(String, String)],
    ) -> Result<Rc<dyn SpeechEngine>, EngineError> {
        let adapter = manifest.adapter_id.as_str();
        if adapter == parliq_coreml::nemotron::ADAPTER_ID {
            let e = parliq_coreml::nemotron::NemotronEngine::load(&dir, manifest.audio.lead_in_ms)?;
            e.prewarm()?;
            tracing::info!(model = %id, "engine ready (in-process Core ML)");
            return Ok(Rc::new(e));
        }
        if !WORKER.contains(&adapter) {
            return Err(EngineError::Load(format!(
                "model {id} needs adapter {adapter}, which no daily engine runs"
            )));
        }
        let e = parliq_labs::daily::DailyWorkerEngine::load(parliq_labs::daily::DailyWorkerSpec {
            exe: worker_exe.to_path_buf(),
            model: parliq_ipc::worker::VerifiedModelInput {
                model: id.clone(),
                root_sha256: manifest.root_sha256,
                adapter_id: adapter.to_owned(),
                root: dir,
            },
            caps: capabilities(manifest),
            threads: None,
            env: std::env::var("PARLIQ_WORKER_LOG")
                .map(|v| ("PARLIQ_WORKER_LOG".to_owned(), v))
                .into_iter()
                .chain(extra_env.iter().cloned())
                .collect(),
        })?;
        tracing::info!(model = %id, pid = ?e.pid(), "engine ready (daily worker)");
        Ok(Rc::new(e))
    }
}
