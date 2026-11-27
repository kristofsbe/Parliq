//! The macOS HUD (13 §3.1, ADR-040): a non-activating `NSPanel` holding Core
//! Animation layers, behind `HudSurface`.
//!
//! Why not Rune here: S-UI2 on the M1 Pro measured ~3.4 ms of process CPU per
//! Rune present, 6.6% of a core while the meter moves. Here a meter change only
//! sets layer frames inside a `CATransaction` with actions off; the WindowServer
//! composites it, so the agent does almost no per-frame work.
//!
//! Threads: the panel and its layers are main-thread-only and live in a
//! `thread_local` on main. Every other thread (the coordinator, the meter
//! ticker) sends owned closures to the main dispatch queue, which Rune's loop
//! services. What the bubble shows (copy, timers, meter quantisation) comes from
//! `parliq_platform::hud`, shared with the Rune HUD on Windows and Linux.
//!
//! Cost model (same as the Rune HUD, S-UI2): the panel is ordered in once and
//! stays; `hidden` hides the root layer. Silence changes nothing. The first
//! committed `listening` state per generation is the `ready_cue_us` stamp.

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AllocAnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSPanel, NSScreen, NSStatusWindowLevel, NSView,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_core_foundation::{
    CFArray, CFDictionary, CFRetained, CFString, CFType, CFURL, CGFloat, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{CGColor, CGPath};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontManagerRegisterFontsForURL, CTFontManagerScope,
    kCTFontAttributeName, kCTFontCascadeListAttribute, kCTFontNameAttribute,
    kCTForegroundColorAttributeName,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSMutableAttributedString, NSNumber, NSString,
};
use objc2_quartz_core::{
    CALayer, CAShapeLayer, CATextLayer, CATransaction, kCAAlignmentCenter, kCAAlignmentRight,
};
use parliq_core::design::motion;
use parliq_core::design::{Appearance, Rgba, fonts, hud as dims, roles};
use parliq_platform::hud::{
    Heights, MIN_HEIGHTS, MeterTicker, ONSET_GLYPH, ONSET_TEXT, ONSET_WARNING, coverage_mark,
    phase_timer, status_text, timer_text,
};
use parliq_platform::signpost::{self, Name};
use parliq_platform::{HudPhase, HudSurface, MeterLevel, Preview};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Left edge of the first bar: 8 pt padding, the 6 pt ready dot, an 8 pt gap.
const BARS_X: f64 = 22.0;
const PAD: f64 = 8.0;
/// Text layers are one 11 pt line tall.
const LINE_H: f64 = 14.0;
const TIMER_W: f64 = 48.0;
/// Room the right-aligned `✂?` mark takes from the status line.
const MARK_SLOT: f64 = 18.0;

/// What other threads can see: the ready-cue stamp and commit counts.
#[derive(Default)]
struct Shared {
    cue_generation: AtomicU64,
    cue_at: Mutex<Option<Instant>>,
    /// Transactions that changed what the HUD shows (S-UI2's "presents").
    commits: AtomicU64,
    /// When the last realtime preview was sent to main (13 §2.9: ≤ 1 per 160 ms).
    preview_at: Mutex<Option<Instant>>,
}

/// The macOS `HudSurface`. Cheap to clone; every method may be called from any
/// thread.
#[derive(Clone)]
pub struct CaHud {
    shared: Arc<Shared>,
    meter: Arc<MeterLevel>,
    ticker: Arc<Option<MeterTicker>>,
}

