//! SQL codes for the delivery result types (defined once in `parliq-core`).

use crate::codes::{Code, codes};
pub use parliq_core::{ClipboardDisposition, DeliveryEvidence, DeliveryOutcome, PasteRoute};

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

/// `takes.output_state` code for an automatic attempt with this outcome.
pub(crate) fn output_state(outcome: DeliveryOutcome) -> &'static str {
    outcome.as_sql()
}
