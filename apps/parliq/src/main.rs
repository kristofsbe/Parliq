//! Parliq resident agent: composition root.
//!
//! Executables choose platform implementations here (02 · Portability rule);
//! this is the only place outside platform crates where the target OS is named.

mod demo;
#[cfg(target_os = "macos")]
mod sui2;

use std::path::PathBuf;

/// Set by `cargo xtask bundle`; every bundle gets a fresh one (so S9 rebuilds are binary-changing).
const BUILD_ID: &str = match option_env!("PARLIQ_BUILD_ID") {
    Some(id) => id,
    None => "unbundled",
};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    run(&args)
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// `Contents/Resources/Fonts` beside `Contents/MacOS/parliq` (08 · fonts per bundle).
fn bundled_fonts_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.parent()?.join("Resources/Fonts");
    dir.is_dir().then_some(dir)
}

#[cfg(target_os = "macos")]
fn run(args: &[String]) -> anyhow::Result<()> {
    // S9 permission probes (12 §S9); launched by `cargo xtask s9` through LaunchServices.
    for (flag, request) in [("--s9-probe", false), ("--s9-request", true)] {
        if let Some(out) = arg_value(args, flag) {
            let wait = arg_value(args, "--physical-wait")
                .and_then(|s| s.parse().ok())
                .map(std::time::Duration::from_secs)
                .unwrap_or_default();
            let code =
                parliq_macos::probes::run(std::path::Path::new(&out), request, wait, BUILD_ID);
            std::process::exit(code);
        }
    }
    // Delivery proof (06; M1 exit); launched by `cargo xtask deliver` through LaunchServices.
    if let Some(out) = arg_value(args, "--deliver-probe") {
        std::process::exit(parliq_macos::deliver::probe::run(
            std::path::Path::new(&out),
            BUILD_ID,
        ));
    }
    // S8 capture measurements (12 §S8); launched by `cargo xtask s8` through LaunchServices.
    if arg_value(args, "--s8").is_some() {
        std::process::exit(parliq_macos::audio::s8::run(args, BUILD_ID));
    }

    let fonts_dir = bundled_fonts_dir();
    let mut app = parliq_ui::agent::build(fonts_dir.as_deref());
    app.handle().update(|_, _| {
        if let Err(error) = parliq_macos::agent::install_menu_bar(BUILD_ID) {
            tracing::error!(%error, "could not install the status item");
        }
    });
    // ADR-040: the macOS HUD is Core Animation; `--rune-hud` keeps the Rune overlay
    // for S-UI2 comparison runs.
    let hud: std::sync::Arc<dyn sui2::MeasuredHud> = if args.iter().any(|a| a == "--rune-hud") {
        std::sync::Arc::new(parliq_ui::hud::RuneHud::install(&mut app))
    } else {
        std::sync::Arc::new(parliq_macos::hud::CaHud::install(fonts_dir.as_deref()))
    };
    if args.iter().any(|a| a == "--hud-demo") {
        demo::spawn(hud);
    } else if let Some(out) = arg_value(args, "--sui2") {
        let app_handle = app.handle();
        sui2::spawn(hud, move || app_handle.quit(), out, BUILD_ID);
    }
    app.try_run()
        .map_err(|e| anyhow::anyhow!("event loop failed to start: {e}"))
}

#[cfg(not(target_os = "macos"))]
fn run(_args: &[String]) -> anyhow::Result<()> {
    let _ = (BUILD_ID, bundled_fonts_dir, arg_value, demo::spawn);
    anyhow::bail!("the Parliq agent runs on macOS in v1; Windows and Linux arrive in M7/M8")
}
