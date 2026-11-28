//! Which engine runs the daily model (04 §5.2): a dispatch on the model's `adapter_id`.
//!
//! - `coreml-nemotron-en-v2`: in-process Core ML (the default English model).
//! - `transcribe-cpp-gguf` and `ort-*`: the daily worker ([`parliq_labs::daily`]), so the
//!   agent links no optional runtime (AGENTS.md "agent stays light").
//!
//! Both sit behind the same [`EngineHandle`]: the residency loader reads the current
//! selection at every load, so a model switch is "drop the old engine, the next press or
//! prewarm loads the new one" ([`DailyEngine::switch`]).
//!
//! The choice is 02b `engine.daily_model` (13 §2.11 `[use]`, Labs `Make active`, ADR-110):
//! the settings hook calls [`DailyEngine::switch`] when the coordinator applies a revision,
//! which happens only with no gesture held or in flight. The take in flight finishes on its
//! model; the dev harness's `--model <id>` pins the startup model and settings don't move it.

use parliq_core::ModelId;
use parliq_engine::{EngineCapabilities, PunctuationSupport, StreamingMode, VocabularySupport};
use parliq_store::ModelRef;
use std::sync::{Arc, RwLock};

/// The in-process adapter (Core ML on macOS).
pub const IN_PROCESS: &str = "coreml-nemotron-en-v2";
/// Adapters the daily worker runs.
pub const WORKER: &[&str] = &["transcribe-cpp-gguf", "ort-nemotron-en-sherpa"];
/// Every adapter a daily engine runs (Settings › Model's "runnable").
pub const DAILY_ADAPTERS: &[&str] = &[IN_PROCESS, "transcribe-cpp-gguf", "ort-nemotron-en-sherpa"];

/// Why a model can't be the daily one in this build, or `None` when `runnable` lists its
/// adapter. One sentence, for Settings, Labs and the `SelectDailyModel` refusal.
pub fn needs(adapter: &str, runnable: &[&str]) -> Option<String> {
    if runnable.contains(&adapter) {
        return None;
    }
    Some(
        if adapter.starts_with("ort-") {
            "labs only: ONNX Runtime runs in the bench worker"
        } else {
            "no adapter for it in this build"
        }
        .to_owned(),
    )
}

/// The model the daily engine runs, as History stamps it (re-runs, recovery) and Settings
/// shows it (`in use`, the delete refusal). Set at startup and by every switch.
#[derive(Clone, Debug, Default)]
pub struct DailyCell(Arc<RwLock<Option<ModelRef>>>);

impl DailyCell {
    pub fn new(model: Option<ModelRef>) -> Self {
        Self(Arc::new(RwLock::new(model)))
    }

    pub fn get(&self) -> Option<ModelRef> {
        self.0.read().ok().and_then(|g| g.clone())
    }

    pub fn id(&self) -> Option<ModelId> {
        self.get().map(|m| m.id)
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn set(&self, model: ModelRef) {
        if let Ok(mut g) = self.0.write() {
            *g = Some(model);
        }
    }
}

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

use parliq_engine::EngineHandle;
use parliq_store::models::{InstalledModel, ModelStatus, Registry};
use std::path::PathBuf;
use std::sync::Mutex;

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
    /// Where a switched model (and a startup model not installed at launch) is found:
    /// the registry Settings › Model lists, and the copies it may migrate from.
    registry: Registry,
    seeds: Vec<PathBuf>,
    /// What History and Settings name as the daily model.
    cell: DailyCell,
    /// `--model` (dev harness): settings never move the daily model.
    pinned: bool,
    /// Extra environment for every daily worker (dev A/B knobs).
    env: Vec<(String, String)>,
}

