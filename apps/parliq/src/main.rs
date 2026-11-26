//! Parliq resident agent: composition root.
//!
//! Executables choose platform implementations here (02 · Portability rule);
//! this is the only place outside platform crates where the target OS is named.

// Used by the macOS agent today; the Linux and Windows agents arrive in M7/M8.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod coordinator;
mod demo;
#[cfg(all(feature = "dev-harness", target_os = "macos"))]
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
        // Keep the tap, store and instance lock alive for the life of the process.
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
        tracing::info!(gesture = gesture.0, draft_only, %text, "final text (no delivery)");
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

    fn deliver(
        &mut self,
        gesture: parliq_core::GestureId,
        text: String,
        draft_only: bool,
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
        // Paste Last and other explicit actions freeze the target now.
        let prepared = prepared.unwrap_or_else(|| self.deliverer.prepare(gesture));
        self.deliverer
            .deliver(prepared, text, move |receipt, facts| {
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
            });
    }
}

/// What must outlive the dictation loop's setup.
#[cfg(target_os = "macos")]
struct Agent {
    _tap: std::sync::Arc<parliq_macos::hotkey::TapHotkey>,
    _pressure: parliq_macos::residency::DispatchPressure,
    _spool: Option<parliq_audio::spool::SpoolWriter>,
    _store: Option<parliq_store::Store>,
    _lock: Option<std::fs::File>,
}

/// The model's registry identity until the registry (04 §6) exists: the slug of the
/// adapter and the SHA-256 of its pinned file list in `s1-files.sha256` (the S1 fetch).
#[cfg(target_os = "macos")]
fn model_ref(
    models: &std::path::Path,
) -> anyhow::Result<(parliq_store::ModelRef, serde_json::Value)> {
    use sha2::Digest;
    let list = models
        .parent()
        .map(|p| p.join("s1-files.sha256"))
        .unwrap_or_default();
    let text = std::fs::read_to_string(&list).unwrap_or_default();
    let pinned: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("nemotron-en/"))
        .collect();
    let digest: [u8; 32] = sha2::Sha256::digest(pinned.join("\n").as_bytes()).into();
    let model = parliq_store::ModelRef {
        id: parliq_core::ModelId::new("nemotron-en-v2-1120ms")?,
        sha256: parliq_core::Sha256(digest),
    };
    let manifest = serde_json::json!({
        "adapter": parliq_coreml::nemotron::ADAPTER_ID,
        "upstream": "nvidia/nemotron-speech-streaming-en-0.6b",
        "lead_in_ms": 160,
        "pinned_files": pinned.len(),
        "source": list,
    });
    Ok((model, manifest))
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

/// Opens History under the profile's instance lock (02b). Another running agent holds
/// the lock; then this one runs without History rather than sharing the database.
#[cfg(target_os = "macos")]
fn open_store() -> anyhow::Result<Option<(parliq_store::Store, std::fs::File)>> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir)?;
    let lock = std::fs::File::create(dir.join("agent.lock"))?;
    if lock.try_lock().is_err() {
        tracing::error!(dir = %dir.display(), "another agent holds the instance lock; History is off");
        return Ok(None);
    }
    let (store, report) = parliq_store::Store::open(
        &dir,
        parliq_store::StoreOptions {
            events: Some(Box::new(|e| {
                if let parliq_store::StoreEvent::Failed { kind, error, .. } = e {
                    tracing::error!(kind, %error, "history write failed");
                }
            })),
            ..parliq_store::StoreOptions::default()
        },
    )?;
    tracing::info!(
        db = %store.db_path().display(),
        recovered = report.takes.len(),
        "history open"
    );
    Ok(Some((store, lock)))
}

