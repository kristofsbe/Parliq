//! `perf residency` (S5, 04 §7, 10 §1.1–1.2): idle `Parked` → takes → `Warm` → dwell park
//! → reclaim → press-from-`Parked` reload cycles.
//!
//! The agent runs with `--warm-dwell-ms <dwell>`. The first park comes from the dwell timer;
//! later cycles park through an injected memory-pressure `warn` (the reload after a park is
//! the same either way, and it keeps the run short). Reload cost is read from the agent's
//! residency events (`loading` → `active`, both stamped on the engine thread in Mach ns).
//! `aned` is reported as RSS from `ps` (its `phys_footprint` needs root: `sudo footprint`),
//! and system memory as `vm_stat` wired and compressor-occupied pages.

use super::*;

/// One system-memory snapshot: the agent's ledgers plus `aned` and `vm_stat`.
pub(super) fn snapshot(label: &str, pid: i32) -> Value {
    let r = sample_end(pid);
    let ane = r.neural_in_phys.map(|n| n + r.neural_footprint);
    let (wired, compressor) = vm_stat();
    json!({
        "label": label,
        "agent_phys_footprint_mib": mib(r.phys_footprint),
        "agent_ane_share_mib": ane.map(mib),
        "agent_own_mib": ane.map(|n| mib(r.phys_footprint.saturating_sub(n))),
        "agent_neural_footprint_mib": mib(r.neural_footprint),
        "aned_rss_mib": aned_rss().map(mib),
        "vm_wired_mib": wired.map(mib),
        "vm_compressor_mib": compressor.map(mib),
        "load_avg": load_avg(),
    })
}

/// Saves `footprint <pid>`'s category table (where a residue lives).
fn dump_footprint(pid: i32, path: &Path) {
    if let Ok(out) = output(&mut cmd("footprint", &[&pid.to_string()])) {
        let _ = std::fs::write(path, out);
    }
}

/// System-only snapshot (`aned`, `vm_stat`) once the agent has quit.
pub(super) fn system_snapshot(label: &str) -> Value {
    let (wired, compressor) = vm_stat();
    json!({
        "label": label,
        "aned_rss_mib": aned_rss().map(mib),
        "vm_wired_mib": wired.map(mib),
        "vm_compressor_mib": compressor.map(mib),
        "load_avg": load_avg(),
    })
}

/// `aned`'s resident size in bytes (`ps` works without root; `footprint` doesn't).
fn aned_rss() -> Option<u64> {
    let pid = output(&mut cmd("pgrep", &["-x", "aned"])).ok()?;
    let pid = pid.lines().next()?.trim().to_owned();
    let kib = output(&mut cmd("ps", &["-o", "rss=", "-p", &pid])).ok()?;
    kib.trim().parse::<u64>().ok().map(|k| k * 1024)
}

/// `vm_stat` wired and compressor-occupied bytes.
fn vm_stat() -> (Option<u64>, Option<u64>) {
    let Ok(out) = output(&mut cmd("vm_stat", &[])) else {
        return (None, None);
    };
    parse_vm_stat(&out)
}

fn parse_vm_stat(out: &str) -> (Option<u64>, Option<u64>) {
    let page = out
        .lines()
        .next()
        .and_then(|l| l.split("page size of ").nth(1))
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(16384);
    let pages = |key: &str| {
        out.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.rsplit(':').next())
            .and_then(|n| n.trim().trim_end_matches('.').parse::<u64>().ok())
            .map(|n| n * page)
    };
    (
        pages("Pages wired down"),
        pages("Pages occupied by compressor"),
    )
}

/// `vm.loadavg` as `[1, 5, 15]` minutes.
pub(super) fn load_avg() -> Value {
    let (ok, s) = output_any(&mut cmd("sysctl", &["-n", "vm.loadavg"]));
    if !ok {
        return Value::Null;
    }
    let v: Vec<f64> = s
        .trim()
        .trim_matches(|c| c == '{' || c == '}')
        .split_whitespace()
        .filter_map(|x| x.parse().ok())
        .collect();
    json!(v)
}

/// Engine residency events at or after index `from`: `(state, t_ns)`.
fn engine_events(s: &Session, from: usize) -> Vec<(String, u64)> {
    s.events[from..]
        .iter()
        .filter_map(|e| Some((e["engine"].as_str()?.to_owned(), e["t_ns"].as_u64()?)))
        .collect()
}

