//! The "Polly" easter egg (13 §7.1): type `polly` into History search and press ⏎. Piq flies
//! across the window at 6 fps with a 2-colour dithered trail that fades over 4 frames,
//! then the content area flips for 6 s into an ASCII Squawk Report. Any key or click
//! dismisses it.
//!
//! Hard rule (13 §7): it never changes pasted or History text or any timing, and it lives
//! in Studio only. The report's numbers come from one read-only SQL query on a short-lived
//! thread (`parliq_store::StoreReader::squawk`), never leave the machine, and are shown
//! settled: nothing scrambles. Reduce Motion skips the flight (13 §5.8).

use crate::app::Studio;
use parliq_core::design::piq::studio as atlas;
use parliq_core::design::sprite::{CELL, State};
use parliq_core::design::{Appearance, dither, roles};
use parliq_store::{SquawkReport, StoreReader};
use parliq_ui::tokens::{MONO_11, color};
use rune::{Color, El, Pixels, col, el, row, text};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

/// What the search box must hold when ⏎ is pressed.
pub const TRIGGER: &str = "polly";
/// 13 §5.8: Piq's HUD-like flight runs at 6 fps.
const FPS: u64 = 6;
/// Flight steps across the content area (2 s at 6 fps).
const FLIGHT_STEPS: u64 = 12;
const FLIGHT_MS: u64 = FLIGHT_STEPS * 1000 / FPS;
/// How long the Squawk Report stays (13 §7.1: 6 s).
const REPORT_MS: u64 = 6_000;
/// Studio scale: 1 art px = 4 pt; texels are 2 per pt (Retina), so 8 per art px.
const ART_PT: f32 = 4.0;
const TEXELS_PER_ART: u32 = 8;
/// One trail segment, and the dither cell (1 dither px = 2 device px, 13 §5.7).
const TRAIL_W: f32 = 24.0;
const TRAIL_H: f32 = 12.0;
/// The trail behind Piq, newest first: 75 %, 50 %, 25 %, then gone (4 frames).
const TRAIL_LEVELS: [u32; 3] = [75, 50, 25];

static DATA_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// The agent's store directory (`--data-dir`), for the report's read-only query.
pub fn set_data_dir(dir: Option<PathBuf>) {
    let _ = DATA_DIR.set(dir);
}

/// Whether ⏎ in History search with this text starts the egg.
pub fn triggered(query: &str) -> bool {
    query.trim().eq_ignore_ascii_case(TRIGGER)
}

pub struct Polly {
    /// Rune's clock when ⏎ started it, in seconds.
    started: f64,
    /// Where the egg is, as of the latest `tick`.
    stage: Stage,
    rx: Option<Receiver<Result<SquawkReport, String>>>,
    report: Option<Result<SquawkReport, String>>,
    /// The last step drawn, so `poll` redraws only when the picture changes.
    shown: Option<Stage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Flight step `0..FLIGHT_STEPS`.
    Flight(u64),
    Report,
    Done,
}

impl Polly {
    pub fn start(now: f64) -> Self {
        let (tx, rx) = mpsc::channel();
        let dir = DATA_DIR.get().cloned().flatten();
        let spawned = std::thread::Builder::new()
            .name("studio-polly".into())
            .spawn(move || {
                let r = match dir {
                    Some(d) => StoreReader::open_read_only(&d)
                        .and_then(|r| r.squawk())
                        .map_err(|e| e.to_string()),
                    None => Err("no History".into()),
                };
                let _ = tx.send(r);
            });
        tracing::info!(ok = spawned.is_ok(), "polly");
        Self {
            started: now,
            stage: Stage::Flight(0),
            rx: spawned.is_ok().then_some(rx),
            report: (spawned.is_err()).then(|| Err("no History".into())),
            shown: None,
        }
    }

    fn stage_at(&self, now: f64) -> Stage {
        let ms = ((now - self.started).max(0.0) * 1000.0) as u64;
        if ms < FLIGHT_MS {
            Stage::Flight(ms * FPS / 1000)
        } else if ms < FLIGHT_MS + REPORT_MS {
            Stage::Report
        } else {
            Stage::Done
        }
    }

    /// What to draw: Reduce Motion shows the report in the flight's place (13 §5.8).
    pub fn stage(&self, reduced_motion: bool) -> Stage {
        match self.stage {
            Stage::Flight(_) if reduced_motion => Stage::Report,
            s => s,
        }
    }

