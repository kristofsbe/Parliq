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
    parliq_macos::agent::run(BUILD_ID)?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn run() -> anyhow::Result<()> {
    let _ = BUILD_ID;
    anyhow::bail!("the Parliq agent runs on macOS in v1; Windows and Linux arrive in M7/M8")
}
