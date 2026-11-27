//! Counts where ORT places a graph's nodes under the CUDA EP, and the host↔device copies
//! it inserts: `ort_placement <model.onnx>` (needs the `cuda` feature and the CUDA 13 and
//! cuDNN 9 libraries). The INT8 encoder keeps its quantize and integer-matmul nodes on the
//! CPU EP, which is why the CUDA arm runs the FP32 export (ADR-0XX).
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

static TO_DEVICE: AtomicUsize = AtomicUsize::new(0);
static TO_HOST: AtomicUsize = AtomicUsize::new(0);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .ok_or("usage: ort_placement <model.onnx>")?;
    let env = ort::init()
        .with_telemetry(false)
        .with_logger(Arc::new(
            |_: ort::logging::LogLevel, _: &str, _: &str, _: &str, m: &str| {
                if m.contains("MemcpyFromHost") {
                    TO_DEVICE.fetch_add(1, Ordering::Relaxed);
                } else if m.contains("MemcpyToHost") {
                    TO_HOST.fetch_add(1, Ordering::Relaxed);
                } else if m.contains("placed on") {
                    println!("{}", m.trim());
                }
            },
        ))
        .build()?;
    let s = ort::session::Session::builder(&env)?
        .with_log_level(ort::logging::LogLevel::Verbose)?
        .with_execution_providers([ort::ep::CUDA::default().build().error_on_failure()])?
        .commit_from_file(&path)?;
    drop(s);
    println!(
        "copies inserted: {} to device, {} to host",
        TO_DEVICE.load(Ordering::Relaxed),
        TO_HOST.load(Ordering::Relaxed)
    );
    Ok(())
}