    pub fn report(&self) -> Option<&Result<SquawkReport, String>> {
        self.report.as_ref()
    }

    /// From `Studio::poll`: picks up the report, schedules the next frame, and says whether
    /// anything on screen changed. `false` once the egg is over.
    pub fn tick(&mut self, now: f64, tx: &mut rune::Tx) -> (bool, bool) {
        let mut changed = false;
        if let Some(rx) = &self.rx
            && let Ok(r) = rx.try_recv()
        {
            match &r {
                Ok(q) => tracing::info!(
                    takes = q.takes,
                    words = q.words,
                    kept_as_said = q.kept_as_said,
                    nots = q.nots_protected,
                    fastest_ms = ?q.fastest_ms,
                    "squawk report"
                ),
                Err(e) => tracing::warn!(error = %e, "squawk report unavailable"),
            }
            self.report = Some(r);
            self.rx = None;
            changed = true;
        }
        // Reduce Motion is a view decision; poll steps at 6 fps either way, which costs a
        // few wakes for 8 s and nothing after.
        let stage = self.stage_at(now);
        self.stage = stage;
        if self.shown != Some(stage) {
            self.shown = Some(stage);
            changed = true;
        }
        if stage == Stage::Done {
            return (changed, false);
        }
        tx.wake_after(Duration::from_millis(1000 / FPS));
        (changed, true)
    }
}

/// The History content with the egg over it, or the content alone.
pub fn over(s: &Studio, content: El, dark: bool, reduced_motion: bool) -> El {
    let Some(p) = &s.polly else {
        return content;
    };
    let r = roles(if dark {
        Appearance::Dark
    } else {
        Appearance::Light
    });
    let (fg, muted, bg, border) = (color(r.fg), color(r.muted), color(r.bg), color(r.rule));
    match p.stage(reduced_motion) {
        Stage::Flight(step) => el()
            .key("polly")
            .grow(1.0)
            .h_full()
            .min_h(0.0)
            .child(content.pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)))
            .child(flight(step, dark, bg, border).pin(Some(0.0), Some(96.0), Some(0.0), None))
            .on_press(|s: &mut Studio| s.polly = None),
        Stage::Report | Stage::Done => {
            report_view(p.report(), fg, muted, bg).on_press(|s: &mut Studio| s.polly = None)
        }
    }
}

/// Piq at fraction `step / (FLIGHT_STEPS - 1)` of the width, the dithered trail behind it,
/// on a crisp `bg`-filled runway lane so the sprite never collides with list rows underneath
/// (screen review 2026-11-28 #12).
fn flight(step: u64, dark: bool, bg: Color, border: Color) -> El {
    let sprites = sprites();
    let t = step as f32 / (FLIGHT_STEPS - 1) as f32;
    // A one-pixel bob with the wing beat.
    let bob = if step.is_multiple_of(2) { 0.0 } else { ART_PT };
    let trail = if dark {
        &sprites.trail_dark
    } else {
        &sprites.trail_light
    };
    let size = CELL as f32 * ART_PT;
    let mut r = row()
        .key("polly-flight")
        .w_full()
        .h(size + ART_PT + 16.0)
        .py(8.0)
        .fill(bg)
        .border_sides([1.0, 0.0, 1.0, 0.0], border);
    r = r.child(el().key("polly-before").grow(t.max(0.0001)));
    // Oldest (faintest) first, so the densest segment sits right behind Piq; the first
    // steps show only as much trail as Piq has flown.
    let segments = (step as usize).min(TRAIL_LEVELS.len());
    for (i, px) in trail.iter().enumerate().take(segments).rev() {
        r = r.child(
            el().key(TRAIL_KEYS[i])
                .size(TRAIL_W, TRAIL_H)
                .mt(size / 2.0)
                .pixels(px),
        );
    }
    if let Some(i) = fly_frame_index(step, sprites.fly.len()) {
        let frame = &sprites.fly[i];
        r = r.child(el().key("polly-piq").size(size, size).mt(bob).pixels(frame));
    }
    r.child(el().key("polly-after").grow((1.0 - t).max(0.0001)))
}

fn fly_frame_index(step: u64, frames: usize) -> Option<usize> {
    (frames > 0).then(|| (step % frames as u64) as usize)
}

