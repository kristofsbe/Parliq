//! Parliq resident agent: composition root.
//!
//! Executables choose platform implementations here (02 · Portability rule);
//! this is the only place outside platform crates where the target OS is named.

// Used by the macOS agent today; the Linux and Windows agents arrive in M7/M8.
// Started and stopped by the dev harness until Studio's Labs IPC calls it.
#[cfg_attr(
    any(not(target_os = "macos"), not(feature = "dev-harness")),
    allow(dead_code)
)]
mod bench;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod cleanup;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod coordinator;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod daily_engine;
mod demo;
#[cfg(all(feature = "dev-harness", target_os = "macos"))]
mod harness;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod history_ops;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod ipc;
#[cfg(all(test, unix))]
mod ipc_tests;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod labs;
#[cfg(test)]
mod lifecycle_tests;
mod live_settings;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod recovery;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod setup;
#[cfg(target_os = "macos")]
mod sui2;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod timings;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod vocabulary;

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

/// The longest the release clock boost spins per key-up (ADR-097): covers a 200 ms
/// mid-speech fence wait plus the engine's terminal chunk and delivery.
#[cfg(target_os = "macos")]
const RELEASE_BOOST_CAP: std::time::Duration = std::time::Duration::from_millis(400);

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
    // S10 paste route × app fixtures (12 §S10); launched by `cargo xtask s10`.
    if let Some(out) = arg_value(args, "--s10") {
        let fixtures = arg_value(args, "--fixtures").unwrap_or_default();
        std::process::exit(parliq_macos::deliver::s10::run(
            std::path::Path::new(&out),
            std::path::Path::new(&fixtures),
            BUILD_ID,
        ));
    }
    // The S10 stalled pasteboard provider, a plain child of the S10 run.
    if args.iter().any(|a| a == "--s10-stall-provider") {
        std::process::exit(parliq_macos::deliver::s10::stall_provider());
    }
    // S5 self-check (04 §7.3 rule 1): run under `taskpolicy -b`, the inherited background
    // policy must clear. Prints the policy as JSON and exits.
    if args.iter().any(|a| a == "--qos-check") {
        let policy = parliq_macos::residency::clear_background_policy();
        println!("{}", serde_json::to_string(&policy)?);
        std::process::exit(i32::from(policy.after != 0));
    }
    // S8 capture measurements (12 §S8); launched by `cargo xtask s8` through LaunchServices.
    if arg_value(args, "--s8").is_some() {
        std::process::exit(parliq_macos::audio::s8::run(args, BUILD_ID));
    }

    #[cfg(feature = "dev-harness")]
    if let Some(dir) = arg_value(args, "--harness-history-dir") {
        let _ = HISTORY_DIR.set(PathBuf::from(dir));
    }
    let fonts_dir = bundled_fonts_dir();
    let mut app = parliq_ui::agent::build(fonts_dir.as_deref());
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
        // M6b: the floating editor's overlay spec, registered before `try_run`; nothing
        // native exists until it first shows (`prewarm: false`).
        // `--harness-no-editor` (dev-harness): leave it out, the "before" side of
        // `perf editor-open-close`.
        let skip = cfg!(feature = "dev-harness") && args.iter().any(|a| a == "--harness-no-editor");
        // `--harness-editor-gpu keep|<ms>` (dev-harness): the GPU policy compared there.
        use parliq_ui::editor::GpuPolicy;
        let gpu = match arg_value(args, "--harness-editor-gpu")
            .filter(|_| cfg!(feature = "dev-harness"))
        {
            Some(v) if v == "keep" => GpuPolicy::Keep,
            Some(v) if v == "0" => GpuPolicy::ReleaseWhenHidden,
            Some(v) => v.parse().map_or(GpuPolicy::DEFAULT, |ms| {
                GpuPolicy::ReleaseAfter(std::time::Duration::from_millis(ms))
            }),
            None => GpuPolicy::DEFAULT,
        };
        let editor = (!skip).then(|| {
            let e = parliq_ui::editor::RuneEditor::install_with(&mut app, gpu);
            // 13 §3.2 `→ app ▾`: the picker lists the running apps when it opens.
            e.set_app_lister(std::sync::Arc::new(parliq_macos::activate::running_apps));
            std::sync::Arc::new(e)
        });
        // Review 2026-11-28 B6: acquire the profile's single-instance lock before starting
        // capture, hotkey tap, engine, or UI so a second same-profile launch never double-pastes.
        let Some(lock) = try_acquire_instance_lock(&history_dir())? else {
            tracing::warn!(
                dir = %history_dir().display(),
                "another Parliq agent holds the instance lock; exiting"
            );
            return Ok(());
        };
        // Keep the tap, store and instance lock alive for the life of the process.
        let agent = start_dictation(args, hud, editor, lock)?;
        install_menu_bar(&app, Some(&agent));
        app.try_run()
            .map_err(|e| anyhow::anyhow!("event loop failed to start: {e}"))?;
        drop(agent);
        return Ok(());
    }
    install_menu_bar(&app, None);
    app.try_run()
        .map_err(|e| anyhow::anyhow!("event loop failed to start: {e}"))
}

/// The status item, on the loop's first turn. With a dictation agent, Quit drains it (06)
/// and the menu wires Paste Last, Mode toggles, Style ▸, Model ▸, and per-tab Studio items
/// (13 §3.4, AC-19.3).
#[cfg(target_os = "macos")]
fn install_menu_bar<S: 'static>(app: &rune::App<S>, agent: Option<&Agent>) {
    let quit: Box<dyn Fn() + Send> = match agent {
        Some(a) => {
            let drain = a.drain.clone();
            Box::new(move || quit_drained(drain.clone()))
        }
        None => Box::new(parliq_macos::agent::terminate),
    };
    let paste_last: Box<dyn Fn() + Send> = match agent {
        Some(a) => {
            let mailbox = a.mailbox.clone();
            Box::new(move || {
                mailbox.post(coordinator::Event::PasteLast);
            })
        }
        None => Box::new(|| {}),
    };
    let post = |make: fn() -> coordinator::Event| -> Box<dyn Fn() + Send> {
        match agent {
            Some(a) => {
                let mailbox = a.mailbox.clone();
                Box::new(move || {
                    mailbox.post(make());
                })
            }
            None => Box::new(|| {}),
        }
    };
    let (toggle_editor, toggle_realtime, recover_cancelled) = (
        post(|| coordinator::Event::Edge(menu_edge(parliq_platform::Edge::ToggleEditor))),
        post(|| coordinator::Event::Edge(menu_edge(parliq_platform::Edge::ToggleRealtime))),
        post(|| coordinator::Event::Edge(menu_edge(parliq_platform::Edge::RecoverCancelled))),
    );
    app.handle().update(move |_, _| {
        let actions = parliq_macos::agent::MenuActions {
            quit,
            paste_last,
            open_studio_tab: Box::new(|tab| open_studio_with(&["--tab".into(), tab.into()])),
            toggle_editor,
            toggle_realtime,
            recover_cancelled,
            select_style: Box::new(|style| {
                if let Some(ctx) = IPC.get() {
                    ctx.set_default_style(style);
                }
            }),
            select_model: Box::new(|id| {
                if let Some(ctx) = IPC.get() {
                    ctx.select_daily_by_id(id);
                }
            }),
            snapshot: Box::new(menu_snapshot),
        };
        if let Err(error) = parliq_macos::agent::install_menu_bar(BUILD_ID, actions) {
            tracing::error!(%error, "could not install the status item");
        }
    });
}

