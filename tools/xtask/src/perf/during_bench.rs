//! `perf dictation-during-bench` (10 §3.1 #8, 09 §1 rule 3, M5 exit): release latency of
//! harness takes while the agent's bench thread loops a Labs bench through
//! `parliq-worker`, against quiet takes, in alternating blocks (quiet, bench, quiet,
//! bench) so host drift hits both cohorts alike.
//!
//! The bench is the ORT Nemotron candidate (`nemotron-en-ort-1120ms-int8`, CPU EP, the
//! worker at background QoS), or another installed model with `--bench-model` (the Core ML
//! `nemotron-en-v2-1120ms`), over the ORT model's two LibriSpeech clips and `hello.wav`, started and
//! stopped over the harness socket. Every take is spaced by the same gap in both cohorts;
//! the gap is longer than the 5 s resume interval, so at each bench-cohort key-down the
//! bench is computing again. Each press either finds the worker attached (the guard pauses
//! it within the 40 ms grace, or freezes it with `SIGSTOP`, or hard-stops it if the freeze
//! fails); the loop keeps one worker per block, so it is never between workers unless one
//! was killed (admission is already closed then). The stop summary lists
//! every pause with its outcome, how long each freeze lasted and how it ended, and whether
//! the bench lost in-flight work (a hard stop, or a freeze ended by a kill).
//!
//! Gate (10 §1.2): `I0–I3` (key-up → text observed) under bench within +10 % p50 and
//! +15 % p95 of quiet. On mini-m4 with harness edges this is preliminary; the M1 Pro run
//! decides.

use super::{PerfOpts, check, focus_target, sample, sample_end, stats, window};
use crate::e2e::{Session, held_take};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

/// The bench candidate (pinned in the catalog, ADR-061).
pub(super) const MODEL: &str = "nemotron-en-ort-1120ms-int8";
/// After `bench start`: worker spawn, model load and prewarm (~1–2 s on mini-m4).
const BENCH_WARM: Duration = Duration::from_secs(10);
/// 10 §1.2 `dictation-during-bench` budget.
const MAX_P50_RATIO: f64 = 1.10;
const MAX_P95_RATIO: f64 = 1.15;

pub(super) struct Out {
    pub takes: Vec<Value>,
    pub windows: Vec<Value>,
    pub report: Value,
}

fn bench_cmd(s: &mut Session, cmd: Value) -> Result<Value> {
    s.send(&cmd)?;
    s.until("bench reply", |v| v.get("bench").is_some())
}

