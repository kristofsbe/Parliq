//! `perf physical [--file <path>] [--normal] [--record]`: the speed budgets from real use
//! (10 §1.2, ADR-0XX).
//!
//! Reads the agent's physical-take log (`timings.jsonl` in the profile's data directory,
//! one line per finished take, written after delivery) and summarizes it into p50/p95 per
//! 10 §1.2 cohort. A line counts toward a budget only when both of its edges came from the
//! event tap (`edges: physical`) and it was written on the M1 Pro (AGENTS.md · Machines);
//! the report is `budget_eligible` only when every row comes from such lines. Otherwise it
//! summarizes every line as functional/preliminary and judges nothing. Runs anywhere: on
//! the MBP against its own log, or on desk-1 with `--file`.

use crate::sh::{cmd, git_rev, output};
use anyhow::{Context, Result};
use parliq_core::Profile;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// The log the installed agent of `profile` writes.
pub fn default_log(profile: Profile) -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Library/Application Support")
        .join(profile.store_dir_name())
        .join("timings.jsonl")
}

/// One 10 §1.2 row: which lines, which field, and its budget in ms (`None` = report only).
struct Row {
    key: &'static str,
    cohort: &'static str,
    field: &'static str,
    p50: Option<f64>,
    p95: Option<f64>,
    note: &'static str,
    pick: fn(&Value) -> bool,
}

fn warm(v: &Value) -> bool {
    v["capture_start"] == "warm"
}
fn cold(v: &Value) -> bool {
    v["capture_start"] == "cold"
}
fn within_120s(v: &Value) -> bool {
    v["audio_ms"].as_f64().is_some_and(|ms| ms <= 120_000.0)
}

const ROWS: &[Row] = &[
    Row {
        key: "key_up_to_text_observed",
        cohort: "warm takes ≤ 120 s",
        field: "key_up_to_text_observed_ms",
        p50: Some(150.0),
        p95: Some(300.0),
        note: "headline F1 gate; only takes whose evidence proved the exact text (Inserted)",
        pick: |v| warm(v) && within_120s(v),
    },
    Row {
        key: "key_up_to_paste_posted_quiet",
        cohort: "warm quiet release",
        field: "key_up_to_paste_posted_ms",
        p50: Some(65.0),
        p95: Some(110.0),
        note: "`I0+I1+I2` on releases with no speech-extended tail; budget [unverified]",
        pick: |v| warm(v) && within_120s(v) && v["extended_for_speech"] == false,
    },
    Row {
        key: "press_to_ready_cue_warm",
        cohort: "warm mic",
        field: "press_to_ready_cue_ms",
        p50: None,
        p95: Some(24.0),
        note: "p50 budget is \"same frame as the HUD's first frame\"; p95 ≤ 24 ms",
        pick: warm,
    },
    Row {
        key: "press_to_ready_cue_cold",
        cohort: "cold mic, all inputs",
        field: "press_to_ready_cue_ms",
        p50: Some(90.0),
        p95: Some(150.0),
        note: "10 reports device classes separately; the log doesn't split them yet; budget [unverified, S8]",
        pick: cold,
    },
    Row {
        key: "key_up_to_fence_ready",
        cohort: "all takes",
        field: "key_up_to_fence_ready_ms",
        p50: None,
        p95: None,
        note: "`I0` as the coordinator saw it (report only)",
        pick: |_| true,
    },
    Row {
        key: "key_up_to_transcript",
        cohort: "all takes",
        field: "key_up_to_transcript_ms",
        p50: None,
        p95: None,
        note: "`I0+I1` (report only)",
        pick: |_| true,
    },
];

