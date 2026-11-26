//! `deliver`: run the delivery probe from the installed dev agent (06; M1 exit).
//!
//! Launched through LaunchServices (`open -n -W`) so TCC sees the installed bundle's
//! Accessibility grant for posting and AX. Results land in `results/deliver/`.

use crate::bundle::{self, BundleOpts, installed_path};
use crate::sh::{cmd, output_any};
use anyhow::{Context, Result, bail, ensure};
use parliq_core::Profile;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The probe takes ~30 s; anything past this is a hung agent, not a slow probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(180);

/// `bundle_first`: rebuild and install the dev bundle inside the same mini-wide lock,
/// so another checkout's install cannot land between the install and the run.
pub fn deliver(profile: Profile, bundle_first: bool) -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "run on mini-m4: `cargo xtask mini deliver`"
    );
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
    ensure!(
        app.exists(),
        "{} not installed; run `cargo xtask bundle --dev --install`",
        app.display()
    );
    // An installed bundle from another checkout may not know the flag and would run
    // as a normal agent; the timeout below ends that run. (The flag can't be found in
    // the binary: LLVM turns short literal compares into integer compares.)
    let dir = crate::root().join("results/deliver");
    std::fs::create_dir_all(&dir)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let out = dir.join(format!("{ts}-probe.json"));
    let (app_s, out_s) = (app.to_string_lossy(), out.to_string_lossy());
    println!("running the delivery probe (~30 s); a test window and TextEdit will appear");
    // The probe exits non-zero when a check fails; the JSON is the verdict either way.
    let mut child = cmd(
        "open",
        &["-n", "-W", &app_s, "--args", "--deliver-probe", &out_s],
    )
    .spawn()?;
    let t = Instant::now();
    while child.try_wait()?.is_none() {
        if t.elapsed() > PROBE_TIMEOUT {
            let _ = child.kill();
            let _ = output_any(&mut cmd(
                "pkill",
                &["-f", &format!("--deliver-probe {out_s}")],
            ));
            bail!(
                "delivery probe did not finish in {} s",
                PROBE_TIMEOUT.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let text = std::fs::read_to_string(&out).with_context(|| format!("no report at {out_s}"))?;
    let doc: serde_json::Value = serde_json::from_str(&text)?;
    if let Some(checks) = doc["checks"].as_array() {
        for c in checks {
            let mark = if c["pass"].as_bool() == Some(true) {
                "pass"
            } else {
                "FAIL"
            };
            println!("  {mark}  {}", c["name"].as_str().unwrap_or("?"));
        }
    }
    println!("wrote {out_s}");
    ensure!(
        doc["pass"].as_bool() == Some(true),
        "delivery probe failed; see {out_s}"
    );
    Ok(())
}