impl CaHud {
    /// Creates the surface and schedules the panel's construction on the main
    /// queue, so it is built on the first turn of the app's loop (after
    /// `NSApplication` exists). Calls made before that are dropped, which is
    /// fine: nothing shows the HUD before the agent's loop runs.
    pub fn install(fonts_dir: Option<&Path>) -> Self {
        let shared = Arc::new(Shared::default());
        let meter = Arc::new(MeterLevel::default());
        let fonts_dir = fonts_dir.map(Path::to_path_buf);
        DispatchQueue::main().exec_async(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return; // the main queue always runs on main
            };
            register_fonts(fonts_dir.as_deref());
            let view = HudView::new(mtm);
            VIEW.with(|v| *v.borrow_mut() = Some(view));
        });
        let s = shared.clone();
        let ticker = MeterTicker::spawn(meter.clone(), move |generation, heights, secs| {
            let s = s.clone();
            DispatchQueue::main().exec_async(move || {
                with_view(|v| v.meter(generation, heights, secs, &s));
            });
        })
        .map_err(|error| tracing::error!(%error, "HUD meter thread did not start"))
        .ok();
        Self {
            shared,
            meter,
            ticker: Arc::new(ticker),
        }
    }

    /// Transactions that changed the HUD since launch (S-UI2 counts these as presents).
    pub fn presents(&self) -> u64 {
        self.shared.commits.load(Ordering::Relaxed)
    }

    /// One-line summary for S-UI2 reports.
    pub fn surface_summary(&self) -> String {
        format!(
            "Parliq HUD (Core Animation): {} committed changes since launch",
            self.presents()
        )
    }
}

impl HudSurface for CaHud {
    fn set_phase(&self, phase: HudPhase, generation: u64) {
        if let Some(ticker) = self.ticker.as_ref() {
            ticker.set(phase, generation);
        }
        let s = self.shared.clone();
        DispatchQueue::main().exec_async(move || {
            with_view(|v| v.enter(phase, generation, &s));
        });
        if let Some(due) = phase_timer(phase) {
            let s = self.shared.clone();
            if let Ok(when) = DispatchTime::try_from(due) {
                let _ = DispatchQueue::main().after(when, move || {
                    with_view(|v| v.timer(phase, generation, &s));
                });
            }
        }
    }

    fn meter(&self) -> Arc<MeterLevel> {
        self.meter.clone()
    }

    fn listening_presented(&self, generation: u64) -> Option<Instant> {
        if self.shared.cue_generation.load(Ordering::Acquire) != generation {
            return None;
        }
        self.shared.cue_at.lock().ok().and_then(|at| *at)
    }

    fn preview(&self, preview: Option<Preview>) {
        if preview.is_some() {
            let min = std::time::Duration::from_millis(u64::from(motion::RT_MIN_INTERVAL_MS));
            let Ok(mut at) = self.shared.preview_at.lock() else {
                return;
            };
            let now = Instant::now();
            if at.is_some_and(|a| now < a + min) {
                return;
            }
            *at = Some(now);
        }
        let s = self.shared.clone();
        DispatchQueue::main().exec_async(move || {
            with_view(|v| v.set_preview(preview, &s));
        });
    }

    fn onset_warning(&self, generation: u64) {
        let s = self.shared.clone();
        DispatchQueue::main().exec_async(move || {
            with_view(|v| v.set_onset(generation, true, &s));
        });
        let s = self.shared.clone();
        if let Ok(when) = DispatchTime::try_from(ONSET_WARNING) {
            let _ = DispatchQueue::main().after(when, move || {
                with_view(|v| v.set_onset(generation, false, &s));
            });
        }
    }
}

thread_local! {
    /// The panel and its layers. **Thread:** main only.
    static VIEW: RefCell<Option<HudView>> = const { RefCell::new(None) };
}

fn with_view(f: impl FnOnce(&mut HudView)) {
    VIEW.with(|v| {
        if let Some(view) = v.borrow_mut().as_mut() {
            f(view);
        }
    });
}

/// Registers the bundled fonts for this process so text layers can name them.
fn register_fonts(dir: Option<&Path>) {
    let Some(dir) = dir else { return };
    for name in fonts::FILES {
        let Some(url) = CFURL::from_file_path(dir.join(name)) else {
            continue;
        };
        // SAFETY: a valid CFURL and a null error out-pointer.
        let ok = unsafe {
            CTFontManagerRegisterFontsForURL(
                &url,
                CTFontManagerScope::Process,
                std::ptr::null_mut(),
            )
        };
        if !ok {
            tracing::warn!(name, "could not register font for the HUD");
        }
    }
}