impl DailyEngine {
    pub fn new(
        id: ModelId,
        installed: Option<InstalledModel>,
        registry: Registry,
        seeds: Vec<PathBuf>,
        cell: DailyCell,
        pinned: bool,
    ) -> Self {
        Self {
            selection: Arc::new(Mutex::new(Selection { id, installed })),
            registry,
            seeds,
            cell,
            pinned,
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

    /// A revision was applied: when `choice` (`None` = the default model) differs from
    /// the current model, checks it is installed and runnable (no hashing: the loader
    /// verifies it on the engine thread), makes the loader use it and drops the old
    /// engine (a Warm model unloads now; an Active one when its take ends). The next
    /// press or prewarm loads the new one. Returns what History registers for it, or
    /// `None` when nothing changed. Off the release path: settings apply between takes.
    pub fn switch(
        &self,
        engine: &EngineHandle,
        choice: Option<&ModelId>,
    ) -> anyhow::Result<Option<(ModelRef, serde_json::Value)>> {
        if self.pinned {
            return Ok(None);
        }
        let id = choice
            .cloned()
            .unwrap_or_else(parliq_store::models::default_model);
        if self.current().as_ref() == Some(&id) {
            return Ok(None);
        }
        anyhow::ensure!(
            matches!(self.registry.status(&id), ModelStatus::Ready { .. }),
            "model {id} isn't installed"
        );
        let m = self
            .registry
            .manifest(&id)
            .ok_or_else(|| anyhow::anyhow!("model {id} has no manifest"))?;
        if let Some(why) = needs(&m.adapter_id, DAILY_ADAPTERS) {
            anyhow::bail!("model {id}: {why}");
        }
        let model = ModelRef {
            id: id.clone(),
            sha256: m.root_sha256,
        };
        let json = serde_json::to_value(&m).unwrap_or_default();
        if let Ok(mut s) = self.selection.lock() {
            s.id = id.clone();
            s.installed = None;
        }
        engine.model_changed()?;
        self.cell.set(model.clone());
        tracing::info!(model = %id, "daily model switched; the next press loads it");
        Ok(Some((model, json)))
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use parliq_engine::{EngineError, Loader, SpeechEngine};
    use std::rc::Rc;

    impl DailyEngine {
        /// The residency loader: builds the selected model's engine (04 §7.1, called again
        /// after every park).
        pub fn loader(&self, worker_exe: PathBuf, before_load: Box<dyn Fn() + Send>) -> Loader {
            let selection = self.selection.clone();
            let (registry, seeds) = (self.registry.clone(), self.seeds.clone());
            let env = self.env.clone();
            Box::new(move || {
                before_load();
                let (id, m) = {
                    let mut s = selection
                        .lock()
                        .map_err(|_| EngineError::Load("model selection poisoned".into()))?;
                    if s.installed.is_none() {
                        let m = resolve(&registry, &seeds, &s.id)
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

    /// The verified model from `registry` (re-hashing without a current receipt), migrated
    /// from `seeds` when needed, refused when no daily engine runs its adapter.
    fn resolve(
        registry: &Registry,
        seeds: &[PathBuf],
        id: &ModelId,
    ) -> anyhow::Result<InstalledModel> {
        let m = registry.resolve(id, seeds).map_err(|e| {
            anyhow::anyhow!("{e}; run `cargo xtask model fetch` (add --dev for Parliq Dev)")
        })?;
        if let Some(why) = needs(&m.manifest.adapter_id, DAILY_ADAPTERS) {
            anyhow::bail!("model {id}: {why}");
        }
        tracing::info!(model = %m.id, dir = %m.dir.display(), rehashed = m.rehashed, "model verified");
        Ok(m)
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
            tracing::info!(model = %id, dir = %dir.display(), "engine ready (in-process Core ML)");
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
                root: dir.clone(),
            },
            caps: capabilities(manifest),
            threads: None,
            env: std::env::var("PARLIQ_WORKER_LOG")
                .map(|v| ("PARLIQ_WORKER_LOG".to_owned(), v))
                .into_iter()
                .chain(extra_env.iter().cloned())
                .collect(),
        })?;
        tracing::info!(model = %id, dir = %dir.display(), pid = ?e.pid(), "engine ready (daily worker)");
        Ok(Rc::new(e))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use parliq_engine::{Dwell, EngineError, ResidentOptions};

    /// A GGUF file with `arch`, imported into `reg`.
    fn import(reg: &Registry, dir: &std::path::Path, name: &str, arch: &str) -> ModelRef {
        let mut b = b"GGUF".to_vec();
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&2u64.to_le_bytes());
        let s = |b: &mut Vec<u8>, v: &str| {
            b.extend_from_slice(&(v.len() as u64).to_le_bytes());
            b.extend_from_slice(v.as_bytes());
        };
        for (k, v) in [("general.architecture", arch), ("general.name", name)] {
            s(&mut b, k);
            b.extend_from_slice(&8u32.to_le_bytes());
            s(&mut b, v);
        }
        let f = dir.join(format!("{name}.gguf"));
        std::fs::write(&f, b).unwrap();
        reg.import_gguf_file(&f).unwrap().model_ref()
    }

    // ADR-110 (choose the daily model): a revision switches only to an installed model a
    // daily engine runs (GGUF included), `None` means the default, a refused or repeated
    // choice keeps the current model, `--model` pins it, and History's cell follows.
    #[test]
    fn switch_rules() {
        let dir = std::env::temp_dir().join(format!("parliq-daily-switch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let reg = Registry::with_catalog(&dir, Vec::new());
        let whisper = import(&reg, &dir, "w", "whisper");
        let parakeet = import(&reg, &dir, "p", "parakeet");
        let engine = EngineHandle::spawn_resident(
            Box::new(|| Err(EngineError::Load("test".into()))),
            ResidentOptions {
                queue: 8,
                dwell: Dwell::DEFAULT,
                thread_init: None,
            },
        )
        .unwrap();
        let startup = parliq_store::models::default_model();
        let cell = DailyCell::default();
        let daily = |pinned| {
            DailyEngine::new(
                startup.clone(),
                None,
                reg.clone(),
                Vec::new(),
                cell.clone(),
                pinned,
            )
        };
        let d = daily(false);
        // No choice is the default, which is current: nothing moves.
        assert!(d.switch(&engine, None).unwrap().is_none());
        let got = d.switch(&engine, Some(&whisper.id)).unwrap().unwrap();
        assert_eq!(got.0, whisper);
        assert_eq!(cell.get(), Some(whisper.clone()));
        assert_eq!(d.current(), Some(whisper.id.clone()));
        assert!(d.switch(&engine, Some(&whisper.id)).unwrap().is_none());
        assert!(d.switch(&engine, Some(&parakeet.id)).unwrap().is_some());
        // Back to the default, which this registry doesn't hold: refused, kept.
        assert!(d.switch(&engine, None).is_err());
        // Not installed (deleted behind its back): refused, kept.
        let gone = ModelId::new("custom-0000000000000000").unwrap();
        assert!(d.switch(&engine, Some(&gone)).is_err());
        assert_eq!(cell.id(), Some(parakeet.id.clone()));
        assert_eq!(d.current(), Some(parakeet.id.clone()));
        // `--model` pins the startup model.
        let p = daily(true);
        assert!(p.switch(&engine, Some(&whisper.id)).unwrap().is_none());
        assert_eq!(p.current(), Some(startup));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
