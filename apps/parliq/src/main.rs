//! Parliq resident agent: composition root.
//!
//! Executables choose platform implementations here (02 · Portability rule);
//! this is the only place outside platform crates where the target OS is named.

// Used by the macOS agent today; the Linux and Windows agents arrive in M7/M8.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod coordinator;
mod demo;
#[cfg(all(feature = "dev-harness", unix))]
mod harness;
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
    init_logging();
    run(&args)
}

/// One reporting stack (AGENTS.md): `tracing` to `~/Library/Logs/<bundle name>/agent.log`
/// when bundled, stderr otherwise. `RUST_LOG` overrides the `info` default.
fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let file = std::env::current_exe().ok().and_then(|exe| {
        let app = exe
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))?;
        let name = app.file_stem()?.to_owned();
        let dir = PathBuf::from(std::env::var_os("HOME")?)
            .join("Library/Logs")
            .join(name);
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("agent.log"))
            .ok()
    });
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    let _ = match file {
        Some(f) => builder
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(f))
            .try_init(),
        None => builder.with_writer(std::io::stderr).try_init(),
    };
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
    } else {
        // Keep the tap alive for the life of the process.
        let _agent = start_dictation(args, hud)?;
        app.try_run()
            .map_err(|e| anyhow::anyhow!("event loop failed to start: {e}"))?;
        return Ok(());
    }
    app.try_run()
        .map_err(|e| anyhow::anyhow!("event loop failed to start: {e}"))
}

/// `$PARLIQ_MODELS/nemotron-en`, else `~/parliq-models/nemotron-en` (the S1 fetch) until
/// the model registry (04 §6) lands.
#[cfg(target_os = "macos")]
fn models_dir() -> PathBuf {
    std::env::var_os("PARLIQ_MODELS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("parliq-models")))
        .unwrap_or_default()
        .join("nemotron-en")
}

/// Logs final text until the delivery transaction (06) is wired in.
struct LogSink;

impl coordinator::OutputSink for LogSink {
    fn deliver(
        &mut self,
        gesture: parliq_core::GestureId,
        text: &str,
        draft_only: bool,
    ) -> coordinator::Outcome {
        tracing::info!(gesture = gesture.0, draft_only, %text, "final text (no delivery yet)");
        coordinator::Outcome::Draft
    }
}

/// The M1 dictation loop: talk-key tap → coordinator → AUHAL capture → Nemotron engine.
#[cfg(target_os = "macos")]
fn start_dictation(
    args: &[String],
    hud: std::sync::Arc<dyn sui2::MeasuredHud>,
) -> anyhow::Result<std::sync::Arc<parliq_macos::hotkey::TapHotkey>> {
    use parliq_audio::capture::{CaptureConfig, CaptureHandle};
    use parliq_engine::{EngineHandle, SpeechEngine};
    use parliq_macos::audio::ffi::now_ns;
    use parliq_platform::{HotkeySource, HudSurface};
    use std::sync::Arc;

    // 10 §2.4: latency signposts under the profile's agent subsystem.
    parliq_macos::signpost::OsSignposter::install(
        parliq_macos::agent::running_profile().signpost_subsystem(),
    );
    let models = models_dir();
    let engine = EngineHandle::spawn(
        move || {
            let e = parliq_coreml::nemotron::NemotronEngine::load(&models, 160)?;
            e.prewarm()?;
            tracing::info!("engine ready");
            Ok(std::rc::Rc::new(e) as std::rc::Rc<dyn SpeechEngine>)
        },
        8192,
    )?;
    let hud_surface: Arc<dyn HudSurface> = hud;
    let mut tap = parliq_macos::hotkey::TapHotkey::new();
    let (active_tx, active_rx) = std::sync::mpsc::channel::<bool>();
    let mut coord = coordinator::Coordinator::new(
        engine,
        hud_surface,
        Box::new(move |a| {
            let _ = active_tx.send(a);
        }),
        Box::new(LogSink),
        now_ns,
    );
    #[cfg(feature = "dev-harness")]
    if let Some(sock) = arg_value(args, "--harness") {
        let obs = harness::serve(std::path::Path::new(&sock), coord.mailbox(), now_ns)?;
        coord.set_observer(Box::new(obs));
    }
    #[cfg(not(feature = "dev-harness"))]
    let _ = args;
    let capture = CaptureHandle::spawn(
        parliq_macos::audio::AuhalDriver::new,
        CaptureConfig::new(now_ns),
        Box::new(coord.capture_bridge()),
    )?;
    coord.set_capture(capture);
    if let Err(e) = tap.start(Box::new(coord.mailbox())) {
        tracing::error!(error = %e, "talk key unavailable");
    }
    let tap = Arc::new(tap);
    let t = tap.clone();
    // Esc is consumed only while a gesture is active (06).
    std::thread::spawn(move || {
        for active in active_rx {
            t.set_gesture_active(active);
        }
    });
    std::thread::Builder::new()
        .name("parliq-coordinator".into())
        .spawn(move || {
            parliq_macos::audio::ffi::set_user_interactive_qos();
            coord.run();
        })?;
    Ok(tap)
}

#[cfg(not(target_os = "macos"))]
fn run(_args: &[String]) -> anyhow::Result<()> {
    let _ = (BUILD_ID, bundled_fonts_dir, arg_value, demo::spawn, LogSink);
    anyhow::bail!("the Parliq agent runs on macOS in v1; Windows and Linux arrive in M7/M8")
}