fn cg(c: Rgba) -> CFRetained<CGColor> {
    let Rgba(rgb, a) = c;
    let ch = |v: u8| CGFloat::from(v) / 255.0;
    CGColor::new_srgb(ch(rgb.0), ch(rgb.1), ch(rgb.2), CGFloat::from(a))
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect::new(CGPoint::new(x, y), CGSize::new(w, h))
}

/// Runs `f` as one Core Animation transaction with implicit animations off:
/// state changes, never animations (13 §3.1.3).
fn snap(f: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    f();
    CATransaction::commit();
}

struct Colors {
    ink: CFRetained<CGColor>,
    paper: CFRetained<CGColor>,
    paper_dim: CFRetained<CGColor>,
    arming_border: CFRetained<CGColor>,
    ash: CFRetained<CGColor>,
    ember: CFRetained<CGColor>,
    border: CFRetained<CGColor>,
}

struct HudView {
    panel: Retained<NSPanel>,
    /// The panel's bottom centre on screen: it grows around it for realtime text.
    anchor: CGPoint,
    /// Realtime text (13 §2.9): two lines under the bars while a preview shows.
    rt_text: Retained<CATextLayer>,
    rt: bool,
    rt_font: CFRetained<CTFont>,
    root: Retained<CALayer>,
    shadow: Retained<CALayer>,
    bubble: Retained<CALayer>,
    dashed: Retained<CAShapeLayer>,
    dot: Retained<CALayer>,
    bars: Vec<Retained<CALayer>>,
    status: Retained<CATextLayer>,
    timer: Retained<CATextLayer>,
    /// The ash `✂?` slot at the right edge (13 §3.1.2).
    mark: Retained<CATextLayer>,
    /// Onset evidence during the take: an ember `◆` in the dot's place and the warning text.
    diamond: Retained<CATextLayer>,
    warn: Retained<CATextLayer>,
    onset: bool,
    colors: Colors,
    phase: HudPhase,
    generation: u64,
    flash: bool,
    slow_arming: bool,
    heights: Heights,
    secs: u64,
    cue_pending: bool,
}

impl HudView {
    fn new(mtm: MainThreadMarker) -> Self {
        let r = roles(Appearance::Hud);
        let colors = Colors {
            ink: cg(r.bg),
            paper: cg(r.fg),
            paper_dim: cg(Rgba(r.fg.0, 0.7)),
            arming_border: cg(Rgba(r.fg.0, dims::ARMING_BORDER_ALPHA)),
            ash: cg(r.muted),
            ember: cg(r.accent),
            border: cg(r.border),
        };
        let (w, h) = (f64::from(dims::W), f64::from(dims::H));
        let (pw, ph) = (w + f64::from(dims::SHADOW), h + f64::from(dims::SHADOW));

        let screen = NSScreen::mainScreen(mtm);
        let scale = screen.as_ref().map_or(2.0, |s| s.backingScaleFactor());
        // 13 §3.1.1: bottom centre, `DOCK_GAP` above the Dock (the visible frame's bottom).
        let anchor = screen.as_ref().map_or(CGPoint::new(pw / 2.0, 0.0), |s| {
            let f = s.visibleFrame();
            CGPoint::new(
                f.origin.x + f.size.width / 2.0,
                f.origin.y + f64::from(dims::DOCK_GAP),
            )
        });
        let origin = CGPoint::new(anchor.x - pw / 2.0, anchor.y);

        let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
        let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            CGRect::new(origin, CGSize::new(pw, ph)),
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: we keep the panel retained for the process lifetime.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setLevel(NSStatusWindowLevel);
        panel.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        panel.setIgnoresMouseEvents(true);
        panel.setOpaque(false);
        panel.setHasShadow(false);
        panel.setHidesOnDeactivate(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));

        // Layer-hosting view: we own the layer tree, AppKit doesn't redraw it. AppKit syncs
        // the hosting layer's `hidden` with the view's visibility when it attaches, so the
        // hosting layer stays visible and empty and `root` (its only child) is what hides.
        let host = CALayer::new();
        host.setGeometryFlipped(true); // top-left origin, like the spec's coordinates
        host.setFrame(rect(0.0, 0.0, pw, ph));
        let view = NSView::initWithFrame(NSView::alloc(mtm), rect(0.0, 0.0, pw, ph));
        view.setLayer(Some(&host));
        view.setWantsLayer(true);
        panel.setContentView(Some(&view));
        let root = CALayer::new();
        root.setFrame(rect(0.0, 0.0, pw, ph));
        root.setHidden(true);
        host.addSublayer(&root);

