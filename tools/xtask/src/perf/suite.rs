//! `perf suite [--gate] [--record] [--no-bundle]`: perf CI on this Mac (10 §4, M6a).
//!
//! Runs every perf scenario that measures a 10 §1 budget, in a fixed order, then judges
//! each budget from the scenario reports and writes one summary:
//! `results/perf/<unix>-suite/summary.{json,md}` (and, with `--record`,
//! `bench/perf/<host>/<date>-suite.{json,md}` plus each scenario report under
//! `bench/perf/<host>/<date>-suite/`, which is what `xtask readme` publishes).
//!
//! A budget row is `budget_eligible` only when its number could pass on the baseline:
//! the M1 Pro, and for rows timed from a key edge, physical edges (the `perf physical`
//! log). Every other row is labelled preliminary and is never a pass or a fail.

use super::*;
use crate::bundle::BundleOpts;

/// The full suite in its fixed order. `physical` summarizes the agent's own physical-take
/// log (ADR-054), so on the M1 Pro the key-edge rows come from real presses.
pub(crate) const STEPS: &[&str] = &[
    "cleanup-microbench",
    "m1",
    "residency",
    "dictation-during-bench",
    "asr-gpu-contention",
    "studio-open-close",
    "physical",
];

/// `--gate`: the ~5 minute smoke subset (10 §4) for perf-sensitive commits.
const GATE_STEPS: &[&str] = &["cleanup-microbench", "m1", "studio-open-close", "physical"];

/// How a row's number relates to the baseline rules (AGENTS.md · Machines, 10 §3.1a).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Timing {
    /// Timed from a key edge: eligible only from physical edges on the M1 Pro.
    KeyEdges,
    /// No key edge or mic involved (footprint, idle CPU, engine-internal intervals,
    /// in-process benches): eligible on the M1 Pro whatever drove the agent.
    Host,
    /// Depends on the real input device: eligible on the M1 Pro, not from BlackHole.
    RealMic,
    /// The scenario doesn't measure what the budget defines; reported, never judged.
    Never(&'static str),
}

