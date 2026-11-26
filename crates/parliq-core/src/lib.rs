//! Shared Parliq types, defined once (02 · Core types).
//!
//! Every other crate imports these; none redefines them. Range endpoints are
//! exclusive. All times are signed `i64` microseconds from the physical press
//! unless a field name says otherwise (`*_host_ns`).

pub mod audio;
pub mod design;
pub mod ids;
pub mod profile;
pub mod text;
pub mod transcript;

pub use audio::*;
pub use ids::*;
pub use profile::Profile;
pub use transcript::*;
