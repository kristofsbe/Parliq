//! Owned write commands. Each one is applied by the writer thread in its own
//! immediate transaction, in the order it was posted.

use crate::codes::{AttemptSource, TranscriptPurpose};
use crate::delivery::{ClipboardDisposition, DeliveryEvidence, DeliveryOutcome, PasteRoute};
use parliq_core::{
    AudioArtifactId, CleanRecord, DeliveryAttemptId, DraftId, DumpId, ModelId, OnsetReport,
    ReleaseFence, SettingsRevision, Sha256, TakeId, Transcript, TranscriptVersionId,
};
use std::ops::Range;

/// Frontmost-app identity frozen at press (06), as History shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetApp {
    pub bundle_id: Option<String>,
    pub display_name: Option<String>,
}

/// A registry model identity (02 `ModelKey`: slug + content digest).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelRef {
    pub id: ModelId,
    pub sha256: Sha256,
}

/// One write. Post with [`crate::StoreHandle::try_post`].
#[derive(Clone, Debug)]
pub enum StoreCmd {
    /// Upsert a verified model into `model_registry` as `ready`. Takes and
    /// transcripts reference it by FK, so post it before them (FIFO keeps order).
    RegisterModel {
        model: ModelRef,
        manifest: serde_json::Value,
        at_ms: i64,
    },
    /// A gesture was accepted (hold or latch): create the Dump if new, assign the
    /// next ordinal, insert the Take as `capturing` / output `pending`.
    TakeAccepted(Box<NewTake>),
    /// 03's onset report. May be posted again when `ready_cue_us` arrives; a later
    /// report never clears an already stored `ready_cue_us`.
    OnsetReported { take: TakeId, onset: OnsetReport },
    /// The capture axis closed. Coverage becomes mandatory here: a take that
    /// reaches pending/partial with no stored coverage is written as
    /// `partial` + `unknown` (R2c), never `full`.
    TakeClosed {
        take: TakeId,
        end: TakeEnd,
        fence: Option<ReleaseFence>,
        at_ms: i64,
    },
    /// The spool closed the take's audio (seal, partial prefix, or gone).
    AudioClosed {
        take: TakeId,
        audio: AudioEnd,
        at_ms: i64,
    },
    /// Raw transcript and clean record, as one immutable version.
    TranscriptStored(Box<NewTranscript>),
    /// The take produced no usable text: output `empty` (06 "Silence/no usable text").
    OutputEmpty { take: TakeId, at_ms: i64 },
    /// Insert a delivery attempt. `result: None` records the intent before
    /// dispatch; settle it later with [`StoreCmd::DeliverySettled`].
    DeliveryRecorded(Box<NewAttempt>),
    /// Settle an attempt recorded without a result.
    DeliverySettled {
        attempt: DeliveryAttemptId,
        result: AttemptResult,
    },
    /// Create a draft, or append the next autosaved revision to an existing one.
    DraftSaved(Box<NewDraftRevision>),
    /// The editor's draft left it (13 §3.2): sent with `⌘↩` (it stays a Paste Last
    /// candidate) or discarded (`⌘⌫` past its undo window: a tombstone, 02b).
    DraftClosed {
        draft: DraftId,
        end: DraftEnd,
        at_ms: i64,
    },
    /// Startup spool reconciliation found an accepted spool take with no store row (its
    /// `TakeAccepted` was lost in the crash) and re-posted `TakeAccepted` for it: mark it
    /// as `Store::open` recovery does, possible-post and never auto-delivered. Stale if the
    /// take's output already settled.
    TakeRecovered { take: TakeId, at_ms: i64 },
    /// Pin or unpin a Take for the bench (09 `bench_pinned`). A pinned Take keeps its audio
    /// for `retention.pinned_audio` (02b rule 3). `NotFound` for a deleted Take: a pin
    /// never recreates a row. Pinning a Take whose audio already expired pins its text.
    SetPin {
        take: TakeId,
        pinned: bool,
        at_ms: i64,
    },
    /// Explicit delete (02b rule 4): the row and every derived copy go in one transaction,
    /// leases are revoked, and the final unlink is queued under the same ID (the tombstone).
    /// Delete wins over any pin or lease. `NotFound` if already deleted.
    DeleteTake { take: TakeId, at_ms: i64 },
    /// The retention job removed a purge key's files (rule 5). Idempotent; the key row
    /// stays as the tombstone.
    PurgeUnlinked {
        key: crate::retention::PurgeKey,
        at_ms: i64,
    },
}

#[derive(Clone, Debug)]
pub struct NewTake {
    pub take: TakeId,
    /// The Dump to join; created if it doesn't exist (M1: one new Dump per Take).
    pub dump: DumpId,
    /// Names the spool directory (03).
    pub audio_artifact: AudioArtifactId,
    pub accepted_at_ms: i64,
    pub key_down_host_ns: u64,
    /// Frozen at press. `None` = the current pointer at commit (M1 has only rev 1).
    pub settings_revision: Option<SettingsRevision>,
    pub rules_revision: Option<u64>,
    /// 02b `ResolvedTakeSettings`, versioned JSON (`{}` until the typed codec lands).
    pub resolved_settings: serde_json::Value,
    pub model: Option<ModelRef>,
    pub target: TargetApp,
}