/// Live menu state mirrored from the coordinator/settings without touching SQLite on main.
#[cfg(target_os = "macos")]
static MENU_EDITOR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(target_os = "macos")]
static MENU_REALTIME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 0 = Light, 1 = AsIType, 2 = Verbatim.
#[cfg(target_os = "macos")]
static MENU_STYLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(target_os = "macos")]
fn style_to_u8(s: parliq_core::settings::OutputStyle) -> u8 {
    match s {
        parliq_core::settings::OutputStyle::Light => 0,
        parliq_core::settings::OutputStyle::AsIType => 1,
        parliq_core::settings::OutputStyle::Verbatim => 2,
    }
}

#[cfg(target_os = "macos")]
fn style_from_u8(v: u8) -> parliq_core::settings::OutputStyle {
    match v {
        1 => parliq_core::settings::OutputStyle::AsIType,
        2 => parliq_core::settings::OutputStyle::Verbatim,
        _ => parliq_core::settings::OutputStyle::Light,
    }
}

#[cfg(target_os = "macos")]
struct MenuStateObserver;

#[cfg(target_os = "macos")]
impl coordinator::Observer for MenuStateObserver {
    fn output(&mut self, editor_mode: bool, realtime: bool) {
        MENU_EDITOR.store(editor_mode, std::sync::atomic::Ordering::Relaxed);
        MENU_REALTIME.store(realtime, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Live state read when the menu opens (`menuNeedsUpdate:`, 13 §3.4).
#[cfg(target_os = "macos")]
fn menu_snapshot() -> parliq_macos::agent::MenuSnapshot {
    let status_line = labs::menu_line().or_else(|| {
        setup::STALE_GRANT
            .load(std::sync::atomic::Ordering::Relaxed)
            .then(|| "⚠ permissions".to_owned())
    });
    let editor_mode = MENU_EDITOR.load(std::sync::atomic::Ordering::Relaxed);
    let realtime = MENU_REALTIME.load(std::sync::atomic::Ordering::Relaxed);
    let style = style_from_u8(MENU_STYLE.load(std::sync::atomic::Ordering::Relaxed));
    let models = IPC
        .get()
        .map(|ctx| {
            ctx.menu_models()
                .into_iter()
                .map(|(id, name, active)| parliq_macos::agent::MenuModelEntry { id, name, active })
                .collect()
        })
        .unwrap_or_default();
    parliq_macos::agent::MenuSnapshot {
        status_line,
        editor_mode,
        realtime,
        style,
        models,
    }
}

/// A menu item as a global-shortcut edge (its twin key, 13 §4.1). Not a key event, so it
/// never counts as physical timing.
#[cfg(target_os = "macos")]
fn menu_edge(edge: parliq_platform::Edge) -> parliq_platform::KeyEdge {
    parliq_platform::KeyEdge {
        edge,
        source: parliq_platform::EdgeSource::Harness,
        host_ns: parliq_macos::audio::ffi::now_ns(),
        ordinal: 0,
    }
}

/// [`open_studio_with`] with extra arguments for a fresh Studio (the menu tabs & harness).
#[cfg(target_os = "macos")]
fn open_studio_with(extra: &[String]) {
    let profile = parliq_macos::agent::running_profile();
    // A running Studio switches tab over IPC (02b `Navigate`); LaunchServices below only
    // brings it to the front, and passes the arguments to a fresh launch.
    let tab_arg = extra
        .windows(2)
        .find(|w| w[0] == "--tab")
        .map(|w| w[1].as_str());
    let tab = match tab_arg {
        Some("onboarding") => parliq_ipc::StudioTab::Onboarding,
        Some("vocabulary") => parliq_ipc::StudioTab::Vocabulary,
        Some("labs") => parliq_ipc::StudioTab::Labs,
        Some("settings") => parliq_ipc::StudioTab::Settings,
        _ => parliq_ipc::StudioTab::History,
    };
    if let Some(ctx) = IPC.get()
        && ctx.navigate(tab)
    {
        tracing::info!("studio running: navigate sent");
    }
    let mut args = vec![
        "--data-dir".to_owned(),
        history_dir().to_string_lossy().into_owned(),
    ];
    // A caller's `--tab` (onboarding) wins: Studio reads the first one.
    if !extra.iter().any(|a| a == "--tab") {
        args.extend(["--tab".to_owned(), "history".to_owned()]);
    }
    if IPC.get().is_some()
        && let Ok(path) = parliq_macos::ipc::socket_path(profile)
    {
        args.extend(["--socket".to_owned(), path.to_string_lossy().into_owned()]);
    }
    args.extend(extra.iter().cloned());
    if let Err(error) = parliq_macos::studio::open(profile, &args) {
        tracing::warn!(%error, "could not open Studio");
    }
}

/// The IPC service, once listening: Open Studio uses it to reach a running Studio.
#[cfg(target_os = "macos")]
static IPC: std::sync::OnceLock<std::sync::Arc<ipc::Context>> = std::sync::OnceLock::new();

/// 06 Quit: never hang more than ~2 s. The drain runs off main; a main-queue timer
/// terminates regardless at the bound.
#[cfg(target_os = "macos")]
fn quit_drained(drain: std::sync::Arc<std::sync::Mutex<Option<Drain>>>) {
    let Some(d) = drain.lock().ok().and_then(|mut g| g.take()) else {
        return; // a second Quit while draining
    };
    parliq_macos::agent::terminate_after(QUIT_BOUND);
    let spawned = std::thread::Builder::new()
        .name("parliq-quit".into())
        .spawn(move || {
            d.run(std::time::Instant::now() + QUIT_BOUND - std::time::Duration::from_millis(300));
            parliq_macos::agent::terminate();
        });
    if spawned.is_err() {
        parliq_macos::agent::terminate();
    }
}

/// Keeps final text as a draft without posting (ports without a delivery owner yet).
#[cfg(not(target_os = "macos"))]
struct LogSink;

#[cfg(not(target_os = "macos"))]
impl coordinator::OutputSink for LogSink {
    fn deliver(
        &mut self,
        gesture: parliq_core::GestureId,
        text: String,
        draft_only: bool,
        done: Box<dyn FnOnce(coordinator::Delivered) + Send>,
    ) {
        // Review 2026-11-28 B14: log only counts, never dictated text.
        tracing::info!(
            gesture = gesture.0,
            draft_only,
            chars = text.chars().count(),
            "final text (no delivery)"
        );
        done(coordinator::Delivered {
            outcome: coordinator::Outcome::Draft,
            receipt: None,
            facts: serde_json::Value::Null,
        });
    }
}

/// The macOS delivery transaction (06): the target is frozen at the press, the text is
/// staged, pasted with the layout's ⌘V and the clipboard restored by `changeCount`.
#[cfg(target_os = "macos")]
struct MacSink {
    deliverer: parliq_macos::deliver::Deliverer,
    prepared: std::collections::HashMap<parliq_core::GestureId, parliq_macos::deliver::Prepared>,
}

#[cfg(target_os = "macos")]
impl coordinator::OutputSink for MacSink {
    fn prepare(&mut self, gesture: parliq_core::GestureId) {
        self.prepared
            .insert(gesture, self.deliverer.prepare(gesture));
    }

    fn forget(&mut self, gesture: parliq_core::GestureId) {
        self.prepared.remove(&gesture);
    }

    fn target_bundle(&self, gesture: parliq_core::GestureId) -> Option<String> {
        self.prepared
            .get(&gesture)
            .and_then(|p| p.target_bundle())
            .map(str::to_owned)
    }

    fn frontmost(&self) -> Option<parliq_platform::Destination> {
        parliq_macos::activate::frontmost()
    }

    fn destination(&self, bundle_id: &str) -> Option<parliq_platform::Destination> {
        parliq_macos::activate::destination(bundle_id)
    }

    fn activate(
        &mut self,
        destination: &parliq_platform::Destination,
        done: Box<dyn FnOnce(bool) + Send>,
    ) {
        let bundle = destination.bundle_id.clone();
        let spawned = std::thread::Builder::new()
            .name("parliq-send-activate".into())
            .spawn(move || {
                done(parliq_macos::activate::activate(
                    &bundle,
                    coordinator::editor::SEND_ACTIVATION_WAIT,
                ));
            });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "editor send: activation thread failed to start");
        }
    }

    fn deliver(
        &mut self,
        gesture: parliq_core::GestureId,
        text: String,
        draft_only: bool,
        done: Box<dyn FnOnce(coordinator::Delivered) + Send>,
    ) {
        self.deliver_with_notice(gesture, text, draft_only, None, Box::new(|_, _| {}), done);
    }

    fn deliver_with_notice(
        &mut self,
        gesture: parliq_core::GestureId,
        text: String,
        draft_only: bool,
        expected_bundle: Option<String>,
        on_observed: Box<dyn FnOnce(coordinator::Outcome, parliq_deliver::DeliveryEvidence) + Send>,
        done: Box<dyn FnOnce(coordinator::Delivered) + Send>,
    ) {
        use coordinator::{Delivered, Outcome};
        use parliq_deliver::DeliveryOutcome;
        let prepared = self.prepared.remove(&gesture);
        if draft_only {
            // Interrupted takes are never auto-pasted (06).
            done(Delivered {
                outcome: Outcome::Draft,
                receipt: None,
                facts: serde_json::Value::Null,
            });
            return;
        }
        // Paste Last and Editor Send freeze the target now; Editor Send enforces its
        // expected destination bundle (review 2026-11-28 B1).
        let prepared = prepared.unwrap_or_else(|| {
            self.deliverer
                .prepare_for(gesture, expected_bundle.as_deref())
        });
        let observed = Box::new(move |o: DeliveryOutcome, ev| {
            let outcome = match o {
                DeliveryOutcome::Inserted => Outcome::Inserted,
                DeliveryOutcome::Unconfirmed => Outcome::Unconfirmed,
                DeliveryOutcome::Draft => Outcome::Draft,
                DeliveryOutcome::Failed => Outcome::Failed("delivery".into()),
            };
            on_observed(outcome, ev);
        });
        self.deliverer.deliver_with_notice(
            prepared,
            text,
            Some(observed),
            move |receipt, facts| {
                let outcome = match receipt.outcome {
                    DeliveryOutcome::Inserted => Outcome::Inserted,
                    DeliveryOutcome::Unconfirmed => Outcome::Unconfirmed,
                    DeliveryOutcome::Draft => Outcome::Draft,
                    DeliveryOutcome::Failed if receipt.draft => Outcome::Draft,
                    DeliveryOutcome::Failed => Outcome::Failed(format!("{:?}", receipt.reason)),
                };
                done(Delivered {
                    outcome,
                    receipt: Some(receipt),
                    facts: serde_json::to_value(&facts).unwrap_or_default(),
                });
            },
        );
    }
}

/// What must outlive the dictation loop's setup.
#[cfg(target_os = "macos")]
struct Agent {
    _tap: std::sync::Arc<std::sync::Mutex<parliq_macos::hotkey::TapHotkey>>,
    /// The spool and store, taken by the Quit drain.
    drain: std::sync::Arc<std::sync::Mutex<Option<Drain>>>,
    mailbox: coordinator::Mailbox,
    _pressure: parliq_macos::residency::DispatchPressure,
    _route_listener: parliq_macos::audio::devices::AudioRouteListener,
    _lifecycle: parliq_macos::residency::SystemLifecycleMonitor,
    _lock: Option<std::fs::File>,
}

/// The whole Quit path, inside the 06 bound.
#[cfg(target_os = "macos")]
const QUIT_BOUND: std::time::Duration = std::time::Duration::from_millis(2_000);

/// What Quit closes, in order (06 Quit): the coordinator drains in-flight takes, the spool
/// seals, the coordinator turns seal notices into History and stops, the store flushes.
#[cfg(target_os = "macos")]
struct Drain {
    mailbox: coordinator::Mailbox,
    spool: Option<parliq_audio::spool::SpoolWriter>,
    store: Option<parliq_store::Store>,
}

#[cfg(target_os = "macos")]
impl Drain {
    /// Each step waits only until `deadline`; whatever is left stays recoverable on disk.
    fn run(mut self, deadline: std::time::Instant) {
        use std::sync::mpsc;
        let wait = |rx: mpsc::Receiver<()>, what: &str| {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if rx.recv_timeout(left).is_err() {
                tracing::warn!(step = what, "quit: drain step timed out");
            }
        };
        let (tx, rx) = mpsc::channel();
        let posted = self.mailbox.post(coordinator::Event::Quit {
            done: Box::new(move || {
                let _ = tx.send(());
            }),
        });
        if posted {
            wait(rx, "takes");
        }
        if let Some(spool) = self.spool.take() {
            spool.shutdown();
        }
        let (tx, rx) = mpsc::channel();
        if self.mailbox.post(coordinator::Event::Exit {
            done: Box::new(move || {
                let _ = tx.send(());
            }),
        }) {
            wait(rx, "coordinator");
        }
        // A running Labs bench is parked as `paused` for the next launch (09 resume).
        labs::park_for_quit(
            deadline
                .saturating_duration_since(std::time::Instant::now())
                .min(std::time::Duration::from_millis(500)),
        );
        if let Some(store) = self.store.take() {
            if let Err(e) = store.handle().flush_blocking() {
                tracing::warn!(error = %e, "quit: store flush failed");
            }
            drop(store); // joins the writer after its final checkpoint
        }
        tracing::info!("quit: drained");
    }
}

/// The default engine's verified model from the registry (04 §6). On first launch it
/// migrates the S1 fetch (`$PARLIQ_MODELS/nemotron-en`, `~/parliq-models/nemotron-en`).
#[cfg(target_os = "macos")]
fn installed_model(
    id: &parliq_core::ModelId,
) -> anyhow::Result<parliq_store::models::InstalledModel> {
    use parliq_store::models;
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let legacy = models::legacy_s1_dirs(std::env::var_os("PARLIQ_MODELS"), &home);
    let model = models::Registry::new(&data_dir())
        .resolve(id, &legacy)
        .map_err(|e| {
            anyhow::anyhow!("{e}; run `cargo xtask model fetch` (add --dev for Parliq Dev)")
        })?;
    anyhow::ensure!(
        daily_engine::DAILY_ADAPTERS.contains(&model.manifest.adapter_id.as_str()),
        "model {} needs adapter {}, which no daily engine runs",
        model.id,
        model.manifest.adapter_id
    );
    tracing::info!(model = %model.id, dir = %model.dir.display(), rehashed = model.rehashed, "model verified");
    Ok(model)
}

/// The daily engine's catalogue model: the default, or (dev harness) `--model <id>` for runs
/// of another catalogue model (ADR-104; GGUF and ORT models run in the daily worker).
#[cfg(target_os = "macos")]
fn daily_model(#[allow(unused_variables)] args: &[String]) -> parliq_core::ModelId {
    #[cfg(feature = "dev-harness")]
    if let Some(id) = arg_value(args, "--model") {
        match parliq_core::ModelId::new(id.clone()) {
            Ok(id) => return id,
            Err(e) => tracing::warn!(model = %id, error = %e, "--model ignored"),
        }
    }
    parliq_store::models::default_model()
}

/// The registry Settings › Model and the daily-model switch use, and the copies a download
/// clones from: the profile's, or (dev harness, e2e `studio-models`) `--harness-models-dir`,
/// a registry of the run's own (the shared dev models stay untouched, no seeds).
#[cfg(target_os = "macos")]
fn models_home(#[allow(unused_variables)] args: &[String]) -> (PathBuf, Vec<PathBuf>) {
    #[cfg(feature = "dev-harness")]
    if let Some(dir) = arg_value(args, "--harness-models-dir") {
        return (PathBuf::from(dir), Vec::new());
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    (
        data_dir(),
        parliq_store::models::legacy_s1_dirs(std::env::var_os("PARLIQ_MODELS"), &home),
    )
}

/// Which machine wrote a timing line: `xtask perf physical` counts budgets only from the
/// M1 Pro (AGENTS.md · Machines). Runs on the timing log's thread, once.
#[cfg(target_os = "macos")]
fn host_stamp() -> serde_json::Value {
    let get = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    serde_json::json!({
        "chip": get("/usr/sbin/sysctl", &["-n", "machdep.cpu.brand_string"]),
        "model": get("/usr/sbin/sysctl", &["-n", "hw.model"]),
        "macos": get("/usr/bin/sw_vers", &["-productVersion"]),
    })
}

/// The profile's private data directory (History, the take spool, the instance lock).
#[cfg(target_os = "macos")]
fn data_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    parliq_store::data_dir(
        parliq_macos::agent::running_profile(),
        &home.join("Library/Application Support"),
    )
}

/// Where History (the database and the take spool) lives: the profile's data directory,
/// or, in dev-harness bundles only, `--harness-history-dir <dir>`, so an e2e run gets its own
/// History, apart from the shared dev store other checkouts migrate (08 · E2E). Models and
/// the timing log stay in the profile directory.
#[cfg(target_os = "macos")]
fn history_dir() -> PathBuf {
    HISTORY_DIR.get().cloned().unwrap_or_else(data_dir)
}

#[cfg(target_os = "macos")]
static HISTORY_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Called on the writer thread after each commit (commit revision, command kind, IDs).
#[cfg(target_os = "macos")]
type OnCommit = Box<dyn Fn(u64, &'static str, &parliq_store::CommitIds) + Send>;

/// Acquires the profile's exclusive instance lock (`<dir>/agent.lock`, review 2026-11-28 B6).
/// Returns `Ok(None)` when another agent (or `xtask bench`) already holds the lock.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn try_acquire_instance_lock(dir: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    std::fs::create_dir_all(dir)?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("agent.lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// Opens History under the caller-held instance lock (02b).
#[cfg(target_os = "macos")]
fn open_store(
    on_commit: OnCommit,
) -> anyhow::Result<(parliq_store::Store, parliq_store::RecoveryReport)> {
    let dir = history_dir();
    let (store, report) = parliq_store::Store::open(
        &dir,
        parliq_store::StoreOptions {
            // Runs on the writer thread: log, and fan committed changes out to IPC
            // subscribers (non-blocking, 02b invalidations).
            events: Some(Box::new(move |e| match e {
                parliq_store::StoreEvent::Failed { kind, error, .. } => {
                    tracing::error!(kind, %error, "history write failed");
                }
                parliq_store::StoreEvent::Committed {
                    commit_revision,
                    kind,
                    ids,
                } => on_commit(commit_revision, kind, &ids),
            })),
            ..parliq_store::StoreOptions::default()
        },
    )?;
    tracing::info!(
        db = %store.db_path().display(),
        recovered = report.takes.len(),
        "history open"
    );
    Ok((store, report))
}

/// Reads and compiles the current rule revision. Dev-harness builds first add every
/// `--vocab-term "Canonical|sounds like|…"` through the store (a real rule revision), so
/// e2e exercises the same path as a Studio edit.
#[cfg(target_os = "macos")]
fn load_vocabulary(
    #[allow(unused_variables)] args: &[String],
    store: Option<&parliq_store::Store>,
    extra: Vec<parliq_clean::UserRuleSpec>,
) -> vocabulary::VocabularyCell {
    let Some(store) = store else {
        return vocabulary::VocabularyCell::from_revision(None, extra);
    };
    let reader = match store.reader() {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "vocabulary unreadable; cleanup runs without it");
            return vocabulary::VocabularyCell::from_revision(None, extra);
        }
    };
    let current = reader
        .current_rules()
        .map_err(|e| tracing::error!(error = %e, "rule revision unreadable"))
        .ok();
    let cell = vocabulary::VocabularyCell::from_revision(current.as_ref(), extra);
    #[cfg(feature = "dev-harness")]
    {
        let have = cell.current();
        let edits: Vec<_> = args
            .windows(2)
            .filter(|w| w[0] == "--vocab-term")
            .filter_map(|w| vocabulary::parse_term_arg(&w[1]))
            .filter(|t| !have.terms.iter().any(|h| h.canonical == t.canonical))
            .map(parliq_core::text::VocabularyEdit::AddTerm)
            .collect();
        if let (false, Some(expected)) = (edits.is_empty(), have.revision) {
            match vocabulary::save_and_publish(
                &store.handle(),
                &reader,
                &cell,
                expected,
                edits,
                None,
            ) {
                Ok(rev) => tracing::info!(rev, "harness vocabulary saved"),
                Err(e) => tracing::error!(error = %e, "harness vocabulary refused"),
            }
        }
    }
    let v = cell.current();
    tracing::info!(revision = ?v.revision, terms = v.terms.len(), rules = v.rules.len(), "vocabulary loaded");
    cell
}