/// `loading` → the next state, in ms, plus that state.
fn reload_ms(ev: &[(String, u64)]) -> Option<(f64, u64, String)> {
    let i = ev.iter().position(|(s, _)| s == "loading")?;
    let (next, t) = ev.get(i + 1)?;
    Some(((*t as f64 - ev[i].1 as f64) / 1e6, *t, next.clone()))
}

pub(super) struct Residency {
    pub windows: Vec<Value>,
    pub takes: Vec<Value>,
    pub report: Value,
}

/// `dwell_ms` must outlast the Warm window (12 s eviction wait + `idle_secs`).
pub(super) fn drive(
    s: &mut Session,
    o: &PerfOpts,
    pid: i32,
    wav: &Path,
    target: &Path,
    dir: &Path,
) -> Result<Residency> {
    let mut windows = Vec::new();
    let mut takes = Vec::new();
    let mut snaps = Vec::new();
    let mut checks = Vec::new();
    ensure!(
        o.dwell_ms >= (12 + o.idle_secs + 5) * 1000,
        "--dwell-ms {} is shorter than the Warm window ({} s); raise it or lower --idle-secs",
        o.dwell_ms,
        12 + o.idle_secs + 5
    );

    // 1. Parked at launch: 0 weights (04 §7.1).
    std::thread::sleep(Duration::from_secs(10));
    let a = sample(pid);
    std::thread::sleep(Duration::from_secs(o.idle_secs));
    let b = sample_end(pid);
    windows.push(window(
        "parked_at_launch",
        &a,
        &b,
        "launched Parked: no ASR weights, mic off, HUD hidden",
    ));
    snaps.push(snapshot("parked_at_launch", pid));
    dump_footprint(pid, &dir.join("footprint-parked-at-launch.txt"));

    // 2. Takes: the first loads the model from Parked (cold launch), the rest are warm.
    focus_target(target);
    let from = s.events.len();
    let a = sample(pid);
    for _ in 0..o.takes {
        takes.push(held_take(s, wav, true, 0)?);
    }
    let b = sample_end(pid);
    windows.push(window(
        "active_takes",
        &a,
        &b,
        "take loop (Active during takes, ANE share resident)",
    ));
    snaps.push(snapshot("right_after_takes", pid));
    let launch_ev = engine_events(s, from);
    let launch_reload = reload_ms(&launch_ev);
    checks.push(check(
        "first_take_from_parked",
        takes
            .first()
            .is_some_and(|t| t["engine_at_press"] == "parked"),
        takes
            .first()
            .map(|t| t["engine_at_press"].to_string())
            .unwrap_or_default(),
    ));
    let warm_at = launch_ev
        .iter()
        .rev()
        .find(|(st, _)| st == "warm")
        .map(|(_, t)| *t);

    // 3. Warm: wait for the OS to evict the ANE share (5–10 s, ADR-047), then sample.
    std::thread::sleep(Duration::from_secs(12));
    let a = sample(pid);
    std::thread::sleep(Duration::from_secs(o.idle_secs));
    let b = sample_end(pid);
    windows.push(window(
        "warm_idle",
        &a,
        &b,
        "Warm after the last take, ANE share evicted (12 s wait), HUD hidden",
    ));
    snaps.push(snapshot("warm_idle", pid));
    dump_footprint(pid, &dir.join("footprint-warm-idle.txt"));

    // 4. Dwell park and reclaim.
    let parked = s.until("engine parked after the dwell", |v| v["engine"] == "parked")?;
    snaps.push(snapshot("parked_at_unload", pid));
    let dwell_obs_ms = match (parked["t_ns"].as_u64(), warm_at) {
        (Some(p), Some(w)) => Some((p as f64 - w as f64) / 1e6),
        _ => None,
    };
    checks.push(check(
        "dwell_parks_on_time",
        dwell_obs_ms.is_some_and(|d| d >= o.dwell_ms as f64 && d <= o.dwell_ms as f64 + 1000.0),
        format!(
            "Warm → Parked after {dwell_obs_ms:?} ms (dwell {} ms)",
            o.dwell_ms
        ),
    ));
    std::thread::sleep(Duration::from_secs(2));
    snaps.push(snapshot("parked_unload_plus_2s", pid));
    let a = sample(pid);
    std::thread::sleep(Duration::from_secs(o.idle_secs));
    let b = sample_end(pid);
    windows.push(window(
        "parked_after_unload",
        &a,
        &b,
        "Parked again after the dwell dropped the model",
    ));
    snaps.push(snapshot("parked_after_unload", pid));

    // 5. Reload cycles: press from Parked → engine ready, take pasted.
    let mut cycles = Vec::new();
    let mut reloads = Vec::new();
    let mut press_ready = Vec::new();
    let mut key_up_tr = Vec::new();
    let mut not_hidden = 0;
    let mut not_parked = 0;
    for c in 0..o.cycles {
        if c > 0 {
            s.pressure("warn")?;
            s.until("engine parked on warn", |v| v["engine"] == "parked")?;
            s.pressure("normal")?;
            s.until("normal echoed", |v| v["pressure"] == "normal")?;
        }
        std::thread::sleep(Duration::from_secs(2));
        focus_target(target);
        let from = s.events.len();
        let t = held_take(s, wav, true, 0)?;
        let ev = engine_events(s, from);
        let rl = reload_ms(&ev);
        let press = t["press_ns"].as_u64().unwrap_or(0);
        let key_up = t["key_up_ns"].as_u64().unwrap_or(0);
        let ready_ms = rl
            .as_ref()
            .map(|(_, at, _)| (*at as f64 - press as f64) / 1e6);
        let hidden = rl.as_ref().is_some_and(|(_, at, _)| *at <= key_up);
        if !hidden {
            not_hidden += 1;
        }
        if t["engine_at_press"] != "parked" {
            not_parked += 1;
        }
        let up_tr = match (t["transcript_at_ns"].as_u64(), key_up) {
            (Some(a), b) if b > 0 => Some((a as f64 - b as f64) / 1e6),
            _ => None,
        };
        reloads.extend(rl.as_ref().map(|r| r.0));
        press_ready.extend(ready_ms);
        key_up_tr.extend(up_tr);
        cycles.push(json!({
            "cycle": c,
            "parked_by": if c == 0 { "dwell" } else { "pressure_warn" },
            "engine_at_press": t["engine_at_press"],
            "loading_to_ready_ms": rl.as_ref().map(|r| round3(r.0)),
            "ready_state": rl.as_ref().map(|r| r.2.clone()),
            "press_to_engine_ready_ms": ready_ms.map(round3),
            "reload_hidden_before_key_up": hidden,
            "key_up_to_transcript_ms": up_tr.map(round3),
            "text": t["text"],
            "outcome": t["outcome"],
        }));
        takes.push(t);
    }
    checks.push(check(
        "cycles_start_parked",
        not_parked == 0,
        format!(
            "{not_parked} of {} reload takes did not start Parked",
            o.cycles
        ),
    ));
    checks.push(check(
        "reload_hidden_in_take",
        not_hidden == 0,
        format!(
            "{not_hidden} of {} reloads finished after key-up (held ~1.9 s takes)",
            o.cycles
        ),
    ));
    snaps.push(snapshot("after_cycles", pid));
    let last_take = Instant::now();

    // 6. Park once more and wait out the warm mic window (03: 120 s after the last
    // accepted take), so the residue left by a park is measured with the input unit closed.
    s.pressure("warn")?;
    s.until("engine parked on warn", |v| v["engine"] == "parked")?;
    s.pressure("normal")?;
    s.until("normal echoed", |v| v["pressure"] == "normal")?;
    std::thread::sleep(Duration::from_secs(2));
    snaps.push(snapshot("parked_after_cycles", pid));
    let mic_closed = last_take + Duration::from_secs(125);
    std::thread::sleep(mic_closed.saturating_duration_since(Instant::now()));
    let a = sample(pid);
    std::thread::sleep(Duration::from_secs(o.idle_secs));
    let b = sample_end(pid);
    windows.push(window(
        "parked_mic_closed",
        &a,
        &b,
        "Parked after takes, warm mic window closed (> 125 s after the last take)",
    ));
    snaps.push(snapshot("parked_mic_closed", pid));
    dump_footprint(pid, &dir.join("footprint-parked-mic-closed.txt"));

    // Reclaim (S5 pass 2): system model footprint = agent phys + aned RSS above the
    // launch Parked level; how much of it is gone 2 s after the unload.
    let sys = |label: &str| {
        snaps.iter().find(|v| v["label"] == label).and_then(|v| {
            Some(v["agent_phys_footprint_mib"].as_f64()? + v["aned_rss_mib"].as_f64()?)
        })
    };
    let reclaim = |from: &str, to: &str| match (sys(from), sys(to), sys("parked_at_launch")) {
        (Some(w), Some(p), Some(base)) if w > base => Some(round3((w - p) / (w - base))),
        _ => None,
    };
    let warm_tail = takes
        .iter()
        .take(o.takes)
        .skip(1)
        .filter_map(|t| {
            Some((t["transcript_at_ns"].as_u64()? as f64 - t["key_up_ns"].as_u64()? as f64) / 1e6)
        })
        .collect::<Vec<_>>();
    let report = json!({
        "dwell_ms": o.dwell_ms,
        "cycles": o.cycles,
        "launch_reload_ms": launch_reload.as_ref().map(|r| round3(r.0)),
        "dwell_observed_ms": dwell_obs_ms.map(round3),
        "reload_loading_to_ready_ms": stats(&reloads),
        "reload_press_to_engine_ready_ms": stats(&press_ready),
        "reload_key_up_to_transcript_ms": stats(&key_up_tr),
        "warm_key_up_to_transcript_ms": stats(&warm_tail),
        "reclaim_fraction_warm_idle": reclaim("warm_idle", "parked_unload_plus_2s"),
        "reclaim_fraction_after_takes": reclaim("right_after_takes", "parked_unload_plus_2s"),
        "reclaim_fraction_warm_idle_mic_closed": reclaim("warm_idle", "parked_mic_closed"),
        "reclaim_basis": "(agent phys_footprint + aned RSS): (from − parked 2 s after unload) / (from − parked at launch)",
        "snapshots": snaps,
        "cycle_rows": cycles,
        "checks": checks,
    });
    Ok(Residency {
        windows,
        takes,
        report,
    })
}

