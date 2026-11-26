//! `s9`: run the S9 permission probes from the installed dev agent (12 §S9).
//!
//! The agent is launched through LaunchServices (`open -n -W`), so TCC sees the
//! installed bundle's identity. Results land in `results/s9/`.

use crate::bundle::installed_path;
use crate::sh::{cmd, run};
use anyhow::{Context, Result, ensure};
use parliq_core::Profile;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn s9(request: bool, physical_wait: Option<u64>, profile: Profile) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "run on mini-m4: `cargo xtask mini s9 …`"
    );
    let app = installed_path(profile)?;
    ensure!(
        app.exists(),
        "{} not installed; run `cargo xtask bundle --dev --install`",
        app.display()
    );
    let dir = crate::root().join("results/s9");
    std::fs::create_dir_all(&dir)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let mode = if request { "request" } else { "probe" };
    let out = dir.join(format!("{ts}-{mode}.json"));
    let app_s = app.to_string_lossy();
    let out_s = out.to_string_lossy();
    let flag = if request {
        "--s9-request"
    } else {
        "--s9-probe"
    };
    let wait = physical_wait.unwrap_or(0).to_string();
    // The probe exits non-zero when a probe fails; the JSON is the verdict either way.
    let _ = run(&mut cmd(
        "open",
        &[
            "-n",
            "-W",
            &app_s,
            "--args",
            flag,
            &out_s,
            "--physical-wait",
            &wait,
        ],
    ));
    let text = std::fs::read_to_string(&out).with_context(|| format!("no report at {out_s}"))?;
    println!("{text}");
    println!("wrote {out_s}");
    Ok(())
}

/// `sui2`: the machine half of S-UI2 from the installed dev agent. Results land in
/// `results/sui2/`. On mini-m4 the numbers are preliminary; gates are measured on the MBP.
/// `rune_hud`: measure the Rune overlay instead of the default Core Animation HUD (ADR-040).
pub fn sui2(profile: Profile, rune_hud: bool) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "run on a Mac: `cargo xtask mini sui2`"
    );
    let app = installed_path(profile)?;
    ensure!(
        app.exists(),
        "{} not installed; run `cargo xtask bundle --dev --install`",
        app.display()
    );
    let dir = crate::root().join("results/sui2");
    std::fs::create_dir_all(&dir)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let renderer = if rune_hud { "rune" } else { "ca" };
    let out = dir.join(format!("{ts}-{renderer}.json"));
    let (app_s, out_s) = (app.to_string_lossy(), out.to_string_lossy());
    println!("running S-UI2 measurements (~55 s); the HUD will flash on screen");
    let mut args = vec!["-n", "-W", &*app_s, "--args", "--sui2", &*out_s];
    if rune_hud {
        args.push("--rune-hud");
    }
    let _ = run(&mut cmd("open", &args));
    let text = std::fs::read_to_string(&out).with_context(|| format!("no report at {out_s}"))?;
    println!("{text}\nwrote {out_s}");
    Ok(())
}
