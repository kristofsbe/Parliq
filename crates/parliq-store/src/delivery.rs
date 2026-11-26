//! Delivery result types from 06 §Delivery plan, as the store persists them.
//!
//! 02 says these are shared types, defined once. `parliq-core` doesn't carry them
//! yet, so they live here until they move to core (or to `parliq-deliver`'s
//! serializable receipt). Moving them is mechanical: the SQL codes are a
//! store-local trait impl in this file, so only the type definitions move and the
//! `codes!` impls stay.

use crate::codes::{Code, codes};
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
    Unchanged,
    Restored,
    Superseded,
    RestoreFailed,
}

/// The route actually used, persisted in `delivery_attempts.route`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteRoute {
    ToPid,
    Hid,
    SendInput,
    VirtualKeyboard,
    InputMethod,
    Portal,
    #[serde(rename = "xtest")] // snake_case alone would give "x_test"
    XTest,
}

codes!(DeliveryOutcome, "delivery_attempts.outcome", {
    DeliveryOutcome::Inserted => "inserted",
    DeliveryOutcome::Unconfirmed => "unconfirmed",
    DeliveryOutcome::Failed => "failed",
    DeliveryOutcome::Draft => "draft",
});
codes!(DeliveryEvidence, "delivery_attempts.evidence", {
    DeliveryEvidence::ExactText => "exact_text",
    DeliveryEvidence::CaretAndSelection => "caret_and_selection",
    DeliveryEvidence::DispatchOnly => "dispatch_only",
    DeliveryEvidence::ObservedMismatch => "observed_mismatch",
    DeliveryEvidence::CrashUncertain => "crash_uncertain",
    DeliveryEvidence::NotDispatched => "not_dispatched",
});
codes!(ClipboardDisposition, "delivery_attempts.clipboard", {
    ClipboardDisposition::Unchanged => "unchanged",
    ClipboardDisposition::Restored => "restored",
    ClipboardDisposition::Superseded => "superseded",
    ClipboardDisposition::RestoreFailed => "restore_failed",
});
codes!(PasteRoute, "delivery_attempts.route", {
    PasteRoute::ToPid => "to_pid",
    PasteRoute::Hid => "hid",
    PasteRoute::SendInput => "send_input",
    PasteRoute::VirtualKeyboard => "virtual_keyboard",
    PasteRoute::InputMethod => "input_method",
    PasteRoute::Portal => "portal",
    PasteRoute::XTest => "xtest",
});

impl DeliveryOutcome {
    /// `takes.output_state` code for an automatic attempt with this outcome.
    pub(crate) fn output_state(self) -> &'static str {
        self.as_sql()
    }
}