/// The M1 dictation loop: talk-key tap → coordinator → AUHAL capture → Nemotron engine.
#[cfg(target_os = "macos")]
fn start_dictation(
    args: &[String],
    hud: std::sync::Arc<dyn sui2::MeasuredHud>,
    editor: Option<std::sync::Arc<parliq_ui::editor::RuneEditor>>,
    lock: std::fs::File,
) -> anyhow::Result<Agent> {
    use parliq_audio::capture::{CaptureConfig, CaptureHandle};
    use parliq_core::ResidencyState;
    use parliq_engine::{EngineHandle, ResidentOptions};
    use parliq_macos::audio::ffi::now_ns;
    use parliq_platform::signpost::{self, Name};
    use parliq_platform::{HotkeySource, HudSurface, PressureMonitor};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

    // 10 §2.4: latency signposts under the profile's agent subsystem.
    parliq_macos::signpost::OsSignposter::install(
        parliq_macos::agent::running_profile().signpost_subsystem(),
    );
    // 04 §7.3 rule 1: an inherited background policy would clamp the engine to E-cores.
    let policy = parliq_macos::residency::clear_background_policy();
    tracing::info!(?policy, "process policy at startup");
    // A fresh account has no model yet: the agent still starts (onboarding fetches it,
    // 13 §2.10 step 5) with the catalogue's pinned identity, and each load resolves the
    // registry again until the model is installed (ADR: agent starts without a model).
    let model_id = daily_model(args);
    let installed = installed_model(&model_id)
        .map_err(|e| tracing::warn!(error = %e, "no verified model yet; onboarding offers it"))
        .ok();
    let pinned = parliq_store::models::catalog::get(&model_id)
        .ok_or_else(|| anyhow::anyhow!("model {model_id} isn't in the catalogue"))?;
    // `--warm-dwell-ms` (dev harness) pins the dwell; otherwise `engine.warm_dwell` decides.
    let dwell_override = warm_dwell_override(args);
    let (model, manifest) = match &installed {
        Some(m) => (m.model_ref(), m.manifest_json()),
        None => (
            pinned.model_ref(),
            serde_json::to_value(&pinned).unwrap_or_default(),
        ),
    };
    // e2e `warming-model`: hold every load back so a press lands while it runs.
    #[cfg(feature = "dev-harness")]
    let load_delay = arg_value(args, "--harness-load-delay-ms")
        .and_then(|v| v.parse::<u64>().ok())
        .map(std::time::Duration::from_millis);
    #[cfg(not(feature = "dev-harness"))]
    let load_delay: Option<std::time::Duration> = None;
    // 04 §5.2: Core ML in-process, every other daily adapter in the daily worker; the loader
    // reads the selection at every load, so a switch takes effect at the next press.
    // `engine.daily_model` (13 §2.11 `[use]`, ADR-110) moves it; `--model` pins it.
    let daily_cell = daily_engine::DailyCell::new(Some(model.clone()));
    let (models_home, model_seeds) = models_home(args);
    #[cfg(feature = "dev-harness")]
    let pinned_model = arg_value(args, "--model").is_some();
    #[cfg(not(feature = "dev-harness"))]
    let pinned_model = false;
    if pinned_model {
        tracing::info!(model = %model_id, "--model pins the daily model; settings won't move it");
    }
    let mut daily = daily_engine::DailyEngine::new(
        model_id,
        installed,
        parliq_store::models::Registry::new(&models_home),
        model_seeds,
        daily_cell.clone(),
        pinned_model,
    );
    // Dev A/B (`perf --no-pause-segmentation`): batch models decode whole takes at key-up.
    if cfg!(feature = "dev-harness") && args.iter().any(|a| a == "--no-pause-segmentation") {
        tracing::info!("pause segmentation off (--no-pause-segmentation)");
        daily.set_worker_env("PARLIQ_PAUSE_SEGMENTATION", "off");
    }
    // 04 §7.1: launch into Parked (0 weights); the first press loads while audio queues.
    let loader = daily.loader(
        labs::worker_path(),
        Box::new(move || {
            if let Some(d) = load_delay {
                std::thread::sleep(d);
            }
        }),
    );
    let engine = EngineHandle::spawn_resident(
        loader,
        ResidentOptions {
            queue: 8192,
            dwell: dwell_override.unwrap_or(parliq_engine::Dwell::DEFAULT),
            thread_init: Some(Box::new(parliq_macos::residency::engine_thread_qos)),
        },
    )?;
    #[cfg(feature = "dev-harness")]
    let measured = hud.clone();
    let hud_surface: Arc<dyn HudSurface> = hud;
    let mut tap = parliq_macos::hotkey::TapHotkey::new();
    let (flags_tx, flags_rx) = std::sync::mpsc::channel::<coordinator::TapFlags>();
    let mut coord = coordinator::Coordinator::new(
        engine.clone(),
        hud_surface,
        Box::new(move |f| {
            let _ = flags_tx.send(f);
        }),
        Box::new(MacSink {
            deliverer: parliq_macos::deliver::Deliverer::new()?,
            prepared: std::collections::HashMap::new(),
        }),
        now_ns,
    );
    // Filled once the spool and store exist; Quit (menu or harness) takes it.
    let drain: std::sync::Arc<std::sync::Mutex<Option<Drain>>> = std::sync::Arc::default();
    // Every finished take's timings, after delivery (10 §1.2, `xtask perf physical`).
    match timings::TimingLog::open(
        data_dir().join("timings.jsonl"),
        BUILD_ID,
        Box::new(host_stamp),
    ) {
        Ok(log) => coord.set_timings(log),
        Err(e) => tracing::warn!(error = %e, "timing log unavailable"),
    }
    // The floating editor (M6b) and realtime previews (display only, 05 §6.2).
    if let Some(editor) = editor {
        coord.set_editor(editor);
    }
    let preview_mailbox = coord.mailbox();
    if !engine.observe_preview(Box::new(move |take, update| {
        preview_mailbox.post(coordinator::Event::Preview { take, update });
    })) {
        tracing::warn!("engine preview observer already installed");
    }
    let first_word_mailbox = coord.mailbox();
    if !engine.observe_first_word(Box::new(move |take, at| {
        first_word_mailbox.post(coordinator::Event::FirstWord { take, at });
    })) {
        tracing::warn!("engine first-word observer already installed");
    }
    // "warming model" (13 edge states): the engine is loading at processing time.
    let probe = engine.clone();
    coord.set_model_loading(Box::new(move || {
        probe.residency() == ResidencyState::Loading
    }));
    // Live status for IPC clients (02b `StatusSnapshot`), fed by the coordinator.
    let hub = Arc::new(ipc::Hub::default());
    let instance_id = parliq_core::InstanceId::new().to_string();
    let status = Arc::new(ipc::StatusBoard::new(
        hub.clone(),
        instance_id.clone(),
        parliq_core::SettingsRevision::new(1)?,
    ));
    #[allow(unused_mut)]
    let mut observer: Box<dyn coordinator::Observer> = Box::new(ipc::Tee(
        Box::new(MenuStateObserver),
        Box::new(ipc::StatusObserver(status.clone())),
    ));
    // The Labs bench thread (09 §1): pre-empted by every gesture through the busy edge.
    // A missed pause grace freezes the worker (SIGSTOP) rather than killing it.
    let bench = Arc::new(bench::BenchHost::new(Some(Arc::new(
        parliq_macos::process::Signals,
    ))));
    coord.set_busy_hook(bench.busy_hook());
    // ADR-097: a busy core from key-up until the text goes to delivery keeps the clocks up for
    // the terminal chunk (an idle host otherwise runs it 2–3× slower). Dev bundles take
    // `--no-clock-boost` for A/B runs.
    let no_boost = cfg!(feature = "dev-harness") && args.iter().any(|a| a == "--no-clock-boost");
    if !no_boost {
        match parliq_engine::ClockBoost::spawn(
            RELEASE_BOOST_CAP,
            Some(Box::new(parliq_macos::residency::engine_thread_qos)),
        ) {
            Ok(boost) => {
                coord.set_release_hook(Box::new(
                    move |on| {
                        if on { boost.start() } else { boost.stop() }
                    },
                ))
            }
            Err(e) => tracing::warn!(error = %e, "release clock boost unavailable"),
        }
    } else {
        tracing::info!("release clock boost off (--no-clock-boost)");
    }
    // Extra cleanup user rules from the harness's `--user-rule` (never stored); they ride
    // along with the stored vocabulary below.
    #[allow(unused_mut)]
    let mut user_rules: Vec<parliq_clean::UserRuleSpec> = Vec::new();
    #[cfg(feature = "dev-harness")]
    if let Some(sock) = arg_value(args, "--harness") {
        let d = drain.clone();
        let b = bench.clone();
        let obs = harness::serve(
            std::path::Path::new(&sock),
            coord.mailbox(),
            now_ns,
            Box::new(move || quit_drained(d.clone())),
            Box::new(|extra: &[String]| open_studio_with(extra)),
            Box::new(move |v| match v.get("bench").and_then(|c| c.as_str()) {
                Some("start") => match serde_json::from_value(v.clone()) {
                    Ok(spec) => match b.start(spec) {
                        Ok(()) => serde_json::json!({ "bench": "started" }),
                        Err(e) => serde_json::json!({ "bench": "error", "error": e }),
                    },
                    Err(e) => serde_json::json!({ "bench": "error", "error": e.to_string() }),
                },
                Some("stop") => serde_json::json!({ "bench": "stopped", "summary": b.stop() }),
                _ => serde_json::json!({ "bench": "status", "summary": b.status() }),
            }),
        )?;
        observer = Box::new(ipc::Tee(Box::new(obs), observer));
        harness::install_menu(|m| {
            match m {
                "open" => parliq_macos::agent::open_menu_for_harness(),
                "close" => parliq_macos::agent::close_menu_for_harness(),
                _ => {}
            }
            serde_json::json!({ "line": labs::menu_line() })
        });
        harness::install_hud_stats(
            move || serde_json::json!({ "renderer": measured.renderer(), "presents": measured.presents() }),
        );
        // `--user-rule from=to` (repeatable): fixture user rules for cleanup e2e runs.
        user_rules = args
            .windows(2)
            .filter(|w| w[0] == "--user-rule")
            .filter_map(|w| w[1].split_once('='))
            .zip(1u32..)
            .map(|((from, to), id)| parliq_clean::UserRuleSpec {
                id: parliq_core::UserRuleId(id),
                from: from.to_owned(),
                to: to.to_owned(),
            })
            .collect();
    }
    coord.set_observer(observer);
    // Settings the coordinator doesn't own, applied when it applies a revision.
    let talk_key = tap.talk_key();
    let dwell_engine = engine.clone();
    coord.set_settings_hook(Box::new(move |s| {
        MENU_STYLE.store(
            style_to_u8(s.cleanup.default_style),
            std::sync::atomic::Ordering::Relaxed,
        );
        MENU_EDITOR.store(
            s.output.destination == parliq_core::settings::Destination::Editor,
            std::sync::atomic::Ordering::Relaxed,
        );
        MENU_REALTIME.store(
            s.output.realtime_visible,
            std::sync::atomic::Ordering::Relaxed,
        );
        talk_key.set(s.input.talk_key.key);
        if dwell_override.is_none()
            && let Err(e) = dwell_engine.set_dwell(dwell_of(s.engine.warm_dwell))
        {
            tracing::warn!(error = %e, "engine dwell not applied");
        }
        // `engine.daily_model` (02b, ADR-110): a new choice drops the old engine; the take in
        // flight keeps its model and the next press loads the new one. Returned synchronously
        // so the coordinator updates History's model before the next press (review B15).
        let choice = s.engine.daily_model.as_ref().map(|c| &c.id);
        match daily.switch(&dwell_engine, choice) {
            Ok(switched) => switched,
            Err(e) => {
                tracing::error!(error = %e, "daily model not switched");
                None
            }
        }
    }));
    // Residency changes: the App Nap bracket (04 §7.3 rule 2), the `engine.load` signpost
    // (10 §2.4; id = load count) and the coordinator's observers.
    let engine_mailbox = coord.mailbox();
    let loads = AtomicU64::new(0);
    let last = AtomicU8::new(ResidencyState::Parked as u8);
    engine_observer(&engine, move |state| {
        let t_ns = now_ns();
        parliq_macos::residency::activity_follow(state);
        let was = last.swap(state as u8, Ordering::AcqRel);
        if state == ResidencyState::Loading {
            signpost::begin_at(
                Name::EngineLoad,
                loads.fetch_add(1, Ordering::AcqRel) + 1,
                t_ns,
            );
        } else if was == ResidencyState::Loading as u8 {
            let ok = i64::from(state != ResidencyState::Parked);
            signpost::end_at(Name::EngineLoad, loads.load(Ordering::Acquire), t_ns, ok);
        }
        engine_mailbox.post(coordinator::Event::Engine { state, t_ns });
    });
    let mut pressure = parliq_macos::residency::DispatchPressure::default();
    let pressure_mailbox = coord.mailbox();
    let bench_pressure = bench.pressure_hook();
    pressure.start(Box::new(move |level| {
        bench_pressure(level);
        pressure_mailbox.post(coordinator::Event::Pressure(level));
    }));
    #[cfg(not(feature = "dev-harness"))]
    let _ = args;
    let (h, st) = (hub.clone(), status.clone());
    let (store, lock, report) = match open_store(Box::new(move |rev, kind, ids| {
        h.committed(&st, rev, kind, ids);
    })) {
        Ok((store, report)) => {
            let reader = store
                .reader()
                .map_err(|e| tracing::error!(error = %e, "history reader unavailable"))
                .ok();
            // Review 2026-11-28 B15: attach store before applying persisted settings so a
            // startup daily-model switch registers and updates `coord.model` synchronously.
            let startup_settings = reader.as_ref().map(|r| r.current_settings());
            // 13 §2.8 step 5: the editor's unsent draft reopens (hidden) after a restart.
            if let Some(d) = reader.as_ref().and_then(|r| {
                r.recent_drafts(20)
                    .map_err(|e| tracing::warn!(error = %e, "drafts unreadable"))
                    .ok()?
                    .into_iter()
                    .find(|d| d.reason == "editor" && !d.sent)
            }) {
                tracing::info!(revision = d.head_revision, "editor draft restored");
                coord.restore_editor_draft(d.draft, d.text, d.head_revision);
            }
            coord.set_store(store.handle(), reader, model.clone(), manifest);
            // The current settings revision (02b); defaults stay in force if it can't be read.
            match startup_settings {
                Some(Ok(c)) => {
                    tracing::info!(revision = c.revision.get(), "settings loaded");
                    status.apply(parliq_ipc::StatusDelta {
                        settings_revision: Some(c.revision),
                        ..Default::default()
                    });
                    coord.set_settings(c.revision, Arc::new(c.settings));
                }
                Some(Err(e)) => tracing::error!(error = %e, "settings unreadable; using defaults"),
                None => {}
            }
            (Some(store), Some(lock), Some(report))
        }
        Err(e) => {
            tracing::error!(error = %e, "history unavailable");
            (None, Some(lock), None)
        }
    };
    // The vocabulary (07 §6.2.3, 04 §8.1): the store's current rule revision compiled once,
    // plus the harness's rules. Takes freeze it at key-down; saved edits publish into it.
    let vocabulary = load_vocabulary(args, store.as_ref(), user_rules);
    coord.set_vocabulary(vocabulary.clone());
    // The take spool (03): only with History, since both live under the instance lock.
    let mut spool_writer = None;
    let mut spool_feed = None;
    let mut recovery_job = None;
    let mut retention_job = None;
    if let Some(store) = &store {
        let root = history_dir().join("takes");
        coord.set_spool_root(root.clone());
        // Startup recovery runs on its own thread after dictation is up (03 step 4).
        // It only reads directories of earlier sessions: this session's takes get new ids.
        match (store.reader(), report) {
            (Ok(reader), Some(report)) => {
                // Snapshot earlier sessions' take directories now, before capture can open
                // this session's first take (review 2026-11-28 A1).
                let dirs = parliq_audio::spool::take_dirs(&root).unwrap_or_else(|e| {
                    tracing::error!(error = %e, "recovery: spool listing failed");
                    Vec::new()
                });
                recovery_job = Some(recovery::RecoveryJob {
                    dirs,
                    report,
                    store: store.handle(),
                    reader,
                    engine: coord.engine(),
                    // The startup revision may have switched it (`DailyEngine::switch`).
                    model: daily_cell.get().or_else(|| Some(model.clone())),
                    language: coord.language(),
                    busy: coord.busy_flag(),
                });
            }
            (Err(e), _) => tracing::error!(error = %e, "recovery: no reader; skipped"),
            (_, None) => {}
        }
        // Retention (02b rule 3–5): after recovery, then hourly, yielding to dictation.
        if let Ok(reader) = store.reader() {
            let (spool_root, busy) = (root.clone(), coord.busy_flag());
            retention_job = Some(parliq_store::RetentionJob::new(
                store.handle(),
                reader,
                Box::new(move |key: parliq_store::PurgeKey| {
                    parliq_audio::spool::remove_take(&spool_root, key.take)
                }),
                Box::new(move || busy.load(Ordering::Acquire)),
            ));
        }
        match parliq_audio::spool::SpoolWriter::spawn(
            parliq_audio::spool::SpoolConfig::new(root),
            Box::new(coordinator::SpoolBridge(coord.mailbox())),
        ) {
            Ok((writer, handle, feed)) => {
                coord.set_spool(handle);
                spool_writer = Some(writer);
                spool_feed = Some(feed);
            }
            Err(e) => tracing::error!(error = %e, "spool unavailable"),
        }
    }
    // Settings › Microphone's live meter: idle (no lease, no command) until Studio asks.
    let mic_test = Arc::new(setup::MicTest::default());
    // Active-device disconnect / format-change listener (03): forwards to the capture owner.
    let capture_slot: Arc<std::sync::OnceLock<CaptureHandle>> =
        Arc::new(std::sync::OnceLock::new());
    let dev_slot = capture_slot.clone();
    let capture = CaptureHandle::spawn_with_spool(
        move || {
            parliq_macos::audio::AuhalDriver::with_device_listener(Arc::new(move |ev| {
                if let Some(c) = dev_slot.get() {
                    match ev {
                        parliq_macos::audio::devices::DeviceEvent::Lost(why) => {
                            c.send(parliq_audio::capture::CaptureCmd::DeviceLost(
                                why.to_owned(),
                            ));
                        }
                        parliq_macos::audio::devices::DeviceEvent::Reconfigure(why) => {
                            tracing::info!(
                                why,
                                "input device format changed; scheduling re-prepare"
                            );
                            c.send(parliq_audio::capture::CaptureCmd::RouteChanged);
                        }
                    }
                }
            }))
        },
        CaptureConfig::new(now_ns),
        Box::new(coord.capture_bridge().with_mic_test(mic_test.clone())),
        spool_feed,
    )?;
    let _ = capture_slot.set(capture.clone());
    let route_ctl = capture.clone();
    let route_listener = parliq_macos::audio::devices::AudioRouteListener::start(move || {
        route_ctl.send(parliq_audio::capture::CaptureCmd::RouteChanged);
    });
    let meter_ctl = capture.clone();
    mic_test.set_switch(Box::new(move |on| {
        meter_ctl.send(parliq_audio::capture::CaptureCmd::Meter(on));
    }));
    coord.set_capture(capture);
    coord.set_recovered_indicator(Box::new(parliq_macos::agent::set_recovered));
    let mailbox = coord.mailbox();
    if let Err(e) = tap.start(Box::new(coord.mailbox())) {
        tracing::error!(error = %e, "talk key unavailable");
    }
    // Locked only to start a tap after a late Input Monitoring grant and to set the
    // gesture flags; the event-tap callback never takes it.
    let tap = Arc::new(std::sync::Mutex::new(tap));
    let life_box = coord.mailbox();
    let life_tap = tap.clone();
    let lifecycle = parliq_macos::residency::SystemLifecycleMonitor::start(move |ev| match ev {
        parliq_macos::residency::SystemEvent::Suspend => {
            life_box.post(coordinator::Event::SystemSuspend);
        }
        parliq_macos::residency::SystemEvent::Resume => {
            // Review 2026-11-28 B7: reconcile physical key state after wake/unlock so a key
            // released while locked does not leave HoldReducer stuck in WaitUp.
            if let Ok(t) = life_tap.lock() {
                t.reconcile();
            }
            life_box.post(coordinator::Event::RouteChanged);
        }
    });
    let mut setup = setup_services(&tap, coord.mailbox(), args, daily_cell.clone());
    setup.mic = Some(mic_test);
    // `cargo xtask update`: the coordinator calls the menu's Quit drain at its first idle
    // turn (08 §Install).
    let (quit_box, quit_drain, busy) = (coord.mailbox(), drain.clone(), coord.busy_flag());
    setup.quit_when_idle = Some(Box::new(move || {
        let drain = quit_drain.clone();
        let posted = quit_box.post(coordinator::Event::QuitWhenIdle {
            quit: Box::new(move || quit_drained(drain)),
        });
        if !posted {
            tracing::warn!("quit when idle: coordinator queue full");
        }
        busy.load(std::sync::atomic::Ordering::Acquire)
    }));
    // Studio / CLI IPC (02b): only with History, under the instance lock that makes
    // replacing a stale socket safe.
    if let Some(store) = &store {
        let ops = history_ops::HistoryOps {
            engine: Some(coord.engine()),
            model: daily_cell.clone(),
            others: Some(history_ops::OtherModels {
                registry: parliq_store::models::Registry::new(&models_home),
                worker: labs::worker_path(),
            }),
            busy: coord.busy_flag(),
            vocabulary: vocabulary.clone(),
            spool_root: history_dir().join("takes"),
            leases: store.leases(),
        };
        let retention = retention_job
            .as_ref()
            .map(parliq_store::RetentionJob::waker);
        labs::start(
            store,
            bench.clone(),
            hub.clone(),
            status.clone(),
            &history_dir(),
            &data_dir(),
            BUILD_ID,
        );
        start_ipc(
            store,
            coord.mailbox(),
            IpcParts {
                instance_id,
                status,
                hub,
                ops,
                retention,
                setup,
            },
            args,
        );
    }
    let t = tap.clone();
    // Esc only during a gesture, ⌃⌥V only with an eligible payload (06).
    std::thread::spawn(move || {
        for f in flags_rx {
            if let Ok(t) = t.lock() {
                t.set_gesture_active(f.gesture_active);
                t.set_paste_last_eligible(f.paste_last_eligible);
                t.set_recover_eligible(f.recover_eligible);
            }
        }
    });
    std::thread::Builder::new()
        .name("parliq-coordinator".into())
        .spawn(move || {
            parliq_macos::audio::ffi::set_user_interactive_qos();
            coord.run();
        })?;
    let recovery_thread = recovery_job.and_then(|job| {
        recovery::spawn(job, mailbox.clone())
            .map_err(|e| tracing::error!(error = %e, "recovery thread failed to start"))
            .ok()
    });
    if let Some(job) = retention_job
        && let Err(e) = job.spawn(
            recovery_thread,
            parliq_store::Schedule::default(),
            Some(Box::new(parliq_macos::residency::retention_thread_qos)),
        )
    {
        tracing::error!(error = %e, "retention thread failed to start");
    }
    if let Ok(mut slot) = drain.lock() {
        *slot = Some(Drain {
            mailbox: mailbox.clone(),
            spool: spool_writer,
            store,
        });
    }
    Ok(Agent {
        _tap: tap,
        drain,
        mailbox,
        _pressure: pressure,
        _route_listener: route_listener,
        _lifecycle: lifecycle,
        _lock: lock,
    })
}

