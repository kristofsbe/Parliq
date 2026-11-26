//! S4 GPU contention arm (12 §S4 gate 4): a Metal GEMM load that keeps the GPU busy while a
//! perf scenario runs. `gpu_load [--threads N] [--secs S]` loads the Nemotron encoder (a
//! stack of large matmuls) with `CPUAndGPU` compute units on N threads and predicts in a
//! loop; it prints the GPU's `Device Utilization %` (IOAccelerator, no sudo) once a second
//! so the run can show the load it was under. Dev tool only: never part of a bundle.

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("gpu_load needs macOS (Core ML / Metal)");
}

#[cfg(target_os = "macos")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use parliq_coreml::{ComputeUnits, CoreMlModel, DType, Tensor};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let val = |f: &str, d: u64| -> u64 {
        args.iter()
            .position(|a| a == f)
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(d)
    };
    let threads = val("--threads", 2) as usize;
    let secs = val("--secs", 3600);
    let root = std::env::var_os("PARLIQ_MODELS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("parliq-models")))
        .ok_or("set HOME or PARLIQ_MODELS")?
        .join("nemotron-en");
    let enc = root.join("encoder-v2/1120ms/encoder_int8_v2.mlmodelc");
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut workers = Vec::new();
    for _ in 0..threads {
        let enc = enc.clone();
        workers.push(std::thread::spawn(move || -> Result<u64, String> {
            let e = |x: parliq_coreml::CoreMlError| x.to_string();
            let m = CoreMlModel::load(&enc, ComputeUnits::CpuAndGpu).map_err(e)?;
            let mel = Tensor::zeros(&[1, 128, 121], DType::F32).map_err(e)?;
            mel.write_f32(&vec![-5.0; 128 * 121]).map_err(e)?;
            let len = Tensor::zeros(&[1], DType::I32).map_err(e)?;
            len.write_i32(&[121]).map_err(e)?;
            let ch = Tensor::zeros(&[1, 24, 70, 1024], DType::F32).map_err(e)?;
            let tm = Tensor::zeros(&[1, 24, 1024, 8], DType::F32).map_err(e)?;
            let cl = Tensor::zeros(&[1], DType::I32).map_err(e)?;
            let mut n = 0u64;
            while Instant::now() < deadline {
                m.predict(&[
                    ("mel", &mel),
                    ("mel_length", &len),
                    ("cache_channel", &ch),
                    ("cache_time", &tm),
                    ("cache_len", &cl),
                ])
                .map_err(e)?;
                n += 1;
            }
            Ok(n)
        }));
    }
    while Instant::now() < deadline && workers.iter().any(|w| !w.is_finished()) {
        std::thread::sleep(Duration::from_secs(1));
        let out = std::process::Command::new("ioreg")
            .args(["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"])
            .output()?;
        let s = String::from_utf8_lossy(&out.stdout);
        let util = s
            .split("\"Device Utilization %\"=")
            .nth(1)
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .unwrap_or("?");
        println!("gpu_util_pct {util}");
    }
    for w in workers {
        match w.join() {
            Ok(Ok(n)) => println!("predictions {n}"),
            Ok(Err(e)) => eprintln!("worker failed: {e}"),
            Err(_) => eprintln!("worker panicked"),
        }
    }
    Ok(())
}
