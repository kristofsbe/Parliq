//! Portable delivery logic (06): the hold/latch reducer, the delivery plan, the
//! clipboard transaction rules, pre-dispatch validation and the outcome reducer.
//! Native posting lives in the platform crates behind `parliq-platform`'s delivery
//! traits.

pub mod clipboard;
pub mod hold;
pub mod outcome;
pub mod plan;
pub mod preflight;
pub mod route;
pub mod slot;

pub use clipboard::{
    ClipboardLease, LeasePermit, ReadGuard, ReadMissed, Saturated, SnapshotRead, StallGate,
};
pub use hold::{HoldAction, HoldConfig, HoldReducer, KeyInput};
pub use outcome::{
    Attempt, AttemptTimes, ClipboardDisposition, DeliveryEvidence, DeliveryOutcome, DeliveryReason,
    DeliveryReceipt, Observation, Step, Verdict,
};
pub use plan::*;
pub use preflight::{
    BaselineCheck, FocusCheck, FrontAppTracker, Grace, Preflight, compare_focus,
    target_bundle_matches,
};
pub use route::{TextRoute, after_delivery, before_delivery};
pub use slot::DispatchSlot;
