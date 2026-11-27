//! Labs bench (09): the worker client ([`WorkerControl`]), scoring ([`score`]) and the
//! minimal bench runner and scorecard behind `cargo xtask bench` ([`bench`]). The same
//! worker client also runs the daily worker engine ([`daily`], 04 §5.2): the agent's
//! engine for models it doesn't run in-process.
//!
//! Built in M5: offline replay through a fresh `parliq-worker` per candidate, corpus
//! snapshots from History or the fixture clips stored as runs ([`run`]), the 09 scorer,
//! rusage energy, Cleanup A/B, and exports of stored runs ([`export`]).

pub mod admission;
pub mod bench;
pub mod cleanup_ab;
pub mod daily;
pub mod eta;
#[cfg(feature = "store")]
pub mod export;
pub mod metrics;
#[cfg(feature = "store")]
pub mod run;
pub mod score;
#[cfg(feature = "store")]
pub mod views;
mod worker;

pub use worker::{LabsError, PauseOutcome, WorkerControl, WorkerHandle};
