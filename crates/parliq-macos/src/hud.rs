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
//!
//! Piq (13 §6): one layer whose contents are the HUD atlas (`piq_hud.png`, nearest
//! sampling, 2 pt per art px). A state change sets `contentsRect`; states that play
//! (`thinking`, `done`, `held`, `error`) get a discrete keyframe animation on
//! `contentsRect`, which the render server steps, so the agent does no per-frame work.
//! `listening` swaps the rect only when the RMS bucket changes, inside the meter's own
//! transaction. Hidden removes the animation: nothing animates while the HUD is hidden.

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSImage, NSPanel, NSScreen, NSStatusWindowLevel, NSView,
    NSWindowCollectionBehavior, NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::{
    CFArray, CFAttributedString, CFDictionary, CFIndex, CFRetained, CFString, CFType, CFURL,
    CGFloat, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{CGColor, CGPath};
use objc2_core_text::{
    CTFont, CTFontDescriptor, CTFontManagerRegisterFontsForURL, CTFontManagerScope, CTTypesetter,
    kCTFontAttributeName, kCTFontCascadeListAttribute, kCTFontNameAttribute,
    kCTForegroundColorAttributeName,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSMutableAttributedString, NSNumber, NSString,
};
use objc2_foundation::{NSData, NSValue};
use objc2_quartz_core::{
    CAKeyframeAnimation, CALayer, CAMediaTiming, CAShapeLayer, CATextLayer, CATransaction,
    kCAAlignmentCenter, kCAAlignmentRight, kCAAnimationDiscrete, kCAFillModeForwards,
    kCAFilterNearest,
};
use parliq_core::design::motion;
use parliq_core::design::piq::hud as atlas;
use parliq_core::design::sprite::{Mode, State};
use parliq_core::design::{Appearance, Rgba, fonts, hud as dims, roles};
use parliq_platform::hud::{
    Heights, MIN_HEIGHTS, MeterTicker, ONSET_GLYPH, ONSET_TEXT, ONSET_WARNING, coverage_mark,
    phase_timer, piq_bucket, piq_shows, piq_state, status_accent, status_text, timer_text,
};
use parliq_platform::signpost::{self, Name};
use parliq_platform::{HudPhase, HudSurface, MeterLevel, Preview};
use std::cell::RefCell;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const BARS_X: f64 = dims::BARS_X as f64;
const PAD: f64 = dims::PAD as f64;
/// Text layers are one 11 pt line tall.
const LINE_H: f64 = 14.0;
const TIMER_W: f64 = 48.0;
const MARK_SLOT: f64 = dims::MARK_SLOT as f64;
/// The key of Piq's frame animation on its layer.
const PIQ_ANIM: &str = "piq";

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
            with_view(|v| v.set_preview(preview, false, &s));
        });
    }

    fn shows_preview(&self) -> bool {
        true
    }

    /// 13 §2.9 step 4: the final text for the beat, never dropped by the 160 ms limit and
    /// drawn without the live caret.
    fn final_text(&self, preview: Preview) {
        if let Ok(mut at) = self.shared.preview_at.lock() {
            *at = Some(Instant::now());
        }
        let s = self.shared.clone();
        DispatchQueue::main().exec_async(move || {
            with_view(|v| v.set_preview(Some(preview), true, &s));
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
    /// Realtime text (13 §2.9): two lines above the bars while a preview shows.
    rt_text: Retained<CATextLayer>,
    rt: bool,
    rt_font: CFRetained<CTFont>,
    mono_font: CFRetained<CTFont>,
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
    /// Piq's sprite; `None` if the atlas didn't decode (the HUD works without it).
    piq: Option<Retained<CALayer>>,
    /// The `listening` frame on screen (the RMS bucket), so the rect changes only with it.
    piq_bucket: Option<u32>,
    /// The bubble state Piq was last set up for: a flash or onset redraw of the same state
    /// doesn't restart its frames.
    piq_for: Option<(HudPhase, u64)>,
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
    /// Anchor (bottom-centre, `DOCK_GAP` above visible frame bottom) and backing scale for
    /// the display containing the mouse pointer (13 §3.1.1, review 2026-11-28 B19).
    fn active_screen_anchor(mtm: MainThreadMarker, pw: f64) -> (CGPoint, CGFloat) {
        let mouse = NSEvent::mouseLocation();
        let screens = NSScreen::screens(mtm);
        let screen = screens
            .iter()
            .find(|s| {
                let f = s.frame();
                mouse.x >= f.origin.x
                    && mouse.x < f.origin.x + f.size.width
                    && mouse.y >= f.origin.y
                    && mouse.y < f.origin.y + f.size.height
            })
            .or_else(|| NSScreen::mainScreen(mtm));
        let scale = screen.as_ref().map_or(2.0, |s| s.backingScaleFactor());
        let anchor = screen.as_ref().map_or(CGPoint::new(pw / 2.0, 0.0), |s| {
            let f = s.visibleFrame();
            CGPoint::new(
                f.origin.x + f.size.width / 2.0,
                f.origin.y + f64::from(dims::DOCK_GAP),
            )
        });
        (anchor, scale)
    }

    fn reposition_for_active_screen(&mut self) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let (w, h) = if self.rt {
            (f64::from(dims::W_RT), f64::from(dims::H_RT))
        } else {
            (f64::from(dims::W), f64::from(dims::H))
        };
        let s = f64::from(dims::SHADOW);
        let (pw, ph) = (w + s, h + s);
        let (anchor, scale) = Self::active_screen_anchor(mtm, pw);
        if (anchor.x - self.anchor.x).abs() > 0.5 || (anchor.y - self.anchor.y).abs() > 0.5 {
            self.anchor = anchor;
            self.panel.setFrame_display(
                CGRect::new(
                    CGPoint::new(self.anchor.x - pw / 2.0, self.anchor.y),
                    CGSize::new(pw, ph),
                ),
                false,
            );
        }
        for layer in [
            &self.status,
            &self.timer,
            &self.mark,
            &self.diamond,
            &self.warn,
            &self.rt_text,
        ] {
            if (layer.contentsScale() - scale).abs() > 0.01 {
                layer.setContentsScale(scale);
            }
        }
        if let Some(p) = &self.piq
            && (p.contentsScale() - scale).abs() > 0.01
        {
            p.setContentsScale(scale);
        }
    }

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

        // 13 §3.1.1: bottom centre, `DOCK_GAP` above the Dock (the visible frame's bottom).
        let (anchor, scale) = Self::active_screen_anchor(mtm, pw);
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

        let piq = piq_layer(scale);
        if let Some(p) = &piq {
            bubble.addSublayer(p);
        }

        let dot = CALayer::new();
        let d = f64::from(dims::DOT);
        dot.setFrame(rect(f64::from(dims::DOT_X), (h - d) / 2.0, d, d));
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
        let diamond = text_layer(
            scale,
            rect(
                f64::from(dims::DOT_X) - 2.0,
                (h - LINE_H) / 2.0,
                12.0,
                LINE_H,
            ),
        );
        diamond.setForegroundColor(Some(&colors.ember));
        diamond.setHidden(true);
        bubble.addSublayer(&diamond);
        // Right after the bars: `start may be cut` needs all 112 pt to the right padding.
        let warn_x =
            BARS_X + f64::from(dims::BARS as u32 * (dims::BAR_W + dims::BAR_GAP) as u32) + 2.0;
        let warn = text_layer(
            scale,
            rect(warn_x, (h - LINE_H) / 2.0, w - PAD - warn_x, LINE_H),
        );
        warn.setAlignmentMode(unsafe { kCAAlignmentRight });
        warn.setForegroundColor(Some(&colors.paper));
        warn.setHidden(true);
        bubble.addSublayer(&warn);
        // Realtime text: Space Grotesk 13/18, two lines above the meter row (13 §2.9).
        // `bubble` is bottom-up (y=0..36 is the meter row; y=36..84 is 48 pt above it), so
        // 40 pt height comfortably fits two full lines without vertical clipping.
        let rt_h = f64::from(dims::H_RT) - h - 6.0;
        let rt_text = text_layer(
            scale,
            rect(PAD, h + 2.0, f64::from(dims::W_RT) - 2.0 * PAD, rt_h),
        );
        rt_text.setWrapped(true);
        rt_text.setHidden(true);
        bubble.addSublayer(&rt_text);
        // SAFETY: a valid name and size; Core Text falls back if the family is missing.
        let rt_font =
            unsafe { CTFont::with_name(&CFString::from_str(fonts::SANS), 13.0, std::ptr::null()) };
        let mono_font = hud_font(11.0);

        // Ordered in once and never out: a hidden root draws nothing, and the
        // reveal is a layer change instead of a window ordering (S-UI2).
        panel.orderFrontRegardless();

        let v = Self {
            panel,
            anchor,
            rt_text,
            rt: false,
            rt_font,
            mono_font,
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
            piq,
            piq_bucket: None,
            piq_for: None,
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
        let was_hidden = self.phase == HudPhase::Hidden;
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
            if was_hidden && phase != HudPhase::Hidden {
                v.reposition_for_active_screen();
            }
            v.apply_phase();
            v.apply_bars();
        });
        if first_frame {
            signpost::end(Name::HudFirstFrame, generation);
        }
    }

    /// 13 §2.9: stable preview in paper, tentative in ash, under the bars; the bubble grows
    /// to `W_RT × H_RT` around its bottom centre. `None` shrinks it back. `final_text`: the
    /// take's final text for the 600 ms beat, without the live caret.
    fn set_preview(&mut self, preview: Option<Preview>, final_text: bool, shared: &Shared) {
        match preview {
            Some(p)
                if p.generation == self.generation
                    && matches!(self.phase, HudPhase::Listening | HudPhase::Processing) =>
            {
                let text = self.rt_string(&p, !final_text);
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

    /// The last two wrapped lines of preview (13 §2.9 step 3, screen review #1): whole-word
    /// breaks measured by Core Text `CTTypesetter`, scrolling by whole lines so the newest
    /// words and ember `▌` caret are never clipped on line 1.
    fn rt_string(&self, p: &Preview, caret: bool) -> Retained<NSMutableAttributedString> {
        const KEEP_CHARS: usize = 360;
        let skip = p.stable.chars().count().saturating_sub(KEEP_CHARS);
        let mut stable: String = p.stable.chars().skip(skip).collect();
        if skip > 0
            && let Some(i) = stable.find(' ')
        {
            stable = stable[i + 1..].to_owned();
        }
        let gap = if stable.is_empty() || p.tentative.is_empty() {
            ""
        } else {
            " "
        };
        let caret_s = if caret { "▌" } else { "" };
        let full = format!("{stable}{gap}{}{caret_s}", p.tentative);
        let stable_end = stable.len();
        let tentative_end = stable.len() + gap.len() + p.tentative.len();

        // Map UTF-16 code unit indices (Core Text) back to Rust UTF-8 byte indices.
        let mut u16_to_byte = Vec::with_capacity(full.len() + 1);
        for (byte_idx, ch) in full.char_indices() {
            for _ in 0..ch.len_utf16() {
                u16_to_byte.push(byte_idx);
            }
        }
        u16_to_byte.push(full.len());
        let total_u16 = u16_to_byte.len().saturating_sub(1);

        // Leave 12 pt for the optional leading `…` when older lines scroll off.
        let wrap_w = (f64::from(dims::W_RT) - 2.0 * PAD - 12.0).max(80.0);
        let measure = attributed(&full, &self.rt_font, &self.colors.paper);
        let lines = break_lines_u16(&measure, total_u16, wrap_w);

        let scrolled = skip > 0 || lines.len() > 2;
        let kept = &lines[lines.len().saturating_sub(2)..];

        let out = NSMutableAttributedString::new();
        for (line_idx, &(u0, u1)) in kept.iter().enumerate() {
            if line_idx > 0 {
                out.appendAttributedString(&attributed("\n", &self.rt_font, &self.colors.paper));
            }
            let b0 = u16_to_byte.get(u0).copied().unwrap_or(full.len());
            let b1 = u16_to_byte.get(u1).copied().unwrap_or(full.len());
            let slice = &full[b0..b1];
            let trim_start = slice.len() - slice.trim_start_matches(' ').len();
            let trim_end = slice.trim_end_matches(' ').len();
            let s0 = (b0 + trim_start).min(b1);
            let s1 = (b0 + trim_end).max(s0);
            if line_idx == 0 && scrolled {
                out.appendAttributedString(&attributed("…", &self.rt_font, &self.colors.paper));
            }
            for (seg_start, seg_end, color) in [
                (s0, s1.min(stable_end), &self.colors.paper),
                (s0.max(stable_end), s1.min(tentative_end), &self.colors.ash),
                (s0.max(tentative_end), s1, &self.colors.ember),
            ] {
                if seg_start < seg_end {
                    out.appendAttributedString(&attributed(
                        &full[seg_start..seg_end],
                        &self.rt_font,
                        color,
                    ));
                }
            }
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
            v.apply_piq_bucket();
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
            self.hide_piq();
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
        let status = status_text(phase, self.slow_arming);
        if let Some(acc) = status_accent(phase, &status) {
            let attr = NSMutableAttributedString::new();
            if acc.ember.start > 0 {
                attr.appendAttributedString(&attributed(
                    &status[..acc.ember.start],
                    &self.mono_font,
                    &self.colors.paper,
                ));
            }
            attr.appendAttributedString(&attributed(
                &status[acc.ember.clone()],
                &self.mono_font,
                &self.colors.ember,
            ));
            if let Some(ash_range) = acc.ash {
                attr.appendAttributedString(&attributed(
                    &status[ash_range],
                    &self.mono_font,
                    &self.colors.ash,
                ));
            } else if acc.ember.end < status.len() {
                attr.appendAttributedString(&attributed(
                    &status[acc.ember.end..],
                    &self.mono_font,
                    &self.colors.paper,
                ));
            }
            let obj: &AnyObject = &attr;
            // SAFETY: CATextLayer accepts an NSAttributedString.
            unsafe { self.status.setString(Some(obj)) };
        } else {
            self.set_text(&self.status, &status);
        }
        let mark = coverage_mark(phase);
        self.mark.setHidden(mark.is_empty());
        self.set_text(&self.mark, mark);
        // The status line is centred between Piq (when it shows) and the `✂?` slot, so a
        // long outcome line (`◆ N kept as said`) never runs under the mark or the sprite.
        let piq = piq_shows(phase, &status, mark);
        let (w, h) = (f64::from(dims::W), f64::from(dims::H));
        let slot = if mark.is_empty() { 0.0 } else { MARK_SLOT };
        let x = if piq {
            f64::from(dims::STATUS_X_PIQ)
        } else {
            PAD
        };
        self.status
            .setFrame(rect(x, (h - LINE_H) / 2.0, w - x - PAD - slot, LINE_H));
        if piq {
            self.show_piq(phase);
        } else {
            self.hide_piq();
        }
    }

    /// Piq for a new phase: a still rect, or the state's frames as a discrete keyframe
    /// animation the render server plays (Reduce Motion: a still frame, 13 §5.8).
    fn show_piq(&mut self, phase: HudPhase) {
        let (Some(layer), Some((state, plays))) = (&self.piq, piq_state(phase)) else {
            return;
        };
        if self.piq_for == Some((phase, self.generation)) {
            return;
        }
        self.piq_for = Some((phase, self.generation));
        layer.removeAnimationForKey(&NSString::from_str(PIQ_ANIM));
        layer.setHidden(false);
        self.piq_bucket = None;
        let still = !plays || reduce_motion();
        let held_frame = match state.mode {
            Mode::Once | Mode::Hold if !still => state.frames - 1,
            _ => 0,
        };
        layer.setContentsRect(frame_rect(state, held_frame));
        if state.mode == Mode::Bucket && !still {
            self.piq_bucket = Some(0);
            return;
        }
        if still || state.fps == 0 || state.frames < 2 {
            return;
        }
        let anim =
            CAKeyframeAnimation::animationWithKeyPath(Some(&NSString::from_str("contentsRect")));
        let values: Vec<Retained<AnyObject>> = (0..state.frames)
            // SAFETY: valueWithRect boxes a plain CGRect.
            .map(|i| unsafe { NSValue::valueWithRect(frame_rect(state, i)) })
            .map(|v| Retained::into_super(Retained::into_super(v)))
            .collect();
        let values = NSArray::from_retained_slice(&values);
        // SAFETY: an NSArray of NSValue-boxed CGRects, as `contentsRect` keyframes expect.
        unsafe { anim.setValues(Some(&values)) };
        // SAFETY: a valid calculation mode constant.
        anim.setCalculationMode(unsafe { kCAAnimationDiscrete });
        anim.setDuration(f64::from(state.frames) / f64::from(state.fps));
        if state.mode == Mode::Loop {
            anim.setRepeatCount(f32::INFINITY);
        } else {
            // Plays once and holds the last frame (also the layer's model value).
            anim.setRemovedOnCompletion(false);
            // SAFETY: a valid fill mode constant.
            anim.setFillMode(unsafe { kCAFillModeForwards });
        }
        layer.addAnimation_forKey(&anim, Some(&NSString::from_str(PIQ_ANIM)));
    }

    fn hide_piq(&mut self) {
        if let Some(layer) = &self.piq {
            layer.removeAnimationForKey(&NSString::from_str(PIQ_ANIM));
            layer.setHidden(true);
        }
        self.piq_bucket = None;
        self.piq_for = None;
    }

    /// `listening`: Piq's frame follows the newest bar's RMS bucket, changing only with it.
    fn apply_piq_bucket(&mut self) {
        let (Some(layer), Some(shown)) = (&self.piq, self.piq_bucket) else {
            return;
        };
        let bucket = piq_bucket(&self.heights);
        if bucket != shown {
            layer.setContentsRect(frame_rect(atlas::LISTENING, bucket));
            self.piq_bucket = Some(bucket);
        }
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

/// Piq's layer at (6, 6, 24, 24) holding the HUD atlas, sampled nearest so each art px
/// is a crisp 2 × 2 pt block. `None` if the embedded PNG doesn't decode.
fn piq_layer(scale: CGFloat) -> Option<Retained<CALayer>> {
    let data = NSData::with_bytes(atlas::ATLAS.png);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        tracing::warn!("Piq atlas did not decode; the HUD shows no sprite");
        return None;
    };
    let layer = CALayer::new();
    let (x, s) = (f64::from(dims::PIQ_X), f64::from(dims::PIQ_SIZE));
    layer.setFrame(rect(x, (f64::from(dims::H) - s) / 2.0, s, s));
    layer.setContentsScale(scale);
    // SAFETY: a valid filter constant.
    layer.setMagnificationFilter(unsafe { kCAFilterNearest });
    layer.setMinificationFilter(unsafe { kCAFilterNearest });
    let obj: &AnyObject = &image;
    // SAFETY: CALayer accepts an NSImage as contents on macOS.
    unsafe { layer.setContents(Some(obj)) };
    layer.setContentsRect(frame_rect(atlas::LISTENING, 0));
    layer.setHidden(true);
    Some(layer)
}

/// A frame's `contentsRect`. An image's unit space starts at its bottom-left on macOS,
/// even under the geometry-flipped host (e2e hello on mini-m4 showed mirrored rows), so
/// the atlas's top-left rect is flipped vertically.
fn frame_rect(state: State, i: u32) -> CGRect {
    let [x, y, w, h] = atlas::ATLAS.unit_rect(state, i);
    rect(x, 1.0 - y - h, w, h)
}

/// 13 §5.8: under Reduce Motion Piq holds a still frame.
fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

/// Breaks `attr` (length `total_u16` in UTF-16 code units) into Core Text lines fitting
/// `width` points. Always returns at least one span when `total_u16 > 0`.
fn break_lines_u16(attr: &NSAttributedString, total_u16: usize, width: f64) -> Vec<(usize, usize)> {
    if total_u16 == 0 {
        return Vec::new();
    }
    // SAFETY: `NSAttributedString` is toll-free bridged to `CFAttributedString`.
    let cf_attr = unsafe { &*(attr as *const NSAttributedString as *const CFAttributedString) };
    let ts = unsafe { CTTypesetter::with_attributed_string(cf_attr) };
    let mut lines = Vec::new();
    let mut start = 0usize;
    while start < total_u16 {
        // SAFETY: `start < total_u16` is a valid UTF-16 offset into `cf_attr`.
        let count = unsafe { ts.suggest_line_break(start as CFIndex, width) };
        let step = usize::try_from(count).unwrap_or(0).max(1);
        let end = (start + step).min(total_u16);
        lines.push((start, end));
        start = end;
    }
    lines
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
