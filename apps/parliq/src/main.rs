//! Parliq resident agent: composition root.
//!
//! Executables choose platform implementations here (02 · Portability rule);
//! this is the only place outside platform crates where the target OS is named.

fn main() -> anyhow::Result<()> {
    run()
}

#[cfg(target_os = "macos")]
fn run() -> anyhow::Result<()> {
    parliq_macos::agent::run()?;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn run() -> anyhow::Result<()> {
    anyhow::bail!("the Parliq agent runs on macOS in v1; Windows and Linux arrive in M7/M8")
}
