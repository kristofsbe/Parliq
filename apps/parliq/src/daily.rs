//! The daily model: which installed model dictation runs (02b `engine.daily_model`,
//! 13 §2.11 `[use]`, ADR-0XX "choose the daily model"). Portable.
//!
//! Settings › Model's `[use]` and Labs' `Make active` save a settings revision; the
//! coordinator applies it only when no take is active or in flight and then calls
//! [`Switcher::on_settings`] on its own thread. A different model (or, for a model that
//! takes a language hint, a different `engine.language`) gives the engine a new loader
//! through [`EngineHandle::replace_loader`], posted in order with `begin`: the take in
//! flight finishes on its model, the old one is dropped after it, and the next press or
//! prewarm loads the new one. Nothing here verifies files: the loader does that on the
//! engine thread when it loads, as at startup.
//!
//! The executable decides which adapters its daily engine runs ([`MakeLoader`]); the
//! dev harness's `--model <id>` pins the startup model and settings don't move it.

use parliq_core::ModelId;
use parliq_core::settings::SettingsV1;
use parliq_engine::{EngineHandle, Loader};
use parliq_store::ModelRef;
use parliq_store::models::{Manifest, ModelStatus, Registry, gguf};
use std::sync::{Arc, RwLock};

/// The model History stamps on what the daily engine transcribes (re-runs, recovery),
/// shared with Settings (`in use`, the delete refusal). Updated by the switcher.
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

    fn set(&self, model: ModelRef) {
        if let Ok(mut g) = self.0.write() {
            *g = Some(model);
        }
    }
}

/// What a loader is built from: the registry id (the loader opens and verifies it when it
/// loads), its manifest, and the language the settings choose for it.
pub struct LoadSpec {
    pub id: ModelId,
    pub manifest: Manifest,
    /// `None` = auto. Core ML models take no hint; the transcribe.cpp loader reads it.
    #[allow(dead_code)]
    pub language: Option<String>,
}

/// Builds an engine loader for a model, or `None` when this agent's daily engine has no
/// adapter for it (the caller's [`needs`] explains why).
pub type MakeLoader = Box<dyn Fn(LoadSpec) -> Option<Loader> + Send>;

static RUNNABLE: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();

/// The executable names the adapters its daily engine runs, once at startup.
pub fn set_runnable(adapters: Vec<&'static str>) {
    let _ = RUNNABLE.set(adapters);
}

/// The adapters this agent's daily engine runs (empty before [`set_runnable`]).
pub fn runnable() -> &'static [&'static str] {
    RUNNABLE.get().map_or(&[], Vec::as_slice)
}

/// Why a model can't be the daily one in this build, or `None` when `runnable` lists its
/// adapter. One sentence, for Settings and the refusal.
pub fn needs(adapter: &str, runnable: &[&str]) -> Option<String> {
    if runnable.contains(&adapter) {
        return None;
    }
    Some(
        if adapter == gguf::ADAPTER_ID {
            "needs the transcribe.cpp engine (not in this build yet)"
        } else if adapter.starts_with("ort-") {
            "labs only: ONNX Runtime runs in the bench worker"
        } else {
            "no adapter for it in this build"
        }
        .to_owned(),
    )
}

/// Chooses and switches the daily model as settings revisions are applied.
pub struct Switcher {
    registry: Registry,
    runnable: Vec<&'static str>,
    make_loader: MakeLoader,
    engine: EngineHandle,
    cell: DailyCell,
    /// The model (and language, when it takes one) the engine's loader runs.
    current: (ModelId, Option<String>),
    /// `--model` (dev harness): settings never move the daily model.
    pinned: bool,
}

impl Switcher {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        registry: Registry,
        runnable: Vec<&'static str>,
        make_loader: MakeLoader,
        engine: EngineHandle,
        cell: DailyCell,
        startup: ModelId,
        pinned: bool,
    ) -> Self {
        Self {
            registry,
            runnable,
            make_loader,
            engine,
            cell,
            current: (startup, None),
            pinned,
        }
    }

    /// Called by the coordinator when it applies a revision (no take in flight). Returns
    /// the new model's History identity and manifest when it switched.
    pub fn on_settings(&mut self, s: &SettingsV1) -> Option<(ModelRef, serde_json::Value)> {
        if self.pinned {
            return None;
        }
        let want = s
            .engine
            .daily_model
            .as_ref()
            .map(|c| c.id.clone())
            .unwrap_or_else(parliq_store::models::default_model);
        let manifest = match self.check(&want) {
            Ok(m) => m,
            Err(why) => {
                if want != self.current.0 {
                    tracing::warn!(model = %want, why, kept = %self.current.0, "daily model not switched");
                }
                return None;
            }
        };
        // A language only matters to a model that takes a hint.
        let language = manifest.caps().language_for(s.engine.language.as_deref());
        let next = (want.clone(), language.clone());
        if next == self.current {
            return None;
        }
        let model = ModelRef {
            id: want.clone(),
            sha256: manifest.root_sha256,
        };
        let json = serde_json::to_value(&manifest).unwrap_or_default();
        let Some(loader) = (self.make_loader)(LoadSpec {
            id: want.clone(),
            manifest,
            language: language.clone(),
        }) else {
            tracing::warn!(model = %want, "daily model not switched: no loader");
            return None;
        };
        if let Err(e) = self.engine.replace_loader(loader) {
            tracing::error!(error = %e, "daily model not switched: engine gone");
            return None;
        }
        tracing::info!(from = %self.current.0, to = %want, language = ?language, "daily model switched");
        self.current = next;
        self.cell.set(model.clone());
        Some((model, json))
    }

    /// The model is installed (no hashing) and this engine runs its adapter.
    fn check(&self, id: &ModelId) -> Result<Manifest, String> {
        if !matches!(self.registry.status(id), ModelStatus::Ready { .. }) {
            return Err("not installed".into());
        }
        let m = self
            .registry
            .manifest(id)
            .ok_or_else(|| "no manifest".to_owned())?;
        match needs(&m.adapter_id, &self.runnable) {
            Some(why) => Err(why),
            None => Ok(m),
        }
    }
}