        let shadow = CALayer::new();
        let s = f64::from(dims::SHADOW);
        shadow.setFrame(rect(s, s, w, h));
        shadow.setBackgroundColor(Some(&cg(r.shadow)));
        root.addSublayer(&shadow);

        let bubble = CALayer::new();
        bubble.setFrame(rect(0.0, 0.0, w, h));
        bubble.setBackgroundColor(Some(&colors.ink));
        bubble.setBorderWidth(1.0);
        bubble.setBorderColor(Some(&colors.border));
        bubble.setMasksToBounds(true);
        root.addSublayer(&bubble);

        // `arming`'s dashed border: a 1 pt stroke just inside the bubble's edge.
        let dashed = CAShapeLayer::new();
        dashed.setFrame(rect(0.0, 0.0, w, h));
        // SAFETY: a valid rect and a null transform.
        let path = unsafe { CGPath::with_rect(rect(0.5, 0.5, w - 1.0, h - 1.0), std::ptr::null()) };
        dashed.setPath(Some(&path));
        dashed.setFillColor(None);
        dashed.setStrokeColor(Some(&colors.arming_border));
        dashed.setLineWidth(1.0);
        let dash = NSNumber::new_f64(f64::from(dims::ARMING_DASH));
        dashed.setLineDashPattern(Some(&NSArray::from_retained_slice(&[dash.clone(), dash])));
        dashed.setHidden(true);
        bubble.addSublayer(&dashed);

        let dot = CALayer::new();
        dot.setFrame(rect(PAD, (h - 6.0) / 2.0, 6.0, 6.0));
        dot.setBackgroundColor(Some(&colors.ember));
        bubble.addSublayer(&dot);

        let bars = (0..dims::BARS)
            .map(|_| {
                let bar = CALayer::new();
                bar.setBackgroundColor(Some(&colors.paper));
                bubble.addSublayer(&bar);
                bar
            })
            .collect();

        let status = text_layer(scale, rect(PAD, (h - LINE_H) / 2.0, w - 2.0 * PAD, LINE_H));
        // SAFETY: the alignment constants are valid CATextLayer modes.
        status.setAlignmentMode(unsafe { kCAAlignmentCenter });
        bubble.addSublayer(&status);
        let timer = text_layer(
            scale,
            rect(w - PAD - TIMER_W, (h - LINE_H) / 2.0, TIMER_W, LINE_H),
        );
        timer.setAlignmentMode(unsafe { kCAAlignmentRight });
        timer.setForegroundColor(Some(&colors.paper_dim));
        bubble.addSublayer(&timer);
        let mark = text_layer(
            scale,
            rect(w - PAD - TIMER_W, (h - LINE_H) / 2.0, TIMER_W, LINE_H),
        );
        mark.setAlignmentMode(unsafe { kCAAlignmentRight });
        mark.setForegroundColor(Some(&colors.ash));
        mark.setHidden(true);
        bubble.addSublayer(&mark);
        let diamond = text_layer(scale, rect(PAD - 2.0, (h - LINE_H) / 2.0, 12.0, LINE_H));
        diamond.setForegroundColor(Some(&colors.ember));
        diamond.setHidden(true);
        bubble.addSublayer(&diamond);
        let warn_x =
            BARS_X + f64::from(dims::BARS as u32 * (dims::BAR_W + dims::BAR_GAP) as u32) + 6.0;
        let warn = text_layer(
            scale,
            rect(warn_x, (h - LINE_H) / 2.0, w - PAD - warn_x, LINE_H),
        );
        warn.setAlignmentMode(unsafe { kCAAlignmentRight });
        warn.setForegroundColor(Some(&colors.paper));
        warn.setHidden(true);
        bubble.addSublayer(&warn);
        // Realtime text: Space Grotesk 13/18, two lines, wrapped (13 §2.9).
        let rt_text = text_layer(scale, rect(PAD, h, f64::from(dims::W_RT) - 2.0 * PAD, 36.0));
        rt_text.setWrapped(true);
        rt_text.setHidden(true);
        bubble.addSublayer(&rt_text);
        // SAFETY: a valid name and size; Core Text falls back if the family is missing.
        let rt_font =
            unsafe { CTFont::with_name(&CFString::from_str(fonts::SANS), 13.0, std::ptr::null()) };

