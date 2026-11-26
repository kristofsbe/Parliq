//! The agent's windowless Rune app (02 · Process and thread ownership): Rune
//! (winit) owns the main thread; overlays (the Rune HUD on Windows and Linux, and
//! as a comparison build on macOS, ADR-040) are registered before `try_run`.

use parliq_core::design::fonts;
use rune::{App, AppSpec, Cx, El, el};
use std::path::Path;

/// The agent's own (window-less) state. Surfaces carry theirs in their overlays.
pub struct AgentUi;

fn init() -> AgentUi {
    AgentUi
}

fn view(_: &AgentUi, _: &mut Cx<AgentUi>) -> El {
    el()
}

/// Reads the packaged fonts once at launch (the agent and Studio, each from its own bundle). Rune takes `'static` bytes, so they
/// are leaked deliberately: two files, alive for the whole process anyway.
pub fn load_fonts(dir: Option<&Path>) -> &'static [&'static [u8]] {
    let Some(dir) = dir else { return &[] };
    let loaded: Vec<&'static [u8]> = fonts::FILES
        .iter()
        .filter_map(|name| match std::fs::read(dir.join(name)) {
            Ok(bytes) => Some(&*Box::leak(bytes.into_boxed_slice())),
            Err(error) => {
                tracing::warn!(%error, name, "font missing from bundle");
                None
            }
        })
        .collect();
    Box::leak(loaded.into_boxed_slice())
}

/// Builds the windowless accessory app. Register overlays (`RuneHud::install`)
/// on it before `try_run`.
pub fn build(fonts_dir: Option<&Path>) -> App<AgentUi> {
    let spec = AppSpec {
        fonts: load_fonts(fonts_dir),
        families: (fonts::SANS, fonts::MONO),
        ..AppSpec::new("Parliq", (1.0, 1.0), init, view)
    };
    App::new(spec).windowless().accessory()
}