const TRAIL_KEYS: [&str; 3] = ["polly-trail-0", "polly-trail-1", "polly-trail-2"];

/// The ASCII Squawk Report (13 §7.1), centred in the content area.
fn report_view(
    report: Option<&Result<SquawkReport, String>>,
    fg: Color,
    muted: Color,
    bg: Color,
) -> El {
    let lines = match report {
        Some(Ok(r)) => report_lines(r),
        Some(Err(e)) => box_lines(&[("squawk", "…".into())], Some(e)),
        None => box_lines(&[("counting", "…".into())], None),
    };
    let last = lines.len().saturating_sub(1);
    let mut c = col().key("squawk").gap(0.0);
    for (i, l) in lines.into_iter().enumerate() {
        // The frame in muted, the numbers and labels in fg.
        let ink = if i == 0 || i == last { muted } else { fg };
        c = c.child(
            text(l)
                .key(LINE_KEYS[i.min(LINE_KEYS.len() - 1)])
                .font(MONO_11)
                .color(ink)
                .single_line(),
        );
    }
    col()
        .key("polly-report")
        .grow(1.0)
        .h_full()
        .fill(bg)
        .center()
        .role("dialog")
        .label("Squawk Report")
        .child(c)
}

const LINE_KEYS: [&str; 10] = [
    "sq-0", "sq-1", "sq-2", "sq-3", "sq-4", "sq-5", "sq-6", "sq-7", "sq-8", "sq-9",
];

/// Box inner width in characters (Departure Mono: every glyph one advance).
const INNER: usize = 42;

/// `48 213`: thousands grouped by a space, as 13 §7.1 shows.
fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

pub fn report_lines(r: &SquawkReport) -> Vec<String> {
    let ms = |v: Option<u64>| v.map_or("—".to_owned(), |v| format!("{} ms", grouped(v)));
    let name = r.most_mangled.as_ref().map_or("—".to_owned(), |(n, c)| {
        let n: String = n.chars().take(INNER - 30).collect();
        format!("{n} ×{}", grouped(*c))
    });
    box_lines(
        &[
            ("words you've said to me", grouped(r.words)),
            ("most-mangled name", name),
            ("\"not\"s i protected", grouped(r.nots_protected)),
            ("edits i kept as said", grouped(r.kept_as_said)),
            ("fastest key-up→transcript", ms(r.fastest_ms)),
            ("median key-up→transcript", ms(r.median_ms)),
        ],
        None,
    )
}

fn box_lines(rows: &[(&str, String)], error: Option<&str>) -> Vec<String> {
    let title = "─ SQUAWK REPORT ";
    let mut out = vec![format!(
        "┌{title}{}┐",
        "─".repeat(INNER - title.chars().count())
    )];
    for (label, value) in rows {
        let pad = INNER.saturating_sub(2 + label.chars().count() + value.chars().count());
        out.push(format!("│ {label}{}{value} │", " ".repeat(pad)));
    }
    if let Some(e) = error {
        let e: String = e.chars().take(INNER - 2).collect();
        let pad = INNER - 2 - e.chars().count();
        out.push(format!("│ {e}{} │", " ".repeat(pad)));
    }
    let sig = "— piq, parakeet";
    out.push(format!(
        "│{}{sig} │",
        " ".repeat(INNER - 1 - sig.chars().count())
    ));
    out.push(format!("└{}┘", "─".repeat(INNER)));
    out
}

struct Sprites {
    fly: Vec<Pixels>,
    egg: Vec<Pixels>,
    trail_light: Vec<Pixels>,
    trail_dark: Vec<Pixels>,
}

/// Piq's `egg` frame (`0..4`: whole, hairline crack, wider crack, hatched) pre-scaled to
/// integer texels per art px (13 §2.10 step 5, screen review 2026-11-28 #18).
pub fn egg_sprite(step: usize) -> Option<&'static Pixels> {
    let egg = &sprites().egg;
    if egg.is_empty() {
        None
    } else {
        egg.get(step.min(egg.len() - 1))
    }
}

