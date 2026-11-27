//! `perf <scenario>`: the perf harness (10 §3) on mini-m4 now, the M1 Pro later.
//!
//! Drives the installed dev bundle through its harness socket like `e2e` does, reads the
//! agent's `os_signpost` marks back with `log show --signpost` (10 §2.4; every interval
//! is computed from the marks' `t_ns` payloads, Mach host ns), reads the instrumented
//! target app's change log for "text observed", samples the agent's `proc_pid_rusage`
//! (10 §2.1), and writes `results/perf/<run>/{report.json,report.md,…}`.
//!
//! Scenarios:
//! - `ready-cue` (10 §3.1 #3b, harness subset): press → `listening` presented, cold and
//!   warm. A trial is down → listening → Esc → up before the intent threshold: an
//!   abandoned press, which never starts or extends the warm window, so cold trials stay
//!   cold.
//! - `end-to-end-target` (#4, harness subset): held takes of `fixtures/e2e/hello.wav`
//!   into BlackHole with the target app frontmost: `I0`, `I1`, key-up → transcript, and
//!   `I2`/`I3`/key-up → text observed once delivery posts ⌘V (reported unavailable,
//!   never estimated, until then).
//! - `long-take` (M2, 05 exit criterion): held takes of 5, 30 and 120 s scripts spoken by
//!   `say` (`fixtures/e2e/long/`), interleaved, into the target app. Key-up → transcript
//!   and → text observed per length; release time must stay flat with take length.
//! - `m1` (default): idle sample, cold cue trials, takes, warm cue trials, warm-window
//!   sample; the first published M1 numbers.
//! - `residency` (S5, `residency.rs`): idle Parked → takes → Warm → dwell park → reclaim
//!   → press-from-Parked reload cycles, with `aned` and `vm_stat` beside the agent.
//!
//! Harness edges are stamped on arrival at the agent, so these numbers are functional
//! and never pass a 10 budget: budgets are measured on the M1 Pro with physical keys.
//! `long-take --physical` is that run: no harness edges and no playback; the owner holds
//! Right Option and reads each script aloud into the default mic, and the same signposts
//! give the intervals (`budget_eligible` only then, and only on an M1 Pro).

use crate::bundle::{BundleOpts, TARGET, bundle, installed_path};
use crate::e2e::{Session, held_take, launch_with, quit_agent, say_fixture, wer, words};
use crate::sh::{cmd, git_rev, output, output_any, run};
use anyhow::{Context, Result, bail, ensure};
use parliq_core::Profile;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod during_bench;
mod editor;
pub(crate) mod hex;
mod idle_ui;
mod ort_stream;
mod residency;
mod studio;
pub(crate) mod suite;

const AGENT_PATTERN: &str = "Parliq Dev.app/Contents/MacOS/parliq";
const TARGET_APP: &str = "Parliq Target.app";
const TARGET_PATTERN: &str = "Parliq Target.app/Contents/MacOS/parliq-target";

pub struct PerfOpts {
    pub scenario: String,
    pub takes: usize,
    pub trials: usize,
    pub idle_secs: u64,
    pub no_bundle: bool,
    pub record: bool,
    /// `residency`: the agent's warm dwell.
    pub dwell_ms: u64,
    /// `residency`: press-from-Parked reload cycles.
    pub cycles: usize,
    /// S4 gate 4: run `gpu_load` (Core ML encoder on the GPU) during the scenario.
    pub gpu_load: bool,
    /// `long-take` with the owner's own key presses and voice (M1 Pro gate run).
    pub physical: bool,
    /// `dictation-during-bench`: the gap after every take (default 6.5 s).
    pub gap_ms: u64,
    /// `dictation-during-bench`: the bench candidate (`--bench-model`, default the ORT
    /// Nemotron; `nemotron-en-v2-1120ms` benches the Core ML worker).
    pub bench_model: Option<String>,
    /// `idle-ui`: `sudo -n powermetrics` beside each idle window (owner runs).
    pub powermetrics: bool,
    /// `suite`: the smoke subset (10 §4 `--gate`).
    pub gate: bool,
    /// `compare-hex`: blocks per app, Hex's checkout, `--setup` / `--check-hex`.
    pub blocks: usize,
    pub hex_dir: Option<PathBuf>,
    pub setup: bool,
    pub check_hex: bool,
    /// `--takes` was given (scenarios with their own default).
    pub takes_given: bool,
    /// `suite --rejudge <summary.json>`.
    pub rejudge: Option<PathBuf>,
    /// `compare-hex --parliq-only`: the Parliq blocks alone, a harness check (never recorded).
    pub parliq_only: bool,
    /// `ort-stream --arms a,b` (or `all`).
    pub arms: Option<String>,
    /// `ort-stream --passes N`: fresh processes per arm, alternating.
    pub passes: usize,
    /// Launch the agent with `--no-clock-boost` (A/B runs of ADR-097's release boost).
    pub no_clock_boost: bool,
    /// Launch the agent with `--no-pause-segmentation`: batch models decode the whole take
    /// at key-up (A/B runs of ADR-0XX "pause segmentation").
    pub no_pause_segmentation: bool,
}

impl PerfOpts {
    pub fn parse(rest: &[String]) -> Result<Self> {
        let val = |f: &str| {
            rest.iter()
                .position(|a| a == f)
                .and_then(|i| rest.get(i + 1))
                .cloned()
        };
        let num = |f: &str, d: u64| -> Result<u64> {
            val(f).map_or(Ok(d), |v| v.parse().with_context(|| format!("{f} {v}")))
        };
        let mut skip = false;
        let mut scenario = None;
        for a in rest {
            if skip {
                skip = false;
            } else if [
                "--takes",
                "--trials",
                "--idle-secs",
                "--dwell-ms",
                "--cycles",
                "--gap-ms",
                "--bench-model",
                "--blocks",
                "--hex-dir",
                "--rejudge",
                "--arms",
                "--passes",
                "--model",
            ]
            .contains(&a.as_str())
            {
                skip = true;
            } else if !a.starts_with("--") {
                scenario = Some(a.clone());
            }
        }
        let scenario = scenario.unwrap_or_else(|| "m1".into());
        let residency = scenario == "residency";
        let long = scenario == "long-take";
        Ok(Self {
            takes: num(
                "--takes",
                if residency {
                    5
                } else if long {
                    3
                } else {
                    20
                },
            )? as usize,
            trials: num("--trials", 20)? as usize,
            idle_secs: num(
                "--idle-secs",
                match scenario.as_str() {
                    "idle-ui" => 30,
                    "ort-stream" => 20,
                    _ => 20,
                },
            )?,
            dwell_ms: num("--dwell-ms", 45_000)?,
            cycles: num("--cycles", 6)? as usize,
            gap_ms: num("--gap-ms", 6_500)?,
            bench_model: val("--bench-model"),
            scenario,
            no_bundle: rest.iter().any(|a| a == "--no-bundle"),
            record: rest.iter().any(|a| a == "--record"),
            gpu_load: rest.iter().any(|a| a == "--gpu-load"),
            physical: rest.iter().any(|a| a == "--physical"),
            powermetrics: rest.iter().any(|a| a == "--powermetrics"),
            gate: rest.iter().any(|a| a == "--gate"),
            blocks: num("--blocks", 2)? as usize,
            hex_dir: val("--hex-dir").map(PathBuf::from),
            setup: rest.iter().any(|a| a == "--setup"),
            check_hex: rest.iter().any(|a| a == "--check-hex"),
            takes_given: rest.iter().any(|a| a == "--takes"),
            rejudge: val("--rejudge").map(PathBuf::from),
            parliq_only: rest.iter().any(|a| a == "--parliq-only"),
            arms: val("--arms"),
            passes: num("--passes", 3)? as usize,
            no_clock_boost: rest.iter().any(|a| a == "--no-clock-boost"),
            no_pause_segmentation: rest.iter().any(|a| a == "--no-pause-segmentation"),
        })
    }
}

// ---------------------------------------------------------------------------------------
// Statistics

/// Nearest-rank percentile of a sorted, non-empty slice.
fn nearest_rank(sorted: &[f64], p: f64) -> f64 {
    let rank = (p * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.min(sorted.len()) - 1]
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

/// `{n, p50, p95, min, max, mean}` in the values' unit, or `{n: 0}`.
fn stats(values: &[f64]) -> Value {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return json!({ "n": 0 });
    }
    v.sort_by(f64::total_cmp);
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    json!({
        "n": v.len(),
        "p50": round3(nearest_rank(&v, 0.50)),
        "p95": round3(nearest_rank(&v, 0.95)),
        "min": round3(v[0]),
        "max": round3(v[v.len() - 1]),
        "mean": round3(mean),
    })
}

fn unavailable(reason: &str) -> Value {
    json!({ "n": 0, "unavailable": reason })
}

// ---------------------------------------------------------------------------------------
// Signposts (10 §2.4)

#[derive(Default, Debug)]
struct Marks {
    /// name → (t_ns, value) for begin, end and event marks.
    begin: BTreeMap<String, (u64, i64)>,
    end: BTreeMap<String, (u64, i64)>,
    event: BTreeMap<String, (u64, i64)>,
    /// Every `engine.*` interval of the gesture in emission order: (name, begin, end).
    /// Engine stages repeat per chunk, so the first-mark maps above can't hold them.
    engine: Vec<(String, u64, Option<u64>)>,
}