/// The residency section of `report.md`.
pub(super) fn markdown(r: &Value) -> String {
    let f = |v: &Value| match v.as_f64() {
        Some(x) => format!("{x:.1}"),
        None => "–".into(),
    };
    let mut s = String::from("\n#### Residency\n\n");
    s.push_str(&format!(
        "Dwell {} ms, observed Warm → Parked {} ms. Launch reload (first take from Parked) {} ms. \
         Reclaim 2 s after unload: {} of the Warm-idle model footprint, {} of the right-after-takes one; \
         {} of the Warm-idle one once the warm mic window closed.\n\n",
        r["dwell_ms"],
        f(&r["dwell_observed_ms"]),
        f(&r["launch_reload_ms"]),
        r["reclaim_fraction_warm_idle"],
        r["reclaim_fraction_after_takes"],
        r["reclaim_fraction_warm_idle_mic_closed"],
    ));
    s.push_str("| Metric | n | p50 ms | p95 ms | max ms |\n|---|---|---|---|---|\n");
    for key in [
        "reload_loading_to_ready_ms",
        "reload_press_to_engine_ready_ms",
        "reload_key_up_to_transcript_ms",
        "warm_key_up_to_transcript_ms",
    ] {
        let v = &r[key];
        s.push_str(&format!(
            "| {key} | {} | {} | {} | {} |\n",
            v["n"],
            f(&v["p50"]),
            f(&v["p95"]),
            f(&v["max"])
        ));
    }
    s.push_str("\n| Snapshot | agent phys MiB | ANE share MiB | own MiB | aned RSS MiB | vm wired MiB | vm compressor MiB | load avg |\n|---|---|---|---|---|---|---|---|\n");
    let after_quit = r["after_quit"].as_object().map(|_| &r["after_quit"]);
    for v in r["snapshots"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(after_quit)
    {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
            v["label"].as_str().unwrap_or(""),
            f(&v["agent_phys_footprint_mib"]),
            f(&v["agent_ane_share_mib"]),
            f(&v["agent_own_mib"]),
            f(&v["aned_rss_mib"]),
            f(&v["vm_wired_mib"]),
            f(&v["vm_compressor_mib"]),
            v["load_avg"],
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects S5's system-memory columns (wired, compressor) read from `vm_stat`.
    #[test]
    fn vm_stat_pages() {
        let out = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
                   Pages wired down:                             107452.\n\
                   Pages occupied by compressor:                 115285.\n";
        assert_eq!(
            parse_vm_stat(out),
            (Some(107_452 * 16384), Some(115_285 * 16384))
        );
    }
}
