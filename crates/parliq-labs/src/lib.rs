//! Labs bench (09): the worker client ([`WorkerControl`]), scoring ([`score`]) and the
//! minimal bench runner and scorecard behind `cargo xtask bench` ([`bench`]).
//!
//! Built in M5 so far: offline replay of external clips through a fresh `parliq-worker`
//! per candidate, WER-raw, simulated key-up → text, RTF and footprint. Corpus snapshots
//! from History, CWER/NER, energy and Cleanup A/B come next (09 §2–§5).

pub mod admission;
pub mod bench;
pub mod cleanup_ab;
pub mod metrics;
pub mod score;
mod worker;

pub use worker::{LabsError, PauseOutcome, WorkerControl, WorkerHandle};
