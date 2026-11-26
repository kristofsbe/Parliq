//! Delivery boundary (06 · Clipboard transaction, paste, verification).

/// Opaque clipboard generation (`changeCount` on macOS, sequence number on Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClipboardGeneration(pub i64);

#[derive(Debug, thiserror::Error)]
pub enum DeliverError {
    #[error("clipboard snapshot missed its deadline")]
    SnapshotDeadline,
    #[error("posting not permitted")]
    PostNotPermitted,
    #[error("platform error: {0}")]
    Platform(String),
}

/// Clipboard transaction: snapshot, stage, restore-if-unchanged.
///
/// **Thread:** staging and restore run on the agent main thread; `snapshot` runs
/// on the clipboard snapshot worker with a hard deadline.
pub trait ClipboardTxn {
    type Snapshot: Send;
    fn snapshot(&self) -> Result<(Self::Snapshot, ClipboardGeneration), DeliverError>;
    fn stage_text(&self, text: &str) -> Result<ClipboardGeneration, DeliverError>;
    /// Restores only if the generation still equals `staged`. Returns whether it did.
    fn restore_if_unchanged(
        &self,
        snapshot: Self::Snapshot,
        staged: ClipboardGeneration,
    ) -> Result<bool, DeliverError>;
}

/// Sends the layout-correct paste chord. **Thread:** agent main.
pub trait PasteSender {
    fn post_paste(&self) -> Result<(), DeliverError>;
}

/// Focused-target evidence. **Thread:** the AX worker only, never main.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusEvidence {
    Editable {
        secure: bool,
        bundle_id: Option<String>,
    },
    Opaque {
        bundle_id: Option<String>,
    },
    Unavailable,
}

pub trait FocusProbe: Send {
    fn probe(&self) -> FocusEvidence;
}