/// Dev bundles built with the harness accept `--warm-dwell-ms N` (0 = Keep hot) for
/// residency proofs; it pins the dwell over `engine.warm_dwell`.
#[cfg(target_os = "macos")]
fn warm_dwell_override(args: &[String]) -> Option<parliq_engine::Dwell> {
    #[cfg(feature = "dev-harness")]
    if let Some(ms) = arg_value(args, "--warm-dwell-ms").and_then(|v| v.parse::<u64>().ok()) {
        return Some(match ms {
            0 => parliq_engine::Dwell::KeepHot,
            ms => parliq_engine::Dwell::After(std::time::Duration::from_millis(ms)),
        });
    }
    let _ = args;
    None
}

/// 02b `engine.warm_dwell` → the residency dwell (04 §7.1).
#[cfg(target_os = "macos")]
fn dwell_of(d: parliq_core::settings::WarmDwell) -> parliq_engine::Dwell {
    match d {
        parliq_core::settings::WarmDwell::Ms(ms) => {
            parliq_engine::Dwell::After(std::time::Duration::from_millis(u64::from(ms)))
        }
        parliq_core::settings::WarmDwell::KeepHot => parliq_engine::Dwell::KeepHot,
    }
}

/// What the IPC service gets from the dictation loop's setup.
#[cfg(target_os = "macos")]
struct IpcParts {
    instance_id: String,
    status: std::sync::Arc<ipc::StatusBoard>,
    hub: std::sync::Arc<ipc::Hub>,
    ops: history_ops::HistoryOps,
    retention: Option<parliq_store::RetentionWake>,
    setup: setup::SetupIpc,
}

