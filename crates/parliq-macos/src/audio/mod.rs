//! Microphone capture (03): CoreAudio device queries, the input-only AUHAL
//! [`MicDriver`](parliq_platform::MicDriver), the optional `cpal` comparator
//! and the S8 measurement mode.

pub mod alloc_audit;
pub mod auhal;
#[cfg(feature = "cpal")]
pub mod cpal_driver;
pub mod devices;
pub mod ffi;
pub mod s8;

pub use auhal::{AuhalDriver, CallbackStats};
