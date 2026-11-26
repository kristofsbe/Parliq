//! Core ML backend (04). Native code lives here, behind `cfg(target_os = "macos")`.
//!
//! On other targets the crate is empty. On macOS it exposes the thin `objc2-core-ml` layer the
//! S1 probe (`examples/s1_probe.rs`) and, later, the engine adapters build on:
//! [`CoreMlModel`] (load with explicit compute units, describe I/O, predict inside an
//! autorelease pool), [`Tensor`] (typed `MLMultiArray` with stride-aware reads and writes),
//! [`compute_plan`] (`MLComputePlan` preferred-device ratios) and [`footprint`]
//! (`proc_pid_rusage` `RUSAGE_INFO_V6`). [`accelerate`] runs the `decoder.parliq-bin` predictor +
//! joint with `cblas_sgemv` and vForce (S2b).
//!
//! None of these types are `Send`: native Core ML objects stay on the thread that made them
//! (04 §2.2 engine-thread confinement).

#[cfg(target_os = "macos")]
pub mod accelerate;
#[cfg(target_os = "macos")]
mod error;
#[cfg(target_os = "macos")]
pub mod footprint;
#[cfg(target_os = "macos")]
mod model;
#[cfg(target_os = "macos")]
pub mod nemotron;
#[cfg(target_os = "macos")]
mod plan;
#[cfg(target_os = "macos")]
mod tensor;

#[cfg(target_os = "macos")]
pub use error::CoreMlError;
#[cfg(target_os = "macos")]
pub use model::{ComputeUnits, CoreMlModel, FeatureInfo, ModelIo, Outputs};
#[cfg(target_os = "macos")]
pub use plan::{Placement, compute_plan};
#[cfg(target_os = "macos")]
pub use tensor::{DType, Tensor};
