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

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_core::settings::ModelChoice;
    use parliq_engine::{Dwell, EngineError, ResidentOptions};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A GGUF file with `arch` and two declared languages, imported into `reg`.
    fn import(reg: &Registry, dir: &std::path::Path, name: &str, arch: &str) -> ModelRef {
        let mut b = b"GGUF".to_vec();
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&3u64.to_le_bytes());
        let s = |b: &mut Vec<u8>, v: &str| {
            b.extend_from_slice(&(v.len() as u64).to_le_bytes());
            b.extend_from_slice(v.as_bytes());
        };
        for (k, v) in [("general.architecture", arch), ("general.name", name)] {
            s(&mut b, k);
            b.extend_from_slice(&8u32.to_le_bytes());
            s(&mut b, v);
        }
        s(&mut b, "general.languages");
        b.extend_from_slice(&9u32.to_le_bytes());
        b.extend_from_slice(&8u32.to_le_bytes());
        b.extend_from_slice(&2u64.to_le_bytes());
        s(&mut b, "en");
        s(&mut b, "nl");
        let f = dir.join(format!("{name}.gguf"));
        std::fs::write(&f, b).unwrap();
        reg.import_gguf_file(&f).unwrap().model_ref()
    }

    fn settings(model: Option<&ModelRef>, language: Option<&str>) -> SettingsV1 {
        let mut s = SettingsV1::default();
        s.engine.daily_model = model.map(|m| ModelChoice {
            id: m.id.clone(),
            sha256: m.sha256,
        });
        s.engine.language = language.map(str::to_owned);
        s
    }

    // ADR-0XX (choose the daily model): a revision switches the engine only to an installed
    // model its adapter list runs, and again only when the model or a hinted language
    // changes; `--model` pins the startup model; History's cell follows each switch.
    #[test]
    fn switch_rules() {
        let dir = std::env::temp_dir().join(format!("parliq-daily-switch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let reg = Registry::with_catalog(&dir, Vec::new());
        let whisper = import(&reg, &dir, "w", "whisper"); // takes a hint
        let parakeet = import(&reg, &dir, "p", "parakeet"); // no hint input
        let engine = EngineHandle::spawn_resident(
            Box::new(|| Err(EngineError::Load("test".into()))),
            ResidentOptions {
                queue: 8,
                dwell: Dwell::DEFAULT,
                thread_init: None,
            },
        )
        .unwrap();
        let loads = std::sync::Arc::new(AtomicUsize::new(0));
        let made = loads.clone();
        let make = move || -> MakeLoader {
            let made = made.clone();
            Box::new(move |_spec: LoadSpec| {
                made.fetch_add(1, Ordering::SeqCst);
                Some(Box::new(|| Err(EngineError::Load("t".into()))) as Loader)
            })
        };
        let cell = DailyCell::default();
        let startup = parliq_store::models::default_model();
        let mut sw = Switcher::new(
            reg.clone(),
            vec![gguf::ADAPTER_ID],
            make(),
            engine.clone(),
            cell.clone(),
            startup.clone(),
            false,
        );
        // No choice: the default, which this registry doesn't hold, so nothing moves.
        assert!(sw.on_settings(&settings(None, None)).is_none());
        let got = sw.on_settings(&settings(Some(&whisper), None)).unwrap();
        assert_eq!(got.0, whisper);
        assert_eq!(cell.get(), Some(whisper.clone()));
        assert!(sw.on_settings(&settings(Some(&whisper), None)).is_none());
        // A hinted language the model offers is a new loader; one it doesn't reads auto.
        assert!(
            sw.on_settings(&settings(Some(&whisper), Some("nl")))
                .is_some()
        );
        assert!(
            sw.on_settings(&settings(Some(&whisper), Some("fr")))
                .is_some()
        );
        assert!(sw.on_settings(&settings(Some(&whisper), None)).is_none());
        // A model without a hint input ignores the language.
        assert!(
            sw.on_settings(&settings(Some(&parakeet), Some("nl")))
                .is_some()
        );
        assert!(sw.on_settings(&settings(Some(&parakeet), None)).is_none());
        assert_eq!(loads.load(Ordering::SeqCst), 4);
        // Not installed (deleted behind its back): kept on the current model.
        let gone = ModelRef {
            id: ModelId::new("custom-0000000000000000").unwrap(),
            sha256: whisper.sha256,
        };
        assert!(sw.on_settings(&settings(Some(&gone), None)).is_none());
        assert_eq!(cell.id(), Some(parakeet.id.clone()));
        // An adapter this engine doesn't run is refused before any loader is made.
        let mut coreml_only = Switcher::new(
            reg.clone(),
            vec!["coreml-nemotron-en-v2"],
            make(),
            engine.clone(),
            DailyCell::default(),
            startup.clone(),
            false,
        );
        assert!(
            coreml_only
                .on_settings(&settings(Some(&whisper), None))
                .is_none()
        );
        // `--model` pins the startup model.
        let mut pinned = Switcher::new(
            reg,
            vec![gguf::ADAPTER_ID],
            make(),
            engine,
            DailyCell::default(),
            startup,
            true,
        );
        assert!(
            pinned
                .on_settings(&settings(Some(&whisper), None))
                .is_none()
        );
        assert_eq!(loads.load(Ordering::SeqCst), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
