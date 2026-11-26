//! Audio timeline and first-word coverage types (02 · Core types, 03 · Public boundary).

use serde::{Deserialize, Serialize};

/// Absolute sample index within the canonical 16 kHz Take or Recording track.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct SampleIndex(pub u64);

/// Canonical track rate. Every `SampleIndex` counts samples at this rate.
pub const CANONICAL_RATE_HZ: u32 = 16_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackId {
    Mic,
    System,
    File(u16),
}

/// A borrowed block of normalized f32 samples starting at `start`.
#[derive(Clone, Copy, Debug)]
pub struct AudioFrame<'a> {
    pub start: SampleIndex,
    pub samples: &'a [f32],
}

/// Whether the press landed inside the warm mic window. Declared once here; 03 uses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureStart {
    Warm,
    Cold,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum StartCoverage {
    Full,
    Partial { cause: CoverageCause },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageCause {
    Cold,
    RingGap,
    StaleEpoch,
    DelayedArm,
    /// Recovery found no evidence either way.
    Unknown,
}

/// Acoustic evidence that the first word may be clipped (03 defines when each fires).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnsetEvidence {
    EarlyGate,
    EarlyFirstWord,
}

/// Recorded (never inferred) start coverage for one take. All times are signed µs
/// from the physical press.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnsetReport {
    pub start: CaptureStart,
    pub coverage: StartCoverage,
    /// Press → first trustworthy sample; 0 when pre-roll covers the press.
    pub start_uncovered_us: i64,
    /// Ingress saw the first trustworthy sample (generation-tagged).
    pub sample_ready_us: i64,
    /// The renderer presented the first `listening` frame; `None` if never shown.
    pub ready_cue_us: Option<i64>,
    pub clip_suspected: Option<OnsetEvidence>,
}

impl OnsetReport {
    /// The ash `✂?` glyph is shown for every partially covered take.
    pub fn is_partial(&self) -> bool {
        matches!(self.coverage, StartCoverage::Partial { .. })
    }
}

/// Exact, delay-compensated end of a take's audio (03 owns the policy).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFence {
    /// Clamped coordinate of the physical key-up.
    pub key_up_sample: SampleIndex,
    /// Exclusive, delay-compensated.
    pub fence_sample: SampleIndex,
    pub key_up_host_ns: u64,
    pub extended_for_speech: bool,
}