/// Piq's `fly` and `egg` frames cut from the Studio atlas and pre-scaled to whole texels
/// per art px (Rune samples bilinearly; 13 §1.3 wants integer pre-scaled sprites), and the
/// trail's dither segments in each appearance's fg. Built once, on first use.
fn sprites() -> &'static Sprites {
    static S: OnceLock<Sprites> = OnceLock::new();
    S.get_or_init(|| {
        let decoded = decode_atlas();
        let cut = |state: State| -> Vec<Pixels> {
            decoded
                .as_ref()
                .map(|(w, rgba)| {
                    (0..state.frames)
                        .map(|i| frame(rgba, *w, state, i))
                        .collect()
                })
                .unwrap_or_default()
        };
        let fly = cut(atlas::FLY);
        let egg = cut(atlas::EGG);
        let trail = |a: Appearance| {
            TRAIL_LEVELS
                .iter()
                .map(|&level| trail_segment(level, roles(a).fg.0))
                .collect()
        };
        Sprites {
            fly,
            egg,
            trail_light: trail(Appearance::Light),
            trail_dark: trail(Appearance::Dark),
        }
    })
}

fn decode_atlas() -> Option<(u32, Vec<u8>)> {
    let decoder = png::Decoder::new(std::io::Cursor::new(atlas::ATLAS.png));
    let mut reader = decoder
        .read_info()
        .map_err(|e| tracing::warn!(error = %e, "Piq atlas unreadable"))
        .ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    (info.color_type == png::ColorType::Rgba && info.bit_depth == png::BitDepth::Eight)
        .then(|| (info.width, buf[..info.buffer_size()].to_vec()))
}

/// Frame `i` of `state`, each art px a `TEXELS_PER_ART` square.
fn frame(rgba: &[u8], atlas_w: u32, state: State, i: u32) -> Pixels {
    let k = TEXELS_PER_ART;
    let side = CELL * k;
    let mut out = vec![0u8; (side * side * 4) as usize];
    for y in 0..side {
        for x in 0..side {
            let (ax, ay) = (i * CELL + x / k, state.row * CELL + y / k);
            let src = ((ay * atlas_w + ax) * 4) as usize;
            let dst = ((y * side + x) * 4) as usize;
            if let (Some(s), Some(d)) = (rgba.get(src..src + 4), out.get_mut(dst..dst + 4)) {
                d.copy_from_slice(s);
            }
        }
    }
    let p = Pixels::new();
    p.set(side, side, out);
    p
}

/// A trail segment at `level` % Bayer coverage (13 §5.7: two colours, fg on transparent,
/// 1 dither px = 2 texels).
fn trail_segment(level: u32, fg: parliq_core::design::Rgb) -> Pixels {
    let (w, h) = ((TRAIL_W * 2.0) as u32, (TRAIL_H * 2.0) as u32);
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            if dither::on((x / 2) as usize, (y / 2) as usize, level) {
                let i = ((y * w + x) * 4) as usize;
                out[i..i + 4].copy_from_slice(&[fg.0, fg.1, fg.2, 255]);
            }
        }
    }
    let p = Pixels::new();
    p.set(w, h, out);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 13 §7.1: the Squawk Report box keeps its shape whatever the numbers (every
    // line the same width in Departure Mono), shows `—` where History has no number, and
    // groups thousands with a space.
    #[test]
    fn squawk_box_is_square() {
        for r in [
            SquawkReport::default(),
            SquawkReport {
                takes: 9,
                words: 48_213,
                most_mangled: Some(("omarchy-but-a-very-long-term-name".into(), 14)),
                nots_protected: 1_207,
                kept_as_said: 63,
                fastest_ms: Some(41),
                median_ms: Some(63),
            },
        ] {
            let lines = report_lines(&r);
            let w = lines[0].chars().count();
            assert!(lines.iter().all(|l| l.chars().count() == w), "{lines:#?}");
        }
        let full = report_lines(&SquawkReport {
            words: 48_213,
            ..SquawkReport::default()
        });
        assert!(full[1].contains("48 213"), "{}", full[1]);
        assert!(full[5].contains('—'), "{}", full[5]);
        assert!(triggered(" Polly ") && !triggered("polly want"));
    }

    // review 2026-11-28 C21d: empty sprite frames must not panic with `% 0`.
    #[test]
    fn fly_frame_index_handles_zero_frames() {
        assert_eq!(fly_frame_index(0, 0), None);
        assert_eq!(fly_frame_index(5, 0), None);
        assert_eq!(fly_frame_index(5, 3), Some(2));
    }
}