/// Onboarding's agent side (13 §2.10): live permission probes and requests (the active
/// tap restarts once Input Monitoring is granted), the inputs CoreAudio offers, and the
/// model catalogue with pinned downloads.
#[cfg(target_os = "macos")]
fn setup_services(
    tap: &std::sync::Arc<std::sync::Mutex<parliq_macos::hotkey::TapHotkey>>,
    mailbox: coordinator::Mailbox,
    #[allow(unused_variables)] args: &[String],
    daily_cell: daily_engine::DailyCell,
) -> setup::SetupIpc {
    use parliq_platform::HotkeySource;
    let (probe_tap, retry) = (tap.clone(), tap.clone());
    let board = setup::PermissionBoard::new(
        Box::new(parliq_macos::permissions::MacPermissions),
        Box::new(move || probe_tap.lock().is_ok_and(|t| t.running())),
        std::sync::Arc::new(move || {
            let Ok(mut t) = retry.lock() else { return };
            if t.running() {
                return;
            }
            match t.start(Box::new(mailbox.clone())) {
                Ok(()) => tracing::info!("talk key tap started after a late grant"),
                Err(e) => tracing::warn!(error = %e, "talk key tap still unavailable"),
            }
        }),
    );
    // 08: the identity and results of the last successful probe, for the stale check.
    let board = board.with_record(data_dir().join("permissions-verified.json"));
    // e2e `stale-grant`: these read denied and possibly stale until repaired (a dry run).
    #[cfg(feature = "dev-harness")]
    if let Some(list) = arg_value(args, "--harness-stale-grant") {
        use parliq_ipc::PermissionCapability as P;
        let caps: Vec<P> = list
            .split(',')
            .filter_map(|c| serde_json::from_value(serde_json::Value::from(c.trim())).ok())
            .collect();
        tracing::info!(?caps, "harness: permissions reported stale until repaired");
        board.fake_stale(&caps);
    }
    // e2e `onboarding`: walk the checklist on a machine where every grant is given.
    #[cfg(feature = "dev-harness")]
    if args.iter().any(|a| a == "--harness-permissions-unasked") {
        use parliq_ipc::PermissionCapability as P;
        board.fake_unasked(&[P::Microphone, P::Ax, P::Listen, P::Post]);
        tracing::info!("harness: permissions reported not asked until requested");
    }
    let (models_home, seeds) = models_home(args);
    let models = setup::ModelHost::new(
        parliq_store::models::Registry::new(&models_home),
        daily_cell,
        daily_engine::DAILY_ADAPTERS.to_vec(),
        seeds,
    )
    .with_in_use(Box::new(|_| {
        labs::menu_line().map(|_| "a Labs bench is running; stop it first".to_owned())
    }));
    setup::SetupIpc {
        permissions: Some(std::sync::Arc::new(board)),
        devices: Some(Box::new(input_devices)),
        models: Some(std::sync::Arc::new(models)),
        mic: None,
        app_behind: Some(Box::new(|| {
            parliq_macos::activate::app_behind_parliq().map(|d| (d.bundle_id, d.name))
        })),
        autostart: Some(std::sync::Arc::new(parliq_macos::login_item::LoginItem)),
        quit_when_idle: None,
    }
}