/// How the capture axis closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TakeEnd {
    /// Released normally with an exact fence → `pending` until sealed.
    Fenced,
    /// Interrupted with a valid prefix (device loss, pressure, ...).
    Partial { reason: String },
    /// Esc / explicit cancel. Output becomes `cancelled`.
    Cancelled { reason: String },
    /// The speech gate heard nothing. Output becomes `empty`.
    Silent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioEnd {
    Sealed { samples: u64, sha256: Sha256 },
    Partial { samples: u64 },
    Gone,
}

#[derive(Clone, Debug)]
pub struct NewTranscript {
    pub id: TranscriptVersionId,
    pub take: TakeId,
    pub purpose: TranscriptPurpose,
    pub parent: Option<TranscriptVersionId>,
    pub created_at_ms: i64,
    pub model: ModelRef,
    pub transcript: Transcript,
    /// `None` while cleanup is off/absent (M1): clean text = raw text.
    pub clean: Option<CleanRecord>,
    pub timing: serde_json::Value,
}

/// A settled attempt result (06 `DeliveryReceipt` minus the attempt ID).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttemptResult {
    pub outcome: DeliveryOutcome,
    pub evidence: DeliveryEvidence,
    pub clipboard: Option<ClipboardDisposition>,
}

#[derive(Clone, Debug)]
pub struct NewAttempt {
    pub id: DeliveryAttemptId,
    pub source: AttemptSource,
    pub take: Option<TakeId>,
    pub transcript_version: Option<TranscriptVersionId>,
    /// Draft and the exact revision sent (Send / Paste Last of a draft).
    pub draft: Option<(DraftId, u64)>,
    pub created_at_ms: i64,
    pub result: Option<AttemptResult>,
    pub route: Option<PasteRoute>,
    pub target: TargetApp,
    pub input_source_id: Option<String>,
    /// The exact bytes staged/posted. Its SHA-256 is computed by the store.
    pub payload: String,
    pub reason: Option<String>,
    pub trace: serde_json::Value,
}

/// How a draft left the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftEnd {
    Sent,
    Discarded,
}

#[derive(Clone, Debug)]
pub struct NewDraftRevision {
    pub draft: DraftId,
    pub at_ms: i64,
    /// 06 draft reason (e.g. `secure_field`, `focus_changed`, `not_dispatched`).
    /// Stored on creation; later revisions keep the original reason.
    pub reason: String,
    /// `None` = the first source take's Dump, or standalone when there is none.
    pub dump: Option<DumpId>,
    pub target: TargetApp,
    pub text: String,
    /// UTF-16 selection; `None` = caret at the end.
    pub selection_utf16: Option<Range<u32>>,
    pub sources: Vec<TakeId>,
}

impl StoreCmd {
    pub fn kind(&self) -> &'static str {
        match self {
            StoreCmd::RegisterModel { .. } => "register_model",
            StoreCmd::TakeAccepted(_) => "take_accepted",
            StoreCmd::OnsetReported { .. } => "onset_reported",
            StoreCmd::TakeClosed { .. } => "take_closed",
            StoreCmd::AudioClosed { .. } => "audio_closed",
            StoreCmd::TranscriptStored(_) => "transcript_stored",
            StoreCmd::OutputEmpty { .. } => "output_empty",
            StoreCmd::DeliveryRecorded(_) => "delivery_recorded",
            StoreCmd::DeliverySettled { .. } => "delivery_settled",
            StoreCmd::DraftSaved(_) => "draft_saved",
            StoreCmd::DraftClosed { .. } => "draft_closed",
            StoreCmd::TakeRecovered { .. } => "take_recovered",
            StoreCmd::SetPin { .. } => "set_pin",
            StoreCmd::DeleteTake { .. } => "delete_take",
            StoreCmd::PurgeUnlinked { .. } => "purge_unlinked",
        }
    }

    /// Bounds from 02b §Transcript and draft revisions, checked before enqueueing.
    /// `Err` carries the offending byte length.
    pub(crate) fn check_size(&self) -> Result<(), usize> {
        let check = |s: &str| {
            if s.len() > crate::MAX_TEXT_BYTES {
                Err(s.len())
            } else {
                Ok(())
            }
        };
        match self {
            StoreCmd::TranscriptStored(t) => {
                check(&t.transcript.text)?;
                if let Some(c) = &t.clean {
                    check(&c.text)?;
                }
                Ok(())
            }
            StoreCmd::DeliveryRecorded(a) => check(&a.payload),
            StoreCmd::DraftSaved(d) => check(&d.text),
            _ => Ok(()),
        }
    }
}
