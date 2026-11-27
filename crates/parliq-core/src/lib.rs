//! Shared Parliq types, defined once (02 · Core types).
//!
//! Every other crate imports these; none redefines them. Range endpoints are
//! exclusive. All times are signed `i64` microseconds from the physical press
//! unless a field name says otherwise (`*_host_ns`).

pub mod audio;
pub mod bench;
pub mod delivery;
pub mod design;
pub mod history;
pub mod ids;
pub mod profile;
pub mod residency;
pub mod settings;
pub mod text;
pub mod transcript;

pub use audio::*;
pub use delivery::{ClipboardDisposition, DeliveryEvidence, DeliveryOutcome, PasteRoute};
pub use ids::*;
pub use profile::Profile;
pub use residency::{PressureLevel, ResidencyState};
pub use settings::SettingsV1;
pub use text::{
    Authority, CleanPath, CleanRecord, Evidence, GuardId, GuardReport, HeldBack, HeldBy, Patch,
    PatchClass, PatchId, ProtectedKind, Reason, RuleId, SrcSpan, Stage, Suggestion, TermId,
    UserRuleId,
};
pub use transcript::*;
