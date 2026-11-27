//! `perf editor-open-close` (M6b; AGENTS.md · Agent stays light): what the floating editor
//! costs the agent.
//!
//! Three launches of the same dev bundle, each Parked and settled:
//! 1. `--harness-no-editor`: no editor overlay registered (the agent before M6b);
//! 2. the shipped policy (`GpuPolicy::DEFAULT`, the window kept after its first show): never
//!    shown, shown (editor mode on, as ⌃⌥E does), hidden, then eight more show/hide cycles
//!    with the footprint after each hide;
//! 3. `--harness-editor-gpu 0` (13 §3.2's `release_gpu_when_hidden`): the same cycles, to
//!    track Rune's macOS release path (+2.25 MiB per cycle at the pinned rev) across bumps.
//!
//! Checks (shipped policy): registering the hidden editor moves `phys_footprint` by ≤ 1 MiB;
//! after the first show and hide the agent is within [`AFTER_HIDE_MIB`] of never-shown;
//! eight more cycles don't ratchet; a hidden editor wakes nothing beyond the no-editor level.

use super::*;

const REGISTERED_MIB: f64 = 1.0;
/// The kept window and surface (520 × 360 pt at 2×) plus the text system: ~6 MiB measured.
const AFTER_HIDE_MIB: f64 = 8.0;
const CYCLES: usize = 8;

fn launch_settled(app: &Path, dir: &Path, name: &str, extra: &[&str]) -> Result<(Session, i32)> {
    quit_agent();
    let history = dir.join(format!("history-{name}"));
    let history = history.to_string_lossy().into_owned();
    let mut args = vec!["--harness-history-dir", history.as_str()];
    args.extend_from_slice(extra);
    launch_with(app, &args)?;
    let s = Session::connect(&dir.join(format!("events-{name}.jsonl")))?;
    let pid = agent_pid()?;
    // Launch work settles (Parked, menu installed) before the first window.
    std::thread::sleep(Duration::from_secs(10));
    Ok((s, pid))
}

fn measure(pid: i32, idle: Duration, name: &str, note: &str) -> (Value, f64) {
    let a = sample(pid);
    std::thread::sleep(idle);
    let end = sample_end(pid);
    (window(name, &a, &end, note), mib(end.phys_footprint))
}

/// `footprint` and `vmmap --summary` of the agent, to diff where retained memory sits.
fn dump(pid: i32, dir: &Path, name: &str) {
    for (tool, args) in [("footprint", vec![]), ("vmmap", vec!["--summary"])] {
        let mut a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        a.push(pid.to_string());
        let refs: Vec<&str> = a.iter().map(String::as_str).collect();
        if let Ok(out) = output(&mut cmd(tool, &refs)) {
            let _ = std::fs::write(dir.join(format!("{tool}-{name}.txt")), out);
        }
    }
}

fn editor_mode(s: &mut Session, on: bool) -> Result<()> {
    s.send(&json!({ "output": { "editor_mode": on } }))?;
    s.until("editor visibility", |v| v["editor"]["visible"] == on)?;
    // The window comes or goes and the first frame lands before the window samples.
    std::thread::sleep(Duration::from_secs(3));
    Ok(())
}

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
    let idle = Duration::from_secs(o.idle_secs);

    let (_s, pid) = launch_settled(&app, dir, "no-editor", &["--harness-no-editor"])?;
    let (none, none_mib) = measure(pid, idle, "agent · no editor registered", "Parked, idle");

    let (mut s, pid) = launch_settled(&app, dir, "editor", &[])?;
    let (hidden, hidden_mib) = measure(
        pid,
        idle,
        "agent · editor registered, never shown",
        "Parked, idle",
    );
    editor_mode(&mut s, true)?;
    let (shown, shown_mib) = measure(pid, idle, "agent · editor shown", "empty draft, untouched");
    editor_mode(&mut s, false)?;
    let (after, after_mib) = measure(pid, idle, "agent · editor hidden again", "3 s after hide");
    dump(pid, dir, "after-first-hide");
    // The footprint after each hide: a leak climbs every cycle, allocator high water levels off.
    let mut per_cycle = Vec::new();
    for _ in 0..CYCLES {
        editor_mode(&mut s, true)?;
        editor_mode(&mut s, false)?;
        per_cycle.push(round3(mib(sample_end(pid).phys_footprint)));
    }
    dump(pid, dir, "after-cycles");
    let (cycled, cycled_mib) = measure(
        pid,
        idle,
        "agent · hidden after 8 more cycles",
        "3 s after the last hide",
    );
    // The same cycles releasing the window and surface on every hide.
    let (mut k, kpid) = launch_settled(&app, dir, "release", &["--harness-editor-gpu", "0"])?;
    let release_hidden = round3(mib(sample_end(kpid).phys_footprint));
    let mut release_cycle = Vec::new();
    for _ in 0..CYCLES {
        editor_mode(&mut k, true)?;
        editor_mode(&mut k, false)?;
        release_cycle.push(round3(mib(sample_end(kpid).phys_footprint)));
    }
    dump(kpid, dir, "release-after-cycles");
    quit_agent();

    let registered = round3(hidden_mib - none_mib);
    let shown_delta = round3(shown_mib - hidden_mib);
    let after_delta = round3(after_mib - hidden_mib);
    let cycled_delta = round3(cycled_mib - after_mib);
    let wake = |w: &Value| w["wakeups_per_s"].as_f64().unwrap_or(f64::MAX);
    let checks = vec![
        check(
            "hidden_editor_costs_no_memory",
            registered.abs() <= REGISTERED_MIB,
            format!("{registered:+} MiB vs no editor (±{REGISTERED_MIB})"),
        ),
        check(
            "kept_surface_is_bounded",
            after_delta <= AFTER_HIDE_MIB,
            format!(
                "{after_delta:+} MiB vs never shown (≤ {AFTER_HIDE_MIB}); shown {shown_delta:+}"
            ),
        ),
        check(
            "no_ratchet_over_cycles",
            cycled_delta <= REGISTERED_MIB,
            format!("{cycled_delta:+} MiB after {CYCLES} more cycles (≤ {REGISTERED_MIB})"),
        ),
        check(
            "hidden_editor_wakes_nothing",
            wake(&hidden) <= wake(&none) + 1.0 && wake(&cycled) <= wake(&none) + 1.0,
            format!(
                "wakeups/s: no editor {}, hidden {}, after cycles {}",
                none["wakeups_per_s"], hidden["wakeups_per_s"], cycled["wakeups_per_s"]
            ),
        ),
    ];
    Ok(json!({
        "registered_delta_mib": registered,
        "shown_delta_mib": shown_delta,
        "after_hide_delta_mib": after_delta,
        "cycles_delta_mib": cycled_delta,
        "after_each_hide_mib": per_cycle,
        "release_on_hide": { "never_shown_mib": release_hidden, "after_each_hide_mib": release_cycle },
        "windows": [none, hidden, shown, after, cycled],
        "checks": checks,
    }))
}

pub(super) fn markdown(r: &Value) -> String {
    let mut s = String::from(
        "| Agent window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB |\n|---|---|---|---|---|\n",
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
        "\nΔ registered (hidden) vs none: {} MiB · Δ shown: {} MiB · Δ hidden again: {} MiB · Δ after cycles: {} MiB\n",
        r["registered_delta_mib"], r["shown_delta_mib"], r["after_hide_delta_mib"], r["cycles_delta_mib"]
    ));
    s
}
