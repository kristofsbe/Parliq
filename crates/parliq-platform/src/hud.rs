//! Portable HUD logic shared by every `HudSurface` renderer (13 §3.1): the
//! Rune overlay (Windows, Linux) and the Core Animation panel (macOS, ADR-040).
//! Renderers only draw; what the bubble shows and when it changes lives here.

use crate::{DraftWhy, HudOutcome, HudPhase, MeterLevel};
use parliq_core::design::piq::hud as atlas;
use parliq_core::design::sprite::State;
use parliq_core::design::{fonts, hud as dims, motion};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Bar heights in whole points, oldest first.
pub type Heights = [u8; dims::BARS];
pub const MIN_HEIGHTS: Heights = [dims::BAR_MIN_H as u8; dims::BARS];

/// The status copy for a phase (13 §3.1.2). Listening shows bars and a timer instead.
pub fn status_text(phase: HudPhase, slow_arming: bool) -> String {
    match phase {
        HudPhase::Arming if slow_arming => "mic starting…".into(),
        HudPhase::Processing => "finishing".into(),
        HudPhase::Warming => "warming model".into(),
        HudPhase::Outcome {
            kind,
            words,
            onset: true,
            ..
        } if !matches!(
            kind,
            HudOutcome::Cancelled | HudOutcome::CancelledRecoverable
        ) =>
        {
            let glyph = match kind {
                HudOutcome::Pasted => format!("✓ {words} w"),
                HudOutcome::Sent | HudOutcome::SentUnverified => format!("→ {words} w"),
                HudOutcome::Draft(_) | HudOutcome::DraftInEditor(_) => "⌁ draft".into(),
                HudOutcome::InEditor => format!("✎ {words} w"),
                HudOutcome::TooShort
                | HudOutcome::HeardNothing
                | HudOutcome::Error
                | HudOutcome::Cancelled
                | HudOutcome::CancelledRecoverable => String::new(),
            };
            format!("{glyph}   {ONSET_GLYPH} {ONSET_TEXT}")
                .trim_start()
                .to_owned()
        }
        // `done_held` (13 §2.6): after `done` or `sent` only; `start may be cut` wins the slot.
        // The `⌃⌥H` hint joins the line when the popover exists (M4, ADR-056).
        HudPhase::Outcome {
            kind: kind @ (HudOutcome::Pasted | HudOutcome::Sent),
            words,
            held: held @ 1..,
            ..
        } => {
            let glyph = if kind == HudOutcome::Pasted {
                '✓'
            } else {
                '→'
            };
            format!("{glyph} {words} w  ◆ {held} kept as said")
        }
        HudPhase::Outcome { kind, words, .. } => match kind {
            HudOutcome::Pasted => format!("✓ pasted · {words} w"),
            HudOutcome::Sent => format!("→ sent · {words} w"),
            HudOutcome::SentUnverified => "→ sent · couldn't verify · ⌃⌥V".into(),
            // 13 §2.1 edge states & §2.7 step 2: name the reason when known.
            HudOutcome::Draft(DraftWhy::SecureField)
            | HudOutcome::DraftInEditor(DraftWhy::SecureField) => {
                "secure field · kept as draft".into()
            }
            HudOutcome::Draft(DraftWhy::FocusMoved)
            | HudOutcome::DraftInEditor(DraftWhy::FocusMoved) => {
                "focus moved · kept as draft".into()
            }
            HudOutcome::Draft(DraftWhy::AppClosed)
            | HudOutcome::DraftInEditor(DraftWhy::AppClosed) => "app closed · kept as draft".into(),
            HudOutcome::Draft(DraftWhy::Generic) => "⌁ kept as draft · ⌃⌥V".into(),
            // 13 §2.7 step 2: the editor holds it; ⌘↩ sends it.
            HudOutcome::DraftInEditor(DraftWhy::Generic) => "⌁ kept as draft · ⌘↩ insert".into(),
            HudOutcome::InEditor => format!("✎ in editor · {words} w"),
            HudOutcome::TooShort => "too short · discarded".into(),
            HudOutcome::HeardNothing => "heard nothing".into(),
            HudOutcome::Error => "! couldn't transcribe".into(),
            // 13 §2.5: the shortcut shows only when recovery can run (ADR-053).
            HudOutcome::Cancelled => "cancelled".into(),
            HudOutcome::CancelledRecoverable => "cancelled · ⌃⌥Z recover".into(),
        },
        _ => String::new(),
    }
}

