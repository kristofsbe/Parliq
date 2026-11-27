//! `perf idle-ui` (14 M6a exit: "zero UI work when idle"; 10 §1.3 `HUD hidden`: 0 presents,
//! 0 UI timers, 0 UI wakeups/s; 13 §8 rule 1: nothing in the agent animates while the HUD
//! is hidden).
//!
//! The agent launches Parked with its own History and the warm window `off` (so the mic
//! closes after the take and audio work can't hide in the window), settles, and three
//! windows sample it:
//! 1. `parked`: launched, the HUD never shown;
//! 2. `take`: one held take of `hello.wav`, through every HUD state to hidden;
//! 3. `after_take`: the HUD hidden again, the engine `Warm`.
//!
//! Per window: the HUD's committed changes (the harness's `{"hud":"stats"}`), the CPU time
//! of the main thread (the UI loop: Core Animation commits and Rune) and of the HUD meter
//! thread (`proc_pidinfo` thread info, same user, no root), and the process's CPU and
//! rusage wakeups (10 §2.1). Gates: no HUD commits and no meter-thread CPU in either idle
//! window, main-thread CPU under [`MAIN_MAX_PCT`], the process within 10 §1.3's idle rows,
//! and some HUD commits during the take (so the counter is proven live, not vacuous).
//!
//! `--powermetrics` adds `sudo -n powermetrics` (tasks sampler) beside each idle window:
//! the energy-side confirmation the M6a exit names. It needs a cached sudo ticket, so it is
//! an owner run (`tools/perf/idle-ui-powermetrics.sh`); without it the report says so.
//! Mini-m4 numbers are preliminary; 10's budgets are measured on the M1 Pro.

use super::*;
use crate::ipc::{IpcClient, socket_path};

/// The main thread's CPU budget in an idle window, % of one core: 3 ms per 30 s. The UI loop
/// should do nothing at all; this leaves room for a stray system callback, not a timer.
const MAIN_MAX_PCT: f64 = 0.01;
/// 10 §1.3: `Parked` < 0.1 %, `Warm` < 0.2 % of a core; < 10 wakeups/s.
const PARKED_MAX_PCT: f64 = 0.1;
const WARM_MAX_PCT: f64 = 0.2;
const MAX_WAKEUPS: f64 = 10.0;
const METER_THREAD: &str = "parliq-hud-meter";

