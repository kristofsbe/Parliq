//! History's read model (13 §3.3.2, 02b `HistoryRow` / `TakeView`), defined once: the
//! store builds it from SQLite, the agent serves it over Studio IPC, and Studio shows it.
//! Row states mirror the CHECK-constrained columns in 02b; their SQL codes live in
//! `parliq-store`, their wire names here (snake-case).

use crate::{
    AudioArtifactId, CaptureStart, CleanRecord, ClipboardDisposition, DeliveryAttemptId,
    DeliveryEvidence, DeliveryOutcome, DumpId, OnsetEvidence, PasteRoute, Sha256, StartCoverage,
    TakeId, TranscriptVersionId,
};
use serde::{Deserialize, Serialize};

/// `takes.state`: the capture axis as persisted (not the coordinator's live `TakeState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// `takes.output_state`: the output axis as persisted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputRowState {
    Pending,
    Empty,
    Inserted,
    Unconfirmed,
    Failed,
    Draft,
    Cancelled,
}

/// `takes.audio_state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRowState {
    Open,
    Sealed,
    Partial,
    Gone,
}

/// `delivery_attempts.source`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// `transcript_versions.purpose`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptPurpose {
    Original,
    Rerun,
    CleanupRerun,
    Kept,
    HeldOverride,
}

/// The persisted take row, typed (History detail and recovery use it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeSummary {
    pub take: TakeId,
    pub dump: DumpId,
    pub ordinal: u64,
    pub revision: u64,
    pub state: TakeRowState,
    pub output: OutputRowState,
    pub audio: AudioRowState,
    pub capture_start: Option<CaptureStart>,
    pub coverage: Option<StartCoverage>,
    pub start_uncovered_us: Option<i64>,
    pub sample_ready_us: Option<i64>,
    pub ready_cue_us: Option<i64>,
    pub clip_suspected: Option<OnsetEvidence>,
}

/// A badge filter (`is:held`, …; 13 §3.3.2 search).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryBadge {
    /// `◆N`: the latest version holds back cleanup edits.
    Held,
    /// `⌁`: kept as a draft (nothing was posted).
    Draft,
    /// `▣`: pinned to bench.
    Pinned,
    /// `✎`: edited later (a kept version exists).
    Edited,
    /// `×`: cancelled.
    Cancelled,
    /// `→`: sent, not verified.
    Unconfirmed,
    /// `✂?`: start not fully covered, or start may be cut.
    Partial,
}

/// One History list query. `text` is matched (prefix, every word) against raw and final
/// text through the FTS index; the filters AND together.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryFilter {
    pub text: Vec<String>,
    /// Case-insensitive substring of the target app's name or bundle ID (`app:ghostty`).
    pub app: Option<String>,
    pub badges: Vec<HistoryBadge>,
}

/// Keyset cursor: rows strictly older than this (`accepted_at_ms`, take ID).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCursor {
    pub accepted_at_ms: i64,
    pub take: TakeId,
}

/// One History row (a take; 13 §3.3.2 list).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRow {
    pub take: TakeId,
    pub dump: DumpId,
    pub revision: u64,
    pub accepted_at_ms: i64,
    pub app_name: Option<String>,
    pub app_bundle_id: Option<String>,
    /// The latest version's final text (kept, else clean); empty when none or purged.
    pub final_text: String,
    pub duration_ms: Option<u64>,
    pub state: TakeRowState,
    pub output: OutputRowState,
    /// Held-back edits in the latest version's cleanup record.
    pub held: u32,
    /// `start_coverage = partial` or `onset_clip_suspected`.
    pub start_marked: bool,
    pub pinned: bool,
    pub edited: bool,
    pub text_purged: bool,
    /// Takes in this row's dump (`+n` when more than one).
    pub dump_takes: u32,
}

impl HistoryRow {
    pub fn cursor(&self) -> HistoryCursor {
        HistoryCursor {
            accepted_at_ms: self.accepted_at_ms,
            take: self.take,
        }
    }
}

/// A version's cleanup record as stored (`clean_record_json`, `{"v":1,"record":…}`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum CleanData {
    /// Cleanup didn't run for this version (raw text delivered).
    Absent,
    Record(Box<CleanRecord>),
    /// The JSON doesn't parse as this build's `CleanRecord` (a newer cleanup format).
    Unreadable(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VersionDetail {
    pub id: TranscriptVersionId,
    pub ordinal: u64,
    pub purpose: TranscriptPurpose,
    pub parent: Option<TranscriptVersionId>,
    pub created_at_ms: i64,
    pub model_id: String,
    pub model_sha256: Sha256,
    pub rule_revision: u64,
    pub raw_text: String,
    pub clean_text: String,
    pub kept_text: Option<String>,
    pub clean: CleanData,
    /// `timing_json` (e.g. `key_up_to_transcript_ns`).
    pub timing: serde_json::Value,
}

impl VersionDetail {
    /// What this version delivers: kept text, else clean text.
    pub fn final_text(&self) -> &str {
        self.kept_text.as_deref().unwrap_or(&self.clean_text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptDetail {
    pub id: DeliveryAttemptId,
    pub created_at_ms: i64,
    pub source: AttemptSource,
    pub version: Option<TranscriptVersionId>,
    pub outcome: Option<DeliveryOutcome>,
    pub evidence: Option<DeliveryEvidence>,
    pub clipboard: Option<ClipboardDisposition>,
    pub route: Option<PasteRoute>,
    pub target_name: Option<String>,
    pub reason: Option<String>,
    pub payload_bytes: Option<u64>,
}

/// The sealed audio artifact, as the store records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioInfo {
    pub artifact: AudioArtifactId,
    pub state: AudioRowState,
    pub samples: Option<u64>,
    pub sha256: Option<Sha256>,
}

/// One take for the History detail pane.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TakeDetail {
    pub summary: TakeSummary,
    pub accepted_at_ms: i64,
    pub app_name: Option<String>,
    pub app_bundle_id: Option<String>,
    pub audio: AudioInfo,
    pub key_up_sample: Option<u64>,
    pub fence_sample: Option<u64>,
    pub model: Option<(String, Sha256)>,
    pub settings_revision: u64,
    pub rule_revision: u64,
    pub timing: serde_json::Value,
    pub pinned: bool,
    pub text_purged: bool,
    /// Oldest first.
    pub versions: Vec<VersionDetail>,
    /// Oldest first.
    pub attempts: Vec<AttemptDetail>,
}

impl TakeDetail {
    pub fn latest(&self) -> Option<&VersionDetail> {
        self.versions.last()
    }
    /// The automatic attempt (the take's own delivery), if any.
    pub fn automatic(&self) -> Option<&AttemptDetail> {
        self.attempts
            .iter()
            .find(|a| a.source == AttemptSource::Automatic)
    }
}
