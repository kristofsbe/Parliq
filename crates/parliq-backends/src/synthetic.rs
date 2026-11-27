//! A model-free engine for the worker protocol fixtures (02b contract check 6).
//!
//! Each backend call (`push_lead_in`, every `push`, `finalize`) blocks for `stall_ms`
//! without checking for cancellation, like a non-preemptible Core ML or ORT prediction,
//! and `finalize` returns the configured text. The root holds a `manifest.json` with
//! `adapter_id`, `root_sha256`, `stall_ms` and `text`, and optionally `exit_once`: a marker
//! path; the first process to push a second of audio creates it and exits at once (a worker
//! crash mid-take, for the daily engine's recovery test).

use parliq_core::{AudioFrame, InferenceStats, ReleaseFence, SampleIndex, Transcript};
use parliq_engine::{
    BiasContext, CancelToken, EngineCapabilities, EngineError, EngineSession, InferencePriority,
    PunctuationSupport, SpeechEngine, StreamCadence, StreamUpdate, StreamingMode,
    VocabularySupport,
};
use serde::Deserialize;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

pub const ADAPTER_ID: &str = "synthetic-stall";

#[derive(Deserialize)]
struct Config {
    id: String,
    root_sha256: String,
    stall_ms: u64,
    text: String,
    #[serde(default)]
    exit_once: Option<std::path::PathBuf>,
}

pub struct SyntheticEngine {
    stall: Duration,
    text: String,
    exit_once: Option<std::path::PathBuf>,
    caps: EngineCapabilities,
}

impl SyntheticEngine {
    pub fn load(root: &Path) -> Result<Self, EngineError> {
        let text = std::fs::read_to_string(root.join("manifest.json"))
            .map_err(|e| EngineError::Load(e.to_string()))?;
        let c: Config =
            serde_json::from_str(&text).map_err(|e| EngineError::Load(e.to_string()))?;
        Ok(Self {
            stall: Duration::from_millis(c.stall_ms),
            text: c.text,
            exit_once: c.exit_once,
            caps: EngineCapabilities {
                model_id: c.id,
                model_sha256: c.root_sha256,
                adapter_id: ADAPTER_ID,
                backend: "synthetic",
                streaming: StreamingMode::None,
                languages: vec!["en".into()],
                auto_language_detect: false,
                vocabulary: VocabularySupport::None,
                emits_token_confidence: false,
                emits_alternates: false,
                emits_word_timestamps: false,
                supports_cadence_switch: false,
                concurrent_sessions: 1,
                punctuation: PunctuationSupport::None,
                lead_in_ms: 0,
            },
        })
    }
}

impl SpeechEngine for SyntheticEngine {
    fn capabilities(&self) -> &EngineCapabilities {
        &self.caps
    }

    fn prewarm(&self) -> Result<(), EngineError> {
        Ok(())
    }

    fn transcribe_batch(
        &self,
        samples_16k: &[f32],
        _bias: &BiasContext,
        _priority: InferencePriority,
        _cancel: &CancelToken,
    ) -> Result<Transcript, EngineError> {
        std::thread::sleep(self.stall);
        Ok(transcript(&self.text, samples_16k.len() as u64))
    }

    fn begin_session(
        self: Rc<Self>,
        _bias: BiasContext,
        _priority: InferencePriority,
    ) -> Result<Box<dyn EngineSession>, EngineError> {
        Ok(Box::new(SyntheticSession {
            engine: self,
            pushed: 0,
        }))
    }
}

fn transcript(text: &str, end: u64) -> Transcript {
    Transcript {
        text: text.to_owned(),
        words: Vec::new(),
        language: Some("en".into()),
        audio_end: SampleIndex(end),
        fallback_reason: None,
        stats: InferenceStats::default(),
    }
}

struct SyntheticSession {
    engine: Rc<SyntheticEngine>,
    pushed: u64,
}

impl EngineSession for SyntheticSession {
    fn push_lead_in(&mut self) -> Result<(), EngineError> {
        std::thread::sleep(self.engine.stall);
        Ok(())
    }

    fn push(&mut self, frames: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError> {
        if frames.start.0 != self.pushed {
            return Err(EngineError::OutOfOrder {
                expected: self.pushed,
                got: frames.start.0,
            });
        }
        std::thread::sleep(self.engine.stall);
        self.pushed += frames.samples.len() as u64;
        if let Some(marker) = &self.engine.exit_once
            && self.pushed >= u64::from(parliq_core::CANONICAL_RATE_HZ)
            && std::fs::File::create_new(marker).is_ok()
        {
            std::process::exit(3);
        }
        Ok(None)
    }

    fn first_word_start(&self) -> Option<SampleIndex> {
        None
    }

    fn set_cadence(&mut self, _cadence: StreamCadence) {}

    fn finalize(self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError> {
        std::thread::sleep(self.engine.stall);
        Ok(transcript(
            &self.engine.text,
            self.pushed.min(fence.fence_sample.0),
        ))
    }

    fn cancel(self: Box<Self>) {}
}