        // Ordered in once and never out: a hidden root draws nothing, and the
        // reveal is a layer change instead of a window ordering (S-UI2).
        panel.orderFrontRegardless();

        let v = Self {
            panel,
            anchor,
            rt_text,
            rt: false,
            rt_font,
            root,
            shadow,
            bubble,
            dashed,
            dot,
            bars,
            status,
            timer,
            mark,
            diamond,
            warn,
            onset: false,
            colors,
            phase: HudPhase::Hidden,
            generation: 0,
            flash: false,
            slow_arming: false,
            heights: MIN_HEIGHTS,
            secs: 0,
            cue_pending: false,
        };
        snap(|| v.apply_bars());
        v
    }

    fn enter(&mut self, phase: HudPhase, generation: u64, shared: &Shared) {
        if phase == self.phase && generation == self.generation {
            return;
        }
        let first_frame = generation != self.generation && phase != HudPhase::Hidden;
        self.phase = phase;
        self.generation = generation;
        self.flash = phase == HudPhase::Listening;
        self.slow_arming = false;
        self.heights = MIN_HEIGHTS;
        self.secs = 0;
        self.cue_pending = phase == HudPhase::Listening;
        self.onset = false;
        // Realtime text lives only while listening or finishing; any other state shrinks
        // the bubble back (the outcome line is the normal one).
        let keep_rt = self.rt && matches!(phase, HudPhase::Listening | HudPhase::Processing);
        self.commit(shared, |v| {
            if !keep_rt {
                v.set_rt(false);
            }
            v.apply_phase();
            v.apply_bars();
        });
        if first_frame {
            signpost::end(Name::HudFirstFrame, generation);
        }
    }

    /// 13 §2.9: stable preview in paper, tentative in ash, under the bars; the bubble grows
    /// to `W_RT × H_RT` around its bottom centre. `None` shrinks it back.
    fn set_preview(&mut self, preview: Option<Preview>, shared: &Shared) {
        match preview {
            Some(p)
                if p.generation == self.generation
                    && matches!(self.phase, HudPhase::Listening | HudPhase::Processing) =>
            {
                let text = self.rt_string(&p);
                self.commit(shared, |v| {
                    v.set_rt(true);
                    let obj: &AnyObject = &text;
                    // SAFETY: CATextLayer accepts an NSAttributedString.
                    unsafe { v.rt_text.setString(Some(obj)) };
                });
            }
            Some(_) => {}
            None if self.rt => self.commit(shared, |v| v.set_rt(false)),
            None => {}
        }
    }

    /// The last two lines' worth of preview: whole words, stable then tentative.
    fn rt_string(&self, p: &Preview) -> Retained<NSMutableAttributedString> {
        const KEEP: usize = 110;
        let skip = p.stable.chars().count().saturating_sub(KEEP);
        let mut stable: String = p.stable.chars().skip(skip).collect();
        if skip > 0
            && let Some(i) = stable.find(' ')
        {
            stable = format!("…{}", &stable[i..]);
        }
        let out = NSMutableAttributedString::new();
        let tentative = if stable.is_empty() || p.tentative.is_empty() {
            p.tentative.clone()
        } else {
            format!(" {}", p.tentative)
        };
        for (text, color) in [
            (stable.as_str(), &self.colors.paper),
            (tentative.as_str(), &self.colors.ash),
            ("▌", &self.colors.ember),
        ] {
            out.appendAttributedString(&attributed(text, &self.rt_font, color));
        }
        out
    }

    /// Grows (or shrinks) the panel and bubble for realtime text, around the bottom centre.
    fn set_rt(&mut self, on: bool) {
        if on == self.rt {
            return;
        }
        self.rt = on;
        let (w, h) = if on {
            (f64::from(dims::W_RT), f64::from(dims::H_RT))
        } else {
            (f64::from(dims::W), f64::from(dims::H))
        };
        let s = f64::from(dims::SHADOW);
        let (pw, ph) = (w + s, h + s);
        self.panel.setFrame_display(
            CGRect::new(
                CGPoint::new(self.anchor.x - pw / 2.0, self.anchor.y),
                CGSize::new(pw, ph),
            ),
            false,
        );
        if let Some(host) = self.root.superlayer() {
            host.setFrame(rect(0.0, 0.0, pw, ph));
        }
        self.root.setFrame(rect(0.0, 0.0, pw, ph));
        self.shadow.setFrame(rect(s, s, w, h));
        self.bubble.setFrame(rect(0.0, 0.0, w, h));
        let line = (f64::from(dims::H) - LINE_H) / 2.0;
        self.timer
            .setFrame(rect(w - PAD - TIMER_W, line, TIMER_W, LINE_H));
        self.rt_text.setHidden(!on);
    }

    fn set_onset(&mut self, generation: u64, on: bool, shared: &Shared) {
        if self.phase != HudPhase::Listening || self.generation != generation || self.onset == on {
            return;
        }
        self.onset = on;
        self.commit(shared, Self::apply_phase);
    }

    fn timer(&mut self, phase: HudPhase, generation: u64, shared: &Shared) {
        if phase != self.phase || generation != self.generation {
            return; // a later state replaced the one that armed this timer
        }
        match phase {
            HudPhase::Arming => self.slow_arming = true,
            HudPhase::Listening => self.flash = false,
            _ => return,
        }
        self.commit(shared, Self::apply_phase);
    }

    fn meter(&mut self, generation: u64, heights: Heights, secs: u64, shared: &Shared) {
        if self.phase != HudPhase::Listening || self.generation != generation {
            return; // stale tick for an older take
        }
        let secs_changed = secs != self.secs;
        self.heights = heights;
        self.secs = secs;
        self.commit(shared, |v| {
            v.apply_bars();
            if secs_changed {
                v.set_text(&v.timer, &timer_text(v.secs));
            }
        });
    }

    /// One snapped transaction, flushed so the WindowServer gets it now; the
    /// first `listening` commit of a generation stamps the ready cue.
    fn commit(&mut self, shared: &Shared, f: impl FnOnce(&mut Self)) {
        snap(|| f(self));
        CATransaction::flush();
        shared.commits.fetch_add(1, Ordering::Relaxed);
        if self.cue_pending && self.phase == HudPhase::Listening {
            self.cue_pending = false;
            signpost::end(Name::CaptureReadyCue, self.generation);
            if let Ok(mut at) = shared.cue_at.lock() {
                *at = Some(Instant::now());
            }
            shared
                .cue_generation
                .store(self.generation, Ordering::Release);
        }
    }

    /// Bubble-level states (13 §3.1.2, ADR-038).
    fn apply_phase(&mut self) {
        let phase = self.phase;
        self.root.setHidden(phase == HudPhase::Hidden);
        if phase == HudPhase::Hidden {
            return;
        }
        let arming = phase == HudPhase::Arming;
        let listening = phase == HudPhase::Listening;
        // `arming`: ink fill, dashed paper border, nothing inside, no shadow.
        self.shadow.setHidden(arming);
        self.dashed.setHidden(!arming);
        self.bubble.setBorderWidth(if arming { 0.0 } else { 1.0 });
        let border = if self.flash {
            &self.colors.ember
        } else {
            &self.colors.border
        };
        self.bubble.setBorderColor(Some(border));
        // Ember means "the mic is live": nothing shows it before real samples arrive.
        let warning = listening && self.onset;
        // The dot means "the mic is live": only on the `listening` bubble (13 §3.1.3).
        self.dot.setHidden(!listening || warning);
        self.diamond.setHidden(!warning);
        self.warn.setHidden(!warning);
        if warning {
            self.set_text(&self.diamond, ONSET_GLYPH);
            self.set_text(&self.warn, ONSET_TEXT);
        }
        for bar in &self.bars {
            bar.setHidden(!listening);
        }
        self.timer.setHidden(!listening || warning);
        if listening {
            self.set_text(&self.timer, &timer_text(self.secs));
        }
        self.status.setHidden(listening);
        let color = if arming {
            &self.colors.ash
        } else {
            &self.colors.paper
        };
        self.status.setForegroundColor(Some(color));
        self.set_text(&self.status, &status_text(phase, self.slow_arming));
        let mark = coverage_mark(phase);
        self.mark.setHidden(mark.is_empty());
        self.set_text(&self.mark, mark);
        // The status line is centred between the dot and the `✂?` slot when it shows,
        // so a long outcome line (`◆ N kept as said`) never runs under the mark.
        let (w, h) = (f64::from(dims::W), f64::from(dims::H));
        let slot = if mark.is_empty() { 0.0 } else { MARK_SLOT };
        self.status
            .setFrame(rect(PAD, (h - LINE_H) / 2.0, w - 2.0 * PAD - slot, LINE_H));
    }

    fn apply_bars(&self) {
        let h = f64::from(dims::H);
        let step = f64::from(dims::BAR_W + dims::BAR_GAP);
        for (i, (bar, bh)) in self.bars.iter().zip(self.heights).enumerate() {
            let bh = f64::from(bh);
            bar.setFrame(rect(
                BARS_X + i as f64 * step,
                (h - bh) / 2.0,
                f64::from(dims::BAR_W),
                bh,
            ));
        }
    }

    fn set_text(&self, layer: &CATextLayer, text: &str) {
        let s = NSString::from_str(text);
        let obj: &AnyObject = &s;
        // SAFETY: CATextLayer accepts an NSString.
        unsafe { layer.setString(Some(obj)) };
    }
}