/// Colour spans inside a HUD outcome line (13 §2.6 step 2, §2.1 edge states):
/// - `done_held`: `◆` and the count are ember, rest paper;
/// - `onset`: `◆` is ember, `" start may be cut"` is ash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusAccent {
    pub ember: std::ops::Range<usize>,
    pub ash: Option<std::ops::Range<usize>>,
}

pub fn status_accent(phase: HudPhase, status: &str) -> Option<StatusAccent> {
    let start = status.find('◆')?;
    let after_diamond = start + '◆'.len_utf8();
    match phase {
        HudPhase::Outcome { onset: true, .. } => Some(StatusAccent {
            ember: start..after_diamond,
            ash: (after_diamond < status.len()).then_some(after_diamond..status.len()),
        }),
        HudPhase::Outcome {
            kind: HudOutcome::Pasted | HudOutcome::Sent,
            held: 1..,
            ..
        } => {
            // Ember covers `◆ N` (13 §2.6 step 2: "The ◆ and count are ember").
            let rest = &status[after_diamond..];
            let mut end = after_diamond;
            if let Some(after_space) = rest.strip_prefix(' ') {
                let digits = after_space
                    .bytes()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                if digits > 0 {
                    end = after_diamond + 1 + digits;
                }
            }
            Some(StatusAccent {
                ember: start..end,
                ash: None,
            })
        }
        _ => None,
    }
}

/// The ash coverage glyph in its fixed right-edge slot whenever start coverage is partial
/// (13 §3.1.2 marker priority: never displaced by a `◆` item).
pub fn coverage_mark(phase: HudPhase) -> &'static str {
    match phase {
        HudPhase::Outcome { partial: true, .. } => "✂?",
        _ => "",
    }
}

/// Piq's HUD sprite for a phase (13 §3.1.2, §6.3): the state, and whether its frames play
/// (`false`: a still frame, frame 0). No Piq while hidden or `arming` (ADR-038: the empty
/// bubble).
pub fn piq_state(phase: HudPhase) -> Option<(State, bool)> {
    use HudOutcome::*;
    Some(match phase {
        HudPhase::Hidden | HudPhase::Arming => return None,
        HudPhase::Listening => (atlas::LISTENING, true),
        HudPhase::Processing | HudPhase::Warming => (atlas::THINKING, true),
        HudPhase::Outcome { kind, held, .. } => match kind {
            Error => (atlas::ERROR, true),
            Pasted | Sent if held > 0 => (atlas::HELD, true),
            Pasted | Sent | SentUnverified => (atlas::DONE, true),
            // Calm lines: Piq perched, not hopping.
            Draft(_) | TooShort | HeardNothing | Cancelled | DraftInEditor(_) | InEditor
            | CancelledRecoverable => (atlas::DONE, false),
        },
    })
}

/// Piq's `listening` frame from the newest bar (13 §3.1.3: three RMS buckets, < −45 dBFS,
/// < −25, else), so it changes only when the bucket does. Heights are quantised, so the
/// edges sit within a point of the dBFS thresholds.
pub fn piq_bucket(heights: &Heights) -> u32 {
    let newest = heights[dims::BARS - 1];
    if newest < dims::bar_height(-45.0) {
        0
    } else if newest < dims::bar_height(-25.0) {
        1
    } else {
        2
    }
}

/// Width of a HUD line in Departure Mono 11 (every glyph, the Parliq Glyphs fallback
/// included, is drawn on its advance, ADR-052).
pub fn line_width(text: &str) -> f32 {
    text.chars().count() as f32 * 11.0 * fonts::MONO_ADVANCE_EM
}

