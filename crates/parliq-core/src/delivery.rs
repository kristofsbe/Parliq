//! Delivery result types (06 · Plan preparation, Verification and outcome), defined once:
//! `parliq-deliver` produces them, `parliq-store` persists them.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryOutcome {
    Inserted,
    Unconfirmed,
    Failed,
    Draft,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryEvidence {
    ExactText,
    CaretAndSelection,
    DispatchOnly,
    ObservedMismatch,
    CrashUncertain,
    NotDispatched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardDisposition {
    /// Never staged: the board is as the user left it.
    Unchanged,
    Restored,
    /// Someone wrote the board after staging; their content wins.
    Superseded,
    RestoreFailed,
}

/// The route actually used, persisted in `delivery_attempts.route` (02b).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteRoute {
    ToPid,
    Hid,
    SendInput,
    VirtualKeyboard,
    InputMethod,
    Portal,
    /// snake_case alone would give "x_test".
    #[serde(rename = "xtest")]
    XTest,
}
