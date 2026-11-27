//! Parliq Studio: a separate Rune process, started on demand by the agent's menu, that
//! quits when its window closes (13 §3.3.1, AGENTS.md · Agent stays light).
//!
//! `parliq-studio --data-dir <profile store dir> [--socket <agent socket>]
//!                [--tab history|vocabulary|labs|settings|onboarding]`
//!
//! With `--socket` (the agent passes it), History, audio, mutations, live status and tab
//! switches go through the agent (02b §Studio IPC: [`backend::IpcHistory`],
//! [`agent_link::IpcAgent`]). Without an agent that answers, Studio reads the store
//! read-only ([`backend::LocalStore`]) and mutations say they need the agent. Headless
//! Rune runs (`--snap`, `--script`, `--tree`) read `--data-dir` directly, for checking
//! the UI on desk-1.

mod agent_link;
mod app;
mod audio;
mod backend;
#[cfg(feature = "dev-harness")]
mod harness;
mod ipc_client;
mod labs;
mod labs_link;
mod labs_present;
mod onboarding;
mod onboarding_view;
mod polly;
mod present;
mod search;
mod settings;
mod settings_view;
#[cfg(feature = "dev-harness")]
mod setup_harness;
mod setup_link;
mod view;
mod vocab;
mod vocab_import;
mod vocab_view;

use agent_link::{AgentLink, Disconnected, IpcAgent};
use app::{Studio, Tab};
use backend::{Backend, HistorySource, IpcHistory, LocalStore, Unavailable};
use parliq_core::design::fonts;
use rune::{App, AppSpec};
use std::path::PathBuf;

/// Rune's headless tooling flags: serve History inline so the virtual clock sees it.
const HEADLESS: &[&str] = &[
    "--snap", "--script", "--tree", "--frames", "--video", "--strip",
];