/// `I1` split into the engine's stages (10 §1.2 planning rows), from the `engine.*`
/// spans the backend stamps under the gesture's id. All ms; `None` when a mark is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct EngineSplit {
    /// `take.fence_ready` → `engine.finalize` (coordinator hand-off).
    handoff: Option<f64>,
    /// `engine.finalize` → the engine thread's first stage after it (queue + thread wake).
    pickup: Option<f64>,
    /// The terminal flush's `engine.mel`.
    mel: Option<f64>,
    /// `engine.ane_terminal` (the last encoder chunk).
    ane_terminal: Option<f64>,
    /// The terminal chunk's `engine.decode` (+ `engine.vocab_rescore` when biasing is on).
    decode: Option<f64>,
    /// The engine's last stage end → `take.transcript` (reply + coordinator wake).
    reply: Option<f64>,
    /// The last in-hold `engine.ane_chunk` before key-up, for comparison with the terminal.
    ane_chunk_in_hold: Option<f64>,
}

impl Marks {
    fn engine_split(&self) -> EngineSplit {
        let ms = |a: u64, b: u64| (b as f64 - a as f64) / 1e6;
        let ev = |n: &str| self.event.get(n).map(|e| e.0);
        let (fence, fin, tr, up) = (
            ev("take.fence_ready"),
            ev("engine.finalize"),
            ev("take.transcript"),
            ev("take.key_up"),
        );
        let dur = |name: &str, after: u64| {
            self.engine
                .iter()
                .filter(|(n, b, _)| n == name && *b >= after)
                .filter_map(|(_, b, e)| e.map(|e| ms(*b, e)))
                .reduce(|a, b| a + b)
        };
        let mut out = EngineSplit {
            handoff: fence.zip(fin).map(|(a, b)| ms(a, b)),
            ..EngineSplit::default()
        };
        if let Some(fin) = fin {
            out.pickup = self
                .engine
                .iter()
                .map(|(_, b, _)| *b)
                .filter(|b| *b >= fin)
                .min()
                .map(|b| ms(fin, b));
            out.mel = dur("engine.mel", fin);
            out.ane_terminal = dur("engine.ane_terminal", fin);
            let term = self
                .engine
                .iter()
                .find(|(n, b, _)| n == "engine.ane_terminal" && *b >= fin)
                .map_or(fin, |(_, b, _)| *b);
            out.decode = match (
                dur("engine.decode", term),
                dur("engine.vocab_rescore", term),
            ) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
            };
            let last_end = self
                .engine
                .iter()
                .filter(|(_, b, _)| *b >= fin)
                .filter_map(|(_, _, e)| *e)
                .max();
            out.reply = last_end.zip(tr).map(|(a, b)| ms(a, b));
        }
        if let Some(up) = up {
            out.ane_chunk_in_hold = self
                .engine
                .iter()
                .filter(|(n, b, _)| n == "engine.ane_chunk" && *b < up)
                .filter_map(|(_, b, e)| e.map(|e| ms(*b, e)))
                .next_back();
        }
        out
    }

    /// End minus begin of an interval, ms.
    fn interval_ms(&self, name: &str) -> Option<f64> {
        let (b, _) = self.begin.get(name)?;
        let (e, _) = self.end.get(name)?;
        Some((*e as f64 - *b as f64) / 1e6)
    }

    fn event_ms(&self, from: &str, to: &str) -> Option<f64> {
        let (a, _) = self.event.get(from)?;
        let (b, _) = self.event.get(to)?;
        Some((*b as f64 - *a as f64) / 1e6)
    }
}

/// The `I1` stages of [`EngineSplit`], in report order.
const I1_SPLIT: [&str; 7] = [
    "handoff",
    "pickup",
    "mel",
    "ane_terminal",
    "decode",
    "reply",
    "ane_chunk_in_hold",
];

/// `t_ns=<u64> v=<i64>` → (t, v).
fn parse_payload(msg: &str) -> Option<(u64, i64)> {
    let mut t = None;
    let mut v = 0;
    for part in msg.split_whitespace() {
        if let Some(x) = part.strip_prefix("t_ns=") {
            t = x.parse().ok();
        } else if let Some(x) = part.strip_prefix("v=") {
            v = x.parse().unwrap_or(0);
        }
    }
    Some((t?, v))
}

/// `parliq_platform::signpost::DISK_ID`: disk intervals belong to no gesture.
const DISK_ID: u64 = 0xD15C_0000_0000;

/// One disk interval (`disk.*`): an SQLite transaction, a spool sync or a spool seal.
#[derive(Clone, Debug, PartialEq)]
struct DiskSpan {
    name: String,
    begin: u64,
    end: Option<u64>,
}

/// Pairs `disk.*` begin/end marks in time order, per name (each kind runs on one thread).
fn disk_spans(mut raw: Vec<(String, bool, u64)>) -> Vec<DiskSpan> {
    raw.sort_by_key(|(_, _, t)| *t);
    let mut open: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut out: Vec<DiskSpan> = Vec::new();
    for (name, is_begin, t) in raw {
        if is_begin {
            open.entry(name.clone()).or_default().push(out.len());
            out.push(DiskSpan {
                name,
                begin: t,
                end: None,
            });
        } else if let Some(i) = open.get_mut(&name).and_then(|v| {
            if v.is_empty() {
                None
            } else {
                Some(v.remove(0))
            }
        }) {
            out[i].end = Some(t);
        }
    }
    out
}

/// M1 exit "no disk wait on the paste path, as shown by signposts": disk intervals that
/// begin between a take's key-up and its paste dispatch (violations), and those already
/// running at key-up (carried over from before the release; reported, not failed).
fn disk_on_paste_path(
    spans: &[DiskSpan],
    key_up: u64,
    post: u64,
) -> (Vec<DiskSpan>, Vec<DiskSpan>) {
    let started = spans
        .iter()
        .filter(|s| s.begin >= key_up && s.begin < post)
        .cloned()
        .collect();
    let carried = spans
        .iter()
        .filter(|s| s.begin < key_up && s.end.is_none_or(|e| e > key_up))
        .cloned()
        .collect();
    (started, carried)
}

/// This run's signposts: gesture marks by signpost id, plus every disk interval.
struct Signposts {
    by_id: BTreeMap<u64, Marks>,
    disk: Vec<DiskSpan>,
}

/// Reads this run's signposts from the unified log, grouped by signpost id (= gesture).
fn read_signposts(since: &str, subsystem: &str, raw_out: &Path) -> Result<Signposts> {
    // The log store takes a moment to receive the last marks.
    std::thread::sleep(Duration::from_secs(2));
    let text = output(&mut cmd(
        "/usr/bin/log",
        &[
            "show",
            "--signpost",
            "--style",
            "ndjson",
            "--start",
            since,
            "--predicate",
            &format!("subsystem == \"{subsystem}\""),
        ],
    ))?;
    std::fs::write(raw_out, &text)?;
    let mut by_id: BTreeMap<u64, Marks> = BTreeMap::new();
    let mut disk = Vec::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue; // the "Filtering the log data…" banner
        };
        let (Some(name), Some(kind), Some(id), Some(msg)) = (
            v["signpostName"].as_str(),
            v["signpostType"].as_str(),
            v["signpostID"].as_u64(),
            v["eventMessage"].as_str(),
        ) else {
            continue;
        };
        let Some(mark) = parse_payload(msg) else {
            continue;
        };
        if id == DISK_ID {
            disk.push((name.to_owned(), kind == "begin", mark.0));
            continue;
        }
        let m = by_id.entry(id).or_default();
        if name.starts_with("engine.") && name != "engine.finalize" && name != "engine.load" {
            match kind {
                "begin" => m.engine.push((name.to_owned(), mark.0, None)),
                "end" => {
                    if let Some(open) = m
                        .engine
                        .iter_mut()
                        .find(|(n, _, e)| n == name && e.is_none())
                    {
                        open.2 = Some(mark.0);
                    }
                }
                _ => {}
            }
        }
        let map = match kind {
            "begin" => &mut m.begin,
            "end" => &mut m.end,
            _ => &mut m.event,
        };
        map.entry(name.to_owned()).or_insert(mark);
    }
    Ok(Signposts {
        by_id,
        disk: disk_spans(disk),
    })
}

// ---------------------------------------------------------------------------------------
// Process sampling (10 §2.1)

#[derive(Clone, Copy, Debug, Default)]
struct Rusage {
    cpu_ns: u64,
    wakeups: u64,
    phys_footprint: u64,
    lifetime_max_phys_footprint: u64,
    neural_footprint: u64,
    /// Neural-tagged memory billed *into* `phys_footprint` (the ANE share of a
    /// LaunchServices-launched app, ADR-047), from `footprint`; window ends only.
    neural_in_phys: Option<u64>,
    at: Option<Instant>,
    /// The agent's daily worker (04 §5.2) at the same moment, when one runs: its PID,
    /// `phys_footprint` (+ neural) and CPU time. Gates count agent + worker.
    worker: Option<(i32, u64, u64)>,
}

#[cfg(target_os = "macos")]
mod rusage_ffi {
    use std::ffi::c_void;

