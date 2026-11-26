//! Parliq resident agent: composition root.
//!
//! Executables choose platform implementations here (02 · Portability rule);
//! this is the only place outside platform crates where the target OS is named.

/// Set by `cargo xtask bundle`; every bundle gets a fresh one (so S9 rebuilds are binary-changing).
const BUILD_ID: &str = match option_env!("PARLIQ_BUILD_ID") {
    Some(id) => id,
    None => "unbundled",
};

fn main() -> anyhow::Result<()> {
    run()
}

#[cfg(target_os = "macos")]
fn run() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let value = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    // S9 permission probes (12 §S9); launched by `cargo xtask s9` through LaunchServices.
    for (flag, request) in [("--s9-probe", false), ("--s9-request", true)] {
        if let Some(out) = value(flag) {
            let wait = value("--physical-wait")
                .and_then(|s| s.parse().ok())
                .map(std::time::Duration::from_secs)
                .unwrap_or_default();
            let code =
                parliq_macos::probes::run(std::path::Path::new(&out), request, wait, BUILD_ID);
            std::process::exit(code);
        }
    }
    parliq_macos::agent::run(BUILD_ID)?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn run() -> anyhow::Result<()> {
    let _ = BUILD_ID;
    anyhow::bail!("the Parliq agent runs on macOS in v1; Windows and Linux arrive in M7/M8")
}
