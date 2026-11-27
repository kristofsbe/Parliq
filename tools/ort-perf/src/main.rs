//! `parliq-ort-perf`: one arm of `xtask perf ort-stream` in a fresh process.
//!
//! ```text
//! parliq-ort-perf --model <root> --items <items.json> [--ep cpu|cuda] [--step-on-ep]
//!                 [--threads N] [--baseline-ms MS] [--idle-ms MS] [--gap-ms MS] [--no-preview]
//! ```
//!
//! Prints one JSON object per line on stdout (flushed per line): `phase` marks that the
//! parent tags its RSS/VRAM/CPU samples with, `loaded`, one `take` row per item, `done`.
//! `items.json` is `[{"id": "...", "wav": "/abs/16k-mono.wav"}, …]`.

use anyhow::{Context, Result, bail};
use parliq_ort::{OrtOptions, Provider};
use parliq_ort_perf::{Config, Pipeline, clock};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

fn emit(v: Value) {
    println!("{v}");
}

fn phase(name: &str) {
    emit(json!({ "event": "phase", "phase": name, "t_ns": clock() }));
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let val = |f: &str| {
        args.iter()
            .position(|a| a == f)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let num = |f: &str, d: u64| -> Result<u64> {
        val(f).map_or(Ok(d), |v| v.parse().with_context(|| format!("{f} {v}")))
    };
    let model = PathBuf::from(val("--model").context("--model <root>")?);
    let items: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(val("--items").context("--items <items.json>")?)
            .context("reading --items")?,
    )?;
    let provider = match val("--ep").as_deref().unwrap_or("cpu") {
        "cpu" => Provider::Cpu,
        "cuda" => Provider::Cuda { device: 0 },
        other => bail!("--ep {other}: cpu or cuda"),
    };
    let ort = OrtOptions {
        encoder_threads: val("--threads").map(|v| v.parse()).transpose()?,
        provider,
        step_on_provider: args.iter().any(|a| a == "--step-on-ep"),
        ..OrtOptions::default()
    };
    let preview = !args.iter().any(|a| a == "--no-preview");
    let sleep = |ms: u64| std::thread::sleep(Duration::from_millis(ms));

    emit(json!({ "event": "start", "pid": std::process::id(), "t_ns": clock() }));
    phase("baseline");
    sleep(num("--baseline-ms", 1_500)?);
    phase("loading");
    let mut p = Pipeline::start(&Config { model, ort })?;
    let l = p.load_info().clone();
    emit(json!({
        "event": "loaded",
        "t_ns": clock(),
        "load_ms": l.load_ms,
        "prewarm_ms": l.prewarm_ms,
        "runtime": l.runtime,
        "model_id": l.model_id,
        "chunk_samples": l.chunk_samples,
        "lead_in_samples": l.lead_in_samples,
    }));
    let idle = num("--idle-ms", 5_000)?;
    phase("idle_warm");
    sleep(idle);
    phase("takes");
    let gap = num("--gap-ms", 800)?;
    for (i, item) in items.iter().enumerate() {
        let id = item["id"].as_str().unwrap_or("?").to_owned();
        let wav = PathBuf::from(item["wav"].as_str().context("item without wav")?);
        let pcm =
            parliq_audio::wav::read_mono_16k(&wav).with_context(|| format!("{}", wav.display()))?;
        let out = p.take(&pcm, preview)?;
        let mut row = out.row;
        row["event"] = json!("take");
        row["id"] = json!(id);
        row["index"] = json!(i);
        row["t_ns"] = json!(clock());
        emit(row);
        sleep(gap);
    }
    phase("idle_after");
    sleep(idle);
    let ended = p.shutdown();
    emit(json!({ "event": "done", "t_ns": clock(), "engine_thread_ended": ended }));
    Ok(())
}
