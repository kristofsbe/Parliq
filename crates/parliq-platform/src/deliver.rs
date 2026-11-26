//! Delivery boundary (06 · Clipboard transaction, paste, verification).
//!
//! The portable rules (validation order, restore rule, outcome reducer) live in
//! `parliq-deliver`; these traits are the native mechanisms behind them.

use std::ops::Range;

/// `kCGEventSourceUserData` on macOS (and `dwExtraInfo` on Windows) for every input
/// event Parliq posts, so the hotkey source ignores its own events (06).
pub const SYNTHETIC_EVENT_TAG: i64 = 0x5041_524C_4951_0001;

/// Opaque clipboard generation (`changeCount` on macOS, sequence number on Windows).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClipboardGeneration(pub i64);

#[derive(Debug, thiserror::Error)]
pub enum DeliverError {
    #[error("clipboard snapshot missed its deadline")]
    SnapshotDeadline,
    /// Promised/lazy data that can't be materialized, oversized or count-racy.
    #[error("clipboard is unsnapshotable: {0}")]
    Unsnapshotable(String),
    #[error("posting not permitted")]
    PostNotPermitted,
    #[error("no layout-correct paste chord: {0}")]
    LayoutUnavailable(String),
    #[error("platform error: {0}")]
    Platform(String),
}

/// What the clipboard owner holds on the board after staging (06 · restore rule).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedBoard {
    /// Our staged item, published at this generation, carrying the attempt marker.
    Staged(ClipboardGeneration),
    /// A failed stage left a board we cleared at this generation and never filled.
    Empty(ClipboardGeneration),
}

impl OwnedBoard {
    pub fn generation(self) -> ClipboardGeneration {
        match self {
            Self::Staged(g) | Self::Empty(g) => g,
        }
    }
}

/// A stage that failed before any post. The board may be owned-empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StageFault {
    /// Someone wrote the board between our clear and our write.
    #[error("clipboard ownership lost after clear")]
    ClearLost,
    /// The single write failed; we own an empty board at the clear's generation.
    #[error("clipboard write failed")]
    WriteFailed(OwnedBoard),
    /// The published item does not carry our marker.
    #[error("staged clipboard marker does not match")]
    MarkerMismatch(OwnedBoard),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreResult {
    Restored,
    /// The board changed hands since staging; the new content wins.
    Superseded,
    Failed,
}

/// Clipboard transaction: snapshot, stage, restore-if-still-ours.
///
/// **Thread:** `snapshot` runs on the clipboard snapshot worker, bounded by the
/// caller's deadline, never on main. `generation`, `stage_text` and
/// `restore_if_owned` run on the agent main thread and never read a foreign provider.
pub trait ClipboardTxn {
    type Snapshot: Send;
    fn snapshot(&self) -> Result<(Self::Snapshot, ClipboardGeneration), DeliverError>;
    fn generation(&self) -> ClipboardGeneration;
    /// Clears and publishes one item: the text, the transient/auto-generated markers
    /// and the private attempt `marker`, then confirms the marker.
    fn stage_text(&self, text: &str, marker: &[u8]) -> Result<OwnedBoard, StageFault>;
    /// Restores `snapshot` only while `owned` still holds (generation plus marker, or
    /// generation plus emptiness).
    fn restore_if_owned(
        &self,
        snapshot: &Self::Snapshot,
        owned: OwnedBoard,
        marker: &[u8],
    ) -> RestoreResult;
}

/// Sends the layout-correct paste chord. **Thread:** agent main.
pub trait PasteSender {
    /// The prepared chord for the current layout (macOS: Command-layer key code).
    type Prepared;
    /// Where the chord goes (macOS: the frozen target PID).
    type Destination;
    fn prepare(&self) -> Result<Self::Prepared, DeliverError>;
    /// Whether the prepared chord still matches the current layout.
    fn is_current(&self, op: &Self::Prepared) -> bool;
    /// Posts the chord once. A successful return is evidence of dispatch, never of
    /// target acknowledgment.
    fn post_paste(&self, op: &Self::Prepared, to: &Self::Destination) -> Result<(), DeliverError>;
}

/// Focused-target evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FocusEvidence {
    Editable {
        secure: bool,
        /// The selection in UTF-16 code units, when readable.
        selection: Option<Range<u64>>,
    },
    Opaque,
    Unavailable,
}

/// **Thread:** the AX worker only, never main (macOS); the implementation lives
/// there and keeps its native handles there.
pub trait FocusProbe {
    /// Probes the focused element of `pid`'s application.
    fn probe(&mut self, pid: i32) -> FocusEvidence;
}