pub(super) fn run(o: &PerfOpts, dir: &Path) -> Result<Value> {
    let profile = Profile::Dev;
    if !o.no_bundle {
        bundle(&BundleOpts {
            profile,
            install: true,
            harness: true,
            s8: false,
            release: true,
        })?;
    }
    let app = installed_path(profile)?;
    let root = crate::root();
    let wav = root.join("fixtures/e2e/hello.wav");
    quit_agent();
    let history = dir.join("history").to_string_lossy().into_owned();
    launch_with(&app, &["--harness-history-dir", &history])?;
    let mut s = Session::connect(&dir.join("events.jsonl"))?;
    let pid = agent_pid()?;
    let mut ipc = IpcClient::connect(&socket_path(profile)?, Duration::from_secs(30))?;
    let rev = ipc.set("audio.warm_window", Value::from("off"))?;
    s.until("warm window off applied", |v| v["settings"] == rev)?;
    drop(ipc);
    let idle = Duration::from_secs(o.idle_secs);
    // Launch work settles (Parked, menu and HUD built, IPC idle) before the first window.
    std::thread::sleep(Duration::from_secs(10));

    let parked = measure(&mut s, pid, idle, o.powermetrics, dir, "parked")?;

    let a = Probe::take(&mut s, pid)?;
    let take = held_take(&mut s, &wav, true, 0)?;
    // The outcome line fades and the History commit lands before the next window.
    std::thread::sleep(Duration::from_secs(3));
    let take_win = Probe::take(&mut s, pid)?.since(&a, "take", "one held take, every HUD state");
    let after = measure(&mut s, pid, idle, o.powermetrics, dir, "after_take")?;
    quit_agent();

    let presents = |w: &Value| w["hud_presents"].as_u64();
    let thread_ms = |w: &Value, name: &str| w["threads_ms"][name].as_f64();
    let mut checks = Vec::new();
    for (w, max_pct) in [(&parked, PARKED_MAX_PCT), (&after, WARM_MAX_PCT)] {
        let label = w["window"].as_str().unwrap_or_default().to_owned();
        checks.push(check(
            &format!("{label}_no_hud_commits"),
            presents(w) == Some(0),
            format!("{:?} commits", presents(w)),
        ));
        let meter = thread_ms(w, METER_THREAD);
        checks.push(check(
            &format!("{label}_meter_thread_idle"),
            meter == Some(0.0),
            format!("{METER_THREAD}: {meter:?} ms"),
        ));
        let main = w["main_thread_pct"].as_f64();
        checks.push(check(
            &format!("{label}_main_thread_idle"),
            main.is_some_and(|p| p <= MAIN_MAX_PCT),
            format!("{main:?} % (≤ {MAIN_MAX_PCT})"),
        ));
        let cpu = w["process"]["cpu_pct_one_core"].as_f64();
        checks.push(check(
            &format!("{label}_process_cpu"),
            cpu.is_some_and(|c| c < max_pct),
            format!("{cpu:?} % (< {max_pct})"),
        ));
        let wk = w["process"]["wakeups_per_s"].as_f64();
        checks.push(check(
            &format!("{label}_process_wakeups"),
            wk.is_some_and(|c| c < MAX_WAKEUPS),
            format!("{wk:?}/s (< {MAX_WAKEUPS})"),
        ));
        if o.powermetrics {
            let pm = &w["powermetrics"];
            checks.push(check(
                &format!("{label}_powermetrics_ran"),
                pm["samples"].as_u64().is_some_and(|n| n > 0),
                pm.to_string(),
            ));
        }
    }
    checks.push(check(
        "take_hud_commits_counted",
        presents(&take_win).is_some_and(|n| n > 0),
        format!("{:?} commits during the take", presents(&take_win)),
    ));
    checks.push(check(
        "take_inserted",
        take["outcome"] == "inserted" || take["outcome"] == "unconfirmed",
        take["outcome"].to_string(),
    ));
    Ok(json!({
        "note": "preliminary unless run on the MBP M1 Pro (10 budgets); harness edges, BlackHole input",
        "idle_secs": o.idle_secs,
        "windows": [parked, take_win, after],
        "take": { "outcome": take["outcome"], "text": take["text"] },
        "checks": checks,
    }))
}

/// One sample of everything a window compares.
struct Probe {
    rusage: Rusage,
    presents: Option<u64>,
    renderer: Option<String>,
    threads: Vec<ThreadCpu>,
    at: Instant,
}

impl Probe {
    fn take(s: &mut Session, pid: i32) -> Result<Self> {
        // The harness reply arrives on the agent's harness thread, not main; ask first so
        // the rusage and thread reads bracket only the agent's own idle work.
        s.send(&json!({ "hud": "stats" }))?;
        let stats = s.until("hud stats", |v| v.get("hud_stats").is_some())?["hud_stats"].clone();
        Ok(Self {
            rusage: sample(pid),
            presents: stats["presents"].as_u64(),
            renderer: stats["renderer"].as_str().map(str::to_owned),
            threads: threads(pid),
            at: Instant::now(),
        })
    }