/// Nearest-rank percentile of a sorted, non-empty slice (same rule as `perf`).
fn nearest_rank(sorted: &[f64], p: f64) -> f64 {
    let rank = (p * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.min(sorted.len()) - 1]
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// A line written on the baseline machine from tap edges.
pub fn eligible(v: &Value) -> bool {
    v["edges"] == "physical"
        && v["host"]["chip"]
            .as_str()
            .is_some_and(|c| c.contains("M1 Pro"))
}

/// The summary of `lines` (already parsed), without I/O.
pub fn summarize(lines: &[Value]) -> Value {
    let good: Vec<&Value> = lines.iter().filter(|v| eligible(v)).collect();
    let budget_eligible = !good.is_empty();
    let used: Vec<&Value> = if budget_eligible {
        good.clone()
    } else {
        lines.iter().collect()
    };
    let mut rows = Vec::new();
    let mut pass = true;
    for r in ROWS {
        let mut vals: Vec<f64> = used
            .iter()
            .filter(|v| (r.pick)(v))
            .filter_map(|v| v[r.field].as_f64())
            .filter(|x| x.is_finite())
            .collect();
        vals.sort_by(f64::total_cmp);
        let (p50, p95) = if vals.is_empty() {
            (None, None)
        } else {
            (
                Some(round3(nearest_rank(&vals, 0.50))),
                Some(round3(nearest_rank(&vals, 0.95))),
            )
        };
        let judged = budget_eligible && (r.p50.is_some() || r.p95.is_some()) && !vals.is_empty();
        let ok = |got: Option<f64>, max: Option<f64>| match (got, max) {
            (Some(g), Some(m)) => g <= m,
            _ => true,
        };
        let verdict = if !judged {
            Value::Null
        } else {
            let p = ok(p50, r.p50) && ok(p95, r.p95);
            pass &= p;
            json!(p)
        };
        rows.push(json!({
            "metric": r.key, "cohort": r.cohort, "field": r.field, "n": vals.len(),
            "p50_ms": p50, "p95_ms": p95,
            "budget_p50_ms": r.p50, "budget_p95_ms": r.p95,
            "pass": verdict, "note": r.note,
        }));
    }
    let count = |f: &dyn Fn(&Value) -> bool| lines.iter().filter(|v| f(v)).count();
    json!({
        "budget_eligible": budget_eligible,
        "pass": if budget_eligible { json!(pass) } else { Value::Null },
        "lines": lines.len(),
        "eligible_lines": good.len(),
        "physical_lines": count(&|v| v["edges"] == "physical"),
        "harness_lines": count(&|v| v["edges"] != "physical"),
        "outcomes": {
            "inserted": count(&|v| v["outcome"] == "inserted"),
            "unconfirmed": count(&|v| v["outcome"] == "unconfirmed"),
            "draft": count(&|v| v["outcome"] == "draft"),
            "failed": count(&|v| v["outcome"] == "failed"),
            "empty": count(&|v| v["outcome"] == "empty"),
        },
        "verified_text": count(&|v| v["key_up_to_text_observed_ms"].is_number()),
        "partial_coverage": count(&|v| v["coverage"]["kind"] == "partial"),
        "onset_flagged": count(&|v| v["onset_clip_suspected"] == true),
        "rows": rows,
    })
}

pub fn physical(file: Option<&Path>, profile: Profile, record: bool) -> Result<()> {
    let path = file.map_or_else(|| default_log(profile), Path::to_path_buf);
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("read the physical-take log {}", path.display()))?;
    let mut bad = 0usize;
    let lines: Vec<Value> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| match serde_json::from_str::<Value>(l) {
            Ok(v) if v["schema"] == "parliq.take-timing.v1" => Some(v),
            _ => {
                bad += 1;
                None
            }
        })
        .collect();
    let summary = summarize(&lines);
    let eligible = summary["budget_eligible"] == true;
    let hosts: Vec<String> = {
        let mut h: Vec<String> = lines
            .iter()
            .filter_map(|v| v["host"]["chip"].as_str().map(str::to_owned))
            .collect();
        h.sort();
        h.dedup();
        h
    };
    let label = if eligible {
        format!(
            "budget run: {} physical takes on the M1 Pro (of {} lines)",
            summary["eligible_lines"], summary["lines"]
        )
    } else {
        format!(
            "functional/preliminary: no line has physical edges on the M1 Pro (chips {hosts:?}); nothing is judged"
        )
    };
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let report = json!({
        "schema": "parliq.perf.v1",
        "scenario": "physical",
        "label": label,
        "budget_eligible": eligible,
        "edges": "physical-take log: tap timestamps for physical edges; harness lines are counted, never judged",
        "clock": "Mach host ns on the agent (key edges, renderer cue, delivery attempt)",
        "commit": git_rev(),
        "started_unix": ts,
        "source": { "file": path, "unparsed_lines": bad, "chips": hosts },
        "summary": summary,
    });
    let md = markdown(&report);
    let dir = crate::root().join(format!("results/perf/{ts}-physical"));
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    std::fs::write(dir.join("report.md"), &md)?;
    println!("{md}");
    println!("wrote {}", dir.join("report.json").display());
    if record {
        let host = output(&mut cmd("hostname", &["-s"])).unwrap_or_else(|_| "unknown".into());
        let out = crate::root().join("bench/perf").join(host);
        std::fs::create_dir_all(&out)?;
        let date = output(&mut cmd("date", &["+%Y-%m-%d"]))?;
        let base = out.join(format!("{date}-physical"));
        std::fs::write(
            base.with_extension("json"),
            serde_json::to_string_pretty(&report)?,
        )?;
        std::fs::write(base.with_extension("md"), &md)?;
        println!("recorded {}", base.with_extension("json").display());
    }
    anyhow::ensure!(
        report["summary"]["pass"] != false,
        "physical takes miss a 10 §1.2 budget"
    );
    Ok(())
}

