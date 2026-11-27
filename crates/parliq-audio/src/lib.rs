//! Portable capture pipeline (03): raw-block ring, warm pre-roll and the
//! start-coverage test, clock calibration, the capture owner with its resampler,
//! speech gate, release fence and onset-clip detector, and the spool writer and
//! recovery reader, and the stateful log-mel front end (05 §2). DTX intervals are still to
//! come.
//!
//! Platform-free by rule: native drivers live behind
//! [`parliq_platform::MicDriver`] and write into [`ring::RingProducer`].

pub mod capture;
pub mod clock;
pub mod fence;
pub mod gate;
pub mod mel;
pub mod onset;
pub mod preroll;
pub mod resample;
pub mod ring;
pub mod segment;
pub mod spool;
pub mod wav;

pub use clock::{DriftReport, fit_drift};
pub use preroll::{Coverage, PreRoll, StartDecision};
pub use ring::{RingConfig, RingConsumer, RingProducer, RingStats, raw_ring};