pub(super) fn drive(
    s: &mut Session,
    o: &PerfOpts,
    pid: i32,
    wav: &Path,
    target: &Path,
    shot: &Path,
    app: &Path,
) -> Result<Out> {
    let root = crate::root();
    let home = std::env::var_os("HOME").context("HOME")?;
    let resolver = crate::bench::Resolver::new(
        parliq_core::Profile::Dev,
        &Path::new(&home).join("Library/Application Support"),
    );
    let model = o.bench_model.as_deref().unwrap_or(MODEL);
    let cand = resolver.candidate(model).with_context(|| {
        format!("the bench candidate (fetch it: cargo xtask model fetch {model} --dev)")
    })?;
    // The ORT model's two LibriSpeech clips for every candidate, so runs compare.
    let clips = resolver
        .candidate(MODEL)
        .with_context(|| format!("the bench clips (cargo xtask model fetch {MODEL} --dev)"))?;
    let wavs = vec![
        clips.model.root.join("test_wavs/0.wav"),
        clips.model.root.join("test_wavs/1.wav"),
        root.join("fixtures/e2e/hello.wav"),
    ];
    let worker = app.join("Contents/Helpers/parliq-worker");
    ensure!(
        worker.exists(),
        "no worker in the bundle: {}",
        worker.display()
    );
    let start = json!({
        "bench": "start",
        "worker": worker,
        "model": cand.model,
        "backend": cand.backend,
        "wavs": wavs,
    });

    // Engine load and first-launch work settle before anything is measured.
    std::thread::sleep(Duration::from_secs(10));
    focus_target(target);
    let _ = crate::sh::cmd("screencapture", &["-x", &shot.to_string_lossy()]).status();
    let per_block = (o.takes / 2).max(1);
    // Between takes in both cohorts (`--gap-ms`, default 6.5 s): the 5 s resume interval
    // plus time for the bench to be back at work. Longer gaps let the respawned worker
    // finish loading, so presses land mid-compute instead of mid-load.
    let gap = Duration::from_millis(o.gap_ms);
    let mut takes = Vec::new();
    let mut windows = Vec::new();
    let mut blocks = Vec::new();
    for (bi, cohort) in ["quiet", "bench", "quiet", "bench"].into_iter().enumerate() {
        let mut presses_before = 0;
        if cohort == "bench" {
            let r = bench_cmd(s, start.clone())?;
            if r["bench"] != "started" {
                bail!("bench did not start: {r}");
            }
            std::thread::sleep(BENCH_WARM);
            let st = bench_cmd(s, json!({ "bench": "status" }))?;
            presses_before = st["summary"]["presses"].as_u64().unwrap_or(0);
            ensure!(
                st["summary"]["failures"].as_u64() == Some(0),
                "bench failing before the first take: {st}"
            );
        }
        let a = sample(pid);
        let t0 = Instant::now();
        for _ in 0..per_block {
            focus_target(target);
            let mut t = held_take(s, wav, true, 0)?;
            t["cohort"] = json!(cohort);
            t["block"] = json!(bi);
            takes.push(t);
            std::thread::sleep(gap);
        }
        let b = sample_end(pid);
        windows.push(window(
            &format!("block{bi}_{cohort}"),
            &a,
            &b,
            "agent process over the block (takes, outcome holds and gaps)",
        ));
        let mut block = json!({
            "block": bi,
            "cohort": cohort,
            "takes": per_block,
            "seconds": t0.elapsed().as_secs_f64(),
        });
        if cohort == "bench" {
            let r = bench_cmd(s, json!({ "bench": "stop" }))?;
            let sum = &r["summary"];
            let presses = sum["presses"].as_u64().unwrap_or(0) - presses_before;
            let pauses: Vec<Value> = sum["pauses"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|p| p["press"].as_u64().unwrap_or(0) > presses_before)
                .collect();
            block["presses"] = json!(presses);
            block["pauses"] = json!(pauses);
            block["loops"] = sum["loops"].clone();
            block["units"] = sum["units"].clone();
            block["workers"] = sum["workers"].clone();
            block["failures"] = sum["failures"].clone();
            block["last_error"] = sum["last_error"].clone();
            // Let the stopped worker's exit settle before the quiet block.
            std::thread::sleep(Duration::from_secs(2));
        }
        blocks.push(block);
    }
    Ok(Out {
        takes,
        windows,
        report: json!({
            "candidate": model,
            "backend": cand.backend,
            "clips": wavs,
            "gap_ms": o.gap_ms,
            "blocks": blocks,
        }),
    })
}

fn ratio(a: &Value, b: &Value, key: &str) -> Option<f64> {
    let (x, y) = (b[key].as_f64()?, a[key].as_f64()?);
    (y > 0.0).then(|| x / y)
}