    /// `struct rusage_info_v6` (10 §2.1; 464 bytes). Same layout as
    /// `parliq_macos::procstats`, kept here so xtask doesn't link the platform crate.
    #[repr(C)]
    #[derive(Default)]
    pub struct RusageInfoV6 {
        pub uuid: [u8; 16],
        pub user_time: u64,
        pub system_time: u64,
        pub pkg_idle_wkups: u64,
        pub interrupt_wkups: u64,
        pub pageins: u64,
        pub wired_size: u64,
        pub resident_size: u64,
        pub phys_footprint: u64,
        /// ri_proc_start_abstime ..= ri_logical_writes
        pub rest_a: [u64; 20],
        pub lifetime_max_phys_footprint: u64,
        /// ri_instructions ..= ri_secure_ptime_in_system
        pub rest_b: [u64; 15],
        pub neural_footprint: u64,
        /// ri_lifetime_max_neural_footprint ..= ri_reserved
        pub rest_c: [u64; 11],
    }
    const _: () = assert!(std::mem::size_of::<RusageInfoV6>() == 464);

    #[repr(C)]
    #[derive(Default)]
    pub struct Timebase {
        pub numer: u32,
        pub denom: u32,
    }

    unsafe extern "C" {
        pub fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut c_void) -> i32;
        pub fn mach_timebase_info(info: *mut Timebase) -> i32;
    }
}

#[cfg(target_os = "macos")]
fn rusage(pid: i32) -> Option<Rusage> {
    use rusage_ffi::*;
    let mut info = RusageInfoV6::default();
    let mut tb = Timebase::default();
    // SAFETY: correctly sized, writable buffers that outlive the calls.
    let (rc, tbrc) = unsafe {
        (
            proc_pid_rusage(pid, 6, (&raw mut info).cast()),
            mach_timebase_info(&raw mut tb),
        )
    };
    if rc != 0 || tbrc != 0 || tb.denom == 0 {
        return None;
    }
    let ticks = u128::from(info.user_time + info.system_time);
    Some(Rusage {
        cpu_ns: (ticks * u128::from(tb.numer) / u128::from(tb.denom)) as u64,
        wakeups: info.pkg_idle_wkups + info.interrupt_wkups,
        phys_footprint: info.phys_footprint,
        lifetime_max_phys_footprint: info.lifetime_max_phys_footprint,
        neural_footprint: info.neural_footprint,
        neural_in_phys: None,
        at: Some(Instant::now()),
        worker: None,
    })
}

#[cfg(not(target_os = "macos"))]
fn rusage(_pid: i32) -> Option<Rusage> {
    None
}

const MIB: f64 = 1024.0 * 1024.0;

fn mib(b: u64) -> f64 {
    round3(b as f64 / MIB)
}

/// One `footprint` size column (`572 MB`, `544 KB`, `0 B`), in bytes (binary units, as
/// `footprint` prints them).
fn footprint_size(num: &str, unit: &str) -> Option<u64> {
    let n: f64 = num.parse().ok()?;
    let k = match unit {
        "B" => 1.0,
        "KB" => 1024.0,
        "MB" => MIB,
        "GB" => MIB * 1024.0,
        _ => return None,
    };
    Some((n * k) as u64)
}

/// Dirty bytes of the neural-tagged categories in `footprint <pid>`'s table, e.g.
/// ` 572 MB  0 B  544 KB  3  Owned physical footprint (unmapped) (neural)`.
fn neural_in_footprint(table: &str) -> u64 {
    table
        .lines()
        .filter(|l| l.contains("(neural)"))
        .filter_map(|l| {
            let mut t = l.split_whitespace();
            footprint_size(t.next()?, t.next()?)
        })
        .sum()
}

/// The ANE share billed into `phys_footprint` (10 §1.1 (2), ADR-047). `ri_neural_footprint`
/// only counts the share when the kernel bills it outside `phys_footprint` (a shell or child
/// process); for the agent it is 0 and the share hides inside `phys_footprint`.
fn neural_in_phys(pid: i32) -> Option<u64> {
    let out = output(&mut cmd("footprint", &[&pid.to_string()])).ok()?;
    out.contains("Footprint:")
        .then(|| neural_in_footprint(&out))
}

/// A window-end sample: rusage plus the `footprint` split (taken after the rusage read, so
/// the tool's own work isn't billed to the window).
fn sample_end(pid: i32) -> Rusage {
    let mut r = sample(pid);
    r.neural_in_phys = neural_in_phys(pid);
    r
}

/// Footprint at `b`, plus CPU % and wakeups/s between `a` and `b`. The ANE share is
/// reported whichever ledger it is billed to, and `own` is `phys_footprint` without it.
fn window(label: &str, a: &Rusage, b: &Rusage, note: &str) -> Value {
    let secs = match (a.at, b.at) {
        (Some(x), Some(y)) => y.duration_since(x).as_secs_f64(),
        _ => 0.0,
    };
    let cpu = if secs > 0.0 {
        Some(round3(
            100.0 * b.cpu_ns.saturating_sub(a.cpu_ns) as f64 / 1e9 / secs,
        ))
    } else {
        None
    };
    let wk = (secs > 0.0).then(|| round3(b.wakeups.saturating_sub(a.wakeups) as f64 / secs));
    json!({
        "window": label,
        "secs": round3(secs),
        "cpu_pct_one_core": cpu,
        "wakeups_per_s": wk,
        "phys_footprint_mib": mib(b.phys_footprint),
        "lifetime_max_phys_footprint_mib": mib(b.lifetime_max_phys_footprint),
        "neural_footprint_mib": (b.neural_footprint > 0).then(|| mib(b.neural_footprint)),
        "neural_in_phys_mib": b.neural_in_phys.map(mib),
        "ane_share_mib": b
            .neural_in_phys
            .map(|n| mib(n + b.neural_footprint)),
        "own_footprint_mib": b
            .neural_in_phys
            .map(|n| mib(b.phys_footprint.saturating_sub(n))),
        // The daily worker (04 §5.2): its footprint at `b`, its CPU over the window when
        // the same process spans it, and agent + worker.
        "worker_footprint_mib": b.worker.map(|(_, f, _)| mib(f)),
        "worker_cpu_pct_one_core": match (a.worker, b.worker) {
            (Some((pa, _, ca)), Some((pb, _, cb))) if pa == pb && secs > 0.0 => {
                Some(round3(100.0 * cb.saturating_sub(ca) as f64 / 1e9 / secs))
            }
            _ => None,
        },
        "combined_footprint_mib": mib(
            b.phys_footprint + b.neural_footprint + b.worker.map_or(0, |(_, f, _)| f)
        ),
        "note": note,
    })
}

fn agent_pid() -> Result<i32> {
    let out = output(&mut cmd("pgrep", &["-f", AGENT_PATTERN]))?;
    out.lines()
        .next()
        .and_then(|l| l.trim().parse().ok())
        .context("agent pid")
}

fn sample(pid: i32) -> Rusage {
    let mut r = rusage(pid).unwrap_or_default();
    r.worker = daily_worker(pid).and_then(|w| {
        let u = rusage(w)?;
        Some((w, u.phys_footprint + u.neural_footprint, u.cpu_ns))
    });
    r
}

/// The agent's `parliq-worker` child, if one runs (the daily worker; a Labs bench worker
/// never runs during perf scenarios).
fn daily_worker(agent: i32) -> Option<i32> {
    let out = crate::sh::output(&mut cmd(
        "pgrep",
        &["-P", &agent.to_string(), "parliq-worker"],
    ))
    .ok()?;
    out.split_whitespace().next()?.parse().ok()
}

// ---------------------------------------------------------------------------------------
// The instrumented target app (10 §1.2)

const TARGET_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>app.parliq.target.dev</string>
  <key>CFBundleName</key><string>Parliq Target</string>
  <key>CFBundleExecutable</key><string>parliq-target</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.0.1</string>
  <key>LSMinimumSystemVersion</key><string>26.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
"#;

/// Builds `target/perf/Parliq Target.app` (ad-hoc signed; no TCC needed).
pub(crate) fn build_target_app(root: &Path) -> Result<PathBuf> {
    run(cmd(
        "cargo",
        &[
            "build",
            "--locked",
            "--release",
            "--target",
            TARGET,
            "-p",
            "parliq-target",
        ],
    )
    .current_dir(root)
    .env("MACOSX_DEPLOYMENT_TARGET", crate::bundle::MIN_MACOS))?;
    let app = root.join("target/perf").join(TARGET_APP);
    let _ = std::fs::remove_dir_all(&app);
    let exe_dir = app.join("Contents/MacOS");
    std::fs::create_dir_all(&exe_dir)?;
    std::fs::copy(
        root.join("target")
            .join(TARGET)
            .join("release/parliq-target"),
        exe_dir.join("parliq-target"),
    )?;
    std::fs::write(app.join("Contents/Info.plist"), TARGET_PLIST)?;
    run(&mut cmd(
        "codesign",
        &["--force", "--sign", "-", &app.to_string_lossy()],
    ))?;
    Ok(app)
}

pub(crate) fn quit_target() {
    let _ = cmd("pkill", &["-f", TARGET_PATTERN]).status();
}

/// Launches the target (frontmost) and waits for its `ready` line.
pub(crate) fn launch_target(app: &Path, log: &Path) -> Result<()> {
    launch_target_with(app, log, &[])
}