/// Generated Markdown (copy verbatim; never retype numbers).
fn markdown(r: &Value) -> String {
    let s = &r["summary"];
    let f = |v: &Value| v.as_f64().map_or_else(|| "–".into(), |x| format!("{x:.1}"));
    let mut out = format!(
        "### `xtask perf physical` · {} · {}\n\n{}\n\n",
        r["commit"].as_str().unwrap_or(""),
        r["source"]["file"].as_str().unwrap_or(""),
        r["label"].as_str().unwrap_or("")
    );
    out.push_str("| Metric | Cohort | n | p50 ms | p95 ms | budget p50 / p95 | pass |\n|---|---|---|---|---|---|---|\n");
    for row in s["rows"].as_array().into_iter().flatten() {
        let pass = match row["pass"].as_bool() {
            Some(true) => "✓",
            Some(false) => "✗",
            None => "not judged",
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} / {} | {} |\n",
            row["metric"].as_str().unwrap_or(""),
            row["cohort"].as_str().unwrap_or(""),
            row["n"],
            f(&row["p50_ms"]),
            f(&row["p95_ms"]),
            f(&row["budget_p50_ms"]),
            f(&row["budget_p95_ms"]),
            pass
        ));
    }
    out.push_str(&format!(
        "\nLines {} (physical on the M1 Pro {}, physical {}, harness {}); outcomes {}; verified text {}; partial coverage {}; onset flagged {}.\n",
        s["lines"],
        s["eligible_lines"],
        s["physical_lines"],
        s["harness_lines"],
        s["outcomes"],
        s["verified_text"],
        s["partial_coverage"],
        s["onset_flagged"]
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn take(edges: &str, chip: &str, observed: f64) -> Value {
        json!({
            "schema": "parliq.take-timing.v1", "edges": edges, "host": { "chip": chip },
            "outcome": "inserted", "capture_start": "warm", "audio_ms": 4_000.0,
            "extended_for_speech": false, "key_up_to_text_observed_ms": observed,
            "key_up_to_paste_posted_ms": observed - 40.0, "press_to_ready_cue_ms": 12.0,
        })
    }

    // Protects 10 §1.2 / AGENTS.md · Machines: budgets are judged only from physical edges on
    // the M1 Pro. Harness takes or another chip's takes never pass or fail a budget, and a
    // budget run uses only the eligible lines.
    #[test]
    fn only_physical_m1_pro_takes_are_judged() {
        let harness = vec![take("not_physical", "Apple M1 Pro", 90.0); 5];
        let s = summarize(&harness);
        assert_eq!(s["budget_eligible"], false);
        assert!(s["rows"][0]["pass"].is_null());
        assert_eq!(s["rows"][0]["n"], 5);

        let m4 = vec![take("physical", "Apple M4", 90.0); 5];
        assert_eq!(summarize(&m4)["budget_eligible"], false);

        let mut mixed = vec![take("physical", "Apple M1 Pro", 100.0); 19];
        mixed.push(take("physical", "Apple M1 Pro", 400.0));
        mixed.push(take("not_physical", "Apple M1 Pro", 9_000.0));
        let s = summarize(&mixed);
        assert_eq!(s["budget_eligible"], true);
        assert_eq!(s["rows"][0]["n"], 20, "the harness line is left out");
        assert_eq!(s["rows"][0]["p95_ms"], 100.0);
        assert_eq!(s["rows"][0]["pass"], true);
        assert_eq!(s["pass"], true);

        let slow = vec![take("physical", "Apple M1 Pro", 320.0); 3];
        assert_eq!(summarize(&slow)["pass"], false);
    }
}