    fn since(&self, a: &Probe, label: &str, note: &str) -> Value {
        let secs = self.at.duration_since(a.at).as_secs_f64();
        let mut by_name = Map::new();
        let mut main_ns = None;
        for (i, t) in self.threads.iter().enumerate() {
            let before = a.threads.iter().find(|b| b.handle == t.handle);
            let d = t.cpu_ns.saturating_sub(before.map_or(0, |b| b.cpu_ns));
            if i == 0 {
                main_ns = Some(d);
            }
            let name = if i == 0 {
                "main".to_owned()
            } else if t.name.is_empty() {
                format!("thread-{}", t.handle)
            } else {
                t.name.clone()
            };
            // Only threads that ran, plus the two the gates name.
            if d > 0 || name == METER_THREAD || name == "main" {
                let ms = round3(d as f64 / 1e6);
                let slot = by_name.entry(name).or_insert(json!(0.0));
                *slot = json!(round3(slot.as_f64().unwrap_or(0.0) + ms));
            }
        }
        json!({
            "window": label,
            "secs": round3(secs),
            "renderer": self.renderer,
            "hud_presents": match (self.presents, a.presents) {
                (Some(b), Some(x)) => Some(b.saturating_sub(x)),
                _ => None,
            },
            "main_thread_pct": main_ns
                .filter(|_| secs > 0.0)
                .map(|ns| round3(100.0 * ns as f64 / 1e9 / secs)),
            "threads_ms": by_name,
            "process": window(label, &a.rusage, &self.rusage, note),
            "note": note,
        })
    }
}

fn measure(
    s: &mut Session,
    pid: i32,
    idle: Duration,
    powermetrics: bool,
    dir: &Path,
    label: &str,
) -> Result<Value> {
    let pm = powermetrics.then(|| Powermetrics::start(dir, label, idle));
    let a = Probe::take(s, pid)?;
    std::thread::sleep(idle);
    let b = Probe::take(s, pid)?;
    let mut w = b.since(&a, label, "HUD hidden, Studio closed, warm window off");
    w["powermetrics"] = match pm {
        Some(Ok(p)) => p.finish(pid),
        Some(Err(e)) => json!({ "unavailable": format!("{e:#}") }),
        None => {
            json!({ "unavailable": "not requested (owner run: tools/perf/idle-ui-powermetrics.sh)" })
        }
    };
    Ok(w)
}

// ---------------------------------------------------------------------------------------
// Per-thread CPU (`proc_pidinfo`, same user, no root)

#[derive(Clone, Debug)]
struct ThreadCpu {
    handle: u64,
    name: String,
    cpu_ns: u64,
}

#[cfg(target_os = "macos")]
fn threads(pid: i32) -> Vec<ThreadCpu> {
    use std::ffi::{c_int, c_void};
    /// `struct proc_threadinfo` (`<sys/proc_info.h>`; times in ns).
    #[repr(C)]
    struct ProcThreadInfo {
        user_time: u64,
        system_time: u64,
        _cpu_usage: i32,
        _policy: i32,
        _run_state: i32,
        _flags: i32,
        _sleep_time: i32,
        _curpri: i32,
        _priority: i32,
        _maxpriority: i32,
        name: [u8; 64],
    }
    const _: () = assert!(std::mem::size_of::<ProcThreadInfo>() == 112);
    const PROC_PIDLISTTHREADS: c_int = 6;
    const PROC_PIDTHREADINFO: c_int = 5;
    unsafe extern "C" {
        fn proc_pidinfo(
            pid: c_int,
            flavor: c_int,
            arg: u64,
            buf: *mut c_void,
            size: c_int,
        ) -> c_int;
    }
    let mut handles = vec![0u64; 512];
    let bytes = (handles.len() * 8) as c_int;
    // SAFETY: a writable buffer of `bytes` bytes that outlives the call.
    let n = unsafe {
        proc_pidinfo(
            pid,
            PROC_PIDLISTTHREADS,
            0,
            handles.as_mut_ptr().cast(),
            bytes,
        )
    };
    if n <= 0 {
        return Vec::new();
    }
    handles.truncate(n as usize / 8);
    handles
        .into_iter()
        .filter_map(|h| {
            // SAFETY: zeroed POD of the size the call expects.
            let mut info: ProcThreadInfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<ProcThreadInfo>() as c_int;
            // SAFETY: as above; `info` outlives the call.
            let rc =
                unsafe { proc_pidinfo(pid, PROC_PIDTHREADINFO, h, (&raw mut info).cast(), size) };
            (rc == size).then(|| {
                let end = info.name.iter().position(|&c| c == 0).unwrap_or(64);
                ThreadCpu {
                    handle: h,
                    name: String::from_utf8_lossy(&info.name[..end]).into_owned(),
                    cpu_ns: info.user_time + info.system_time,
                }
            })
        })
        .collect()
}