/// Where a number comes from in a scenario report.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Get {
    /// A `{n, p50, p95}` object at this JSON pointer.
    Stats(&'static str),
    /// A field of a named process window (`process[]` or `windows[]`).
    Window(&'static str, &'static str),
    /// A row of the `perf physical` summary.
    Physical(&'static str),
    /// Degradation in % of the loaded p50/p95 (pointer in this step) over a baseline
    /// (step, pointer).
    Ratio {
        base_step: &'static str,
        base: &'static str,
        loaded: &'static str,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Src {
    pub(crate) step: &'static str,
    pub(crate) get: Get,
    pub(crate) timing: Timing,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Unit {
    Ms,
    Mib,
    CpuPct,
    PerSec,
    /// Degradation vs a quiet baseline, %.
    DeltaPct,
}

impl Unit {
    fn name(self) -> &'static str {
        match self {
            Unit::Ms => "ms",
            Unit::Mib => "MiB",
            Unit::CpuPct => "% of one core",
            Unit::PerSec => "/s",
            Unit::DeltaPct => "% vs quiet",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Op {
    Le,
    Lt,
}

/// One 10 §1 budget. `doc_row` finds its row in 10, where the drift test expects every
/// limit written the way 10 writes it.
#[derive(Debug)]
pub(crate) struct Budget {
    pub(crate) id: &'static str,
    pub(crate) what: &'static str,
    pub(crate) doc: &'static str,
    pub(crate) doc_row: &'static str,
    pub(crate) unit: Unit,
    pub(crate) op: Op,
    pub(crate) p50: Option<f64>,
    pub(crate) p95: Option<f64>,
    /// Single-value limit (footprint, CPU, wakeups).
    pub(crate) value: Option<f64>,
    /// In preference order; the first eligible source wins, else the first measured.
    pub(crate) sources: &'static [Src],
    /// Why no scenario measures it (empty `sources`).
    pub(crate) unmeasured: &'static str,
}

const fn src(step: &'static str, get: Get, timing: Timing) -> Src {
    Src { step, get, timing }
}

const E2E: &str = "/metrics/key_up_to_text_observed_ms_I0_I3";

/// Shorthand for the many-field struct below.
const B: Budget = Budget {
    id: "",
    what: "",
    doc: "",
    doc_row: "",
    unit: Unit::Ms,
    op: Op::Le,
    p50: None,
    p95: None,
    value: None,
    sources: &[],
    unmeasured: "",
};

pub(crate) const BUDGETS: &[Budget] = &[
    // 10 §1.2 speed.
    Budget {
        id: "key_up_to_text",
        what: "Key-up → text observed in the target (warm takes ≤ 120 s)",
        doc: "10 §1.2",
        doc_row: "**Warm takes ≤ 120 s (all releases combined)**",
        p50: Some(150.0),
        p95: Some(300.0),
        sources: &[
            src(
                "physical",
                Get::Physical("key_up_to_text_observed"),
                Timing::KeyEdges,
            ),
            src("m1", Get::Stats(E2E), Timing::KeyEdges),
        ],
        ..B
    },
    Budget {
        id: "key_up_to_paste_quiet",
        what: "Key-up → paste dispatched (warm quiet release)",
        doc: "10 §1.2",
        doc_row: "**Warm quiet-release (zero captured acoustic tail)**",
        p50: Some(65.0),
        p95: Some(110.0),
        sources: &[
            src(
                "physical",
                Get::Physical("key_up_to_paste_posted_quiet"),
                Timing::KeyEdges,
            ),
            src(
                "m1",
                Get::Stats("/metrics/key_up_to_paste_dispatched_ms_I0_I2"),
                Timing::KeyEdges,
            ),
        ],
        ..B
    },
    Budget {
        id: "fence_to_transcript",
        what: "Fence ready → final transcript (`I1`)",
        doc: "10 §1.2",
        doc_row: "**Pre-paste ASR spike target (S4)**",
        p50: Some(50.0),
        p95: Some(85.0),
        sources: &[src(
            "m1",
            Get::Stats("/metrics/fence_ready_to_transcript_ms_I1"),
            Timing::Host,
        )],
        ..B
    },
    Budget {
        id: "gpu_contention",
        what: "Key-up → text under 90% GPU load, vs quiet",
        doc: "10 §1.2",
        doc_row: "**GPU contention (`90%` Metal GEMM load)**",
        unit: Unit::DeltaPct,
        p50: Some(10.0),
        p95: Some(15.0),
        sources: &[src(
            "asr-gpu-contention",
            Get::Ratio {
                base_step: "m1",
                base: E2E,
                loaded: E2E,
            },
            GPU_UNPAIRED,
        )],
        ..B
    },
    Budget {
        id: "dictation_during_bench",
        what: "Key-up → text while a Labs bench runs, vs quiet",
        doc: "10 §1.2",
        doc_row: "**`dictation-during-bench`**",
        unit: Unit::DeltaPct,
        p50: Some(10.0),
        p95: Some(15.0),
        sources: &[src(
            "dictation-during-bench",
            Get::Ratio {
                base_step: "dictation-during-bench",
                base: "/dictation_during_bench/cohorts/quiet/key_up_to_text_observed_ms_I0_I3",
                loaded: "/dictation_during_bench/cohorts/bench/key_up_to_text_observed_ms_I0_I3",
            },
            Timing::KeyEdges,
        )],
        ..B
    },
    Budget {
        id: "cleanup_light_320w",
        what: "Cleanup + guards, 320-word dump, Light style",
        doc: "10 §1.2",
        doc_row: "**Cleanup + Guards G0–G8**",
        p50: Some(0.3),
        p95: Some(1.0),
        sources: &[src(
            "cleanup-microbench",
            Get::Stats("/metrics/clean_light_320w_ms"),
            Timing::Host,
        )],
        ..B
    },
    Budget {
        id: "cleanup_ait_320w",
        what: "Cleanup + guards, 320-word dump, As I type style",
        doc: "10 §1.2",
        doc_row: "**Cleanup + Guards G0–G8**",
        p50: Some(0.3),
        p95: Some(1.0),
        sources: &[src(
            "cleanup-microbench",
            Get::Stats("/metrics/clean_ait_320w_ms"),
            Timing::Host,
        )],
        ..B
    },
    Budget {
        id: "cold_launch",
        what: "Cold launch (Parked) → active hotkey tap",
        doc: "10 §1.2",
        doc_row: "**Cold launch (`Parked`)** → active hotkey tap",
        p50: Some(150.0),
        p95: Some(250.0),
        unmeasured: "no scenario times launch → active tap yet",
        ..B
    },
    Budget {
        id: "warm_reload",
        what: "Reload Parked → Active (engine load)",
        doc: "10 §1.2",
        doc_row: "**Warm reload (`Parked → Active`)**",
        p50: Some(250.0),
        p95: Some(400.0),
        sources: &[src(
            "residency",
            Get::Stats("/residency/reload_loading_to_ready_ms"),
            Timing::Host,
        )],
        ..B
    },
    Budget {
        id: "hud_first_frame_cold",
        what: "Key-down → HUD first frame (cold mic)",
        doc: "10 §1.2",
        doc_row: "**HUD first frame on key-down**",
        p50: Some(20.0),
        p95: Some(24.0),
        sources: &[src(
            "m1",
            Get::Stats("/metrics/press_to_hud_first_frame_ms/cold"),
            Timing::KeyEdges,
        )],
        ..B
    },
    Budget {
        id: "hud_first_frame_warm",
        what: "Key-down → HUD first frame (warm mic)",
        doc: "10 §1.2",
        doc_row: "**HUD first frame on key-down**",
        p50: Some(20.0),
        p95: Some(24.0),
        sources: &[src(
            "m1",
            Get::Stats("/metrics/press_to_hud_first_frame_ms/warm"),
            Timing::KeyEdges,
        )],
        ..B
    },
    Budget {
        id: "ready_cue_warm",
        what: "Key-down → `listening` shown (warm mic)",
        doc: "10 §1.2",
        doc_row: "**Key-down → listening cue (warm mic)**",
        p95: Some(24.0),
        sources: &[
            src(
                "physical",
                Get::Physical("press_to_ready_cue_warm"),
                Timing::KeyEdges,
            ),
            src(
                "m1",
                Get::Stats("/metrics/press_to_ready_cue_ms/warm"),
                Timing::KeyEdges,
            ),
        ],
        ..B
    },
    Budget {
        id: "ready_cue_cold",
        what: "Key-down → `listening` shown (cold mic)",
        doc: "10 §1.2",
        doc_row: "**Key-down → listening cue (cold mic)**",
        p50: Some(90.0),
        p95: Some(150.0),
        sources: &[
            src(
                "physical",
                Get::Physical("press_to_ready_cue_cold"),
                Timing::KeyEdges,
            ),
            src(
                "m1",
                Get::Stats("/metrics/press_to_ready_cue_ms/cold"),
                Timing::RealMic,
            ),
        ],
        ..B
    },
    Budget {
        id: "studio_first_frame",
        what: "Studio launch → first frame",
        doc: "10 §1.2",
        doc_row: "**Studio first frame**",
        p50: Some(350.0),
        p95: Some(650.0),
        unmeasured: "`studio-open-close` times launch → process start, not the first frame",
        ..B
    },
    // 10 §1.1 memory.
    Budget {
        id: "parked_footprint",
        what: "Agent idle, Parked: `phys_footprint`",
        doc: "10 §1.1",
        doc_row: "**`parliq` Idle (`Parked`)**",
        unit: Unit::Mib,
        value: Some(45.0),
        sources: &[
            src(
                "residency",
                Get::Window("parked_at_launch", "phys_footprint_mib"),
                Timing::Host,
            ),
            src(
                "m1",
                Get::Window("idle_before_takes", "phys_footprint_mib"),
                Timing::Host,
            ),
        ],
        ..B
    },
    Budget {
        id: "warm_footprint",
        what: "Agent idle, Warm (model loaded): `phys_footprint`",
        doc: "10 §1.1",
        doc_row: "**`parliq` Idle (`Warm`)**",
        unit: Unit::Mib,
        value: Some(400.0),
        sources: &[src(
            "residency",
            Get::Window("warm_idle", "phys_footprint_mib"),
            Timing::Host,
        )],
        ..B
    },
    Budget {
        id: "active_footprint",
        what: "Agent dictating: `phys_footprint` (ANE share included, ADR-047)",
        doc: "10 §1.1",
        doc_row: "**`parliq` Active Dictation**",
        unit: Unit::Mib,
        value: Some(475.0),
        sources: &[
            src(
                "residency",
                Get::Window("active_takes", "phys_footprint_mib"),
                Timing::Host,
            ),
            src(
                "m1",
                Get::Window("takes_phase", "phys_footprint_mib"),
                Timing::Host,
            ),
        ],
        ..B
    },
    Budget {
        id: "studio_footprint",
        what: "Studio open: `phys_footprint`",
        doc: "10 §1.1",
        doc_row: "**`parliq-studio` open**",
        unit: Unit::Mib,
        value: Some(90.0),
        sources: &[src(
            "studio-open-close",
            Get::Window("parliq-studio · open", "phys_footprint_mib"),
            Timing::Host,
        )],
        ..B
    },
    // 10 §1.3 CPU and wakeups.
    Budget {
        id: "parked_cpu",
        what: "Agent idle, Parked: CPU",
        doc: "10 §1.3",
        doc_row: "**`parliq` Idle (`Parked`, HUD hidden)**",
        unit: Unit::CpuPct,
        op: Op::Lt,
        value: Some(0.1),
        sources: &[
            src(
                "residency",
                Get::Window("parked_at_launch", "cpu_pct_one_core"),
                Timing::Host,
            ),
            src(
                "m1",
                Get::Window("idle_before_takes", "cpu_pct_one_core"),
                Timing::Host,
            ),
        ],
        ..B
    },
    Budget {
        id: "parked_wakeups",
        what: "Agent idle, Parked: wakeups",
        doc: "10 §1.3",
        doc_row: "**`parliq` Idle (`Parked`, HUD hidden)**",
        unit: Unit::PerSec,
        op: Op::Lt,
        value: Some(10.0),
        sources: &[
            src(
                "residency",
                Get::Window("parked_at_launch", "wakeups_per_s"),
                Timing::Host,
            ),
            src(
                "m1",
                Get::Window("idle_before_takes", "wakeups_per_s"),
                Timing::Host,
            ),
        ],
        ..B
    },
    Budget {
        id: "warm_cpu",
        what: "Agent idle, Warm: CPU",
        doc: "10 §1.3",
        doc_row: "**`parliq` Idle (`Warm`, HUD hidden)**",
        unit: Unit::CpuPct,
        op: Op::Lt,
        value: Some(0.2),
        sources: &[src(
            "residency",
            Get::Window("warm_idle", "cpu_pct_one_core"),
            WARM_MIC_OPEN,
        )],
        ..B
    },
    Budget {
        id: "warm_wakeups",
        what: "Agent idle, Warm: wakeups",
        doc: "10 §1.3",
        doc_row: "**`parliq` Idle (`Warm`, HUD hidden)**",
        unit: Unit::PerSec,
        op: Op::Lt,
        value: Some(10.0),
        sources: &[src(
            "residency",
            Get::Window("warm_idle", "wakeups_per_s"),
            WARM_MIC_OPEN,
        )],
        ..B
    },
    Budget {
        id: "warm_mic_cpu",
        what: "Warm mic window (ring only): CPU",
        doc: "10 §1.3",
        doc_row: "**`parliq` Warm mic window**",
        unit: Unit::CpuPct,
        op: Op::Lt,
        value: Some(0.5),
        sources: &[src(
            "m1",
            Get::Window("warm_mic_window_after_takes", "cpu_pct_one_core"),
            Timing::RealMic,
        )],
        ..B
    },
    Budget {
        id: "warm_mic_wakeups",
        what: "Warm mic window (ring only): wakeups",
        doc: "10 §1.3",
        doc_row: "**`parliq` Warm mic window**",
        unit: Unit::PerSec,
        op: Op::Lt,
        value: Some(60.0),
        sources: &[src(
            "m1",
            Get::Window("warm_mic_window_after_takes", "wakeups_per_s"),
            Timing::RealMic,
        )],
        ..B
    },
    Budget {
        id: "hud_metering_cpu",
        what: "HUD metering: CPU",
        doc: "10 §1.3",
        doc_row: "**HUD Bubble metering",
        unit: Unit::CpuPct,
        value: Some(2.0),
        unmeasured: "measured by `xtask sui2` (S-UI2) on the MacBook Pro, outside the suite",
        ..B
    },
];

const GPU_UNPAIRED: Timing = Timing::Never(
    "loaded takes vs `m1`'s from earlier in the run, not paired blocks; on mini-m4 a busy host gives a faster `I1` than a quiet one, so this ratio isn't a degradation",
);

const WARM_MIC_OPEN: Timing = Timing::Never(
    "the warm mic window is still open in this window; 10 §3.1 #2 samples Warm with it off",
);

// ---------------------------------------------------------------------------------------
// Judging

#[derive(Debug, Default, Clone, PartialEq)]
struct Measured {
    n: Option<u64>,
    p50: Option<f64>,
    p95: Option<f64>,
    value: Option<f64>,
    note: String,
}

fn stats_at(v: &Value) -> Option<Measured> {
    let n = v["n"].as_u64()?;
    if n == 0 {
        return None;
    }
    Some(Measured {
        n: Some(n),
        p50: v["p50"].as_f64(),
        p95: v["p95"].as_f64(),
        ..Default::default()
    })
}

fn find_window<'a>(r: &'a Value, name: &str) -> Option<&'a Value> {
    ["process", "windows"]
        .iter()
        .filter_map(|k| r[*k].as_array())
        .flatten()
        .find(|w| w["window"] == name)
}

/// Degradation in % (`loaded / base − 1`), rounded to 0.1.
fn delta_pct(base: Option<f64>, loaded: Option<f64>) -> Option<f64> {
    let (b, l) = (base?, loaded?);
    (b > 0.0).then(|| ((l / b - 1.0) * 1000.0).round() / 10.0)
}

fn measure(get: &Get, r: &Value, reports: &Reports) -> Option<Measured> {
    match get {
        Get::Stats(p) => stats_at(r.pointer(p)?),
        Get::Window(name, field) => {
            let w = find_window(r, name)?;
            let value = w[*field].as_f64()?;
            let note = match (field, w["own_footprint_mib"].as_f64()) {
                (&"phys_footprint_mib", Some(own)) => {
                    format!("own (phys − ANE share) {own:.1} MiB")
                }
                _ => String::new(),
            };
            Some(Measured {
                value: Some(value),
                note,
                ..Default::default()
            })
        }
        Get::Physical(metric) => {
            let row = r["summary"]["rows"]
                .as_array()?
                .iter()
                .find(|row| row["metric"] == *metric)?;
            let n = row["n"].as_u64().filter(|n| *n > 0)?;
            Some(Measured {
                n: Some(n),
                p50: row["p50_ms"].as_f64(),
                p95: row["p95_ms"].as_f64(),
                ..Default::default()
            })
        }
        Get::Ratio {
            base_step,
            base,
            loaded,
        } => {
            let b = stats_at(reports.get(*base_step)?.1.pointer(base)?)?;
            let l = stats_at(r.pointer(loaded)?)?;
            Some(Measured {
                n: l.n,
                p50: delta_pct(b.p50, l.p50),
                p95: delta_pct(b.p95, l.p95),
                note: format!(
                    "{} vs {} takes; p50 {:.1} vs {:.1} ms",
                    l.n.unwrap_or(0),
                    b.n.unwrap_or(0),
                    l.p50.unwrap_or(f64::NAN),
                    b.p50.unwrap_or(f64::NAN)
                ),
                ..Default::default()
            })
        }
    }
}

fn on_baseline_host(r: &Value) -> bool {
    r["host"]["chip"]
        .as_str()
        .is_some_and(|c| c.contains("M1 Pro"))
}

/// Whether this source's number could pass or fail a budget (10 §3.1a, ADR-054).
fn eligible(s: &Src, r: &Value) -> bool {
    if matches!(s.get, Get::Physical(_)) {
        return r["budget_eligible"] == true;
    }
    match s.timing {
        Timing::KeyEdges => {
            on_baseline_host(r)
                && r["edges"]
                    .as_str()
                    .is_some_and(|e| e.starts_with("physical"))
        }
        Timing::Host => on_baseline_host(r),
        Timing::RealMic => {
            on_baseline_host(r)
                && !r["config"]["input"]
                    .as_str()
                    .unwrap_or("BlackHole")
                    .contains("BlackHole")
        }
        Timing::Never(_) => false,
    }
}

fn within(op: Op, got: Option<f64>, limit: Option<f64>) -> bool {
    match (got, limit) {
        (Some(g), Some(l)) => match op {
            Op::Le => g <= l,
            Op::Lt => g < l,
        },
        (None, Some(_)) => false,
        _ => true,
    }
}

/// Step name → (repo-relative source path, report).
pub(crate) type Reports = BTreeMap<String, (String, Value)>;

/// Every 10 budget judged from the reports. Pure: `xtask readme` re-runs it over the
/// committed sources and refuses a summary that disagrees.
pub(crate) fn evaluate(reports: &Reports) -> Vec<Value> {
    BUDGETS.iter().map(|b| row(b, reports)).collect()
}

fn row(b: &Budget, reports: &Reports) -> Value {
    let mut base = json!({
        "id": b.id, "what": b.what, "doc": b.doc, "doc_row": b.doc_row, "unit": b.unit.name(),
        "op": if b.op == Op::Le { "≤" } else { "<" },
        "budget": { "p50": b.p50, "p95": b.p95, "value": b.value },
    });
    let found: Vec<(&Src, &String, &Value, Measured)> = b
        .sources
        .iter()
        .filter_map(|s| {
            let (path, r) = reports.get(s.step)?;
            Some((s, path, r, measure(&s.get, r, reports)?))
        })
        .collect();
    // Without an eligible source, this run's own scenario beats the physical-take log,
    // which on a harness Mac holds every earlier run's harness takes, whatever the build.
    let pick = found
        .iter()
        .find(|(s, _, r, _)| eligible(s, r))
        .or_else(|| {
            found
                .iter()
                .find(|(s, ..)| !matches!(s.get, Get::Physical(_)))
        })
        .or(found.first());
    let Some((s, path, r, m)) = pick else {
        let why = if b.sources.is_empty() {
            b.unmeasured.to_owned()
        } else {
            format!(
                "not measured in this run (from {})",
                b.sources
                    .iter()
                    .map(|s| s.step)
                    .collect::<Vec<_>>()
                    .join(" or ")
            )
        };
        base["verdict"] = json!("unavailable");
        base["budget_eligible"] = json!(false);
        base["note"] = json!(why);
        return base;
    };
    let ok =
        within(b.op, m.p50, b.p50) && within(b.op, m.p95, b.p95) && within(b.op, m.value, b.value);
    let el = eligible(s, r);
    let verdict = match (el, ok) {
        _ if matches!(s.timing, Timing::Never(_)) => "not comparable",
        (true, true) => "pass",
        (true, false) => "fail",
        (false, true) => "within (preliminary)",
        (false, false) => "over (preliminary)",
    };
    let mut note = m.note.clone();
    if let Timing::Never(why) = s.timing {
        note = if note.is_empty() {
            why.to_owned()
        } else {
            format!("{note}; {why}")
        };
    }
    base["measured"] = json!({ "n": m.n, "p50": m.p50, "p95": m.p95, "value": m.value });
    base["step"] = json!(s.step);
    base["source"] = json!(path);
    base["budget_eligible"] = json!(el);
    base["verdict"] = json!(verdict);
    base["note"] = json!(note);
    base
}

// ---------------------------------------------------------------------------------------
// Running

/// One step's outcome in the summary.
struct StepRun {
    step: &'static str,
    status: &'static str,
    detail: String,
    done: Option<Done>,
}

fn opts(args: &[&str]) -> Result<PerfOpts> {
    PerfOpts::parse(&args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
}

/// Steps that play fixtures into BlackHole (the owner's MacBook may not have it).
fn needs_blackhole(step: &str) -> bool {
    !matches!(
        step,
        "cleanup-microbench" | "studio-open-close" | "physical"
    )
}

fn has_blackhole() -> bool {
    output(&mut cmd("SwitchAudioSource", &["-a", "-t", "input"]))
        .is_ok_and(|s| s.contains("BlackHole 2ch"))
}

fn run_step(step: &str, gate: bool) -> Result<Option<Done>> {
    if needs_blackhole(step) && !has_blackhole() {
        return Ok(None);
    }
    Ok(Some(match step {
        "cleanup-microbench" => cleanup_microbench()?,
        "physical" => {
            let log = crate::physical::default_log(Profile::Dev);
            if !log.exists() {
                return Ok(None);
            }
            crate::physical::report(Some(&log), Profile::Dev)?
        }
        "m1" if gate => run_scenario(&opts(&[
            "m1",
            "--no-bundle",
            "--takes",
            "5",
            "--trials",
            "5",
            "--idle-secs",
            "10",
        ])?)?,
        "studio-open-close" if gate => run_scenario(&opts(&[
            "studio-open-close",
            "--no-bundle",
            "--idle-secs",
            "5",
        ])?)?,
        "asr-gpu-contention" => {
            run_scenario(&opts(&["end-to-end-target", "--no-bundle", "--gpu-load"])?)?
        }
        sc => run_scenario(&opts(&[sc, "--no-bundle"])?)?,
    }))
}

/// `perf suite --rejudge <summary.json>`: judges a recorded summary again from its
/// committed sources (after a budget or rule changes in 10), without measuring anything.
fn rejudge(path: &Path) -> Result<()> {
    let root = crate::root();
    let mut summary: Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let mut reports = Reports::new();
    for st in summary["steps"].as_array().into_iter().flatten() {
        if let (Some(step), Some(src)) = (st["step"].as_str(), st["source"].as_str()) {
            reports.insert(
                step.to_owned(),
                (src.to_owned(), crate::readme::source(&root, src)?),
            );
        }
    }
    let rows = evaluate(&reports);
    let failed: Vec<Value> = rows
        .iter()
        .filter(|r| r["verdict"] == "fail")
        .map(|r| r["id"].clone())
        .collect();
    let steps_ok = summary["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .all(|s| s["status"] == "ok" || s["status"] == "skipped");
    summary["budget_eligible_rows"] =
        json!(rows.iter().filter(|r| r["budget_eligible"] == true).count());
    summary["pass"] = json!(steps_ok && failed.is_empty());
    summary["failed_budgets"] = json!(failed);
    summary["rows"] = json!(rows);
    summary["rejudged_at_commit"] = json!(git_rev());
    std::fs::write(path, serde_json::to_string_pretty(&summary)?)?;
    std::fs::write(path.with_extension("md"), markdown(&summary))?;
    println!("rejudged {}", path.display());
    Ok(())
}

pub(crate) fn suite(o: &PerfOpts) -> Result<()> {
    if let Some(p) = &o.rejudge {
        return rejudge(p);
    }
    let gate = o.gate;
    let steps = if gate { GATE_STEPS } else { STEPS };
    let root = crate::root();
    let started = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let dir = root.join(format!("results/perf/{started}-suite"));
    std::fs::create_dir_all(&dir)?;
    if cfg!(target_os = "macos") && !o.no_bundle {
        bundle(&BundleOpts {
            profile: Profile::Dev,
            install: true,
            harness: true,
            s8: false,
            release: true,
        })?;
    }
    let mut runs = Vec::new();
    for step in steps {
        println!("\n=== perf suite: {step} ===\n");
        let run = match run_step(step, gate) {
            Ok(Some(done)) => {
                let failed: Vec<String> = done.report["checks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|c| c["pass"] != true)
                    .filter_map(|c| c["name"].as_str().map(str::to_owned))
                    .collect();
                StepRun {
                    step,
                    status: if failed.is_empty() {
                        "ok"
                    } else {
                        "checks_failed"
                    },
                    detail: failed.join(", "),
                    done: Some(done),
                }
            }
            Ok(None) => StepRun {
                step,
                status: "skipped",
                detail: if *step == "physical" {
                    "no physical-take log on this machine".into()
                } else {
                    "BlackHole 2ch (or SwitchAudioSource) isn't installed".into()
                },
                done: None,
            },
            Err(e) => StepRun {
                step,
                status: "error",
                detail: format!("{e:#}"),
                done: None,
            },
        };
        println!("perf suite: {step}: {} {}", run.status, run.detail);
        runs.push(run);
        crate::sh::refresh_mini_lock();
    }
    let host = host_stamp();
    let date = output(&mut cmd("date", &["+%Y-%m-%d"]))?;
    // With --record the sources are the committed copies, so the summary points at them.
    let mut reports = Reports::new();
    for r in &runs {
        let Some(d) = &r.done else { continue };
        let path = if o.record {
            let sub = host_dir(&json!({ "host": host })).join(format!("{date}-suite"));
            std::fs::create_dir_all(&sub)?;
            let json = sub.join(format!("{}.json", r.step));
            std::fs::write(&json, serde_json::to_string_pretty(&d.report)?)?;
            std::fs::write(sub.join(format!("{}.md", r.step)), &d.md)?;
            json
        } else {
            d.dir.join("report.json")
        };
        reports.insert(r.step.to_owned(), (rel(&root, &path), d.report.clone()));
    }
    let summary = summarize(&host, &runs, &reports, gate, started);
    let md = markdown(&summary);
    std::fs::write(
        dir.join("summary.json"),
        serde_json::to_string_pretty(&summary)?,
    )?;
    std::fs::write(dir.join("summary.md"), &md)?;
    println!("\n{md}");
    println!("wrote {}", dir.join("summary.json").display());
    if o.record {
        record(&summary, &md, if gate { "suite-gate" } else { "suite" })?;
    }
    ensure!(
        summary["pass"] == true,
        "perf suite failed (see {})",
        dir.join("summary.md").display()
    );
    Ok(())
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .into_owned()
}

/// `<host> (<chip>)`, the machine label every published number carries.
pub(crate) fn machine(host: &Value) -> String {
    format!(
        "{} ({})",
        host["host"]
            .as_str()
            .filter(|h| !h.is_empty())
            .unwrap_or("unknown"),
        host["chip"]
            .as_str()
            .filter(|h| !h.is_empty())
            .unwrap_or("unknown chip")
    )
}

fn summarize(host: &Value, runs: &[StepRun], reports: &Reports, gate: bool, started: u64) -> Value {
    let rows = evaluate(reports);
    let eligible = rows.iter().filter(|r| r["budget_eligible"] == true).count();
    let failed: Vec<&str> = rows
        .iter()
        .filter(|r| r["verdict"] == "fail")
        .filter_map(|r| r["id"].as_str())
        .collect();
    let steps_ok = runs
        .iter()
        .all(|r| r.status == "ok" || r.status == "skipped");
    let baseline = on_baseline_host(&json!({ "host": host }));
    let label = if baseline {
        format!(
            "{}: budget run; rows marked eligible pass or fail",
            machine(host)
        )
    } else {
        format!(
            "{}: preliminary; not the M1 Pro, so no row passes or fails a 10 budget",
            machine(host)
        )
    };
    json!({
        "schema": "parliq.perf-suite.v1",
        "mode": if gate { "gate" } else { "full" },
        "label": label,
        "machine": machine(host),
        "budget_baseline_host": baseline,
        "commit": git_rev(),
        "started_unix": started,
        "finished_unix": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "host": host,
        "steps": runs.iter().map(|r| json!({
            "step": r.step,
            "status": r.status,
            "detail": r.detail,
            "source": reports.get(r.step).map(|(p, _)| p.clone()),
            "label": r.done.as_ref().map(|d| d.report["label"].clone()),
        })).collect::<Vec<_>>(),
        "rows": rows,
        "budget_eligible_rows": eligible,
        "failed_budgets": failed,
        "pass": steps_ok && failed.is_empty(),
    })
}

// ---------------------------------------------------------------------------------------
// Rendering (shared with `xtask readme`)

fn num(v: f64) -> String {
    if v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 1.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

/// `p50 ≤ 150 / p95 ≤ 300 ms` or `< 0.1 % of one core`.
pub(crate) fn budget_text(r: &Value) -> String {
    let op = r["op"].as_str().unwrap_or("≤");
    let unit = r["unit"].as_str().unwrap_or("");
    let b = &r["budget"];
    let mut parts = Vec::new();
    for k in ["p50", "p95"] {
        if let Some(v) = b[k].as_f64() {
            parts.push(format!("{k} {op} {}", num(v)));
        }
    }
    if let Some(v) = b["value"].as_f64() {
        parts.push(format!("{op} {}", num(v)));
    }
    format!("{} {unit}", parts.join(" / "))
}

pub(crate) fn measured_text(r: &Value) -> String {
    let m = &r["measured"];
    if m.is_null() {
        return "–".into();
    }
    let unit = r["unit"].as_str().unwrap_or("");
    let f = |v: &Value| v.as_f64().map_or_else(|| "–".into(), num);
    if m["value"].is_number() {
        format!("{} {unit}", f(&m["value"]))
    } else {
        let n = m["n"]
            .as_u64()
            .map(|n| format!(" (n {n})"))
            .unwrap_or_default();
        let p50 = if r["budget"]["p50"].is_null() && !m["p50"].is_number() {
            String::new()
        } else {
            format!("p50 {} / ", f(&m["p50"]))
        };
        format!("{p50}p95 {} {unit}{n}", f(&m["p95"]))
    }
}

pub(crate) fn verdict_text(r: &Value) -> String {
    match r["verdict"].as_str().unwrap_or("") {
        "pass" => "✓ pass".into(),
        "fail" => "✗ fail".into(),
        v => v.to_owned(),
    }
}

pub(crate) fn markdown(s: &Value) -> String {
    let mut out = format!(
        "### `xtask perf suite` ({}) · {} · {}\n\n{}\n\n",
        s["mode"].as_str().unwrap_or(""),
        s["commit"].as_str().unwrap_or(""),
        s["host"]["macos"].as_str().unwrap_or(""),
        s["label"].as_str().unwrap_or(""),
    );
    out.push_str("| Budget | Doc | Budget | Measured | Verdict | Source | Note |\n|---|---|---|---|---|---|---|\n");
    for r in s["rows"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} |\n",
            r["what"].as_str().unwrap_or(""),
            r["doc"].as_str().unwrap_or(""),
            budget_text(r),
            measured_text(r),
            verdict_text(r),
            r["step"].as_str().unwrap_or("–"),
            r["note"].as_str().unwrap_or(""),
        ));
    }
    out.push_str("\n| Step | Status | Report | Detail |\n|---|---|---|---|\n");
    for st in s["steps"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            st["step"].as_str().unwrap_or(""),
            st["status"].as_str().unwrap_or(""),
            st["source"].as_str().unwrap_or("–"),
            st["detail"].as_str().unwrap_or("").replace('\n', " "),
        ));
    }
    out.push_str(&format!(
        "\nEligible rows: {}. Failed budgets: {}. Suite pass: {}.\n",
        s["budget_eligible_rows"], s["failed_budgets"], s["pass"]
    ));
    out
}

// ---------------------------------------------------------------------------------------
// cleanup-microbench (10 §3.1 #11)

/// `clean/light_320w   p50   123.4 µs   p95   234.5 µs   (2000 runs)` → (name, p50, p95, runs).
fn parse_bench_line(line: &str) -> Option<(String, f64, f64, u64)> {
    let t: Vec<&str> = line.split_whitespace().collect();
    let name = (*t.first()?).to_owned();
    let at = |k: &str| {
        t.iter()
            .position(|x| *x == k)
            .and_then(|i| t.get(i + 1)?.parse::<f64>().ok())
    };
    let runs = t.iter().find_map(|x| x.strip_prefix('(')?.parse().ok())?;
    Some((name, at("p50")?, at("p95")?, runs))
}

/// `cargo bench -p parliq-clean` (07 §6.9.5) in release, as a perf report.
pub(crate) fn cleanup_microbench() -> Result<Done> {
    let root = crate::root();
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let dir = root.join(format!("results/perf/{ts}-cleanup-microbench"));
    std::fs::create_dir_all(&dir)?;
    let out = output(
        cmd(
            "cargo",
            &[
                "bench",
                "--locked",
                "-p",
                "parliq-clean",
                "--bench",
                "clean",
            ],
        )
        .current_dir(&root),
    )?;
    std::fs::write(dir.join("bench.txt"), &out)?;
    let mut metrics = Map::new();
    for (name, p50, p95, runs) in out.lines().filter_map(parse_bench_line) {
        let key = format!("{}_ms", name.replace(['/', '-'], "_"));
        metrics.insert(
            key,
            json!({ "n": runs, "p50": round3(p50 / 1000.0), "p95": round3(p95 / 1000.0) }),
        );
    }
    ensure!(
        !metrics.is_empty(),
        "no bench lines in `cargo bench -p parliq-clean` output"
    );
    let host = host_stamp();
    let report = json!({
        "schema": "parliq.perf.v1",
        "scenario": "cleanup-microbench",
        "label": format!(
            "{}: in-process microbench (no keys, no mic){}",
            machine(&host),
            if on_baseline_host(&json!({ "host": host })) { "" } else { "; not the M1 Pro, so never a 10 budget" }
        ),
        "edges": "none (in-process microbench)",
        "budget_eligible": on_baseline_host(&json!({ "host": host })),
        "commit": git_rev(),
        "started_unix": ts,
        "host": host,
        "config": { "command": "cargo bench --locked -p parliq-clean --bench clean", "percentiles": "sorted samples, index (len − 1) × q" },
        "metrics": metrics,
        "pass": true,
        "checks": [],
    });
    let mut md = format!(
        "### `xtask perf cleanup-microbench` · {}\n\n{}\n\n| Bench | runs | p50 ms | p95 ms |\n|---|---|---|---|\n",
        report["commit"].as_str().unwrap_or(""),
        report["label"].as_str().unwrap_or("")
    );
    for (k, v) in report["metrics"].as_object().into_iter().flatten() {
        md.push_str(&format!(
            "| {k} | {} | {} | {} |\n",
            v["n"], v["p50"], v["p95"]
        ));
    }
    std::fs::write(
        dir.join("report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    std::fs::write(dir.join("report.md"), &md)?;
    println!("{md}");
    Ok(Done { dir, report, md })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How 10 writes a limit: `≤ 150 ms`, `≤ 45 MiB`, `< 0.1%`, `< 10 / s`, `≤ +10%`.
    fn doc_token(op: Op, v: f64, unit: Unit) -> String {
        let op = if op == Op::Le { "≤" } else { "<" };
        let n = if v >= 10.0 {
            format!("{v:.0}")
        } else {
            format!("{v:.1}")
        };
        match unit {
            Unit::Ms => format!("{op} {n} ms"),
            Unit::Mib => format!("{op} {n} MiB"),
            Unit::CpuPct => format!("{op} {n}%"),
            Unit::PerSec => format!("{op} {n} / s"),
            Unit::DeltaPct => format!("{op} +{n}%"),
        }
    }

    // Protects 10 §4 "gate values are read from this doc's tables": every limit the suite
    // and the README judge against is written the same way in its 10 row.
    #[test]
    fn budgets_match_10() {
        let doc = std::fs::read_to_string(crate::root().join("docs/plan/docs/10-performance.md"))
            .unwrap();
        for b in BUDGETS {
            let line = doc
                .lines()
                .find(|l| l.starts_with('|') && l.contains(b.doc_row))
                .unwrap_or_else(|| panic!("{}: no 10 row containing {:?}", b.id, b.doc_row));
            for v in [b.p50, b.p95, b.value].into_iter().flatten() {
                let t = doc_token(b.op, v, b.unit);
                assert!(line.contains(&t), "{}: 10 row lacks {t:?}: {line}", b.id);
            }
            assert!(
                !b.sources.is_empty() || !b.unmeasured.is_empty(),
                "{}",
                b.id
            );
        }
    }

    fn harness_m1(chip: &str, e2e_p50: f64) -> Value {
        json!({
            "host": { "chip": chip }, "edges": "harness (stamped on arrival at the agent; not physical key timing)",
            "config": { "input": "BlackHole 2ch (default input)" },
            "metrics": {
                "key_up_to_text_observed_ms_I0_I3": { "n": 20, "p50": e2e_p50, "p95": e2e_p50 + 10.0 },
                "fence_ready_to_transcript_ms_I1": { "n": 20, "p50": 60.0, "p95": 70.0 },
            },
            "process": [{ "window": "idle_before_takes", "phys_footprint_mib": 40.0, "cpu_pct_one_core": 0.05, "wakeups_per_s": 4.0 }],
        })
    }

    fn row_of<'a>(rows: &'a [Value], id: &str) -> &'a Value {
        rows.iter().find(|r| r["id"] == id).unwrap()
    }

    // Protects AGENTS.md · Machines and 10 §3.1a: nothing from mini-m4 passes or fails; on the
    // M1 Pro, harness edges never judge a key-edge row, but footprint and engine-internal rows
    // are judged; physical takes win over harness takes for key-edge rows.
    #[test]
    fn only_baseline_numbers_are_judged() {
        let mut reports = Reports::new();
        reports.insert(
            "m1".into(),
            ("m1.json".into(), harness_m1("Apple M4", 80.0)),
        );
        let rows = evaluate(&reports);
        assert_eq!(
            row_of(&rows, "key_up_to_text")["verdict"],
            "within (preliminary)"
        );
        assert_eq!(
            row_of(&rows, "fence_to_transcript")["verdict"],
            "over (preliminary)"
        );
        assert_eq!(
            row_of(&rows, "parked_footprint")["verdict"],
            "within (preliminary)"
        );
        assert!(rows.iter().all(|r| r["budget_eligible"] == false));
        assert_eq!(row_of(&rows, "warm_footprint")["verdict"], "unavailable");

        reports.insert(
            "m1".into(),
            ("m1.json".into(), harness_m1("Apple M1 Pro", 80.0)),
        );
        let rows = evaluate(&reports);
        assert_eq!(row_of(&rows, "key_up_to_text")["budget_eligible"], false);
        assert_eq!(row_of(&rows, "fence_to_transcript")["verdict"], "fail");
        assert_eq!(row_of(&rows, "parked_footprint")["verdict"], "pass");
        assert_eq!(row_of(&rows, "parked_wakeups")["verdict"], "pass");

        let physical = json!({
            "budget_eligible": true,
            "summary": { "rows": [{ "metric": "key_up_to_text_observed", "n": 30, "p50_ms": 120.0, "p95_ms": 320.0 }] },
        });
        reports.insert("physical".into(), ("physical.json".into(), physical));
        let rows = evaluate(&reports);
        let r = row_of(&rows, "key_up_to_text");
        assert_eq!(r["source"], "physical.json");
        assert_eq!(r["verdict"], "fail", "p95 320 > 300");

        // A log with no physical M1 Pro lines doesn't displace this run's own takes.
        reports.get_mut("physical").unwrap().1["budget_eligible"] = json!(false);
        let rows = evaluate(&reports);
        assert_eq!(row_of(&rows, "key_up_to_text")["source"], "m1.json");
    }

    // Protects the GPU-contention and dictation-during-bench rows (10 §1.2): degradation is
    // the loaded p50/p95 over the quiet one, judged against +10% / +15%; the unpaired GPU
    // ratio is shown but never judged (ADR on the suite).
    #[test]
    fn degradation_rows() {
        let mut reports = Reports::new();
        reports.insert(
            "m1".into(),
            ("m1.json".into(), harness_m1("Apple M4", 100.0)),
        );
        reports.insert(
            "asr-gpu-contention".into(),
            ("gpu.json".into(), harness_m1("Apple M4", 112.0)),
        );
        let r = evaluate(&reports);
        let r = row_of(&r, "gpu_contention");
        assert_eq!(r["measured"]["p50"], 12.0);
        assert_eq!(r["measured"]["p95"], 10.9);
        assert_eq!(r["verdict"], "not comparable");

        let cohort = |p50: f64| json!({ "n": 20, "p50": p50, "p95": p50 + 5.0 });
        let during = json!({ "host": { "chip": "Apple M4" }, "dictation_during_bench": { "cohorts": {
            "quiet": { "key_up_to_text_observed_ms_I0_I3": cohort(100.0) },
            "bench": { "key_up_to_text_observed_ms_I0_I3": cohort(112.0) },
        } } });
        reports.insert("dictation-during-bench".into(), ("d.json".into(), during));
        let r = evaluate(&reports);
        let r = row_of(&r, "dictation_during_bench");
        assert_eq!(r["measured"]["p50"], 12.0);
        assert_eq!(r["verdict"], "over (preliminary)");
    }

    // Protects the cleanup rows (10 §3.1 #11): the suite reads the bench's own p50/p95 lines
    // and skips its diagnostics.
    #[test]
    fn bench_lines() {
        let l = "clean/light_320w       p50     41.2 µs   p95     55.0 µs   (2000 runs)";
        assert_eq!(
            parse_bench_line(l),
            Some(("clean/light_320w".into(), 41.2, 55.0, 2000))
        );
        assert_eq!(
            parse_bench_line("  clean/light_320w: path Normal, 3 applied"),
            None
        );
    }
}