/// Whether Piq shows beside this phase's line. Text beats the mascot: an outcome line that
/// doesn't fit between Piq and the right edge (and the `✂?` slot) hides Piq rather than
/// clipping words or markers. `listening` always has room (bars and timer are fixed).
pub fn piq_shows(phase: HudPhase, status: &str, mark: &str) -> bool {
    if piq_state(phase).is_none() {
        return false;
    }
    if phase == HudPhase::Listening {
        return true;
    }
    let slot = if mark.is_empty() {
        0.0
    } else {
        dims::MARK_SLOT
    };
    line_width(status) <= dims::W - dims::STATUS_X_PIQ - dims::PAD - slot
}

/// How long an outcome line stays before the bubble fades (13 §2.5 and edge states).
pub fn outcome_hold(phase: HudPhase) -> Duration {
    match phase {
        HudPhase::Outcome {
            kind: HudOutcome::TooShort,
            ..
        } => ms(600),
        HudPhase::Outcome {
            kind: HudOutcome::Cancelled | HudOutcome::CancelledRecoverable,
            ..
        } => ms(2_000),
        // 13 §3.1.2: "couldn't verify" holds 1.5 s; draft holds 3 s.
        HudPhase::Outcome {
            kind: HudOutcome::SentUnverified,
            ..
        } => ms(1_500),
        // 13 §2.7 step 2 & §3.1.2: `draft` (in editor or Paste Last) holds 3 s.
        HudPhase::Outcome {
            kind: HudOutcome::Draft(_) | HudOutcome::DraftInEditor(_),
            ..
        } => ms(3_000),
        HudPhase::Outcome {
            kind: HudOutcome::Error,
            ..
        }
        | HudPhase::Outcome { onset: true, .. } => ms(4_000),
        HudPhase::Outcome {
            kind: HudOutcome::Pasted | HudOutcome::Sent,
            held: 1..,
            ..
        } => ms(4_000),
        _ => ms(900),
    }
}

/// The in-take onset warning's glyph (ember, in the ready dot's place) and text.
pub const ONSET_GLYPH: &str = "◆";
pub const ONSET_TEXT: &str = "start may be cut";

/// How long the in-take `start may be cut` warning shows (13: 2 s).
pub const ONSET_WARNING: Duration = Duration::from_secs(2);

/// The in-take onset warning (13 §2.1 edge states): an ember `◆` replaces the ready dot and
/// the status reads `start may be cut` for [`ONSET_WARNING`], only while that take's bubble
/// is `listening`. Renderers keep one and ask [`OnsetWarning::active`] when they draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OnsetWarning {
    shown: Option<(u64, Instant)>,
}

impl OnsetWarning {
    /// Onset evidence for `generation` arrived at `now`. Repeats don't extend it.
    pub fn start(&mut self, generation: u64, now: Instant) {
        if self.shown.is_none_or(|(g, _)| g != generation) {
            self.shown = Some((generation, now));
        }
    }

    /// Whether the warning shows for this bubble state at `now`.
    pub fn active(&self, phase: HudPhase, generation: u64, now: Instant) -> bool {
        phase == HudPhase::Listening
            && self
                .shown
                .is_some_and(|(g, at)| g == generation && now.duration_since(at) < ONSET_WARNING)
    }

    /// When the warning for `generation` ends, if it is still showing at `now`.
    pub fn remaining(&self, generation: u64, now: Instant) -> Option<Duration> {
        let (g, at) = self.shown?;
        let left = ONSET_WARNING.checked_sub(now.duration_since(at))?;
        (g == generation && !left.is_zero()).then_some(left)
    }
}