/// 02b `ListInputDevices` from CoreAudio (`selected` is filled from settings by IPC).
#[cfg(target_os = "macos")]
fn input_devices() -> Result<Vec<parliq_ipc::InputDeviceView>, String> {
    use parliq_macos::audio::devices;
    let default = devices::default_input();
    let list = devices::input_devices().map_err(|e| e.to_string())?;
    Ok(list
        .into_iter()
        .map(|d| parliq_ipc::InputDeviceView {
            default: Some(d.id) == default,
            uid: d.uid,
            name: d.name,
            transport: d.transport,
            bluetooth: d.bluetooth,
            input_channels: d.input_channels,
            available: d.alive,
            selected: false,
        })
        .collect())
}

/// 13 §2.10: on launch, Studio opens straight into onboarding while a checklist grant is
/// missing or the daily model isn't installed. Probes off main, after launch work.
#[cfg(target_os = "macos")]
fn onboard_if_needed(ctx: &std::sync::Arc<ipc::Context>, extra: Vec<String>) {
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("parliq-onboarding-check".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let grants = ctx.setup.permissions.as_ref().is_none_or(|p| p.grants_ok());
            let model = ctx.setup.models.as_ref().is_none_or(|m| m.daily_ready());
            tracing::info!(grants, model, "onboarding check");
            if !(grants && model) {
                let mut args = vec!["--tab".to_owned(), "onboarding".to_owned()];
                args.extend(extra);
                open_studio_with(&args);
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "onboarding check didn't start");
    }
}

