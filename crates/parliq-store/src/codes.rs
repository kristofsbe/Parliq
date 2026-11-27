//! Enum ↔ SQL text codes for the CHECK-constrained columns in 02b.
//!
//! The mapping lives here (a store-local trait), so the enums themselves can live
//! wherever their owner doc puts them: core types from `parliq-core`, delivery
//! types from [`crate::delivery`] until they move to core, and store-only row
//! states below.

use crate::StoreError;
/// The persisted row states, defined once in core (History's read model).
pub use parliq_core::history::{
    AttemptSource, AudioRowState, OutputRowState, TakeRowState, TranscriptPurpose,
};
use parliq_core::{CaptureStart, CoverageCause, OnsetEvidence};

/// A value persisted as one of a fixed set of SQL text codes.
pub trait Code: Sized + Copy + PartialEq + 'static {
    const COLUMN: &'static str;
    const ALL: &'static [(Self, &'static str)];

    fn as_sql(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(v, _)| *v == self)
            .map_or("", |(_, s)| s)
    }

    fn from_sql(s: &str) -> Result<Self, StoreError> {
        Self::ALL
            .iter()
            .find(|(_, c)| *c == s)
            .map(|(v, _)| *v)
            .ok_or_else(|| StoreError::BadCode {
                column: Self::COLUMN,
                value: s.to_owned(),
            })
    }
}

macro_rules! codes {
    ($ty:ty, $col:literal, { $($v:expr => $s:literal),* $(,)? }) => {
        impl Code for $ty {
            const COLUMN: &'static str = $col;
            const ALL: &'static [(Self, &'static str)] = &[$(($v, $s)),*];
        }
    };
}
pub(crate) use codes;

codes!(CaptureStart, "takes.capture_start", {
    CaptureStart::Warm => "warm",
    CaptureStart::Cold => "cold",
});
codes!(CoverageCause, "takes.start_coverage_cause", {
    CoverageCause::Cold => "cold",
    CoverageCause::RingGap => "ring_gap",
    CoverageCause::StaleEpoch => "stale_epoch",
    CoverageCause::DelayedArm => "delayed_arm",
    CoverageCause::Unknown => "unknown",
});
codes!(OnsetEvidence, "takes.onset_evidence", {
    OnsetEvidence::EarlyGate => "early_gate",
    OnsetEvidence::EarlyFirstWord => "early_first_word",
});

codes!(TakeRowState, "takes.state", {
    TakeRowState::Capturing => "capturing",
    TakeRowState::Pending => "pending",
    TakeRowState::Complete => "complete",
    TakeRowState::Partial => "partial",
    TakeRowState::Cancelled => "cancelled",
    TakeRowState::Silent => "silent",
});

codes!(OutputRowState, "takes.output_state", {
    OutputRowState::Pending => "pending",
    OutputRowState::Empty => "empty",
    OutputRowState::Inserted => "inserted",
    OutputRowState::Unconfirmed => "unconfirmed",
    OutputRowState::Failed => "failed",
    OutputRowState::Draft => "draft",
    OutputRowState::Cancelled => "cancelled",
});

codes!(AudioRowState, "takes.audio_state", {
    AudioRowState::Open => "open",
    AudioRowState::Sealed => "sealed",
    AudioRowState::Partial => "partial",
    AudioRowState::Gone => "gone",
});

codes!(AttemptSource, "delivery_attempts.source", {
    AttemptSource::Automatic => "automatic",
    AttemptSource::PasteLast => "paste_last",
    AttemptSource::Send => "send",
    AttemptSource::History => "history",
    AttemptSource::Recovery => "recovery",
});

codes!(TranscriptPurpose, "transcript_versions.purpose", {
    TranscriptPurpose::Original => "original",
    TranscriptPurpose::Rerun => "rerun",
    TranscriptPurpose::CleanupRerun => "cleanup_rerun",
    TranscriptPurpose::Kept => "kept",
    TranscriptPurpose::HeldOverride => "held_override",
});