fn main() -> anyhow::Result<()> {
    rune::prewarm_gpu();
    init_logging();
    let extra = rune::extra_args();
    let arg = |flag: &str| {
        extra
            .iter()
            .position(|a| a == flag)
            .and_then(|i| extra.get(i + 1))
            .cloned()
    };
    let given_tab = arg("--tab").as_deref().and_then(Tab::parse);
    polly::set_data_dir(arg("--data-dir").map(PathBuf::from));
    // 13 §2.10: the agent opens Studio straight into onboarding (`--tab onboarding`).
    let onboarding = arg("--tab").as_deref() == Some("onboarding");
    #[cfg(feature = "dev-harness")]
    let harness_script = arg("--harness-script");
    let tab = given_tab.unwrap_or(Tab::History);
    let headless = std::env::args().any(|a| HEADLESS.contains(&a.as_str()));
    // The agent, when it answers: History through it, mutations to it.
    let agent = match arg("--socket").filter(|_| !headless) {
        Some(path) => match ipc_client::Client::connect(
            std::path::Path::new(&path),
            std::time::Duration::from_secs(2),
        )
        .and_then(|c| IpcAgent::start(c.clone()).map(|a| (c, a)))
        {
            Ok(pair) => {
                tracing::info!("connected to the agent");
                Some(pair)
            }
            Err(e) => {
                tracing::warn!(error = %e, "agent unavailable; History read-only");
                None
            }
        },
        None => None,
    };
    let local = |dir: Option<PathBuf>| -> Box<dyn HistorySource> {
        match dir {
            Some(dir) => match LocalStore::open(&dir) {
                Ok(s) => Box::new(s),
                Err(e) => {
                    tracing::warn!(dir = %dir.display(), error = %e, "History unavailable");
                    Box::new(Unavailable(format!("History unavailable: {e}")))
                }
            },
            None => Box::new(Unavailable(
                "no History: open Studio from Parliq's menu".into(),
            )),
        }
    };
    // Labs: the agent's bench over IPC, else stored runs read-only (13 §3.3.5).
    let labs_source: (Box<dyn labs_link::LabsSource>, bool) = match (&agent, arg("--data-dir")) {
        (Some((client, _)), _) => (Box::new(labs_link::IpcLabs(client.clone())), true),
        (None, Some(dir)) => {
            match parliq_store::StoreReader::open_read_only(std::path::Path::new(&dir)) {
                Ok(r) => (Box::new(labs_link::LocalLabs(r)), false),
                Err(e) => (
                    Box::new(labs_link::NoLabs(format!("History unavailable: {e}"))),
                    false,
                ),
            }
        }
        (None, None) => (
            Box::new(labs_link::NoLabs(
                "no History: open Studio from Parliq's menu".into(),
            )),
            false,
        ),
    };
    let (source, link): (Box<dyn HistorySource>, Box<dyn AgentLink>) = match agent {
        Some((client, agent)) => (Box::new(IpcHistory(client)), Box::new(agent)),
        None => (
            local(arg("--data-dir").map(PathBuf::from)),
            Box::new(Disconnected),
        ),
    };
    let export = audio::ExportDir::create()
        .map_err(|e| tracing::warn!(error = %e, "no audio export directory"))
        .ok();
    let export_path = export.as_ref().map(|d| d.path().to_path_buf());
    let backend = if headless {
        Backend::inline(source, export_path)
    } else {
        Backend::thread(source, export_path)
    };

    let spec = AppSpec {
        min_size: Some((980.0, 640.0)),
        fonts: parliq_ui::agent::load_fonts(fonts_dir().as_deref()),
        families: (fonts::SANS, fonts::MONO_STACK),
        setup: Some(|s: &mut Studio, waker| s.set_waker(waker)),
        poll: Some(|s: &mut Studio, t, tx| {
            s.clock = t;
            s.poll(tx)
        }),
        on_key: Some(|s: &mut Studio, e, tx| s.on_key(e, tx)),
        ..AppSpec::new(
            "Parliq Studio",
            (1100.0, 720.0),
            placeholder_init,
            view::view,
        )
    };
    let data_dir = arg("--data-dir").map(PathBuf::from);
    tracing::info!(?tab, headless, "studio starting");
    // No `keep_running`: closing the window ends the event loop and the process (13 §3.3.1).
    App::new(spec)
        // 13 §3.3.1: a standard title bar (Rune's default draws content under a transparent one).
        .chrome(rune::Chrome {
            full_size_content: false,
            traffic_lights: None,
            drag_regions: false,
        })
        .init(move || {
            let mut s = Studio::new(tab, backend, link, export);
            let (src, connected) = labs_source;
            s.labs = labs::Labs::new(if headless {
                labs_link::LabsLink::inline(src, connected)
            } else {
                labs_link::LabsLink::thread(src, connected)
            });
            s.vocab.connect(s.link.client(), data_dir.as_deref());
            if let Some(saved) = s.link.saved_state() {
                s.restore(saved, given_tab.is_some() || onboarding);
            }
            if onboarding {
                tracing::info!("onboarding shown");
                s.onboarding = Some(Default::default());
            }
            #[cfg(feature = "dev-harness")]
            {
                s.harness = harness_script.as_deref().and_then(harness::Script::load);
            }
            s
        })
        .on_close(|s: &mut Studio, _| {
            // 13 §3.3.1: the agent keeps tab, selection and query for the next launch.
            let state = s.ui_state();
            s.link.save_state(state);
            // Remove the WAV export views now; the process is about to exit.
            s.export = None;
        })
        .try_run()
        .map_err(|e| anyhow::anyhow!("event loop failed to start: {e}"))?;
    tracing::info!("studio window closed; exiting");
    Ok(())
}

/// `AppSpec` needs an `fn` init; `App::init` replaces it with the real one.
fn placeholder_init() -> Studio {
    Studio::new(
        Tab::History,
        Backend::inline(Box::new(Unavailable("not initialised".into())), None),
        Box::new(Disconnected),
        None,
    )
}

/// `Contents/Resources/Fonts` in Studio's own bundle (08: fonts per bundle); in an
/// unbundled debug build, the repository's `assets/fonts`.
fn fonts_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bundled = exe.parent()?.parent()?.join("Resources/Fonts");
    if bundled.is_dir() {
        return Some(bundled);
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    (cfg!(debug_assertions) && dev.is_dir()).then_some(dev)
}

/// One reporting stack: `~/Library/Logs/<outer bundle name>/studio.log` when bundled (beside
/// the agent's log), stderr otherwise. `RUST_LOG` overrides `info`.
fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let file = std::env::current_exe().ok().and_then(|exe| {
        let outer = exe
            .ancestors()
            .filter(|p| p.extension().is_some_and(|e| e == "app"))
            .last()?;
        let name = outer.file_stem()?.to_owned();
        let dir = PathBuf::from(std::env::var_os("HOME")?)
            .join("Library/Logs")
            .join(name);
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("studio.log"))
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