/// Every string the HUD can draw, for `xtask assets --check-glyphs` (13 §5.6): each phase
/// and outcome with and without its markers, the timer's digits and the onset warning.
pub fn glyph_inventory() -> Vec<String> {
    use HudOutcome::*;
    let mut out = vec![
        ONSET_GLYPH.to_owned(),
        ONSET_TEXT.to_owned(),
        timer_text(0),
        timer_text(3_599),
        (0..10).map(|d| d.to_string()).collect(),
    ];
    for phase in [
        HudPhase::Hidden,
        HudPhase::Arming,
        HudPhase::Listening,
        HudPhase::Processing,
        HudPhase::Warming,
    ] {
        out.push(status_text(phase, false));
        out.push(status_text(phase, true));
    }
    for kind in [
        Pasted,
        Sent,
        SentUnverified,
        Draft(DraftWhy::Generic),
        Draft(DraftWhy::SecureField),
        Draft(DraftWhy::FocusMoved),
        Draft(DraftWhy::AppClosed),
        DraftInEditor(DraftWhy::Generic),
        DraftInEditor(DraftWhy::SecureField),
        InEditor,
        TooShort,
        HeardNothing,
        Error,
        Cancelled,
        CancelledRecoverable,
    ] {
        for (partial, onset) in [(false, false), (true, false), (false, true), (true, true)] {
            for held in [0, 3] {
                let phase = HudPhase::Outcome {
                    kind,
                    words: 132,
                    partial,
                    onset,
                    held,
                };
                out.push(status_text(phase, false));
                out.push(coverage_mark(phase).to_owned());
            }
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// The listening timer, `m:ss`.
pub fn timer_text(secs: u64) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

pub fn ms(v: u32) -> Duration {
    Duration::from_millis(u64::from(v))
}

/// When the one-shot timer of a phase fires: the slow-arming copy after
/// `ARMING_SLOW_MS`, the end of the ember border flash after `LISTEN_FLASH_MS`.
pub fn phase_timer(phase: HudPhase) -> Option<Duration> {
    match phase {
        HudPhase::Arming => Some(ms(motion::ARMING_SLOW_MS)),
        HudPhase::Listening => Some(ms(motion::LISTEN_FLASH_MS)),
        _ => None,
    }
}

struct TickerCtl {
    listening: AtomicBool,
    generation: AtomicU64,
}

/// The meter thread: parked unless listening; then ticks at `BAR_HZ`, keeps the
/// 15-slot level history and calls `on_change(generation, heights, secs)` only
/// when a quantised bar or the shown second changes. Silence costs a wake per
/// tick and nothing else.
pub struct MeterTicker {
    ctl: Arc<TickerCtl>,
    thread: std::thread::Thread,
}

impl MeterTicker {
    pub fn spawn<F>(level: Arc<MeterLevel>, on_change: F) -> std::io::Result<Self>
    where
        F: Fn(u64, Heights, u64) + Send + 'static,
    {
        let ctl = Arc::new(TickerCtl {
            listening: AtomicBool::new(false),
            generation: AtomicU64::new(0),
        });
        let c = ctl.clone();
        let join = std::thread::Builder::new()
            .name("parliq-hud-meter".into())
            .spawn(move || run(&level, &c, &on_change))?;
        Ok(Self {
            ctl,
            thread: join.thread().clone(),
        })
    }

    /// Follows the HUD phase: ticking only while `Listening`.
    pub fn set(&self, phase: HudPhase, generation: u64) {
        let listening = phase == HudPhase::Listening;
        self.ctl.generation.store(generation, Ordering::Release);
        self.ctl.listening.store(listening, Ordering::Release);
        if listening {
            self.thread.unpark();
        }
    }
}

fn run(level: &MeterLevel, ctl: &TickerCtl, on_change: &dyn Fn(u64, Heights, u64)) {
    let tick = Duration::from_millis(1000 / u64::from(motion::BAR_HZ));
    loop {
        if !ctl.listening.load(Ordering::Acquire) {
            std::thread::park();
            continue;
        }
        let generation = ctl.generation.load(Ordering::Acquire);
        let start = Instant::now();
        let mut history = [-120.0f32; dims::BARS];
        let (mut head, mut shown, mut secs) = (0usize, MIN_HEIGHTS, 0u64);
        while ctl.listening.load(Ordering::Acquire)
            && ctl.generation.load(Ordering::Acquire) == generation
        {
            std::thread::sleep(tick);
            history[head] = level.load();
            head = (head + 1) % dims::BARS;
            let mut heights = MIN_HEIGHTS;
            for (i, h) in heights.iter_mut().enumerate() {
                *h = dims::bar_height(history[(head + i) % dims::BARS]);
            }
            let now_secs = start.elapsed().as_secs();
            if heights != shown || now_secs != secs {
                (shown, secs) = (heights, now_secs);
                on_change(generation, heights, now_secs);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 13 §2.1 edge states and §2.5 (ADR-053): `warming model` while the model
    // loads, `cancelled` offering ⌃⌥Z only when the take is recoverable, and the in-take
    // onset warning only on that take's `listening` bubble, for 2 s.
    #[test]
    fn warming_cancel_and_onset_copy() {
        assert_eq!(status_text(HudPhase::Warming, false), "warming model");
        let cancelled = HudPhase::Outcome {
            kind: HudOutcome::Cancelled,
            words: 0,
            partial: true,
            onset: true,
            held: 0,
        };
        assert_eq!(status_text(cancelled, false), "cancelled");
        assert_eq!(outcome_hold(cancelled), ms(2_000));
        let recoverable = HudPhase::Outcome {
            kind: HudOutcome::CancelledRecoverable,
            words: 0,
            partial: false,
            onset: false,
            held: 0,
        };
        assert_eq!(status_text(recoverable, false), "cancelled · ⌃⌥Z recover");
        assert_eq!(outcome_hold(recoverable), ms(2_000));

        let t0 = Instant::now();
        let mut w = OnsetWarning::default();
        w.start(7, t0);
        w.start(7, t0 + ms(1_500)); // a repeat doesn't extend it
        for (phase, generation, at, want) in [
            (HudPhase::Listening, 7, ms(0), true),
            (HudPhase::Listening, 7, ms(1_999), true),
            (HudPhase::Listening, 7, ms(2_000), false),
            (HudPhase::Listening, 8, ms(10), false),
            (HudPhase::Processing, 7, ms(10), false),
        ] {
            assert_eq!(
                w.active(phase, generation, t0 + at),
                want,
                "{phase:?} {generation} {at:?}"
            );
        }
        assert_eq!(w.remaining(7, t0 + ms(500)), Some(ms(1_500)));
        assert_eq!(w.remaining(7, t0 + ms(2_000)), None);
    }

    // Protects 13 §3.1.2/§6.3 as built: no Piq on the empty `arming` bubble (ADR-038),
    // `held` only after done or sent, and Piq gives way to an outcome line that would not
    // fit beside it (the line and its markers are never clipped for the mascot).
    #[test]
    fn piq_states_and_fit() {
        let with = |kind, held, onset, partial| {
            let phase = HudPhase::Outcome {
                kind,
                words: 132,
                partial,
                onset,
                held,
            };
            let status = status_text(phase, false);
            let shows = piq_shows(phase, &status, coverage_mark(phase));
            (piq_state(phase).map(|(s, _)| s.name), shows)
        };
        assert_eq!(piq_state(HudPhase::Arming), None);
        assert!(piq_shows(HudPhase::Listening, "", ""));
        for (got, want) in [
            (
                with(HudOutcome::Pasted, 0, false, false),
                (Some("done"), true),
            ),
            (
                with(HudOutcome::Pasted, 2, false, false),
                (Some("held"), true),
            ),
            (
                with(HudOutcome::Pasted, 2, false, true),
                (Some("held"), false),
            ),
            (
                with(HudOutcome::Pasted, 0, true, false),
                (Some("done"), false),
            ),
            (
                with(HudOutcome::Draft(DraftWhy::Generic), 2, false, false),
                (Some("done"), true),
            ),
            (
                with(HudOutcome::Error, 0, false, false),
                (Some("error"), true),
            ),
        ] {
            assert_eq!(got, want);
        }
        let quiet = [dims::BAR_MIN_H as u8; dims::BARS];
        let mut loud = quiet;
        loud[dims::BARS - 1] = dims::bar_height(-10.0);
        assert_eq!((piq_bucket(&quiet), piq_bucket(&loud)), (0, 2));
    }

    fn out(kind: HudOutcome, onset: bool, held: u8) -> HudPhase {
        HudPhase::Outcome {
            kind,
            words: 12,
            partial: false,
            onset,
            held,
        }
    }

    // Protects 13 §3.1.2 marker priority (R2c) and §2.6 `done_held`: one `◆` item,
    // `start may be cut` › `◆ N kept as said`, held only after done or sent, shown 4 s.
    #[test]
    fn held_badge_priority() {
        for (phase, text, hold) in [
            (
                out(HudOutcome::Pasted, false, 2),
                "✓ 12 w  ◆ 2 kept as said",
                4_000,
            ),
            (
                out(HudOutcome::Sent, false, 1),
                "→ 12 w  ◆ 1 kept as said",
                4_000,
            ),
            (
                out(HudOutcome::Pasted, true, 2),
                "✓ 12 w   ◆ start may be cut",
                4_000,
            ),
            // review 2026-11-28 B8: Draft holds 3 s and SentUnverified holds 1.5 s (13 §3.1.2).
            (
                out(HudOutcome::Draft(DraftWhy::Generic), false, 2),
                "⌁ kept as draft · ⌃⌥V",
                3_000,
            ),
            (
                out(HudOutcome::SentUnverified, false, 0),
                "→ sent · couldn't verify · ⌃⌥V",
                1_500,
            ),
            // 13 §2.7 step 2 (M6b): the editor holds the draft, 3 s.
            (
                out(HudOutcome::DraftInEditor(DraftWhy::Generic), false, 0),
                "⌁ kept as draft · ⌘↩ insert",
                3_000,
            ),
            // screen review 2026-11-28 #4: draft HUD names the reason when known (13 §2.1, §2.7).
            (
                out(HudOutcome::DraftInEditor(DraftWhy::SecureField), false, 0),
                "secure field · kept as draft",
                3_000,
            ),
            (
                out(HudOutcome::Draft(DraftWhy::FocusMoved), false, 0),
                "focus moved · kept as draft",
                3_000,
            ),
            (
                out(HudOutcome::DraftInEditor(DraftWhy::AppClosed), false, 0),
                "app closed · kept as draft",
                3_000,
            ),
            (
                out(HudOutcome::InEditor, false, 0),
                "✎ in editor · 12 w",
                900,
            ),
            (out(HudOutcome::Pasted, false, 0), "✓ pasted · 12 w", 900),
        ] {
            assert_eq!(status_text(phase, false), text);
            assert_eq!(outcome_hold(phase), ms(hold), "{text}");
        }
    }

    // screen review 2026-11-28 #4: HUD `◆` (and count in `kept as said`, `◆` + ash tail
    // in `start may be cut`) gets ember accent spans, and draft reasons fit inside the bubble
    // alongside the `✂?` partial-coverage slot.
    #[test]
    fn hud_accent_spans_and_draft_reason_fit() {
        let held = out(HudOutcome::Pasted, false, 12);
        let s = status_text(held, false);
        let acc = status_accent(held, &s).expect("held accent");
        assert_eq!(&s[acc.ember], "◆ 12");
        assert_eq!(acc.ash, None);

        let onset = out(HudOutcome::Pasted, true, 0);
        let s = status_text(onset, false);
        let acc = status_accent(onset, &s).expect("onset accent");
        assert_eq!(&s[acc.ember], "◆");
        assert_eq!(acc.ash.map(|r| &s[r]), Some(" start may be cut"));

        let max_with_mark = dims::W - 2.0 * dims::PAD - dims::MARK_SLOT;
        for why in [
            DraftWhy::SecureField,
            DraftWhy::FocusMoved,
            DraftWhy::AppClosed,
        ] {
            let line = status_text(out(HudOutcome::DraftInEditor(why), false, 0), false);
            assert!(
                line_width(&line) <= max_with_mark,
                "{line:?} width {} > {max_with_mark}",
                line_width(&line)
            );
        }
    }

    // review 2026-11-28 B19: glyph_inventory must cover editor and recoverable-cancel outcomes.
    #[test]
    fn glyph_inventory_covers_editor_and_cancel_outcomes() {
        let joined: String = glyph_inventory().join("\n");
        for want in ["⌘", "↩", "✎", "⌥", "cancelled · ⌃⌥Z recover"] {
            assert!(joined.contains(want), "glyph_inventory missing {want:?}");
        }
    }
}