/// Cohort statistics and the gate, from the generic take rows and the drive report.
pub(super) fn analyze(take_rows: &[Value], report: &mut Value) -> Vec<Value> {
    let col = |cohort: &str, key: &str| -> Vec<f64> {
        take_rows
            .iter()
            .filter(|t| t["cohort"] == cohort)
            .filter_map(|t| t[key].as_f64())
            .collect()
    };
    let mut cohorts = serde_json::Map::new();
    for c in ["quiet", "bench"] {
        cohorts.insert(
            c.into(),
            json!({
                "key_up_to_text_observed_ms_I0_I3": stats(&col(c, "key_up_to_text_observed_ms")),
                "key_up_to_transcript_ms": stats(&col(c, "key_up_to_transcript_ms")),
                "fence_ready_to_transcript_ms_I1": stats(&col(c, "fence_ready_to_transcript_ms")),
                "transcript_to_paste_dispatched_ms_I2": stats(&col(c, "transcript_to_paste_dispatched_ms")),
            }),
        );
    }
    let k = "key_up_to_text_observed_ms_I0_I3";
    let (q, b) = (&cohorts["quiet"][k], &cohorts["bench"][k]);
    let p50 = ratio(q, b, "p50");
    let p95 = ratio(q, b, "p95");
    let tr = "key_up_to_transcript_ms";
    let tr_p50 = ratio(&cohorts["quiet"][tr], &cohorts["bench"][tr], "p50");
    let tr_p95 = ratio(&cohorts["quiet"][tr], &cohorts["bench"][tr], "p95");

    let blocks = report["blocks"].as_array().cloned().unwrap_or_default();
    let mut pauses = Vec::new();
    let (mut presses, mut failures, mut units, mut workers) = (0, 0, 0, 0);
    for bl in blocks.iter().filter(|b| b["cohort"] == "bench") {
        workers += bl["workers"].as_u64().unwrap_or(0);
        presses += bl["presses"].as_u64().unwrap_or(0);
        failures += bl["failures"].as_u64().unwrap_or(0);
        units += bl["units"].as_u64().unwrap_or(0);
        pauses.extend(bl["pauses"].as_array().cloned().unwrap_or_default());
    }
    let count = |o: &str| pauses.iter().filter(|p| p["outcome"] == o).count();
    let (coop, frozen, hard, gone) = (
        count("paused"),
        count("frozen"),
        count("hard_stopped"),
        count("worker_gone"),
    );
    let lost = pauses.iter().filter(|p| p["lost_work"] == true).count();
    let frozen_ms: Vec<f64> = pauses
        .iter()
        .filter_map(|p| p["frozen_ms"].as_f64())
        .collect();
    let thawed = pauses
        .iter()
        .filter(|p| p["freeze_end"] == "thawed")
        .count();
    let totals: Vec<f64> = pauses
        .iter()
        .filter_map(|p| p["total_ms"].as_f64())
        .collect();
    let coop_ms: Vec<f64> = pauses
        .iter()
        .filter(|p| p["outcome"] == "paused")
        .filter_map(|p| p["total_ms"].as_f64())
        .collect();
    let wake: Vec<f64> = pauses
        .iter()
        .filter_map(|p| p["wake_ms"].as_f64())
        .collect();
    report["cohorts"] = Value::Object(cohorts.clone());
    report["ratios"] = json!({
        "I0_I3_p50": p50, "I0_I3_p95": p95,
        "key_up_to_transcript_p50": tr_p50, "key_up_to_transcript_p95": tr_p95,
        "budget": { "p50": MAX_P50_RATIO, "p95": MAX_P95_RATIO },
    });
    report["pauses"] = json!({
        "bench_presses": presses,
        "cooperative": coop,
        "frozen": frozen,
        "frozen_thawed": thawed,
        "hard_stopped": hard,
        "lost_in_flight_work": lost,
        "frozen_for_ms": stats(&frozen_ms),
        "worker_gone": gone,
        "no_worker_attached": (presses as usize).saturating_sub(pauses.len()),
        "press_to_settled_ms": stats(&totals),
        "press_to_cooperative_ack_ms": stats(&coop_ms),
        "press_to_guard_wake_ms": stats(&wake),
        "bench_units": units,
        "bench_workers": workers,
        "bench_failures": failures,
        "list": pauses,
    });
    let fmt = |r: Option<f64>| {
        r.map_or("unavailable".into(), |x| {
            format!("{:+.1}%", (x - 1.0) * 100.0)
        })
    };
    vec![
        check(
            "bench_ran_during_takes",
            units > 0 && !pauses.is_empty() && failures == 0,
            format!(
                "{units} bench units, {} pauses, {failures} bench failures",
                pauses.len()
            ),
        ),
        check(
            "pause_freeze_or_hard_stop_succeeds",
            gone == 0 && (coop + frozen + hard) == pauses.len(),
            format!(
                "{coop} cooperative, {frozen} frozen, {hard} hard stops, {gone} found the worker gone, of {} pauses ({presses} bench-cohort presses)",
                pauses.len()
            ),
        ),
        check(
            "no_bench_work_lost_to_hard_stops",
            lost == 0,
            format!(
                "{lost} presses threw away the in-flight unit ({hard} hard stops, {} freezes ended by a kill); {thawed} freezes thawed",
                lost.saturating_sub(hard)
            ),
        ),
        check(
            "release_latency_p50_within_10pct",
            p50.is_some_and(|r| r <= MAX_P50_RATIO),
            format!("I0–I3 p50 bench vs quiet {} (budget +10%)", fmt(p50)),
        ),
        check(
            "release_latency_p95_within_15pct",
            p95.is_some_and(|r| r <= MAX_P95_RATIO),
            format!("I0–I3 p95 bench vs quiet {} (budget +15%)", fmt(p95)),
        ),
    ]
}