/// Binds the profile's IPC socket and serves it on its own threads (02b §Studio IPC).
#[cfg(target_os = "macos")]
fn start_ipc(
    store: &parliq_store::Store,
    mailbox: coordinator::Mailbox,
    parts: IpcParts,
    #[allow(unused_variables)] args: &[String],
) {
    let IpcParts {
        instance_id,
        status,
        hub,
        ops,
        retention,
        setup,
    } = parts;
    setup.connect(status.clone());
    let db = store.db_path().to_owned();
    let ctx = std::sync::Arc::new(ipc::Context {
        instance_id,
        store: store.handle(),
        open_reader: Box::new(move || parliq_store::StoreReader::open(&db)),
        status,
        hub,
        // After commit: the coordinator applies it between gestures. Its queue is bounded;
        // this runs on an IPC thread, so a full queue is retried briefly, never dropped
        // silently.
        apply_settings: Box::new(move |revision, settings| {
            for _ in 0..50 {
                let event = coordinator::Event::Settings {
                    revision,
                    settings: settings.clone(),
                };
                if mailbox.post(event) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            tracing::error!(revision = revision.get(), "settings saved but not applied");
        }),
        settings_lock: std::sync::Mutex::new(()),
        ops,
        retention,
        studio_state: std::sync::Mutex::new(None),
        nav_ticket: Default::default(),
        reruns: Default::default(),
        setup,
        rerun_gate: Default::default(),
    });
    let profile = parliq_macos::agent::running_profile();
    let bound = parliq_macos::ipc::socket_path(profile)
        .and_then(|p| parliq_macos::ipc::UnixSocketTransport::bind(&p));
    match bound {
        Ok(t) => {
            tracing::info!(path = %t.path().display(), "ipc listening");
            let _ = IPC.set(ctx.clone());
            #[allow(unused_mut)]
            let mut studio_extra = Vec::new();
            // e2e `onboarding`: the onboarding Studio runs the harness's script.
            #[cfg(feature = "dev-harness")]
            if let Some(script) = arg_value(args, "--harness-onboarding-script") {
                studio_extra.extend(["--harness-script".to_owned(), script]);
            }
            onboard_if_needed(&ctx, studio_extra);
            if let Err(e) = ipc::spawn(t, ctx) {
                tracing::error!(error = %e, "ipc thread failed to start");
            }
        }
        Err(e) => tracing::error!(error = %e, "ipc socket unavailable"),
    }
}

#[cfg(target_os = "macos")]
fn engine_observer(
    engine: &parliq_engine::EngineHandle,
    f: impl Fn(parliq_core::ResidencyState) + Send + Sync + 'static,
) {
    if !engine.observe_residency(Box::new(f)) {
        tracing::warn!("engine residency observer already installed");
    }
}

#[cfg(not(target_os = "macos"))]
fn run(_args: &[String]) -> anyhow::Result<()> {
    let _ = (BUILD_ID, bundled_fonts_dir, arg_value, demo::spawn, LogSink);
    anyhow::bail!("the Parliq agent runs on macOS in v1; Windows and Linux arrive in M7/M8")
}

#[cfg(test)]
mod tests {
    use super::*;

    // review 2026-11-28 B6: acquiring the profile instance lock refuses a second holder
    // until the first holder drops it, preventing a second same-profile agent from capturing
    // and double-pasting.
    #[test]
    fn instance_lock_refuses_second_holder() {
        let dir =
            std::env::temp_dir().join(format!("parliq-lock-test-{}", parliq_core::TakeId::new()));
        let first = try_acquire_instance_lock(&dir)
            .expect("first acquire")
            .expect("first lock held");
        let second = try_acquire_instance_lock(&dir).expect("second acquire");
        assert!(second.is_none(), "second instance must be refused");
        drop(first);
        let third = try_acquire_instance_lock(&dir).expect("third acquire");
        assert!(third.is_some(), "lock available again after drop");
        drop(third);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
