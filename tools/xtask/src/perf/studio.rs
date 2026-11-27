//! `perf studio-open-close` (10 §3 scenario 12; M4 exit: the agent's footprint is unchanged
//! with Studio open or closed).
//!
//! The agent launches Parked with the harness socket and settles. Three windows sample it:
//! Studio closed, Studio open (opened through the menu's own action, `{"studio":"open"}`),
//! and 3 s after Studio's window closed. Studio is sampled while open. Checks: Studio exits
//! on close, and the agent's `phys_footprint` stays within ±1 MiB of the closed window.

use super::*;
use crate::studio;

const TOLERANCE_MIB: f64 = 1.0;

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
    quit_agent();
    let _ = studio::close();
    // Its own History, so the shared dev store's schema or contents can't change the run.
    let history = dir.join("history").to_string_lossy().into_owned();
    launch_with(&app, &["--harness-history-dir", &history])?;
    let mut s = Session::connect(&dir.join("events.jsonl"))?;
    let pid = agent_pid()?;
    let idle = Duration::from_secs(o.idle_secs);
    // Launch work settles (Parked, menu installed) before the first window.
    std::thread::sleep(Duration::from_secs(10));

    let a = sample(pid);
    std::thread::sleep(idle);
    let closed_end = sample_end(pid);
    let closed = window("agent · Studio closed", &a, &closed_end, "Parked, idle");

    s.studio_open()?;
    let launched = studio::wait_running(Duration::from_secs(15));
    let (studio_pid, launch) = launched.context("Studio didn't start within 15 s")?;
    // First frame and the History query land, then the window rests.
    std::thread::sleep(Duration::from_secs(5));
    let a = sample(pid);
    let sa = sample(studio_pid);
    std::thread::sleep(idle);
    let open_end = sample_end(pid);
    let studio_end = sample_end(studio_pid);
    let open = window(
        "agent · Studio open",
        &a,
        &open_end,
        "Studio on History, untouched",
    );
    let studio_win = window("parliq-studio · open", &sa, &studio_end, "History, idle");

    let how = studio::close();
    let gone = studio::wait_gone(Duration::from_secs(5));
    std::thread::sleep(Duration::from_secs(3));
    let a = sample(pid);
    std::thread::sleep(idle);
    let after_end = sample_end(pid);
    let after = window(
        "agent · after Studio closed",
        &a,
        &after_end,
        "3 s after close",
    );
    quit_agent();

    let base = mib(closed_end.phys_footprint);
    let delta_open = round3(mib(open_end.phys_footprint) - base);
    let delta_after = round3(mib(after_end.phys_footprint) - base);
    // Growth only: Studio must not leave the agent bigger. The agent shrinking while
    // Studio is open or after it closes (the allocator returning pages) is not a leak.
    let checks = vec![
        check(
            "studio_exits_on_close",
            gone.is_some(),
            format!("{how}: {gone:?}"),
        ),
        check(
            "agent_footprint_unchanged_open",
            delta_open <= TOLERANCE_MIB,
            format!("{delta_open:+} MiB (≤ +{TOLERANCE_MIB})"),
        ),
        check(
            "agent_footprint_unchanged_after_close",
            delta_after <= TOLERANCE_MIB,
            format!("{delta_after:+} MiB (≤ +{TOLERANCE_MIB})"),
        ),
    ];
    Ok(json!({
        "studio_launch_to_pid_ms": round3(launch.as_secs_f64() * 1000.0),
        "studio_exit_ms": gone.map(|g| round3(g.as_secs_f64() * 1000.0)),
        "close_method": how,
        "agent_delta_open_mib": delta_open,
        "agent_delta_after_mib": delta_after,
        "windows": [closed, open, after, studio_win],
        "checks": checks,
    }))
}

pub(super) fn markdown(r: &Value) -> String {
    let mut s = String::from(
        "| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB |\n|---|---|---|---|---|\n",
    );
    for w in r["windows"].as_array().into_iter().flatten() {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            w["window"].as_str().unwrap_or_default(),
            w["secs"],
            w["cpu_pct_one_core"],
            w["wakeups_per_s"],
            w["phys_footprint_mib"],
        ));
    }
    s.push_str(&format!(
        "\nAgent Δ open: {} MiB · Δ after close: {} MiB · Studio exit: {} ms ({})\n",
        r["agent_delta_open_mib"],
        r["agent_delta_after_mib"],
        r["studio_exit_ms"],
        r["close_method"]
    ));
    s
}