/// `extra`: more target-app arguments (`--secure` for the password-field variant).
pub(crate) fn launch_target_with(app: &Path, log: &Path, extra: &[&str]) -> Result<()> {
    quit_target();
    let _ = std::fs::remove_file(log);
    let (app_s, log_s) = (app.to_string_lossy(), log.to_string_lossy());
    let mut args = vec!["-n", &*app_s, "--args", "--out", &*log_s];
    args.extend_from_slice(extra);
    run(&mut cmd("open", &args))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if std::fs::read_to_string(log).is_ok_and(|s| s.contains("\"ready\"")) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    bail!(
        "target app did not write its ready line to {}",
        log.display()
    )
}

/// Brings the running target back to the front (the agent's launch can take focus).
pub(crate) fn focus_target(app: &Path) {
    let _ = cmd("open", &[&app.to_string_lossy()]).status();
    std::thread::sleep(Duration::from_millis(500));
}

pub(crate) struct Change {
    pub(crate) t_ns: u64,
    pub(crate) inserted: String,
}

/// What a change inserted: the new text minus its common prefix and suffix with the old.
fn insertion(prev: &str, now: &str) -> String {
    let (p, n): (Vec<char>, Vec<char>) = (prev.chars().collect(), now.chars().collect());
    let pre = p.iter().zip(&n).take_while(|(a, b)| a == b).count();
    let suf = p[pre..]
        .iter()
        .rev()
        .zip(n[pre..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    n[pre..n.len() - suf].iter().collect()
}

/// Whether the target window was key and the app active, from a given host time on.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Focus {
    t_ns: u64,
    key: bool,
    active: bool,
}

/// The target's change log as insertions (the new text minus the common prefix and
/// suffix with the previous text), plus its focus timeline.
pub(crate) fn read_target(log: &Path) -> (Vec<Change>, Vec<Focus>) {
    let mut out = Vec::new();
    let mut prev = String::new();
    let mut focus: Vec<Focus> = Vec::new();
    let text = std::fs::read_to_string(log).unwrap_or_default();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v["event"].as_str() {
            Some(ev @ ("focus" | "active")) => {
                let mut f = focus.last().copied().unwrap_or_default();
                f.t_ns = v["t_ns"].as_u64().unwrap_or(0);
                if ev == "focus" {
                    f.key = v["key"].as_bool().unwrap_or(false);
                } else {
                    f.active = v["active"].as_bool().unwrap_or(false);
                }
                focus.push(f);
            }
            Some("change") => {
                let now = v["text"].as_str().unwrap_or_default().to_owned();
                let inserted = insertion(&prev, &now);
                out.push(Change {
                    t_ns: v["t_ns"].as_u64().unwrap_or(0),
                    inserted,
                });
                prev = now;
            }
            _ => {}
        }
    }
    (out, focus)
}

/// Was the target key and active at `t_ns`?
pub(crate) fn focused_at(focus: &[Focus], t_ns: u64) -> bool {
    focus
        .iter()
        .rev()
        .find(|f| f.t_ns <= t_ns)
        .is_some_and(|f| f.key && f.active)
}

// ---------------------------------------------------------------------------------------
// Host stamp (10 §3.2)

fn host_stamp() -> Value {
    let get = |p: &str, a: &[&str]| {
        let (ok, s) = output_any(&mut cmd(p, a));
        if ok { s } else { String::new() }
    };
    let chip = get("sysctl", &["-n", "machdep.cpu.brand_string"]);
    json!({
        "host": get("hostname", &["-s"]),
        "model": get("sysctl", &["-n", "hw.model"]),
        "chip": chip,
        "macos": get("sw_vers", &["-productVersion"]),
        "macos_build": get("sw_vers", &["-buildVersion"]),
        "thermal": get("pmset", &["-g", "therm"]).lines().filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join("; "),
        "power": get("pmset", &["-g", "batt"]).lines().next().unwrap_or_default().to_owned(),
        "input_device": get("SwitchAudioSource", &["-c", "-t", "input"]),
        "load_avg_start": residency::load_avg(),
        "budget_baseline_host": chip.contains("M1 Pro"),
    })
}

// ---------------------------------------------------------------------------------------
// Driving

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cohort {
    Cold,
    Warm,
}

impl Cohort {
    fn name(self) -> &'static str {
        match self {
            Cohort::Cold => "cold",
            Cohort::Warm => "warm",
        }
    }
}

/// One cue trial: down → listening → Esc → up → hidden, an abandoned press (03: it never
/// starts or extends the warm window). Returns the gesture id.
fn cue_trial(s: &mut Session) -> Result<u64> {
    s.edge("down")?;
    let arming = s.hud("arming")?;
    s.hud("listening")?;
    s.edge("esc")?;
    s.edge("up")?;
    s.hud("hidden")?;
    // Let the input unit stop before the next cold press.
    std::thread::sleep(Duration::from_millis(600));
    arming["gesture"].as_u64().context("gesture id")
}

struct Run {
    cue: Vec<(u64, Cohort)>,
    takes: Vec<Value>,
    windows: Vec<Value>,
    residency: Option<Value>,
    /// `dictation-during-bench`: blocks, bench summaries and pauses.
    bench: Option<Value>,
}

/// A `long-take` fixture: label, WAV, script, WAV SHA-256.
pub(crate) struct LongFixture {
    label: String,
    wav: PathBuf,
    text: String,
    sha256: String,
}

/// Lengths of the `long-take` scenario, shortest first.
const LONG_TAKES: [&str; 3] = ["5s", "30s", "120s"];
/// Flatness bound for `long-take`: the 120 s p50 may exceed the 5 s p50 by at most this
/// many ms, or 25% of the 5 s p50, whichever is larger (ADR on M2 incremental decoding).
const FLAT_SLACK_MS: f64 = 25.0;
/// TTS speech through BlackHole transcribes cleanly; more than this is a broken take.
const LONG_MAX_WER: f64 = 0.08;

