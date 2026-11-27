//! Speech engine contracts, the engine thread and residency (04 §2, §7).
//!
//! [`SpeechEngine`] (immutable weights) and [`EngineSession`] (per-take state) live on the
//! engine thread only and carry no `Send` bound; every other thread talks to them through
//! the `Send + Clone` [`EngineHandle`].

pub mod bias;
mod boost;
mod handle;
pub mod residency;
pub mod segmented;
mod traits;

pub use boost::ClockBoost;
pub use handle::{
    EngineHandle, FinalizeReply, Loader, PREVIEW_INTERVAL, PreviewObserver, ResidencyObserver,
    ResidentOptions,
};
pub use residency::{Dwell, Residency, ResidencyAction, ResidencyEvent};
pub use segmented::{SegmentDecoder, SegmentedEngine};
pub use traits::*;
