//! Speech engine contracts and the engine thread (04 §2).
//!
//! [`SpeechEngine`] (immutable weights) and [`EngineSession`] (per-take state) live on the
//! engine thread only and carry no `Send` bound; every other thread talks to them through
//! the `Send + Clone` [`EngineHandle`].

mod handle;
mod traits;

pub use handle::{EngineHandle, FinalizeReply};
pub use traits::*;