#[cfg(not(target_os = "macos"))]
fn threads(_pid: i32) -> Vec<ThreadCpu> {
    Vec::new()
}

// ---------------------------------------------------------------------------------------
// powermetrics (10 §2.3: NUL-separated plist documents), owner runs only

struct Powermetrics {
    child: std::process::Child,
    out: PathBuf,
}

impl Powermetrics {
    fn start(dir: &Path, label: &str, idle: Duration) -> Result<Self> {
        let out = dir.join(format!("powermetrics-{label}.plist"));
        let n = idle.as_secs().max(1).to_string();
        let child = std::process::Command::new("sudo")
            .args([
                "-n",
                "powermetrics",
                "--samplers",
                "tasks",
                "--show-process-wakeups",
                "--show-process-energy",
                "-i",
                "1000",
                "-n",
                &n,
                "--format",
                "plist",
                "-o",
            ])
            .arg(&out)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .context("sudo powermetrics")?;
        Ok(Self { child, out })
    }

    /// Waits for the run and averages the agent's task rows.
    fn finish(self, pid: i32) -> Value {
        let status = self.child.wait_with_output();
        match status {
            Ok(o) if o.status.success() => {}
            Ok(o) => {
                return json!({ "unavailable": format!(
                    "sudo powermetrics failed (a cached sudo ticket is needed: run `sudo -v` first): {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                ) });
            }
            Err(e) => return json!({ "unavailable": e.to_string() }),
        }
        let raw = std::fs::read(&self.out).unwrap_or_default();
        let mut rows = Vec::new();
        for doc in raw
            .split(|&b| b == 0)
            .filter(|d| !d.iter().all(u8::is_ascii_whitespace))
        {
            let Some(tasks) = plist_tasks(doc) else {
                continue;
            };
            if let Some(t) = tasks.as_array().and_then(|ts| {
                ts.iter()
                    .find(|t| t["pid"].as_i64() == Some(i64::from(pid)))
            }) {
                rows.push(t.clone());
            }
        }
        let avg = |k: &str| {
            let vals: Vec<f64> = rows.iter().filter_map(|r| r[k].as_f64()).collect();
            (!vals.is_empty()).then(|| round3(vals.iter().sum::<f64>() / vals.len() as f64))
        };
        json!({
            "samples": rows.len(),
            "cputime_ms_per_s": avg("cputime_ms_per_s"),
            "intr_wakeups_per_s": avg("intr_wakeups_per_s"),
            "idle_wakeups_per_s": avg("idle_wakeups_per_s"),
            "energy_impact_per_s": avg("energy_impact_per_s"),
            "file": self.out.file_name().map(|f| f.to_string_lossy().into_owned()),
        })
    }
}

/// One plist document's `tasks` array as JSON, through `plutil` (no plist parser in
/// xtask; the whole document has dates JSON can't hold, the tasks don't).
fn plist_tasks(doc: &[u8]) -> Option<Value> {
    use std::io::Write;
    let mut child = std::process::Command::new("plutil")
        .args(["-extract", "tasks", "json", "-o", "-", "--", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(doc).ok()?;
    let out = child.wait_with_output().ok()?;
    serde_json::from_slice(&out.stdout).ok()
}

pub(super) fn markdown(r: &Value) -> String {
    let mut s = String::from(
        "| Window | secs | HUD commits | main thread % | meter thread ms | CPU % (1 core) | wakeups/s | powermetrics ms/s |\n|---|---|---|---|---|---|---|---|\n",
    );
    for w in r["windows"].as_array().into_iter().flatten() {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
            w["window"].as_str().unwrap_or_default(),
            w["secs"],
            w["hud_presents"],
            w["main_thread_pct"],
            w["threads_ms"][METER_THREAD],
            w["process"]["cpu_pct_one_core"],
            w["process"]["wakeups_per_s"],
            w["powermetrics"]["cputime_ms_per_s"],
        ));
    }
    s
}