/// The scenario's Markdown section (generated; never retype numbers).
pub(super) fn markdown(r: &Value) -> String {
    let d = &r["dictation_during_bench"];
    let f = |v: &Value| v.as_f64().map_or("–".into(), |x| format!("{x:.1}"));
    let pct = |v: &Value| {
        v.as_f64()
            .map_or("–".into(), |x| format!("{:+.1}%", (x - 1.0) * 100.0))
    };
    let mut s = format!(
        "\n## dictation-during-bench\n\nBench candidate `{}` ({}).\n\n",
        d["candidate"].as_str().unwrap_or("?"),
        d["backend"].as_str().unwrap_or("?"),
    );
    s.push_str(
        "| cohort | n | I0–I3 p50 | p95 | key-up → transcript p50 | p95 | I1 p50 |\n|---|---|---|---|---|---|---|\n",
    );
    for c in ["quiet", "bench"] {
        let m = &d["cohorts"][c];
        let o = &m["key_up_to_text_observed_ms_I0_I3"];
        let t = &m["key_up_to_transcript_ms"];
        s += &format!(
            "| {c} | {} | {} | {} | {} | {} | {} |\n",
            o["n"],
            f(&o["p50"]),
            f(&o["p95"]),
            f(&t["p50"]),
            f(&t["p95"]),
            f(&m["fence_ready_to_transcript_ms_I1"]["p50"])
        );
    }
    let ra = &d["ratios"];
    let p = &d["pauses"];
    s += &format!(
        "\nBench vs quiet: I0–I3 p50 {}, p95 {} (budget +10% / +15%); key-up → transcript p50 {}, p95 {}.\n\n\
         Pauses: {} bench-cohort presses → {} cooperative, {} frozen ({} thawed, frozen p50 {} ms, max {} ms), {} hard stops, {} with no worker attached, {} found the worker gone; \
         {} presses lost in-flight bench work. Press → settled p50 {} ms, p95 {} ms; press → guard wake p50 {} ms. {} bench units ran on {} worker(s), {} bench failures.\n",
        pct(&ra["I0_I3_p50"]),
        pct(&ra["I0_I3_p95"]),
        pct(&ra["key_up_to_transcript_p50"]),
        pct(&ra["key_up_to_transcript_p95"]),
        p["bench_presses"],
        p["cooperative"],
        p["frozen"],
        p["frozen_thawed"],
        f(&p["frozen_for_ms"]["p50"]),
        f(&p["frozen_for_ms"]["max"]),
        p["hard_stopped"],
        p["no_worker_attached"],
        p["worker_gone"],
        p["lost_in_flight_work"],
        f(&p["press_to_settled_ms"]["p50"]),
        f(&p["press_to_settled_ms"]["p95"]),
        f(&p["press_to_guard_wake_ms"]["p50"]),
        p["bench_units"],
        p["bench_workers"],
        p["bench_failures"],
    );
    s
}
