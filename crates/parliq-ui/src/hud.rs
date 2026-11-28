//! The HUD bubble (13 §3.1): a prewarmed Rune overlay behind `HudSurface`.
//!
//! Bubble-level ready states: `arming` is an empty ink bubble with a dashed paper
//! border (no dot, no bars, no shadow; `mic starting…` after 400 ms), `listening`
//! is the solid bubble with its shadow, ember dot, bars and an ember border for
//! 300 ms.
//!
//! Cost model (S-UI2):
//! - The panel is shown once and stays ordered in; `hidden` is an empty,
//!   transparent view. A shown overlay with nothing changing draws nothing, and
//!   this avoids the ~255 ms first-present delay measured on mini-m4 when a
//!   prewarmed panel is ordered back in (it waits out an occluded state).
//! - The meter runs on its own parked thread, only while listening, at ≤ 20 Hz,
//!   and sends an update only when a quantised bar height or the shown second
//!   changes. Silence builds no frames at all.
//! - A compositor stamps the first drawn `listening` frame per generation: the
//!   `ready_cue_us` source.
//! - Onset evidence during the take swaps the ready dot for an ember `◆` and the timer
//!   for `start may be cut` for 2 s (`parliq_platform::hud::OnsetWarning`, as on macOS).

use crate::tokens::{self, MONO_11};
use parliq_core::design::{Appearance, hud as dims, roles};
use parliq_platform::hud::{
    Heights, MIN_HEIGHTS, MeterTicker, ONSET_GLYPH, ONSET_TEXT, ONSET_WARNING, OnsetWarning,
    coverage_mark, phase_timer, status_accent, status_text, timer_text,
};
use parliq_platform::{HudPhase, HudSurface, MeterLevel};
use rune::compose::{Compositor, Frame};
use rune::{
    Align, Cx, El, OverlayHandle, OverlayInput, OverlayOptions, OverlaySpec, ScreenEdge, Span, Tx,
    el, rich, row, text,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The first drawn `listening` frame per generation.
#[derive(Default)]
struct ReadyCue {
    generation: AtomicU64,
    at: Mutex<Option<Instant>>,
}

pub struct HudState {
    phase: HudPhase,
    generation: u64,
    since: Instant,
    heights: Heights,
    shown_secs: u64,
    flash: bool,
    slow_arming: bool,
    cue_pending: bool,
    cue: Arc<ReadyCue>,
    /// Onset evidence during the take (13 §2.1 edge states), shared with the CA HUD.
    onset: OnsetWarning,
    /// The warning is in the drawn view; `poll` clears it when it expires.
    onset_drawn: bool,
}

impl HudState {
    fn new(cue: Arc<ReadyCue>) -> Self {
        Self {
            phase: HudPhase::Hidden,
            generation: 0,
            since: Instant::now(),
            heights: MIN_HEIGHTS,
            shown_secs: 0,
            flash: false,
            slow_arming: false,
            cue_pending: false,
            cue,
            onset: OnsetWarning::default(),
            onset_drawn: false,
        }
    }

    fn enter(&mut self, phase: HudPhase, generation: u64, tx: &mut Tx) -> bool {
        if phase == self.phase && generation == self.generation {
            return false;
        }
        // State changes, never animations (13 §3.1.3): snap and land running motion,
        // so nothing eases through a filled or ember frame before samples flow.
        tx.instant();
        tx.settle();
        self.phase = phase;
        self.generation = generation;
        self.since = Instant::now();
        self.slow_arming = false;
        self.shown_secs = 0;
        self.heights = MIN_HEIGHTS;
        self.flash = phase == HudPhase::Listening;
        self.cue_pending = phase == HudPhase::Listening;
        self.onset_drawn = false;
        if let Some(due) = phase_timer(phase) {
            tx.wake_after(due);
        }
        true
    }
}

/// One-shot timers only: the slow-arming copy, the end of the ember flash and the end of
/// the onset warning.
fn poll(s: &mut HudState, _t: f64, tx: &mut Tx) -> bool {
    let mut redraw = false;
    if s.onset_drawn {
        match s.onset.remaining(s.generation, Instant::now()) {
            Some(left) => tx.wake_after(left),
            None => {
                s.onset_drawn = false;
                tx.instant();
                redraw = true;
            }
        }
    }
    phase_poll(s, tx) || redraw
}

fn phase_poll(s: &mut HudState, tx: &mut Tx) -> bool {
    let elapsed = s.since.elapsed();
    let flag = match s.phase {
        HudPhase::Arming if !s.slow_arming => &mut s.slow_arming,
        HudPhase::Listening if s.flash => &mut s.flash,
        _ => return false,
    };
    let Some(due) = phase_timer(s.phase) else {
        return false;
    };
    if elapsed < due {
        tx.wake_after(due - elapsed);
        return false;
    }
    // slow_arming turns on; flash turns off.
    *flag = !*flag;
    tx.instant();
    true
}

/// Draws Rune's frame as usual and stamps the first one that shows `listening`.
struct CueStamp;

impl Compositor<HudState> for CueStamp {
    fn render(&mut self, f: &mut Frame<'_, HudState>) {
        f.draw_ui();
        f.rt.update_if(|s, _| {
            if s.cue_pending && s.phase == HudPhase::Listening {
                s.cue_pending = false;
                if let Ok(mut at) = s.cue.at.lock() {
                    *at = Some(Instant::now());
                }
                s.cue.generation.store(s.generation, Ordering::Release);
            }
            false
        });
    }

    fn draws_own(&self) -> bool {
        false
    }
}

fn view(s: &HudState, _: &mut Cx<HudState>) -> El {
    let root = el()
        .key("hud")
        .size(dims::W + dims::SHADOW, dims::H + dims::SHADOW);
    if s.phase == HudPhase::Hidden {
        return root; // transparent: nothing to see, nothing to present
    }
    let r = roles(Appearance::Hud);
    let (ink, paper, ash, ember) = (
        tokens::color(r.bg),
        tokens::color(r.fg),
        tokens::color(r.muted),
        tokens::color(r.accent),
    );
    let arming = s.phase == HudPhase::Arming;

    let status = status_text(s.phase, s.slow_arming);

    let mut content = row()
        .key("content")
        .w_full()
        .h_full()
        .center_y()
        .gap(8.0)
        .px(8.0);
    let warning = s.phase == HudPhase::Listening && s.onset_drawn;
    if warning {
        // Onset evidence: an ember `◆` in the ready dot's place (13 §3.1.3).
        content = content.child(text(ONSET_GLYPH).key("onset").font(MONO_11).color(ember));
    } else if s.phase == HudPhase::Listening {
        // Ember means "the mic is live": nothing shows it before real samples arrive.
        content = content.child(el().key("ready").size(6.0, 6.0).fill(ember));
    }
    if s.phase == HudPhase::Listening {
        let mut bars = row()
            .key("bars")
            .gap(dims::BAR_GAP)
            .center_y()
            .h(dims::BAR_MAX_H);
        for (i, h) in s.heights.iter().enumerate() {
            bars = bars.child(
                el().key(BAR_KEYS[i])
                    .size(dims::BAR_W, f32::from(*h))
                    .fill(paper),
            );
        }
        content = content.child(bars).child(el().grow(1.0));
        content = if warning {
            // `start may be cut` takes the timer's place for 2 s.
            content.child(text(ONSET_TEXT).key("warn").font(MONO_11).color(paper))
        } else {
            content.child(
                text(timer_text(s.shown_secs))
                    .key("timer")
                    .font(MONO_11)
                    .color(paper.alpha(0.7)),
            )
        };
    } else {
        let status_el = match status_accent(s.phase, &status) {
            Some(acc) => {
                let mut spans = vec![Span::new(acc.ember.start, acc.ember.end).color(ember)];
                if let Some(a) = acc.ash {
                    spans.push(Span::new(a.start, a.end).color(ash));
                }
                rich(status, spans).key("status").font(MONO_11).color(paper)
            }
            None => {
                text(status)
                    .key("status")
                    .font(MONO_11)
                    .color(if arming { ash } else { paper })
            }
        };
        content = content
            .child(el().grow(1.0))
            .child(status_el)
            .child(el().grow(1.0));
        let mark = coverage_mark(s.phase);
        if !mark.is_empty() {
            content = content.child(text(mark).key("coverage").font(MONO_11).color(ash));
        }
    }

    let bubble = el()
        .key("bubble")
        .size(dims::W, dims::H)
        .pin(Some(0.0), Some(0.0), None, None);
    let bubble = if arming {
        // Filled so it reads on a bright wallpaper; dashed and empty so it never
        // looks like `listening` (solid, ember, live bars).
        bubble
            .fill(ink)
            .border(1.0, paper.alpha(dims::ARMING_BORDER_ALPHA))
            .border_dash(dims::ARMING_DASH, dims::ARMING_DASH)
    } else {
        let border = if s.flash {
            ember
        } else {
            tokens::color(r.border)
        };
        bubble.fill(ink).border(1.0, border)
    };
    let mut root = root;
    if !arming {
        root = root.child(
            el().key("shadow")
                .size(dims::W, dims::H)
                .pin(Some(dims::SHADOW), Some(dims::SHADOW), None, None)
                .fill(tokens::color(r.shadow)),
        );
    }
    root.child(bubble.child(content))
}

const BAR_KEYS: [&str; dims::BARS] = [
    "b0", "b1", "b2", "b3", "b4", "b5", "b6", "b7", "b8", "b9", "b10", "b11", "b12", "b13", "b14",
];

/// The Rune HUD, registered on the agent's app before `try_run`.
#[derive(Clone)]
pub struct RuneHud {
    handle: OverlayHandle<HudState>,
    meter: Arc<MeterLevel>,
    cue: Arc<ReadyCue>,
    ticker: Arc<Option<MeterTicker>>,
}

impl RuneHud {
    /// Registers the prewarmed overlay (13 §3.1.1: bottom centre, 64 pt above the
    /// Dock) and shows it once, empty. It is never ordered out again.
    pub fn install<S: 'static>(app: &mut rune::App<S>) -> Self {
        let meter = Arc::new(MeterLevel::default());
        let cue = Arc::new(ReadyCue::default());
        let spec = OverlaySpec {
            edge: ScreenEdge::Bottom,
            margin: dims::DOCK_GAP,
            align: Align::Center,
            ..OverlaySpec::new(
                "Parliq HUD",
                (dims::W + dims::SHADOW, dims::H + dims::SHADOW),
                view,
            )
        };
        let configured = spec
            .options(OverlayOptions {
                prewarm: true,
                input: OverlayInput::None,
                ..Default::default()
            })
            .poll(poll)
            .compositor(CueStamp);
        let handle = app.overlay(configured, HudState::new(cue.clone()));
        handle.show();
        let h = handle.clone();
        let ticker = MeterTicker::spawn(meter.clone(), move |generation, heights, secs| {
            h.update_if(move |s, tx| {
                if s.phase != HudPhase::Listening || s.generation != generation {
                    return false; // stale tick for an older take
                }
                s.heights = heights;
                s.shown_secs = secs;
                tx.instant();
                true
            });
        })
        .map_err(|error| tracing::error!(%error, "HUD meter thread did not start"))
        .ok();
        Self {
            handle,
            meter,
            cue,
            ticker: Arc::new(ticker),
        }
    }

    /// Frames this overlay has presented since launch (S-UI2 counts presents).
    pub fn presents(&self) -> u64 {
        self.handle.surface_stats().totals.presents
    }

    /// Rune's one-line surface summary (redraws, presents, pacing, wakes).
    pub fn surface_summary(&self) -> String {
        self.handle.surface_stats().summary()
    }
}

impl HudSurface for RuneHud {
    fn set_phase(&self, phase: HudPhase, generation: u64) {
        self.handle
            .update_if(move |s, tx| s.enter(phase, generation, tx));
        if let Some(ticker) = self.ticker.as_ref() {
            ticker.set(phase, generation);
        }
    }

    fn meter(&self) -> Arc<MeterLevel> {
        self.meter.clone()
    }

    fn listening_presented(&self, generation: u64) -> Option<Instant> {
        if self.cue.generation.load(Ordering::Acquire) != generation {
            return None;
        }
        self.cue.at.lock().ok().and_then(|at| *at)
    }

    fn onset_warning(&self, generation: u64) {
        self.handle.update_if(move |s, tx| {
            if s.phase != HudPhase::Listening || s.generation != generation || s.onset_drawn {
                return false;
            }
            s.onset.start(generation, Instant::now());
            s.onset_drawn = true;
            tx.instant();
            tx.wake_after(ONSET_WARNING);
            true
        });
    }
}
