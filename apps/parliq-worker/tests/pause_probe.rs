//! Investigation probe (ADR "bench freeze"): how long a cooperative pause takes to be
//! acknowledged against a real model in the real worker, and how long one backend call
//! (one `Samples` push) lasts. Ignored by default; run it where the model is installed:
//!
//! ```sh
//! PARLIQ_PROBE_MODEL=nemotron-en-ort-1120ms-int8 \
//!   cargo test --release -p parliq-worker --test pause_probe -- --ignored --nocapture
//! ```
//!
//! The probe streams the model's LibriSpeech clips in a loop exactly like the bench (1.12 s
//! `Samples`, background timing mode) while another thread requests a pause at
//! pseudo-random moments with a 5 s grace (so nothing is hard-stopped), then resumes at
//! once. It prints the press → `Paused` distribution, the share under 02b's 40 ms grace,
//! and the worker's per-push compute split into encode and decode.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use parliq_core::{JobId, LeaseId, ModelId, Sha256};
use parliq_ipc::worker::{
    InputSource, ReplayMode, TimingMode, VerifiedModelInput, WorkInput, WorkUnit, WorkerConfig,
    pcm_sha256,
};
use parliq_labs::{PauseOutcome, WorkerControl};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_parliq-worker");
/// 02b grace and the bench's `Samples` size (1.12 s).
const GRACE_MS: f64 = 40.0;
const PUSH_FRAMES: usize = 17_920;

fn model_root() -> Option<PathBuf> {
    let id = std::env::var("PARLIQ_PROBE_MODEL").ok()?;
    let home = PathBuf::from(std::env::var_os("HOME")?);
    [
        home.join(".local/share/Parliq Dev/models/catalog")
            .join(&id),
        home.join("Library/Application Support/Parliq Dev/models/catalog")
            .join(&id),
    ]
    .into_iter()
    .find(|p| p.join("manifest.json").exists())
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(f64::total_cmp);
    let i = ((p / 100.0) * v.len() as f64).ceil() as usize;
    v[i.clamp(1, v.len()) - 1]
}

// Protects nothing on its own: the measurement behind the freeze ADR (why the cooperative
// pause never made the 40 ms grace on mini-m4).
#[test]
#[ignore = "needs an installed model; an investigation, not a gate"]
fn pause_ack_latency_against_a_real_model() {
    let Some(root) = model_root() else {
        eprintln!("skipped: set PARLIQ_PROBE_MODEL to an installed catalog model");
        return;
    };
    let m: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("manifest.json")).unwrap())
            .unwrap();
    let mut w = WorkerControl::spawn(Path::new(EXE), &[("PARLIQ_WORKER_LOG", "warn")]).unwrap();
    let job = JobId::new();
    let (load_us, runtime) = w
        .prepare(
            job,
            VerifiedModelInput {
                model: ModelId::new("probe").unwrap(),
                root_sha256: m["root_sha256"]
                    .as_str()
                    .unwrap()
                    .parse::<Sha256>()
                    .unwrap(),
                adapter_id: m["adapter_id"].as_str().unwrap().into(),
                root: root.clone(),
            },
            WorkerConfig {
                schema_version: 1,
                timing_mode: TimingMode::Background,
                engine_threads: None,
                prewarm: true,
                language: None,
            },
            Duration::from_secs(300),
        )
        .unwrap();
    eprintln!("prepared {runtime} in {:.0} ms", load_us as f64 / 1e3);
    // The clips ship with the ORT model; `PARLIQ_PROBE_CLIPS` points elsewhere for others.
    let clip_dir = std::env::var_os("PARLIQ_PROBE_CLIPS")
        .map_or_else(|| root.join("test_wavs"), PathBuf::from);
    let clips: Vec<Vec<i16>> = ["0.wav", "1.wav"]
        .iter()
        .map(|f| parliq_labs::bench::load_wav_i16(&clip_dir.join(f)).unwrap())
        .collect();

    let trials: usize = std::env::var("PARLIQ_PROBE_TRIALS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let running = Arc::new(AtomicBool::new(true));
    let in_unit = Arc::new(AtomicBool::new(false));
    let h = w.handle();
    let (r2, u2) = (running.clone(), in_unit.clone());
    let prober = std::thread::spawn(move || {
        let mut acks = Vec::new();
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut generation = 0;
        while acks.len() < trials && r2.load(Ordering::Acquire) {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            std::thread::sleep(Duration::from_millis(150 + (seed >> 33) % 450));
            if !u2.load(Ordering::Acquire) {
                continue;
            }
            generation += 1;
            match h.pause(job, generation, Duration::from_secs(5)).unwrap() {
                PauseOutcome::Paused { after, through } => {
                    acks.push((after.as_secs_f64() * 1e3, through.is_some()));
                }
                other => panic!("{other:?}"),
            }
            h.resume(job, generation).unwrap();
        }
        acks
    });
    let lease = LeaseId::new();
    let (mut pushes, mut compute, mut encode, mut decode, mut audio) =
        (0u64, 0u64, 0u64, 0u64, 0u64);
    let t0 = Instant::now();
    let mut ordinal = 0;
    while !prober.is_finished() && t0.elapsed() < Duration::from_secs(600) {
        let pcm = &clips[ordinal % clips.len()];
        let unit = WorkUnit {
            job,
            attempt: None,
            snapshot_ordinal: ordinal as u32,
            pass: 0,
            generation: 1,
            lease,
        };
        let input = WorkInput {
            source: InputSource::External {
                asset_id: "probe".into(),
            },
            audio_samples: pcm.len() as u64,
            audio_sha256: pcm_sha256(pcm),
            key_up_offset_ms: None,
            replay_mode: ReplayMode::Offline,
        };
        in_unit.store(true, Ordering::Release);
        let r = w
            .run_unit(unit, input, pcm, Duration::from_secs(120))
            .unwrap();
        in_unit.store(false, Ordering::Release);
        pushes += pcm.len().div_ceil(PUSH_FRAMES) as u64;
        compute += r.timing.compute_us - r.timing.keyup_to_text_us;
        encode += r.transcript.stats.encode_us.unwrap_or(0);
        decode += r.transcript.stats.decode_us.unwrap_or(0);
        audio += pcm.len() as u64;
        ordinal += 1;
    }
    running.store(false, Ordering::Release);
    let acks = prober.join().unwrap();
    w.shutdown(Duration::from_secs(2));

    let mut ms: Vec<f64> = acks.iter().map(|a| a.0).collect();
    let under = ms.iter().filter(|&&x| x <= GRACE_MS).count();
    let n = ms.len();
    eprintln!(
        "units {ordinal}, audio {:.1} s, pushes {pushes}: streaming compute per push {:.1} ms \
         (encode share {:.0} %, decode share {:.0} % of all compute incl. finalize)",
        audio as f64 / 16_000.0,
        compute as f64 / 1e3 / pushes as f64,
        100.0 * encode as f64 / (encode + decode).max(1) as f64,
        100.0 * decode as f64 / (encode + decode).max(1) as f64,
    );
    eprintln!(
        "pauses {n} (mid-unit {}): press → Paused p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms; \
         {under}/{n} within the {GRACE_MS} ms grace",
        acks.iter().filter(|a| a.1).count(),
        pct(&mut ms, 50.0),
        pct(&mut ms, 95.0),
        pct(&mut ms, 100.0),
    );
}
