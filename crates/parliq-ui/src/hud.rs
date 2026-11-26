//! The HUD bubble (13 §3.1): a prewarmed Rune overlay behind `HudSurface`.
//!
//! Bubble-level ready states: `arming` is outline only (ash border, no fill, no
//! bars), `listening` is a filled ink bubble with an ember border for 300 ms.
//! The meter ticks at ≤ 20 Hz only while listening, and presents only when a
//! quantised bar height changes. Hidden, it schedules nothing and draws nothing.

use crate::tokens::{self, MONO_11};
use parliq_core::design::{Appearance, hud as dims, motion, roles};
use parliq_platform::{HudPhase, HudSurface, MeterLevel};
use rune::{
    Align, Cx, El, OverlayHandle, OverlayInput, OverlayOptions, OverlaySpec, ScreenEdge, Tx, el,
    row, text,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The first presented `listening` frame per generation (the `ready_cue_us` source).
#[derive(Default)]
struct ReadyCue {
    generation: AtomicU64,
    at: Mutex<Option<Instant>>,
}

pub struct HudState {
    phase: HudPhase,
    generation: u64,
    since: Instant,
    meter: Arc<MeterLevel>,
    history: [f32; dims::BARS],
    head: usize,
    heights: [u8; dims::BARS],
    flash: bool,
    slow_arming: bool,
    shown_secs: u64,
    cue: Arc<ReadyCue>,
    cue_pending: bool,
}

impl HudState {
    fn new(meter: Arc<MeterLevel>, cue: Arc<ReadyCue>) -> Self {
        Self {
            phase: HudPhase::Hidden,
            generation: 0,
            since: Instant::now(),
            meter,
            history: [-120.0; dims::BARS],
            head: 0,
            heights: [dims::BAR_MIN_H as u8; dims::BARS],
            flash: false,
            slow_arming: false,
            shown_secs: 0,
            cue,
            cue_pending: false,
        }
    }

    fn enter(&mut self, phase: HudPhase, generation: u64, tx: &mut Tx) {
        if phase == self.phase && generation == self.generation {
            return;
        }
        // State changes, never animations (13 §3.1.3): snap, and land any running motion,
        // so a reveal can never ease through a filled or ember frame before samples flow.
        tx.instant();
        tx.settle();
        self.phase = phase;
        self.generation = generation;
        self.since = Instant::now();
        self.slow_arming = false;
        self.shown_secs = 0;
        match phase {
            HudPhase::Arming => tx.wake_after(ms(motion::ARMING_SLOW_MS)),
            HudPhase::Listening => {
                self.flash = true;
                self.cue_pending = true;
                self.history = [-120.0; dims::BARS];
                self.heights = [dims::BAR_MIN_H as u8; dims::BARS];
                tx.wake_after(Duration::ZERO);
            }
            _ => self.flash = false,
        }
    }
}

fn ms(v: u32) -> Duration {
    Duration::from_millis(u64::from(v))
}

/// Runs at the start of every frame the overlay draws, and on its own wakes.
/// Returns true only when what the bubble shows changed.
fn poll(s: &mut HudState, _t: f64, tx: &mut Tx) -> bool {
    let elapsed = s.since.elapsed();
    let mut changed = false;
    match s.phase {
        HudPhase::Arming if !s.slow_arming => {
            if elapsed >= ms(motion::ARMING_SLOW_MS) {
                s.slow_arming = true;
                changed = true;
            } else {
                tx.wake_after(ms(motion::ARMING_SLOW_MS) - elapsed);
            }
        }
        HudPhase::Listening => {
            if s.cue_pending {
                // This frame is the first to draw `listening` for this generation.
                // S-UI2 validates it against screen capture (it precedes the present
                // by the encode, about a frame).
                s.cue_pending = false;
                s.cue.generation.store(s.generation, Ordering::Release);
                if let Ok(mut at) = s.cue.at.lock() {
                    *at = Some(Instant::now());
                }
            }
            if s.flash {
                if elapsed >= ms(motion::LISTEN_FLASH_MS) {
                    s.flash = false;
                    changed = true;
                } else {
                    tx.wake_after(ms(motion::LISTEN_FLASH_MS) - elapsed);
                }
            }
            // Meter tick: push the level, re-quantise, present only on change.
            s.history[s.head] = s.meter.load();
            s.head = (s.head + 1) % dims::BARS;
            for i in 0..dims::BARS {
                let h = dims::bar_height(s.history[(s.head + i) % dims::BARS]);
                if h != s.heights[i] {
                    s.heights[i] = h;
                    changed = true;
                }
            }
            let secs = elapsed.as_secs();
            if secs != s.shown_secs {
                s.shown_secs = secs;
                changed = true;
            }
            tx.wake_after(Duration::from_millis(1000 / u64::from(motion::BAR_HZ)));
        }
        _ => {}
    }
    if changed {
        tx.instant();
    }
    changed
}

fn view(s: &HudState, _: &mut Cx<HudState>) -> El {
    let r = roles(Appearance::Hud);
    let (ink, paper, ash, ember) = (
        tokens::color(r.bg),
        tokens::color(r.fg),
        tokens::color(r.muted),
        tokens::color(r.accent),
    );
    // Hidden renders as arming: the prewarmed panel's last frame is an outline, so a
    // reveal never starts from a filled bubble.
    let arming = matches!(s.phase, HudPhase::Arming | HudPhase::Hidden);

    let dot = el().key("ready").size(6.0, 6.0);
    let dot = if arming {
        dot.border(1.0, ash)
    } else {
        dot.fill(ember)
    };

    let status = match s.phase {
        HudPhase::Arming if s.slow_arming => "mic starting…",
        HudPhase::Arming => "…",
        HudPhase::Processing => "finishing",
        HudPhase::Done => "✓ pasted",
        _ => "",
    };

    let mut content = row()
        .key("content")
        .w_full()
        .h_full()
        .center_y()
        .gap(8.0)
        .px(8.0)
        .child(dot);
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
        let timer = format!("{}:{:02}", s.shown_secs / 60, s.shown_secs % 60);
        content = content.child(bars).child(el().grow(1.0)).child(
            text(timer)
                .key("timer")
                .font(MONO_11)
                .color(paper.alpha(0.7)),
        );
    } else {
        content = content
            .child(el().grow(1.0))
            .child(
                text(status)
                    .key("status")
                    .font(MONO_11)
                    .color(if arming { ash } else { paper }),
            )
            .child(el().grow(1.0));
    }

    let bubble = el()
        .key("bubble")
        .size(dims::W, dims::H)
        .pin(Some(0.0), Some(0.0), None, None);
    let bubble = if arming {
        bubble.border(1.0, ash)
    } else {
        let border = if s.flash {
            ember
        } else {
            tokens::color(r.border)
        };
        bubble.fill(ink).border(1.0, border)
    };
    let shadow = el()
        .key("shadow")
        .size(dims::W, dims::H)
        .pin(Some(dims::SHADOW), Some(dims::SHADOW), None, None)
        .fill(tokens::color(r.shadow));

    let mut root = el()
        .key("hud")
        .size(dims::W + dims::SHADOW, dims::H + dims::SHADOW);
    if !arming {
        root = root.child(shadow);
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
}

impl RuneHud {
    /// Registers the prewarmed overlay (13 §3.1.1: bottom centre, 64 pt above the Dock).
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
            .poll(poll);
        let handle = app.overlay(configured, HudState::new(meter.clone(), cue.clone()));
        Self { handle, meter, cue }
    }
}

impl RuneHud {
    /// Frames this overlay has presented since launch (S-UI2 counts presents).
    pub fn presents(&self) -> u64 {
        self.handle.surface_stats().totals.presents
    }
}

impl HudSurface for RuneHud {
    fn set_phase(&self, phase: HudPhase, generation: u64) {
        if phase == HudPhase::Hidden {
            self.handle.hide();
        }
        self.handle
            .update(move |s, tx| s.enter(phase, generation, tx));
        if phase != HudPhase::Hidden {
            self.handle.show();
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
}
