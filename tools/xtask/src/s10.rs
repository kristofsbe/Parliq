//! `s10`: spike S10, paste route × app fixtures (12 §S10; 06 · Route fixture table),
//! from the installed dev agent on mini-m4.
//!
//! Launched through LaunchServices (`open -n -W`) so TCC sees the installed bundle's
//! Accessibility grant for posting and AX. The screen is recorded meanwhile. Results
//! land in `results/s10/`: `<ts>-s10.json` (every attempt and the summary) and
//! `<ts>-s10.mp4`.

use crate::bundle::{self, BundleOpts, installed_path};
use crate::e2e::{record, stop_recording};
use crate::sh::{cmd, output_any};
use anyhow::{Context, Result, bail, ensure};
use parliq_core::Profile;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The run takes ~6 min (11 targets × 2 routes × 5 payloads, layouts, the stall).
const RUN_TIMEOUT: Duration = Duration::from_secs(900);

/// `bundle_first`: rebuild and install the dev bundle inside the same mini-wide lock.
pub fn s10(bundle_first: bool, only: Option<&str>) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "run on mini-m4: `cargo xtask mini s10 --bundle`"
    );
    let profile = Profile::Dev;
    if bundle_first {
        bundle::bundle(&BundleOpts {
            profile,
            install: true,
            harness: false,
            s8: false,
            release: true,
        })?;
    }
    let app = installed_path(profile)?;
    ensure!(app.exists(), "{} not installed", app.display());
    let dir = crate::root().join("results/s10");
    std::fs::create_dir_all(&dir)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let out = dir.join(format!("{ts}-s10.json"));
    let mp4 = dir.join(format!("{ts}-s10.mp4"));
    let fixtures = crate::root().join("fixtures/s10");
    let (app_s, out_s, fix_s) = (
        app.to_string_lossy(),
        out.to_string_lossy(),
        fixtures.to_string_lossy(),
    );
    println!("running S10 (~6 min): TextEdit, Notes, Terminal, Ghostty, Safari, Chrome, VS Code");
    let rec = record(&mp4).ok();
    let mut args = vec![
        "-n",
        "-W",
        &app_s,
        "--args",
        "--s10",
        &out_s,
        "--fixtures",
        &fix_s,
    ];
    if let Some(o) = only {
        args.extend(["--s10-only", o]);
    }
    let mut child = cmd("open", &args).spawn()?;
    let t = Instant::now();
    let mut timed_out = false;
    while child.try_wait()?.is_none() {
        if t.elapsed() > RUN_TIMEOUT {
            let _ = child.kill();
            let _ = output_any(&mut cmd("pkill", &["-f", &format!("--s10 {out_s}")]));
            let _ = output_any(&mut cmd("pkill", &["-f", "--s10-stall-provider"]));
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if let Some(rec) = rec
        && let Err(e) = stop_recording(rec, &mp4)
    {
        eprintln!("warning: recording check failed: {e:#}");
    }
    if timed_out {
        bail!("S10 did not finish in {} s", RUN_TIMEOUT.as_secs());
    }
    let text = std::fs::read_to_string(&out).with_context(|| format!("no report at {out_s}"))?;
    let doc: serde_json::Value = serde_json::from_str(&text)?;
    for row in doc["summary"].as_array().into_iter().flatten() {
        println!(
            "  {:<34} {:<6} landed {}/{} exact {} clipboard ok {} outcomes {}",
            row["target"].as_str().unwrap_or("?"),
            row["route"].as_str().unwrap_or("?"),
            row["landed_as_sent"],
            row["attempts"],
            row["exact"],
            row["clipboard_sentinel_ok"],
            row["outcome"],
        );
    }
    for t in doc["targets"].as_array().into_iter().flatten() {
        if t["available"] == false {
            println!(
                "  {:<34} unavailable: {}",
                t["target"].as_str().unwrap_or("?"),
                t["why"]
            );
        }
    }
    println!(
        "  stalled provider pass: {}",
        doc["stalled_provider"]["pass"]
    );
    println!("  layouts restored: {}", doc["layouts"]["restored"]);
    for r in doc["route_table"].as_array().into_iter().flatten() {
        println!(
            "  route {:<34} {}",
            r["target"].as_str().unwrap_or("?"),
            r["route"].as_str().unwrap_or("?")
        );
    }
    println!("  pass: {}", doc["pass"]);
    println!("wrote {out_s}\n      {}", mp4.display());
    ensure!(doc["pass"] == true, "S10 failed; see {out_s}");
    Ok(())
}
