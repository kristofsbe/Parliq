//! `s8`: S8 capture measurements from the installed dev agent (12 §S8).
//!
//! Like `s9`, the agent is launched through LaunchServices (`open -n -W`) so
//! TCC attributes microphone access to the signed bundle. Results land in
//! `results/s8/<unix>-<host>.json`; `bench/spikes/s8.md` explains them.
//!
//! `--bundle` rebuilds and installs the dev bundle with the cpal comparator
//! first, so the MBP session is one command. `--tone` (mini-m4 only) adds a
//! signal check: ffmpeg plays a tone into BlackHole 2ch while the agent
//! captures, proving real samples flow through the AUHAL path.

use crate::bundle::{self, BundleOpts, installed_path};
use crate::sh::{cmd, output_any, run};
use anyhow::{Context, Result, ensure};
use parliq_core::Profile;
use serde_json::Value;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Flags handled here and not forwarded to the agent.
const LOCAL_FLAGS: &[&str] = &["--bundle", "--tone"];
const LOCAL_VALUES: &[&str] = &["--out"];

pub fn s8(rest: &[String]) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "run on a Mac: `cargo xtask mini s8 …` or on the MBP directly"
    );
    let flag = |f: &str| rest.iter().any(|a| a == f);
    let value = |f: &str| {
        rest.iter()
            .position(|a| a == f)
            .and_then(|i| rest.get(i + 1))
            .cloned()
    };
    if flag("--bundle") {
        bundle::bundle(&BundleOpts {
            profile: Profile::Dev,
            install: true,
            harness: false,
            s8: true,
            release: true,
        })?;
    }
    let app = installed_path(Profile::Dev)?;
    ensure!(
        app.exists(),
        "{} not installed; run `cargo xtask s8 --bundle` or `cargo xtask bundle --dev --install --s8`",
        app.display()
    );
    let label = value("--label").unwrap_or_else(short_hostname);
    let dir = crate::root().join("results/s8");
    std::fs::create_dir_all(&dir)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    // The agent runs with cwd `/` under LaunchServices, so paths must be absolute.
    let out = match value("--out") {
        Some(p) => std::path::absolute(p)?,
        None => dir.join(format!("{ts}-{label}.json")),
    };

    let mut forwarded: Vec<String> = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if LOCAL_FLAGS.contains(&a.as_str()) {
            i += 1;
        } else if LOCAL_VALUES.contains(&a.as_str()) || a == "--label" {
            i += 2;
        } else {
            forwarded.push(a.clone());
            i += 1;
        }
    }
    forwarded.extend(["--label".to_string(), label.clone()]);

    println!("S8: running from {} (this takes minutes)", app.display());
    let power = power_source();
    let mut report = launch(&app, &out, &forwarded)?;
    report["power_source"] = Value::String(power);
    std::fs::write(&out, serde_json::to_string_pretty(&report)?)?;

    if flag("--tone") {
        let tone_out = dir.join(format!("{ts}-{label}-tone.json"));
        let signal = tone_check(&app, &tone_out, &label)?;
        report["signal_with_tone"] = signal["signal"].clone();
        std::fs::write(&out, serde_json::to_string_pretty(&report)?)?;
    }
    summarize(&report);
    println!("wrote {}", out.display());
    Ok(())
}

fn launch(app: &Path, out: &Path, args: &[String]) -> Result<Value> {
    let _ = std::fs::remove_file(out);
    let app_s = app.to_string_lossy().to_string();
    let out_s = out.to_string_lossy().to_string();
    let mut argv: Vec<&str> = vec!["-n", "-W", &app_s, "--args", "--s8", &out_s];
    argv.extend(args.iter().map(String::as_str));
    // The agent exits non-zero when a phase failed; the JSON is the verdict.
    let _ = run(&mut cmd("open", &argv));
    let text = std::fs::read_to_string(out).with_context(|| format!("no report at {out_s}"))?;
    serde_json::from_str(&text).context("parsing the S8 report")
}

/// Plays a 440 Hz tone into BlackHole 2ch (device index 0 on mini-m4) while
/// the agent captures the default input for a few seconds.
fn tone_check(app: &Path, out: &Path, label: &str) -> Result<Value> {
    let mut tone = cmd(
        "ffmpeg",
        &[
            "-hide_banner",
            "-loglevel",
            "error",
            "-re",
            "-f",
            "lavfi",
            "-i",
            "sine=f=440:d=8",
            "-f",
            "audiotoolbox",
            "-audio_device_index",
            &crate::e2e::blackhole_index()?,
            "-",
        ],
    )
    .spawn()
    .context("starting ffmpeg (needed for --tone)")?;
    std::thread::sleep(Duration::from_millis(800));
    let args: Vec<String> = ["--phases", "signal", "--signal-secs", "3", "--label", label]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let r = launch(app, out, &args);
    let _ = tone.kill();
    let _ = tone.wait();
    r
}

/// `AC Power` or `Battery Power` plus charge, from `pmset` (10 §3.2).
fn power_source() -> String {
    let (_, s) = output_any(&mut cmd("pmset", &["-g", "batt"]));
    let mut lines = s.lines();
    let source = lines
        .next()
        .and_then(|l| l.split('\'').nth(1))
        .unwrap_or("unknown")
        .to_string();
    let charge = lines
        .next()
        .and_then(|l| l.split_whitespace().find(|w| w.ends_with("%;")))
        .map(|w| w.trim_end_matches(';').to_string());
    match charge {
        Some(c) => format!("{source} {c}"),
        None => source,
    }
}

fn short_hostname() -> String {
    let (_, h) = output_any(&mut cmd("hostname", &["-s"]));
    if h.is_empty() { "unknown".into() } else { h }
}

fn summarize(r: &Value) {
    println!(
        "mic permission: {}  power: {}",
        r["mic_permission"], r["power_source"]
    );
    println!(
        "cg event timestamp domain: {}",
        r["clock"]["cg_event_timestamp_domain"]
    );
    println!(
        "rt callback allocs: {}",
        r["alloc_audit"]["rt_callback_allocs"]
    );
    for dev in r["cold_open"].as_array().into_iter().flatten() {
        println!(
            "cold open: {} ({}) route changed: {}",
            dev["device_name"], dev["transport"], dev["output_route"]["changed"]
        );
        for b in dev["backends"].as_array().into_iter().flatten() {
            let d = |k: &str, p: &str| b[k][p].clone();
            println!(
                "  {:<15} ok {}/{} not-cold {}  first sample p50/p95 {}/{} µs  ingress ready p50/p95 {}/{} µs",
                b["backend"].as_str().unwrap_or("?"),
                b["ok"],
                b["trials"],
                b["not_cold"],
                d("press_to_first_sample_ts_us", "p50"),
                d("press_to_first_sample_ts_us", "p95"),
                d("press_to_ingress_ready_us", "p50"),
                d("press_to_ingress_ready_us", "p95"),
            );
        }
    }
    let w = &r["warm_window"];
    if !w.is_null() {
        println!(
            "warm window: {} baseline {}",
            w["device_name"], w["baseline_mic_closed"]
        );
        for v in w["variants"].as_array().into_iter().flatten() {
            println!(
                "  {:<15} delta {}  drift {}",
                v["ingress_mode"].as_str().unwrap_or("?"),
                v["delta_vs_baseline"],
                v["clock_drift"]
            );
        }
    }
    if !r["signal_with_tone"].is_null() {
        println!("signal with tone: {}", r["signal_with_tone"]);
    }
}