/// One run of text in `font` and `color`, as Core Text attributes CATextLayer draws.
fn attributed(text: &str, font: &CTFont, color: &CGColor) -> Retained<NSAttributedString> {
    // SAFETY: the keys are Core Text attribute names (CFString, toll-free bridged to
    // NSString) and the values a CTFont and a CGColor, which CATextLayer reads as such.
    unsafe {
        let keys: [&CFString; 2] = [kCTFontAttributeName, kCTForegroundColorAttributeName];
        let values: [&CFType; 2] = [font, color];
        let attrs = CFDictionary::from_slices(&keys, &values);
        let dict = &*(attrs.as_opaque() as *const _ as *const NSDictionary<NSString, AnyObject>);
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(text),
            Some(dict),
        )
    }
}

fn text_layer(scale: CGFloat, frame: CGRect) -> Retained<CATextLayer> {
    let t = CATextLayer::new();
    t.setFrame(frame);
    t.setContentsScale(scale);
    let font = hud_font(11.0);
    // SAFETY: CATextLayer accepts a CTFont.
    unsafe { t.setFont(Some(&font)) };
    t.setFontSize(11.0);
    t
}

/// Departure Mono with the bundled Parliq Glyphs as its cascade list, so the glyphs it lacks
/// (`✓ ◆ ⌁ ✂ ⌃`, 13 §5.6) come from the declared fallback, never from whatever the system
/// cascade picks.
fn hud_font(size: CGFloat) -> CFRetained<CTFont> {
    let mono = CFString::from_str(fonts::MONO_PS);
    let glyphs = CFString::from_str(fonts::GLYPHS_PS);
    // SAFETY: valid PostScript names and sizes; the dictionary holds CFString keys with a
    // CFString and a CFArray of CTFontDescriptor values, as CTFontDescriptor expects.
    unsafe {
        let fallback = CTFontDescriptor::with_name_and_size(&glyphs, size);
        let cascade = CFArray::from_objects(&[&*fallback]);
        let keys: [&CFString; 2] = [kCTFontNameAttribute, kCTFontCascadeListAttribute];
        let values: [&CFType; 2] = [&mono, &cascade];
        let attrs = CFDictionary::from_slices(&keys, &values);
        let desc = CTFontDescriptor::with_attributes(attrs.as_opaque());
        CTFont::with_font_descriptor(&desc, size, std::ptr::null())
    }
}
