//! Portable capture pipeline (03): raw-block ring, warm pre-roll and the
//! start-coverage test, clock calibration. The timeline, fence, gate, mel and
//! spool arrive with M1 (docs/plan/docs/14-milestones.md).
//!
//! Platform-free by rule: native drivers live behind
//! [`parliq_platform::MicDriver`] and write into [`ring::RingProducer`].

pub mod capture;
pub mod clock;
pub mod fence;
pub mod gate;
pub mod onset;
pub mod preroll;
pub mod resample;
pub mod ring;
pub mod spool;
pub mod wav;

pub use clock::{DriftReport, fit_drift};
pub use preroll::{Coverage, PreRoll, StartDecision};
pub use ring::{RingConfig, RingConsumer, RingProducer, RingStats, raw_ring};
