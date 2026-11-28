//! `doctor`: show concrete discrepancies before a permission test (08).

use crate::bundle::{
    IDENTITY_NAME, KNOWN_IDENTITIES, MIN_MACOS, TARGET, installed_path, requirement,
    signing_identity,
};
use crate::sh::{cmd, output_any};
use anyhow::Result;
use parliq_core::Profile;

struct Report {
    problems: usize,
}

impl Report {
    fn ok(&self, what: &str, detail: &str) {
        println!("  ok    {what:<26} {detail}");
    }
    fn warn(&self, what: &str, detail: &str) {
        println!("  warn  {what:<26} {detail}");
    }
    fn bad(&mut self, what: &str, detail: &str) {
        self.problems += 1;
        println!("  FAIL  {what:<26} {detail}");
    }
}

pub fn run() -> Result<()> {
    let mut r = Report { problems: 0 };
    println!("parliq doctor");

    let (_, rustc) = output_any(&mut cmd("rustc", &["--version"]));
    r.ok("rustc", &rustc);
    let (_, targets) = output_any(&mut cmd("rustup", &["target", "list", "--installed"]));
    for t in [TARGET, "x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"] {
        if targets.lines().any(|l| l.trim() == t) {
            r.ok("rust target", t);
        } else if t == TARGET && !cfg!(target_os = "macos") {
            r.warn(
                "rust target",
                &format!("{t} missing (only needed on the Macs)"),
            );
        } else {
            r.bad(
                "rust target",
                &format!("{t} missing: rustup target add {t}"),
            );
        }
    }

    if !cfg!(target_os = "macos") {
        println!(
            "\nnot macOS: SDK, signing and bundle checks run on mini-m4 (`cargo xtask mini doctor`)"
        );
        return finish(r);
    }

    let (_, arch) = output_any(&mut cmd("uname", &["-m"]));
    if arch == "arm64" {
        r.ok("host arch", &arch)
    } else {
        r.bad("host arch", &arch)
    }
    let (_, os) = output_any(&mut cmd("sw_vers", &["-productVersion"]));
    r.ok("macOS", &os);
    let (ok, xcode) = output_any(&mut cmd("xcode-select", &["-p"]));
    if ok {
        r.ok("xcode-select", &xcode)
    } else {
        r.bad("xcode-select", &xcode)
    }
    let (ok, sdk) = output_any(&mut cmd(
        "xcrun",
        &["--sdk", "macosx", "--show-sdk-version"],
    ));
    if ok {
        r.ok(
            "macOS SDK",
            &format!("{sdk} (deployment target {MIN_MACOS})"),
        );
    } else {
        r.bad("macOS SDK", &sdk);
    }

    // `bundle` builds parliq-worker, whose transcribe.cpp build script runs cmake.
    let (ok, cm) = output_any(&mut cmd("cmake", &["--version"]));
    if ok {
        r.ok("cmake", cm.lines().next().unwrap_or_default());
    } else {
        r.bad(
            "cmake",
            "missing: brew install cmake (bundle builds transcribe.cpp)",
        );
    }

    match signing_identity() {
        Ok(sha1) => {
            match KNOWN_IDENTITIES.iter().find(|(h, _)| *h == sha1) {
                Some((_, host)) => r.ok(
                    "signing identity",
                    &format!("{IDENTITY_NAME} {sha1} (pinned: {host})"),
                ),
                None => r.warn(
                    "signing identity",
                    &format!("{sha1} is not pinned in xtask KNOWN_IDENTITIES"),
                ),
            }
            let (_, valid) = output_any(&mut cmd(
                "security",
                &["find-identity", "-v", "-p", "codesigning"],
            ));
            if valid.contains(&sha1) {
                r.ok("identity trust", "valid in find-identity -v");
            } else {
                r.warn(
                    "identity trust",
                    "untrusted (signing still works; see 08 trust-and-test.sh)",
                );
            }
            for p in Profile::ALL {
                check_installed(&mut r, p, &sha1);
            }
        }
        Err(e) => r.bad("signing identity", &e.to_string()),
    }

    let (ok, input) = output_any(&mut cmd("SwitchAudioSource", &["-c", "-t", "input"]));
    if ok {
        r.ok("default audio input", &input)
    } else {
        r.warn("default audio input", "SwitchAudioSource not found")
    }

    finish(r)
}

fn check_installed(r: &mut Report, p: Profile, sha1: &str) {
    let Ok(path) = installed_path(p) else { return };
    let label = format!("installed {}", p.app_name());
    if !path.exists() {
        r.warn(&label, &format!("{} not installed", path.display()));
        return;
    }
    let (_, out) = output_any(&mut cmd(
        "codesign",
        &["-d", "-r-", &path.to_string_lossy()],
    ));
    let want = requirement(p.agent_bundle_id(), sha1).to_lowercase();
    let norm = |s: &str| {
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    if norm(&out).contains(&norm(&want)) {
        r.ok(&label, "designated requirement matches");
    } else {
        r.bad(
            &label,
            &format!("designated requirement differs (stale grant risk): {out}"),
        );
    }
}

fn finish(r: Report) -> Result<()> {
    if r.problems > 0 {
        anyhow::bail!("{} problem(s)", r.problems);
    }
    println!("\nall checks passed");
    Ok(())
}
