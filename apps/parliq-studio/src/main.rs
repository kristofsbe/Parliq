//! Parliq Studio: a separate Rune process, started on demand by the agent's menu, that
//! quits when its window closes (13 §3.3.1, AGENTS.md · Agent stays light).
//!
//! `parliq-studio --data-dir <profile store dir> [--tab history|vocabulary|labs|settings]`
//!
//! History is read through a read-only store connection and the sealed spool
//! ([`backend::LocalStore`]); mutations and live status go to the agent through
//! [`agent_link::AgentLink`], which IPC fills in (02b). Headless Rune runs (`--snap`,
//! `--script`, `--tree`) work against the same `--data-dir` for checking the UI on desk-1.

mod agent_link;
mod app;
mod audio;
mod backend;
mod present;
mod search;
mod view;

use app::{Studio, Tab};
use backend::{Backend, HistorySource, LocalStore, Unavailable};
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
    let tab = arg("--tab")
        .as_deref()
        .and_then(Tab::parse)
        .unwrap_or(Tab::History);
    let source: Box<dyn HistorySource> = match arg("--data-dir").map(PathBuf::from) {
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
    };
    let export = audio::ExportDir::create()
        .map_err(|e| tracing::warn!(error = %e, "no audio export directory"))
        .ok();
    let export_path = export.as_ref().map(|d| d.path().to_path_buf());
    let headless = std::env::args().any(|a| HEADLESS.contains(&a.as_str()));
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
        poll: Some(|s: &mut Studio, _, tx| s.poll(tx)),
        on_key: Some(|s: &mut Studio, e, tx| s.on_key(e, tx)),
        ..AppSpec::new(
            "Parliq Studio",
            (1100.0, 720.0),
            placeholder_init,
            view::view,
        )
    };
    tracing::info!(?tab, headless, "studio starting");
    // No `keep_running`: closing the window ends the event loop and the process (13 §3.3.1).
    App::new(spec)
        // 13 §3.3.1: a standard title bar (Rune's default draws content under a transparent one).
        .chrome(rune::Chrome {
            full_size_content: false,
            traffic_lights: None,
            drag_regions: false,
        })
        .init(move || Studio::new(tab, backend, Box::new(agent_link::Disconnected), export))
        .on_close(|s: &mut Studio, _| {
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
        Box::new(agent_link::Disconnected),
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
