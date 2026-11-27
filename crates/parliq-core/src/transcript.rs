//! Recognition output (02 · Core types).

use crate::audio::SampleIndex;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alternate {
    pub text: String,
    /// Finite, in the adapter's recorded score domain.
    pub log_prob: f32,
}

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub struct WordFlags: u32 {
        const DURATION_ANOMALY = 1 << 0;
        const FRAME_DERIVED = 1 << 1;
        /// The decoder's vocabulary shadow trie chose this word over its greedy path
        /// (04 §8.1).
        const VOCAB_BIASED = 1 << 2;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WordToken {
    pub text: String,
    /// UTF-8 byte boundaries in the exact raw `Transcript::text`.
    pub byte_range: Option<Range<u32>>,
    /// Within `[0, audio_end)`.
    pub samples: Option<Range<SampleIndex>>,
    /// Finite, adapter-qualified, within [0, 1].
    pub confidence: Option<f32>,
    pub alternates: SmallVec<[Alternate; 2]>,
    pub flags: WordFlags,
    /// Always `None` in v1.
    pub speaker: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackReason {
    FenceOvershoot,
    MissingTerminalOutput,
    StreamingMismatch,
    InvalidAlignment,
    InsufficientOnset,
    BackendRecovery,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceStats {
    pub load_us: Option<u64>,
    pub frontend_us: Option<u64>,
    pub encode_us: Option<u64>,
    pub decode_us: Option<u64>,
    pub rescore_us: Option<u64>,
    pub replay_us: Option<u64>,
    pub encoder_frames: Option<u64>,
    /// Vocabulary shadows spawned and accepted in the take (04 §8.1); `None` when biasing
    /// was off.
    pub bias_spawned: Option<u32>,
    pub bias_accepted: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    pub text: String,
    pub words: Vec<WordToken>,
    pub language: Option<String>,
    pub audio_end: SampleIndex,
    pub fallback_reason: Option<FallbackReason>,
    pub stats: InferenceStats,
}