/// The M1 dictation loop: talk-key tap → coordinator → AUHAL capture → Nemotron engine.
#[cfg(target_os = "macos")]
fn start_dictation(
    args: &[String],
    hud: std::sync::Arc<dyn sui2::MeasuredHud>,
) -> anyhow::Result<Agent> {
    use parliq_audio::capture::{CaptureConfig, CaptureHandle};
    use parliq_core::ResidencyState;
    use parliq_engine::{EngineHandle, Loader, ResidentOptions, SpeechEngine};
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
    let models = models_dir();
    let (model, manifest) = model_ref(&models)?;
    // 04 §7.1: launch into Parked (0 weights); the first press loads while audio queues.
    let loader: Loader = Box::new(move || {
        let e = parliq_coreml::nemotron::NemotronEngine::load(&models, 160)?;
        e.prewarm()?;
        tracing::info!("engine ready");
        Ok(std::rc::Rc::new(e) as std::rc::Rc<dyn SpeechEngine>)
    });
    let engine = EngineHandle::spawn_resident(
        loader,
        ResidentOptions {
            queue: 8192,
            dwell: warm_dwell(args),
            thread_init: Some(Box::new(parliq_macos::residency::engine_thread_qos)),
            after_unload: Some(Box::new(parliq_macos::residency::relieve_malloc)),
        },
    )?;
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
    #[cfg(feature = "dev-harness")]
    if let Some(sock) = arg_value(args, "--harness") {
        let obs = harness::serve(std::path::Path::new(&sock), coord.mailbox(), now_ns)?;
        coord.set_observer(Box::new(obs));
    }
    // Residency changes: the App Nap bracket (04 §7.3 rule 2), the `engine.load` signpost
    // (10 §2.4; id = load count) and the coordinator's observers.
    let mailbox = coord.mailbox();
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
        mailbox.post(coordinator::Event::Engine { state, t_ns });
    });
    let mut pressure = parliq_macos::residency::DispatchPressure::default();
    let mailbox = coord.mailbox();
    pressure.start(Box::new(move |level| {
        mailbox.post(coordinator::Event::Pressure(level));
    }));
    let (store, lock) = match open_store() {
        Ok(Some((store, lock))) => {
            let reader = store
                .reader()
                .map_err(|e| tracing::error!(error = %e, "history reader unavailable"))
                .ok();
            coord.set_store(store.handle(), reader, model, manifest);
            (Some(store), Some(lock))
        }
        Ok(None) => (None, None),
        Err(e) => {
            tracing::error!(error = %e, "history unavailable");
            (None, None)
        }
    };
    // The take spool (03): only with History, since both live under the instance lock.
    let mut spool_writer = None;
    let mut spool_feed = None;
    if store.is_some() {
        let root = data_dir().join("takes");
        match parliq_audio::spool::scan(&root) {
            Ok(found) if !found.is_empty() => {
                tracing::info!(takes = found.len(), "spool: takes found at startup")
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "spool scan failed"),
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
    let capture = CaptureHandle::spawn_with_spool(
        parliq_macos::audio::AuhalDriver::new,
        CaptureConfig::new(now_ns),
        Box::new(coord.capture_bridge()),
        spool_feed,
    )?;
    coord.set_capture(capture);
    if let Err(e) = tap.start(Box::new(coord.mailbox())) {
        tracing::error!(error = %e, "talk key unavailable");
    }
    let tap = Arc::new(tap);
    let t = tap.clone();
    // Esc only during a gesture, ⌃⌥V only with an eligible payload (06).
    std::thread::spawn(move || {
        for f in flags_rx {
            t.set_gesture_active(f.gesture_active);
            t.set_paste_last_eligible(f.paste_last_eligible);
        }
    });
    std::thread::Builder::new()
        .name("parliq-coordinator".into())
        .spawn(move || {
            parliq_macos::audio::ffi::set_user_interactive_qos();
            coord.run();
        })?;
    Ok(Agent {
        _tap: tap,
        _pressure: pressure,
        _spool: spool_writer,
        _store: store,
        _lock: lock,
    })
}

/// The warm dwell (04 §7.1): 3 min until settings land (02b `warm_dwell`). Dev bundles
/// built with the harness accept `--warm-dwell-ms N` (0 = Keep hot) for residency proofs.
#[cfg(target_os = "macos")]
fn warm_dwell(args: &[String]) -> parliq_engine::Dwell {
    #[cfg(feature = "dev-harness")]
    if let Some(ms) = arg_value(args, "--warm-dwell-ms").and_then(|v| v.parse::<u64>().ok()) {
        return match ms {
            0 => parliq_engine::Dwell::KeepHot,
            ms => parliq_engine::Dwell::After(std::time::Duration::from_millis(ms)),
        };
    }
    let _ = args;
    parliq_engine::Dwell::DEFAULT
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