#[allow(clippy::too_many_arguments)]
fn drive(
    s: &mut Session,
    o: &PerfOpts,
    pid: i32,
    wav: &Path,
    long: &[LongFixture],
    target: &Path,
    shot: &Path,
    app: &Path,
) -> Result<Run> {
    let mut r = Run {
        cue: Vec::new(),
        takes: Vec::new(),
        windows: Vec::new(),
        residency: None,
        bench: None,
    };
    let sc = o.scenario.as_str();
    if sc == "dictation-during-bench" {
        let out = during_bench::drive(s, o, pid, wav, target, shot, app)?;
        r.takes = out.takes;
        r.windows = out.windows;
        r.bench = Some(out.report);
        return Ok(r);
    }
    if sc == "residency" {
        let dir = shot.parent().unwrap_or(Path::new("."));
        let res = residency::drive(s, o, pid, wav, target, dir)?;
        r.takes = res.takes;
        r.windows = res.windows;
        r.residency = Some(res.report);
        return Ok(r);
    }
    let all = sc == "m1";
    // Engine load and first-launch work settle before anything is measured.
    std::thread::sleep(Duration::from_secs(10));
    if all {
        let a = sample(pid);
        std::thread::sleep(Duration::from_secs(o.idle_secs));
        let b = sample_end(pid);
        r.windows.push(window(
            "idle_before_takes",
            &a,
            &b,
            "launched Parked (no ASR weights; the first take loads them), mic off, HUD hidden",
        ));
    }
    if all || sc == "ready-cue" {
        for _ in 0..o.trials {
            r.cue.push((cue_trial(s)?, Cohort::Cold));
        }
    }
    if sc == "long-take" {
        focus_target(target);
        let _ = cmd("screencapture", &["-x", &shot.to_string_lossy()]).status();
        let a = sample(pid);
        // Interleaved, so drift on the host hits every length alike.
        if o.physical {
            s.set_read_timeout(Duration::from_secs(600))?;
        }
        let total = o.takes * long.len();
        for round in 0..o.takes {
            for (i, f) in long.iter().enumerate() {
                let mut t = if o.physical {
                    println!(
                        "\nTake {} of {total}: click nothing. Hold Right Option, wait for `listening`, \
                         read this aloud at your normal pace, then release:\n\n{}\n",
                        round * long.len() + i + 1,
                        f.text
                    );
                    let t = s.take()?;
                    s.hud("hidden")?;
                    t
                } else {
                    held_take(s, &f.wav, true, 0)?
                };
                t["length"] = json!(f.label);
                r.takes.push(t);
                // Let the outcome line clear and the target settle.
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        let b = sample_end(pid);
        r.windows.push(window(
            "takes_phase",
            &a,
            &b,
            "whole long-take loop incl. playback and outcome holds",
        ));
    }
    if all || sc == "end-to-end-target" {
        focus_target(target);
        // Evidence that the target is on screen and frontmost when the takes start.
        let _ = cmd("screencapture", &["-x", &shot.to_string_lossy()]).status();
        let a = sample(pid);
        for _ in 0..o.takes {
            let t = held_take(s, wav, true, 0)?;
            r.takes.push(t);
        }
        let b = sample_end(pid);
        r.windows.push(window(
            "takes_phase",
            &a,
            &b,
            "whole take loop incl. playback gaps and outcome holds",
        ));
    } else if sc == "ready-cue" {
        // One accepted take opens the warm window for the warm trials.
        r.takes.push(held_take(s, wav, true, 0)?);
    }
    if all || sc == "ready-cue" {
        for _ in 0..o.trials {
            r.cue.push((cue_trial(s)?, Cohort::Warm));
        }
    }
    if all {
        let a = sample(pid);
        std::thread::sleep(Duration::from_secs(o.idle_secs));
        let b = sample_end(pid);
        r.windows.push(window(
            "warm_mic_window_after_takes",
            &a,
            &b,
            "inside the 120 s warm window after the last accepted take: input unit live, ring only, HUD hidden",
        ));
    }
    Ok(r)
}

/// Builds and starts the GPU load generator; its log gets one utilization line a second.
fn start_gpu_load(root: &Path, log: &Path) -> Result<std::process::Child> {
    run(cmd(
        "cargo",
        &[
            "build",
            "--release",
            "-p",
            "parliq-coreml",
            "--example",
            "gpu_load",
        ],
    )
    .current_dir(root))?;
    let child = std::process::Command::new(root.join("target/release/examples/gpu_load"))
        .args(["--threads", "2"])
        .stdout(std::fs::File::create(log)?)
        .spawn()
        .context("gpu_load")?;
    // Let both encoders load and the GPU reach steady state before the first take.
    std::thread::sleep(Duration::from_secs(15));
    Ok(child)
}

/// Stops the generator and returns its utilization samples.
fn stop_gpu_load(mut child: std::process::Child, log: &Path) -> Vec<f64> {
    let _ = child.kill();
    let _ = child.wait();
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix("gpu_util_pct ")?.trim().parse().ok())
        .collect()
}

fn check(name: &str, pass: bool, detail: impl Into<String>) -> Value {
    json!({ "name": name, "pass": pass, "detail": detail.into() })
}

fn ms_or_null(v: Option<f64>) -> Value {
    v.map_or(Value::Null, |x| json!(round3(x)))
}

/// One finished scenario: its results directory, `report.json` and `report.md`.
pub(crate) struct Done {
    pub(crate) dir: PathBuf,
    pub(crate) report: Value,
    pub(crate) md: String,
}

impl Done {
    pub(crate) fn pass(&self) -> bool {
        self.report["pass"] == true
    }
}

pub fn perf(o: &PerfOpts) -> Result<()> {
    if o.scenario == "suite" {
        return suite::suite(o);
    }
    if o.scenario == "compare-hex" {
        return hex::compare(o);
    }
    // The suite's in-process cleanup bench on its own: no app, keys or mic, so it runs on
    // any host (only the M1 Pro's number is a budget; the report says which host it is).
    if o.scenario == "cleanup-microbench" {
        let done = suite::cleanup_microbench()?;
        if o.record {
            record(&done.report, &done.md, &o.scenario)?;
        }
        return Ok(());
    }
    if o.scenario == "ort-stream" {
        return ort_stream::run_ort_stream(o);
    }
    let done = run_scenario(o)?;
    if o.record {
        let arm = match (o.physical, o.gpu_load) {
            (true, true) => "-physical-gpu-load",
            (true, false) => "-physical",
            (false, true) => "-gpu-load",
            (false, false) => "",
        };
        let gap = if o.scenario == "dictation-during-bench" && o.gap_ms != 6_500 {
            format!("-gap{}ms", o.gap_ms)
        } else {
            String::new()
        };
        let gap = match o.bench_model.as_deref() {
            Some(m) if o.scenario == "dictation-during-bench" && m != during_bench::MODEL => {
                format!("{gap}-{m}")
            }
            _ => gap,
        };
        record(&done.report, &done.md, &format!("{}{arm}{gap}", o.scenario))?;
    }
    ensure!(done.pass(), "perf {} checks failed", o.scenario);
    Ok(())
}

/// The host directory a run records into: `bench/perf/<hostname -s>/`.
pub(crate) fn host_dir(report: &Value) -> PathBuf {
    let host = report["host"]["host"]
        .as_str()
        .filter(|h| !h.is_empty())
        .unwrap_or("unknown");
    crate::root().join("bench/perf").join(host)
}

/// Writes `bench/perf/<host>/<date>-<name>.{json,md}` (committed numbers, 10 §3.1a).
pub(crate) fn record(report: &Value, md: &str, name: &str) -> Result<PathBuf> {
    let out = host_dir(report);
    std::fs::create_dir_all(&out)?;
    let date = output(&mut cmd("date", &["+%Y-%m-%d"]))?;
    let base = out.join(format!("{date}-{name}"));
    let json = base.with_extension("json");
    std::fs::write(&json, serde_json::to_string_pretty(report)?)?;
    std::fs::write(base.with_extension("md"), md)?;
    println!("recorded {}", json.display());
    Ok(json)
}

/// Runs one scenario and writes `results/perf/<run>/report.{json,md}`; failing checks
/// are in the report (`pass: false`), not an error.
pub(crate) fn run_scenario(o: &PerfOpts) -> Result<Done> {
    ensure!(
        cfg!(target_os = "macos"),
        "run on mini-m4 (or the MBP): `cargo xtask mini perf {}`",
        o.scenario
    );
    ensure!(
        !o.physical || o.scenario == "long-take",
        "--physical runs with long-take only"
    );
    ensure!(
        [
            "m1",
            "ready-cue",
            "end-to-end-target",
            "residency",
            "long-take",
            "studio-open-close",
            "dictation-during-bench",
            "idle-ui",
            "editor-open-close"
        ]
        .contains(&o.scenario.as_str()),
        "unknown perf scenario {:?} (m1, ready-cue, end-to-end-target, residency, long-take, studio-open-close, dictation-during-bench, idle-ui, editor-open-close)",
        o.scenario
    );
    let profile = Profile::Dev;
    let root = crate::root();
    let wav = root.join("fixtures/e2e/hello.wav");
    let mut long = Vec::new();
    if o.scenario == "long-take" {
        for label in LONG_TAKES {
            let (wav, text, sha256) = say_fixture(&root, label)?;
            long.push(LongFixture {
                label: label.into(),
                wav,
                text,
                sha256,
            });
        }
    }
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let dir = root.join(format!("results/perf/{ts}-{}", o.scenario));
    std::fs::create_dir_all(&dir)?;
    if o.scenario == "editor-open-close" {
        let mut r = editor::run(o, &dir)?;
        r["scenario"] = json!(o.scenario);
        r["commit"] = json!(git_rev());
        r["host"] = host_stamp();
        let pass = r["checks"]
            .as_array()
            .is_some_and(|c| c.iter().all(|c| c["pass"] == true));
        r["pass"] = json!(pass);
        let md = editor::markdown(&r);
        std::fs::write(dir.join("report.json"), serde_json::to_string_pretty(&r)?)?;
        std::fs::write(dir.join("report.md"), &md)?;
        println!("{}", serde_json::to_string_pretty(&r)?);
        println!("wrote {}", dir.join("report.json").display());
        return Ok(Done { dir, report: r, md });
    }
    // Studio and idle-ui need no audio, so these run without BlackHole too.
    if o.scenario == "studio-open-close" || o.scenario == "idle-ui" {
        let idle_ui = o.scenario == "idle-ui";
        let mut r = if idle_ui {
            idle_ui::run(o, &dir)?
        } else {
            studio::run(o, &dir)?
        };
        r["scenario"] = json!(o.scenario);
        r["commit"] = json!(git_rev());
        r["host"] = host_stamp();
        let pass = r["checks"]
            .as_array()
            .is_some_and(|c| c.iter().all(|c| c["pass"] == true));
        r["pass"] = json!(pass);
        let md = if idle_ui {
            idle_ui::markdown(&r)
        } else {
            studio::markdown(&r)
        };
        std::fs::write(dir.join("report.json"), serde_json::to_string_pretty(&r)?)?;
        std::fs::write(dir.join("report.md"), &md)?;
        println!("{}", serde_json::to_string_pretty(&r)?);
        println!("wrote {}", dir.join("report.json").display());
        return Ok(Done { dir, report: r, md });
    }

    if !o.physical {
        crate::e2e::route_input_to_blackhole()?;
    }
    if !o.no_bundle {
        bundle(&BundleOpts {
            profile,
            install: true,
            harness: true,
            s8: false,
            release: true,
        })?;
    }
    let target_app = build_target_app(&root)?;
    let app = installed_path(profile)?;
    let host = host_stamp();
    let load_avg_start = output(&mut cmd("sysctl", &["-n", "vm.loadavg"])).unwrap_or_default();

    quit_agent();
    quit_target();
    let since = output(&mut cmd("date", &["+%Y-%m-%d %H:%M:%S"]))?;
    let dwell = o.dwell_ms.to_string();
    let mut extra: Vec<&str> = if o.scenario == "residency" {
        vec!["--warm-dwell-ms", &dwell]
    } else {
        Vec::new()
    };
    // A/B runs of the release clock boost (ADR-097).
    if o.no_clock_boost {
        extra.push("--no-clock-boost");
    }
    if o.no_pause_segmentation {
        extra.push("--no-pause-segmentation");
    }
    let extra = &extra[..];
    crate::e2e::use_run_history(&dir.join("history"));
    launch_with(&app, extra)?;
    let mut s = Session::connect(&dir.join("events.jsonl"))?;
    let pid = agent_pid()?;
    let launched = sample(pid);
    let target_log = dir.join("target.jsonl");
    launch_target(&target_app, &target_log)?;
    let gpu = if o.gpu_load {
        Some(start_gpu_load(&root, &dir.join("gpu_load.log"))?)
    } else {
        None
    };

    let result = drive(
        &mut s,
        o,
        pid,
        &wav,
        &long,
        &target_app,
        &dir.join("target.png"),
        &app,
    );
    let last = sample_end(pid);
    let gpu_util = gpu.map(|g| stop_gpu_load(g, &dir.join("gpu_load.log")));
    quit_agent();
    quit_target();
    let mut r = result?;
    if let Some(res) = r.residency.as_mut() {
        // What the system holds once the agent is gone (wired ANE pages, `aned`).
        std::thread::sleep(Duration::from_secs(3));
        res["after_quit"] = residency::system_snapshot("after_quit");
    }
    let Signposts { by_id: marks, disk } = read_signposts(
        &since,
        profile.signpost_subsystem(),
        &dir.join("signposts.ndjson"),
    )?;
    let (changes, focus) = read_target(&target_log);

    let mut checks: Vec<Value> = r
        .residency
        .as_ref()
        .and_then(|v| v["checks"].as_array().cloned())
        .unwrap_or_default();

    // Cue trials.
    let mut cue_rows = Vec::new();
    let mut cue: BTreeMap<&str, [Vec<f64>; 3]> = BTreeMap::new();
    let mut violations = 0;
    let mut misclassified = 0;
    let mut missing = 0;
    for (g, intended) in &r.cue {
        let Some(m) = marks.get(g) else {
            missing += 1;
            continue;
        };
        let sample_ready_us = m.end.get("capture.sample_ready").map(|(_, v)| *v);
        let observed = match sample_ready_us {
            Some(v) if v < 0 => Some(Cohort::Warm),
            Some(_) => Some(Cohort::Cold),
            None => None,
        };
        if observed != Some(*intended) {
            misclassified += 1;
        }
        let cue_ms = m.interval_ms("capture.ready_cue");
        let first_ms = m.interval_ms("hud.first_frame");
        if let (Some(c), Some(sr)) = (cue_ms, sample_ready_us)
            && c * 1000.0 < sr as f64
        {
            violations += 1;
        }
        let e = cue.entry(intended.name()).or_default();
        if let Some(c) = cue_ms {
            e[0].push(c);
        }
        if let Some(f) = first_ms {
            e[1].push(f);
        }
        if let Some(sr) = sample_ready_us {
            e[2].push(sr as f64 / 1000.0);
        }
        cue_rows.push(json!({
            "gesture": g,
            "cohort": intended.name(),
            "observed_capture_start": observed.map(Cohort::name),
            "press_to_ready_cue_ms": ms_or_null(cue_ms),
            "press_to_hud_first_frame_ms": ms_or_null(first_ms),
            "sample_ready_us": sample_ready_us,
        }));
    }
    if !r.cue.is_empty() {
        checks.push(check(
            "cue_signposts_present",
            missing == 0,
            format!("{missing} of {} trials without signposts", r.cue.len()),
        ));
        checks.push(check(
            "cue_cohorts_as_intended",
            misclassified == 0,
            format!("{misclassified} trials whose sample_ready_us sign disagrees with the intended cohort"),
        ));
        checks.push(check(
            "ready_cue_not_before_sample_ready",
            violations == 0,
            format!("{violations} trials with ready_cue_us < sample_ready_us (10 §3.1 #3b)"),
        ));
    }
    let cohort_stats = |i: usize| {
        let mut m = Map::new();
        for (k, v) in &cue {
            m.insert((*k).to_owned(), stats(&v[i]));
        }
        Value::Object(m)
    };

    // Takes.
    let mut i0 = Vec::new();
    let mut i1 = Vec::new();
    let mut up_tr = Vec::new();
    let mut i2 = Vec::new();
    let mut up_post = Vec::new();
    let mut clean_ms = Vec::new();
    let mut split: [Vec<f64>; 7] = Default::default();
    let mut observed = Vec::new();
    let mut take_rows = Vec::new();
    let mut mismatched = 0;
    let mut wrong_text = 0;
    let mut outcomes: BTreeMap<String, usize> = BTreeMap::new();
    let mut disk_violations = Vec::new();
    let mut disk_carried = 0;
    let mut disk_checked = 0;
    // long-take: [key-up→transcript, I1, key-up→observed, audio seconds] per length.
    let mut by_length: BTreeMap<String, [Vec<f64>; 4]> = BTreeMap::new();
    for t in &r.takes {
        let g = t["gesture"].as_u64().unwrap_or(0);
        let m = marks.get(&g);
        let release = m.and_then(|m| {
            Some((
                m.event.get("take.key_up")?.0,
                m.event.get("deliver.post")?.0,
            ))
        });
        let (disk_started, carried) = match release {
            Some((up, post)) => {
                disk_checked += 1;
                disk_on_paste_path(&disk, up, post)
            }
            None => (Vec::new(), Vec::new()),
        };
        disk_carried += carried.len();
        for d in &disk_started {
            disk_violations.push(json!({
                "gesture": g,
                "span": d.name,
                "after_key_up_ms": release.map(|(up, _)| (d.begin as f64 - up as f64) / 1e6),
            }));
        }
        let fence_wait = m.and_then(|m| m.interval_ms("take.fence_wait"));
        let fence_tr = m.and_then(|m| m.event_ms("take.fence_ready", "take.transcript"));
        let key_tr = m.and_then(|m| m.event_ms("take.key_up", "take.transcript"));
        let tr_post = m.and_then(|m| m.event_ms("take.transcript", "deliver.post"));
        // 10 §1.2 warm quiet release: key-up → native paste dispatch (`I0+I1+I2`).
        let key_post = m.and_then(|m| m.event_ms("take.key_up", "deliver.post"));
        // 07 cleanup on the coordinator thread, inside I2 (10 §2.4 `clean.pipeline`).
        let clean = m.and_then(|m| m.interval_ms("clean.pipeline"));
        let es = m.map(Marks::engine_split).unwrap_or_default();
        let es_parts = [
            es.handoff,
            es.pickup,
            es.mel,
            es.ane_terminal,
            es.decode,
            es.reply,
            es.ane_chunk_in_hold,
        ];
        for (v, x) in split.iter_mut().zip(es_parts) {
            v.extend(x);
        }
        let harness_key_tr = match (t["transcript_at_ns"].as_u64(), t["key_up_ns"].as_u64()) {
            (Some(a), Some(b)) => Some((a as f64 - b as f64) / 1e6),
            _ => None,
        };
        if key_tr.is_none()
            || harness_key_tr
                .zip(key_tr)
                .is_some_and(|(a, b)| (a - b).abs() > 0.001)
        {
            mismatched += 1;
        }
        let text = t["text"].as_str().unwrap_or_default();
        let length = t["length"].as_str();
        let take_wer = length
            .and_then(|l| long.iter().find(|f| f.label == l))
            .map(|f| wer(&f.text, text));
        // A person reading aloud slips more than TTS does.
        let max_wer = if o.physical { 0.15 } else { LONG_MAX_WER };
        let text_ok = match take_wer {
            Some(e) => e <= max_wer,
            None => words(text) == ["hello", "world"],
        };
        if !text_ok {
            wrong_text += 1;
        }
        let outcome = t["outcome"].as_str().unwrap_or("none").to_owned();
        *outcomes.entry(outcome.clone()).or_default() += 1;
        let key_up = t["key_up_ns"].as_u64().unwrap_or(u64::MAX);
        let seen = changes
            .iter()
            .find(|c| c.t_ns >= key_up && !text.is_empty() && c.inserted.trim() == text.trim());
        let seen_ms = seen.map(|c| (c.t_ns as f64 - key_up as f64) / 1e6);
        i0.extend(fence_wait);
        i1.extend(fence_tr);
        up_tr.extend(key_tr);
        i2.extend(tr_post);
        up_post.extend(key_post);
        clean_ms.extend(clean);
        observed.extend(seen_ms);
        if let Some(l) = length {
            let e = by_length.entry(l.to_owned()).or_default();
            e[0].extend(key_tr);
            e[1].extend(fence_tr);
            e[2].extend(seen_ms);
            e[3].extend(t["audio_samples"].as_f64().map(|n| n / 16_000.0));
        }
        take_rows.push(json!({
            "gesture": g,
            "cohort": t["cohort"],
            "length": length,
            "wer": take_wer.map(round3),
            "text": text,
            "outcome": outcome,
            "capture_start": t["start"]["capture_start"],
            "coverage": t["start"]["coverage"]["kind"],
            "sample_ready_us": t["start"]["sample_ready_us"],
            "key_up_to_fence_ready_ms": ms_or_null(fence_wait),
            "fence_ready_to_transcript_ms": ms_or_null(fence_tr),
            "key_up_to_transcript_ms": ms_or_null(key_tr),
            "transcript_to_paste_dispatched_ms": ms_or_null(tr_post),
            "key_up_to_paste_dispatched_ms": ms_or_null(key_post),
            "clean_pipeline_ms": ms_or_null(clean),
            "i1_split_ms": {
                "handoff": ms_or_null(es.handoff),
                "pickup": ms_or_null(es.pickup),
                "mel": ms_or_null(es.mel),
                "ane_terminal": ms_or_null(es.ane_terminal),
                "decode": ms_or_null(es.decode),
                "reply": ms_or_null(es.reply),
                "ane_chunk_in_hold": ms_or_null(es.ane_chunk_in_hold),
            },
            "key_up_to_text_observed_ms": ms_or_null(seen_ms),
            "exact_text_observed": seen.map(|c| c.inserted == text),
            "disk_spans_key_up_to_paste": disk_started.len(),
            "disk_spans_running_at_key_up": carried.len(),
            "target_focused_at_key_up": focused_at(&focus, key_up),
        }));
    }
    let n_takes = r.takes.len();
    let unfocused = r
        .takes
        .iter()
        .filter(|t| !focused_at(&focus, t["key_up_ns"].as_u64().unwrap_or(0)))
        .count();
    if n_takes > 0 && o.scenario != "ready-cue" {
        checks.push(check(
            "target_frontmost_at_key_up",
            unfocused == 0,
            format!(
                "{unfocused} of {n_takes} takes released while the target was not key and active"
            ),
        ));
    }
    let delivered = outcomes.get("inserted").copied().unwrap_or(0)
        + outcomes.get("unconfirmed").copied().unwrap_or(0);
    let no_paste = format!(
        "delivery not wired: outcomes {outcomes:?}; the agent posts no ⌘V yet, so no paste reached the target (never estimated)"
    );
    if n_takes > 0 {
        checks.push(check(
            "signposts_match_harness",
            mismatched == 0,
            format!("{mismatched} of {n_takes} takes where signpost key-up→transcript is missing or differs from the harness report"),
        ));
        checks.push(check(
            "take_text",
            wrong_text == 0,
            if long.is_empty() {
                format!("{wrong_text} of {n_takes} takes not \"hello world\"")
            } else {
                format!("{wrong_text} of {n_takes} takes above {LONG_MAX_WER} WER vs the script")
            },
        ));
        if delivered > 0 {
            // M1 exit: no spool seal, SQLite transaction or fsync starts between key-up
            // and the paste (10 §2.4 disk.* intervals). Vacuous without disk marks, so a
            // run that saw none fails too.
            checks.push(check(
                "disk_signposts_present",
                !disk.is_empty(),
                format!("{} disk.* intervals in the run", disk.len()),
            ));
            checks.push(check(
                "no_disk_wait_on_paste_path",
                disk_checked > 0 && disk_violations.is_empty(),
                format!(
                    "{disk_checked} pasted takes checked; started between key-up and paste: {}; running at key-up (not failed): {disk_carried}",
                    serde_json::to_string(&disk_violations).unwrap_or_default()
                ),
            ));
            checks.push(check(
                "text_observed_in_target",
                observed.len() == delivered,
                format!(
                    "{} of {delivered} delivered takes observed in the target",
                    observed.len()
                ),
            ));
        }
    }

    let take_metric = |v: &[f64], need_paste: bool| {
        if n_takes == 0 {
            unavailable("scenario ran no takes")
        } else if v.is_empty() && need_paste {
            unavailable(&no_paste)
        } else {
            stats(v)
        }
    };
    let mut lengths = Map::new();
    for f in &long {
        let v = by_length.get(&f.label).cloned().unwrap_or_default();
        lengths.insert(
            f.label.clone(),
            json!({
                "audio_s": stats(&v[3]),
                "key_up_to_transcript_ms": stats(&v[0]),
                "fence_ready_to_transcript_ms_I1": stats(&v[1]),
                "key_up_to_text_observed_ms_I0_I3": stats(&v[2]),
                "fixture_sha256": f.sha256,
            }),
        );
    }
    if let (Some(short), Some(longest)) = (long.first(), long.last()) {
        let p50 = |l: &str| {
            by_length.get(l).and_then(|v| {
                let mut x = v[0].clone();
                x.sort_by(f64::total_cmp);
                (!x.is_empty()).then(|| nearest_rank(&x, 0.5))
            })
        };
        let (a, b) = (p50(&short.label), p50(&longest.label));
        let slack = a.map_or(FLAT_SLACK_MS, |a| FLAT_SLACK_MS.max(0.25 * a));
        checks.push(check(
            "release_time_flat",
            matches!((a, b), (Some(a), Some(b)) if b <= a + slack),
            format!(
                "key-up→transcript p50: {} {:?} ms, {} {:?} ms (allowed +{slack:.1} ms)",
                short.label,
                a.map(round3),
                longest.label,
                b.map(round3)
            ),
        ));
    }
    let mut during = r.bench.clone();
    if let Some(d) = during.as_mut() {
        checks.extend(during_bench::analyze(&take_rows, d));
    }
    let metrics = json!({
        "by_length": lengths,
        "press_to_ready_cue_ms": cohort_stats(0),
        "press_to_hud_first_frame_ms": cohort_stats(1),
        "press_to_sample_ready_ms": cohort_stats(2),
        "key_up_to_fence_ready_ms_I0": take_metric(&i0, false),
        "fence_ready_to_transcript_ms_I1": take_metric(&i1, false),
        "key_up_to_transcript_ms": take_metric(&up_tr, false),
        "transcript_to_paste_dispatched_ms_I2": take_metric(&i2, true),
        "key_up_to_paste_dispatched_ms_I0_I2": take_metric(&up_post, true),
        "clean_pipeline_ms": take_metric(&clean_ms, false),
        "key_up_to_text_observed_ms_I0_I3": take_metric(&observed, true),
        "i1_split_ms": I1_SPLIT
            .iter()
            .zip(&split)
            .map(|(k, v)| ((*k).to_owned(), take_metric(v, false)))
            .collect::<Map<String, Value>>(),
    });

    let mut windows = r.windows.clone();
    windows.push(window(
        "whole_run",
        &launched,
        &last,
        "launch (after the control socket came up) to the end of the run",
    ));

    let pass = checks.iter().all(|c| c["pass"] == true);
    let eligible = o.physical && host["budget_baseline_host"] == true;
    let label = if o.physical {
        format!(
            "physical keys and voice: {} ({}){}",
            host["host"].as_str().unwrap_or("?"),
            host["chip"].as_str().unwrap_or("?"),
            if eligible {
                ""
            } else {
                "; not the M1 Pro, so never a 10 budget"
            }
        )
    } else {
        format!(
            "functional/preliminary: {} ({}), harness edges; never passes a 10 budget (M1 Pro, physical keys only)",
            host["host"].as_str().unwrap_or("?"),
            host["chip"].as_str().unwrap_or("?")
        )
    };
    let report = json!({
        "schema": "parliq.perf.v1",
        "scenario": o.scenario,
        "label": label,
        "budget_eligible": eligible,
        "edges": if o.physical {
            "physical (the owner's Right Option, CGEvent timestamps)"
        } else {
            "harness (stamped on arrival at the agent; not physical key timing)"
        },
        "clock": "Mach host ns from os_signpost payloads (t_ns), agent and target on one clock",
        "commit": git_rev(),
        "started_unix": ts,
        "host": host,
        "load_avg_end": residency::load_avg(),
        "residency": r.residency,
        "dictation_during_bench": during,
        "config": {
            "takes": o.takes, "trials_per_cohort": o.trials, "idle_secs": o.idle_secs,
            "dwell_ms": (o.scenario == "residency").then_some(o.dwell_ms),
            "cycles": (o.scenario == "residency").then_some(o.cycles),
            "gap_ms": (o.scenario == "dictation-during-bench").then_some(o.gap_ms),
            "fixture": if long.is_empty() { json!("fixtures/e2e/hello.wav") } else {
                json!(long.iter().map(|f| json!({"label": f.label, "wav": f.wav, "sha256": f.sha256})).collect::<Vec<_>>())
            },
            "input": if o.physical { "default input: the owner's voice" } else { "BlackHole 2ch (default input)" },
            "load_avg_start": load_avg_start,
            "load_avg": output(&mut cmd("sysctl", &["-n", "vm.loadavg"])).unwrap_or_default(),
            "hud": "core-animation (ADR-040)",
            "model": crate::e2e::agent_model()
                .unwrap_or_else(|| parliq_store::models::catalog::DEFAULT_MODEL.into()),
            "clock_boost": !o.no_clock_boost,
            "pause_segmentation": !o.no_pause_segmentation,
        },
        "pass": pass,
        "checks": checks,
        "gpu_load": gpu_util.map_or(Value::Null, |u| json!({
            "generator": "parliq-coreml example gpu_load: Nemotron encoder, CPUAndGPU, 2 threads",
            "device_utilization_pct": stats(&u),
        })),
        "metrics": metrics,
        "process": windows,
        "target": {
            "changes": changes.len(),
            "focus_events": focus.len(),
            "screenshot": dir.join("target.png"),
        },
        "cue_trials": cue_rows,
        "takes": take_rows,
        "paths": {
            "dir": dir, "events": dir.join("events.jsonl"),
            "signposts": dir.join("signposts.ndjson"), "target": target_log,
        },
    });
    let mut md = markdown(&report);
    if !report["dictation_during_bench"].is_null() {
        md += &during_bench::markdown(&report);
    }
    std::fs::write(
        dir.join("report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    std::fs::write(dir.join("report.md"), &md)?;
    println!("{md}");
    println!("wrote {}", dir.join("report.json").display());
    Ok(Done { dir, report, md })
}

/// The generated Markdown summary (copy it verbatim; never retype numbers).
fn markdown(r: &Value) -> String {
    let mut s = String::new();
    let f = |v: &Value| match v.as_f64() {
        Some(x) => format!("{x:.1}"),
        None => "–".into(),
    };
    s.push_str(&format!(
        "### `xtask perf {}` · {} · {}\n\n{}\n\n",
        r["scenario"].as_str().unwrap_or(""),
        r["commit"].as_str().unwrap_or(""),
        r["host"]["macos"].as_str().unwrap_or(""),
        r["label"].as_str().unwrap_or("")
    ));
    s.push_str("| Metric | Cohort | n | p50 ms | p95 ms | max ms |\n|---|---|---|---|---|---|\n");
    let m = &r["metrics"];
    let row = |s: &mut String, name: &str, cohort: &str, v: &Value| {
        if let Some(why) = v["unavailable"].as_str() {
            s.push_str(&format!(
                "| {name} | {cohort} | 0 | unavailable | | {why} |\n"
            ));
        } else {
            s.push_str(&format!(
                "| {name} | {cohort} | {} | {} | {} | {} |\n",
                v["n"],
                f(&v["p50"]),
                f(&v["p95"]),
                f(&v["max"])
            ));
        }
    };
    for key in [
        "press_to_sample_ready_ms",
        "press_to_hud_first_frame_ms",
        "press_to_ready_cue_ms",
    ] {
        if let Some(o) = m[key].as_object() {
            for (cohort, v) in o {
                row(&mut s, key, cohort, v);
            }
        }
    }
    for key in [
        "key_up_to_fence_ready_ms_I0",
        "fence_ready_to_transcript_ms_I1",
        "key_up_to_transcript_ms",
        "transcript_to_paste_dispatched_ms_I2",
        "key_up_to_paste_dispatched_ms_I0_I2",
        "key_up_to_text_observed_ms_I0_I3",
    ] {
        // Reports from before a metric existed leave it out.
        if m[key].is_null() {
            continue;
        }
        row(&mut s, key, "takes", &m[key]);
    }
    if let Some(o) = m["i1_split_ms"].as_object().filter(|o| !o.is_empty()) {
        s.push_str(
            "\n`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before \
             key-up, for comparison):\n\n| Stage | n | p50 ms | p95 ms | max ms |\n|---|---|---|---|---|\n",
        );
        for k in I1_SPLIT {
            let v = &o.get(k).cloned().unwrap_or(Value::Null);
            if v["n"].as_u64().unwrap_or(0) == 0 {
                continue;
            }
            s.push_str(&format!(
                "| {k} | {} | {} | {} | {} |\n",
                v["n"],
                f(&v["p50"]),
                f(&v["p95"]),
                f(&v["max"])
            ));
        }
    }
    if let Some(o) = m["by_length"].as_object().filter(|o| !o.is_empty()) {
        s.push_str("\n| Take length | n | audio s | key-up → transcript p50 / p95 / max ms | I1 p50 / p95 ms | key-up → text observed p50 / p95 ms |\n|---|---|---|---|---|---|\n");
        for (label, v) in o {
            let k = &v["key_up_to_transcript_ms"];
            let i1 = &v["fence_ready_to_transcript_ms_I1"];
            let seen = &v["key_up_to_text_observed_ms_I0_I3"];
            s.push_str(&format!(
                "| {label} | {} | {} | {} / {} / {} | {} / {} | {} / {} |\n",
                k["n"],
                f(&v["audio_s"]["p50"]),
                f(&k["p50"]),
                f(&k["p95"]),
                f(&k["max"]),
                f(&i1["p50"]),
                f(&i1["p95"]),
                f(&seen["p50"]),
                f(&seen["p95"]),
            ));
        }
        s.push_str(&format!(
            "\nLoad average: start {}, end {}\n",
            r["config"]["load_avg_start"].as_str().unwrap_or("?"),
            r["config"]["load_avg"].as_str().unwrap_or("?")
        ));
    }
    s.push_str("\n| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |\n|---|---|---|---|---|---|---|---|\n");
    for w in r["process"].as_array().into_iter().flatten() {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
            w["window"].as_str().unwrap_or(""),
            f(&w["secs"]),
            w["cpu_pct_one_core"],
            w["wakeups_per_s"],
            f(&w["phys_footprint_mib"]),
            f(&w["ane_share_mib"]),
            f(&w["own_footprint_mib"]),
            f(&w["lifetime_max_phys_footprint_mib"])
        ));
    }
    if r["residency"].is_object() {
        s.push_str(&residency::markdown(&r["residency"]));
    }
    s.push_str(&format!(
        "\nLoad average (1/5/15 min): start {}, end {}.\n",
        r["host"]["load_avg_start"], r["load_avg_end"]
    ));
    s.push_str("\nChecks: ");
    let checks: Vec<String> = r["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            format!(
                "{} {}",
                if c["pass"] == true { "✓" } else { "✗" },
                c["name"].as_str().unwrap_or("")
            )
        })
        .collect();
    s.push_str(&checks.join(", "));
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 10 §1.2's headline metric: a paste is matched to its take by exactly the
    // text it inserted, wherever the caret was and whatever text was already there.
    #[test]
    fn insertion_is_the_pasted_text() {
        for (prev, now, want) in [
            ("", "hello world", "hello world"),
            ("hello world", "hello world hello world", " hello world"),
            ("ab", "a hello world b", " hello world "),
            ("hello", "hellolo", "lo"),
            ("same", "same", ""),
        ] {
            assert_eq!(insertion(prev, now), want, "{prev:?} → {now:?}");
        }
    }

    // Protects the `I1` split (10 §2.4 engine spans): the terminal stages are the ones after
    // `engine.finalize`, decode counts only the terminal chunk's, and the in-hold encoder
    // chunk is the last one before key-up.
    #[test]
    fn engine_split_picks_the_terminal_chunk() {
        let ms = 1_000_000u64;
        let mut m = Marks::default();
        for (n, t) in [
            ("take.key_up", 100),
            ("take.fence_ready", 120),
            ("engine.finalize", 121),
            ("take.transcript", 160),
        ] {
            m.event.insert(n.into(), (t * ms, 0));
        }
        for (n, b, e) in [
            ("engine.ane_chunk", 50, 60),
            ("engine.decode", 60, 65),
            ("engine.mel", 123, 124),
            ("engine.ane_terminal", 124, 144),
            ("engine.decode", 144, 157),
        ] {
            m.engine.push((n.into(), b * ms, Some(e * ms)));
        }
        let s = m.engine_split();
        assert_eq!(
            s,
            EngineSplit {
                handoff: Some(1.0),
                pickup: Some(2.0),
                mel: Some(1.0),
                ane_terminal: Some(20.0),
                decode: Some(13.0),
                reply: Some(3.0),
                ane_chunk_in_hold: Some(10.0),
            }
        );
    }

    // Protects the reported p50/p95 (10 §4 compares them against the baseline).
    // Protects the M1 exit "no disk wait on the paste path, as shown by signposts": a
    // disk interval that starts between key-up and the paste fails; one already running
    // at key-up is reported only; begin/end pairing is per name and in time order.
    #[test]
    fn disk_spans_on_the_paste_path() {
        let raw = vec![
            ("disk.store_commit".to_owned(), true, 100),
            ("disk.spool_sync".to_owned(), true, 150),
            ("disk.store_commit".to_owned(), false, 210),
            ("disk.spool_sync".to_owned(), false, 160),
            ("disk.store_commit".to_owned(), true, 400),
            ("disk.store_commit".to_owned(), false, 450),
            ("disk.spool_seal".to_owned(), true, 900),
        ];
        let spans = disk_spans(raw);
        assert_eq!(spans.len(), 4);
        assert_eq!(spans[0].end, Some(210));
        // Key-up at 200, paste at 500: the commit at 400 is a violation; the one from 100
        // is carried over; the seal at 900 comes after the paste.
        let (started, carried) = disk_on_paste_path(&spans, 200, 500);
        assert_eq!(started.iter().map(|s| s.begin).collect::<Vec<_>>(), [400]);
        assert_eq!(carried.iter().map(|s| s.begin).collect::<Vec<_>>(), [100]);
        let (started, _) = disk_on_paste_path(&spans, 460, 800);
        assert!(started.is_empty());
    }

    #[test]
    fn nearest_rank_percentiles() {
        let v: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(nearest_rank(&v, 0.50), 10.0);
        assert_eq!(nearest_rank(&v, 0.95), 19.0);
        assert_eq!(nearest_rank(&[7.0], 0.95), 7.0);
    }

    // Protects ADR-047's split of the agent's phys_footprint into the ANE share and its own
    // share (table copied from `footprint <pid>` of an app-launched engine on mini-m4).
    #[test]
    fn neural_share_from_footprint_table() {
        let table = "residency [91958]: 64-bit    Footprint: 653 MB (16384 bytes per page)
  Dirty      Clean  Reclaimable    Regions    Category
    ---        ---          ---        ---    ---
 572 MB        0 B       544 KB          3    Owned physical footprint (unmapped) (neural)
  36 MB        0 B          0 B         21    IOSurface
 544 KB        0 B          0 B          1    Owned physical footprint (neural)
  29 MB        0 B          0 B         14    Malloc Small";
        assert_eq!(neural_in_footprint(table), 572 * 1024 * 1024 + 544 * 1024);
        assert_eq!(neural_in_footprint("  36 MB  0 B  0 B  21  IOSurface"), 0);
    }
}
