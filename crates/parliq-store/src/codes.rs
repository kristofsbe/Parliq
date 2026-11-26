//! Enum ↔ SQL text codes for the CHECK-constrained columns in 02b.
//!
//! The mapping lives here (a store-local trait), so the enums themselves can live
//! wherever their owner doc puts them: core types from `parliq-core`, delivery
//! types from [`crate::delivery`] until they move to core, and store-only row
//! states below.

use crate::StoreError;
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

/// `takes.state`: the capture axis as persisted (not the coordinator's live `TakeState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TakeRowState {
    /// Accepted; key not yet released (or the release never got persisted).
    Capturing,
    /// Fenced; audio not yet sealed.
    Pending,
    /// Fenced and sealed.
    Complete,
    /// Capture was interrupted (or recovered after a crash) with a valid prefix.
    Partial,
    Cancelled,
    /// The speech gate heard nothing.
    Silent,
}
codes!(TakeRowState, "takes.state", {
    TakeRowState::Capturing => "capturing",
    TakeRowState::Pending => "pending",
    TakeRowState::Complete => "complete",
    TakeRowState::Partial => "partial",
    TakeRowState::Cancelled => "cancelled",
    TakeRowState::Silent => "silent",
});

/// `takes.output_state`: the output axis as persisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OutputRowState {
    Pending,
    Empty,
    Inserted,
    Unconfirmed,
    Failed,
    Draft,
    Cancelled,
}
codes!(OutputRowState, "takes.output_state", {
    OutputRowState::Pending => "pending",
    OutputRowState::Empty => "empty",
    OutputRowState::Inserted => "inserted",
    OutputRowState::Unconfirmed => "unconfirmed",
    OutputRowState::Failed => "failed",
    OutputRowState::Draft => "draft",
    OutputRowState::Cancelled => "cancelled",
});

/// `takes.audio_state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioRowState {
    Open,
    Sealed,
    Partial,
    Gone,
}
codes!(AudioRowState, "takes.audio_state", {
    AudioRowState::Open => "open",
    AudioRowState::Sealed => "sealed",
    AudioRowState::Partial => "partial",
    AudioRowState::Gone => "gone",
});

/// `delivery_attempts.source`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttemptSource {
    /// The one automatic attempt of a live take (unique per take).
    Automatic,
    PasteLast,
    /// Editor Send.
    Send,
    History,
    /// Written only by startup recovery (unique per take).
    Recovery,
}
codes!(AttemptSource, "delivery_attempts.source", {
    AttemptSource::Automatic => "automatic",
    AttemptSource::PasteLast => "paste_last",
    AttemptSource::Send => "send",
    AttemptSource::History => "history",
    AttemptSource::Recovery => "recovery",
});

/// `transcript_versions.purpose`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TranscriptPurpose {
    Original,
    Rerun,
    CleanupRerun,
    Kept,
    HeldOverride,
}
codes!(TranscriptPurpose, "transcript_versions.purpose", {
    TranscriptPurpose::Original => "original",
    TranscriptPurpose::Rerun => "rerun",
    TranscriptPurpose::CleanupRerun => "cleanup_rerun",
    TranscriptPurpose::Kept => "kept",
    TranscriptPurpose::HeldOverride => "held_override",
});
