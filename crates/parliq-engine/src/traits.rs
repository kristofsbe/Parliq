//! 04 §2.2 engine traits.

use parliq_core::{AudioFrame, FallbackReason, ReleaseFence, SampleIndex, Transcript};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamingMode {
    /// Offline / pause-segmented (Parakeet Ultra, Whisper).
    None,
    /// Sliding `[L, C, R]` window (Parakeet Unified).
    Buffered,
    /// Stateful encoder caches (Nemotron EN, Nemotron 3.5).
    CacheAware,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VocabularySupport {
    None,
    Prompt { max_chars: usize },
    DecoderBias,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum InferencePriority {
    LabsBench = 0,
    BatchFile = 1,
    LiveMeetingDraft = 2,
    Dictation = 3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamCadence {
    Cruise,
    Sprint,
    PausedDtx,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PunctuationSupport {
    None,
    Terminal,
    Full,
}

#[derive(Clone, Debug)]
pub struct EngineCapabilities {
    pub model_id: String,
    pub model_sha256: String,
    pub adapter_id: &'static str,
    pub backend: &'static str,
    pub streaming: StreamingMode,
    pub languages: Vec<String>,
    pub auto_language_detect: bool,
    pub vocabulary: VocabularySupport,
    pub emits_token_confidence: bool,
    pub emits_alternates: bool,
    pub emits_word_timestamps: bool,
    pub supports_cadence_switch: bool,
    pub concurrent_sessions: usize,
    pub punctuation: PunctuationSupport,
    /// From the frozen manifest; zeros, identical on every path.
    pub lead_in_ms: u32,
}

impl EngineCapabilities {
    pub fn lead_in_samples(&self) -> usize {
        self.lead_in_ms as usize * parliq_core::CANONICAL_RATE_HZ as usize / 1000
    }
}

#[derive(Clone, Debug, Default)]
pub struct BiasContext {
    pub language: Option<String>,
    pub terms: Vec<BiasTerm>,
    pub boost_nats: f32,
}

#[derive(Clone, Debug)]
pub struct BiasTerm {
    pub term_id: u32,
    pub canonical: String,
    /// The As-I-type spelling (07 `TermSpec::typed`), also spelled in the trie.
    pub typed: Option<String>,
    /// What the user says; cleanup's S5 maps these. The decoder trie spells only the
    /// written forms, because the model must emit the term, not the sound.
    pub sounds_like: Vec<String>,
    pub weight_scale: f32,
}

impl BiasContext {
    /// 04 §2.1 `boost_nats` Normal.
    pub const NORMAL_BOOST: f32 = 2.5;
}

/// Lossy display-only preview; `finalize()` owns the final `Transcript`.
#[derive(Clone, Debug)]
pub struct StreamUpdate {
    pub stable_preview: String,
    pub tentative_preview: String,
    pub stable_through: SampleIndex,
}

/// Cooperative cancellation, checked at call boundaries.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("model load failed: {0}")]
    Load(String),
    #[error("inference failed: {0}")]
    Inference(String),
    #[error("decoder: {0}")]
    Decode(#[from] parliq_decode::DecodeError),
    #[error("cancelled")]
    Cancelled,
    #[error("audio out of order: expected sample {expected}, got {got}")]
    OutOfOrder { expected: u64, got: u64 },
    #[error("no session for this take")]
    NoSession,
    /// Residency refused the take (04 §7.2); its audio stays in the spool.
    #[error("model unavailable: {0}")]
    Unavailable(&'static str),
    #[error("engine thread is gone")]
    Disconnected,
    /// The streaming result can't be trusted; the scheduler replays `[0, fence)` once
    /// through `transcribe_batch` (05 §7).
    #[error("streaming result rejected ({0:?}); replay the fenced audio")]
    Replay(FallbackReason),
}

/// Immutable model weights. Lives on the engine thread only.
pub trait SpeechEngine {
    fn capabilities(&self) -> &EngineCapabilities;

    /// Warms compute plans and pages in weights.
    fn prewarm(&self) -> Result<(), EngineError>;

    /// Whole-clip transcription with the same lead-in as live sessions.
    fn transcribe_batch(
        &self,
        samples_16k: &[f32],
        bias: &BiasContext,
        priority: InferencePriority,
        cancel: &CancelToken,
    ) -> Result<Transcript, EngineError>;

    fn begin_session(
        self: Rc<Self>,
        bias: BiasContext,
        priority: InferencePriority,
    ) -> Result<Box<dyn EngineSession>, EngineError>;
}

/// Mutable per-take state. Lives on the engine thread only.
pub trait EngineSession {
    /// Called once before the first `push`: `lead_in_ms` of digital zeros, generated here.
    fn push_lead_in(&mut self) -> Result<(), EngineError>;

    /// Monotonic 16 kHz take audio starting at `SampleIndex(0)`.
    fn push(&mut self, frames: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError>;

    /// Start of the first decoded word on the take timeline, once known.
    fn first_word_start(&self) -> Option<SampleIndex>;

    /// The display-only preview of what is decoded so far (05 §6.2), or `None` if the
    /// backend has none. A read: it must not change what `finalize` returns, so the
    /// delivered text is byte-identical with realtime on or off (AC-9.2).
    fn preview(&self) -> Option<StreamUpdate> {
        None
    }

    fn set_cadence(&mut self, cadence: StreamCadence);

    /// Flushes audio through `fence.fence_sample` and returns the final transcript.
    fn finalize(self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError>;

    fn cancel(self: Box<Self>);
}
