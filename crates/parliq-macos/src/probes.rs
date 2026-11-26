//! S9 permission probes (12 §S9, 08 · Permissions): five independent,
//! functional checks run from the installed, signed agent.
//!
//! Launched through LaunchServices (`open -n -W <app> --args --s9-probe <out>`)
//! so TCC attributes every request to the agent's own identity, never to the
//! terminal. `--s9-request` triggers each OS prompt once so a human can grant
//! them all in one Screen Sharing visit.

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEventMask, NSMenu,
    NSMenuItem, NSPasteboard, NSPasteboardTypeString, NSTextField, NSWindow, NSWindowStyleMask,
};
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_avf_audio::{AVAudioEngine, AVAudioPCMBuffer, AVAudioTime};
use objc2_core_foundation::{
    CFDictionary, CFMachPort, CFRetained, CFRunLoop, CFString, CFType, kCFBooleanTrue,
    kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType, CGPreflightListenEventAccess,
    CGPreflightPostEventAccess, CGRequestListenEventAccess, CGRequestPostEventAccess,
};
use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSPoint, NSRect, NSSize, NSString};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const KEY_X: u16 = 7;
const KEY_V: u16 = 9;
const KEY_Y: u16 = 16;
const KEY_COMMAND: u16 = 55;
const KEY_RIGHT_OPTION: u16 = 61;
/// Marks events the probe posts itself (`kCGEventSourceUserData`).
const PROBE_MAGIC: i64 = 0x5051_5339; // "PQS9"

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    fn AXUIElementCreateSystemWide() -> *mut c_void;
    fn AXUIElementCopyAttributeValue(
        element: *mut c_void,
        attribute: *const c_void,
        value: *mut *mut c_void,
    ) -> i32;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

struct Probe {
    name: &'static str,
    pass: Option<bool>,
    detail: String,
}

fn probe(name: &'static str, pass: Option<bool>, detail: impl Into<String>) -> Probe {
    Probe {
        name,
        pass,
        detail: detail.into(),
    }
}

/// Entry point for `--s9-probe <out>` / `--s9-request <out>`.
pub fn run(out: &std::path::Path, request: bool, physical_wait: Duration, build_id: &str) -> i32 {
    let Some(mtm) = MainThreadMarker::new() else {
        return 2;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    install_edit_menu(mtm);

    let probes = if request {
        request_all(mtm)
    } else {
        run_all(mtm, physical_wait)
    };
    let report = serde_json::json!({
        "spike": "S9",
        "mode": if request { "request" } else { "probe" },
        "build_id": build_id,
        "bundle_path": objc2_foundation::NSBundle::mainBundle().bundlePath().to_string(),
        "bundle_id": objc2_foundation::NSBundle::mainBundle().bundleIdentifier().map(|s| s.to_string()),
        "unix_time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "probes": probes.iter().map(|p| serde_json::json!({
            "name": p.name, "pass": p.pass, "detail": p.detail,
        })).collect::<Vec<_>>(),
    });
    let text = serde_json::to_string_pretty(&report).unwrap_or_default();
    let _ = std::fs::write(out, text);
    let all_pass = probes.iter().all(|p| p.pass != Some(false));
    if all_pass { 0 } else { 1 }
}

/// An accessory app has no menu bar, so ⌘V needs an Edit menu whose Paste item
/// carries the key equivalent (as any Mac app's does).
fn install_edit_menu(mtm: MainThreadMarker) {
    let item = |title: &str, action, key: &str| {
        // SAFETY: plain initializer; the selectors are standard responder actions.
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                action,
                &NSString::from_str(key),
            )
        }
    };
    let main = NSMenu::new(mtm);
    let edit_item = item("Edit", None, "");
    let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Edit"));
    edit.addItem(&item("Paste", Some(objc2::sel!(paste:)), "v"));
    edit.addItem(&item("Select All", Some(objc2::sel!(selectAll:)), "a"));
    edit_item.setSubmenu(Some(&edit));
    main.addItem(&edit_item);
    NSApplication::sharedApplication(mtm).setMainMenu(Some(&main));
}

static TAP_CMD_V: AtomicU64 = AtomicU64::new(0);
static KEYDOWNS: AtomicU64 = AtomicU64::new(0);
static CMD_KEYDOWNS: AtomicU64 = AtomicU64::new(0);

/// Pumps the main run loop (AppKit events included) for `dur`.
fn pump(mtm: MainThreadMarker, dur: Duration) {
    let app = NSApplication::sharedApplication(mtm);
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        let until = NSDate::dateWithTimeIntervalSinceNow(0.01);
        // SAFETY: standard event loop iteration on the main thread.
        let ev = unsafe {
            app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::Any,
                Some(&until),
                NSDefaultRunLoopMode,
                true,
            )
        };
        if let Some(ev) = ev {
            if ev.r#type() == objc2_app_kit::NSEventType::KeyDown {
                KEYDOWNS.fetch_add(1, Ordering::Relaxed);
                if ev
                    .modifierFlags()
                    .contains(objc2_app_kit::NSEventModifierFlags::Command)
                {
                    CMD_KEYDOWNS.fetch_add(1, Ordering::Relaxed);
                }
            }
            app.sendEvent(&ev);
        }
    }
}

fn mic_status() -> AVAuthorizationStatus {
    // SAFETY: AVMediaTypeAudio is a valid framework constant.
    unsafe { AVMediaTypeAudio.map(|t| AVCaptureDevice::authorizationStatusForMediaType(t)) }
        .unwrap_or(AVAuthorizationStatus::NotDetermined)
}

fn status_name(s: AVAuthorizationStatus) -> &'static str {
    match s {
        AVAuthorizationStatus::Authorized => "authorized",
        AVAuthorizationStatus::Denied => "denied",
        AVAuthorizationStatus::Restricted => "restricted",
        _ => "not_determined",
    }
}

fn ax_trusted() -> bool {
    // SAFETY: no arguments; pure query.
    unsafe { AXIsProcessTrusted() }
}

fn request_all(mtm: MainThreadMarker) -> Vec<Probe> {
    let done = Arc::new(AtomicBool::new(false));
    if let Some(t) = unsafe { AVMediaTypeAudio } {
        let d = done.clone();
        let block = RcBlock::new(move |_granted: Bool| d.store(true, Ordering::SeqCst));
        // SAFETY: valid media type and a block that only touches an atomic.
        unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(t, &block) };
    }
    let listen = CGRequestListenEventAccess();
    let post = CGRequestPostEventAccess();
    // SAFETY: a one-entry CFDictionary {kAXTrustedCheckOptionPrompt: true}.
    let ax = unsafe {
        let key = &*(kAXTrustedCheckOptionPrompt as *const CFString);
        let val: &CFType = kCFBooleanTrue
            .map(|b| b.as_ref())
            .unwrap_or_else(|| key.as_ref());
        let dict = CFDictionary::from_slices(&[key], &[val]);
        AXIsProcessTrustedWithOptions(CFRetained::as_ptr(&dict).as_ptr() as *const c_void)
    };
    pump(mtm, Duration::from_secs(3));
    vec![
        probe(
            "microphone",
            None,
            format!("requested; status now {}", status_name(mic_status())),
        ),
        probe(
            "listen_events",
            None,
            format!("requested; granted={listen}"),
        ),
        probe("post_events", None, format!("requested; granted={post}")),
        probe("accessibility", None, format!("requested; trusted={ax}")),
    ]
}

fn run_all(mtm: MainThreadMarker, physical_wait: Duration) -> Vec<Probe> {
    let mut out = vec![probe_mic()];
    out.push(probe_listen());
    let window = TestWindow::new(mtm);
    window.focus(mtm);
    out.extend(probe_active_tap(mtm, &window, physical_wait));
    out.push(probe_ax(mtm, &window));
    out.push(probe_paste(mtm, &window));
    window.close();
    out
}

// 1 · Microphone: authorization plus real frames from the default input.
fn probe_mic() -> Probe {
    let status = mic_status();
    if status != AVAuthorizationStatus::Authorized {
        return probe(
            "microphone",
            Some(false),
            format!("status {}", status_name(status)),
        );
    }
    let frames = Arc::new(AtomicU64::new(0));
    let peak_bits = Arc::new(AtomicU64::new(0));
    // SAFETY: AVAudioEngine used on this thread only; the tap block touches atomics.
    let result = unsafe {
        let engine = AVAudioEngine::new();
        let input = engine.inputNode();
        let format = input.outputFormatForBus(0);
        let (f, p) = (frames.clone(), peak_bits.clone());
        let block = RcBlock::new(
            move |buf: NonNull<AVAudioPCMBuffer>, _t: NonNull<AVAudioTime>| {
                let buf = buf.as_ref();
                let n = buf.frameLength();
                f.fetch_add(u64::from(n), Ordering::Relaxed);
                let ch = buf.floatChannelData();
                if !ch.is_null() {
                    let s = std::slice::from_raw_parts((*ch).as_ptr(), n as usize);
                    let peak = s.iter().fold(0f32, |m, x| m.max(x.abs()));
                    p.fetch_max(u64::from(peak.to_bits()), Ordering::Relaxed);
                }
            },
        );
        input.installTapOnBus_bufferSize_format_block(
            0,
            1024,
            Some(&format),
            RcBlock::as_ptr(&block),
        );
        engine.prepare();
        let started = engine.startAndReturnError();
        if started.is_ok() {
            std::thread::sleep(Duration::from_millis(1500));
        }
        input.removeTapOnBus(0);
        engine.stop();
        started
            .map(|_| format.sampleRate())
            .map_err(|e| e.localizedDescription().to_string())
    };
    let n = frames.load(Ordering::Relaxed);
    let peak = f32::from_bits(peak_bits.load(Ordering::Relaxed) as u32);
    match result {
        Ok(rate) => probe(
            "microphone",
            Some(n > 0),
            format!("{n} frames in 1.5 s at {rate} Hz, peak {peak:.4}"),
        ),
        Err(e) => probe(
            "microphone",
            Some(false),
            format!("engine start failed: {e}"),
        ),
    }
}

// 2 · Listen access: preflight plus a listen-only tap that can be created.
fn probe_listen() -> Probe {
    let pre = CGPreflightListenEventAccess();
    let tap = create_tap(CGEventTapOptions::ListenOnly, std::ptr::null_mut());
    probe(
        "listen_events",
        Some(pre && tap.is_some()),
        format!("preflight={pre}, listen-only tap created={}", tap.is_some()),
    )
}

#[derive(Default)]
struct TapStats {
    synthetic_down: AtomicU64,
    physical_edges: AtomicU64,
    suppressed: AtomicU64,
}

unsafe extern "C-unwind" fn tap_callback(
    _proxy: CGEventTapProxy,
    ty: CGEventType,
    event: NonNull<CGEvent>,
    user: *mut c_void,
) -> *mut CGEvent {
    // Constant-time bookkeeping only (AGENTS.md · Never block the release path).
    // SAFETY: `user` is the `TapStats` kept alive by the probe for the tap's lifetime.
    let stats = unsafe { &*(user as *const TapStats) };
    let ev = unsafe { event.as_ref() };
    let magic = CGEvent::integer_value_field(Some(ev), CGEventField::EventSourceUserData);
    let pid = CGEvent::integer_value_field(Some(ev), CGEventField::EventSourceUnixProcessID);
    let key = CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventKeycode) as u16;
    if magic == PROBE_MAGIC {
        if ty == CGEventType::KeyDown {
            stats.synthetic_down.fetch_add(1, Ordering::Relaxed);
            if key == KEY_V {
                TAP_CMD_V.fetch_add(1, Ordering::Relaxed);
            }
        }
        if key == KEY_X && (ty == CGEventType::KeyDown || ty == CGEventType::KeyUp) {
            stats.suppressed.fetch_add(1, Ordering::Relaxed);
            return std::ptr::null_mut(); // suppression through the active tap
        }
    } else if pid == 0 && (ty == CGEventType::FlagsChanged || ty == CGEventType::KeyDown) {
        stats.physical_edges.fetch_add(1, Ordering::Relaxed);
    }
    event.as_ptr()
}

fn mask(types: &[CGEventType]) -> u64 {
    types.iter().fold(0u64, |m, t| m | (1u64 << t.0))
}

fn create_tap(options: CGEventTapOptions, user: *mut c_void) -> Option<CFRetained<CFMachPort>> {
    let m = mask(&[
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ]);
    // SAFETY: valid callback; `user` outlives the tap (caller contract).
    unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            options,
            m,
            Some(tap_callback),
            user,
        )
    }
}

fn post_key(key: u16, down: bool, flags: Option<CGEventFlags>) {
    let ev = CGEvent::new_keyboard_event(None, key, down);
    if let Some(ev) = ev.as_deref() {
        CGEvent::set_integer_value_field(Some(ev), CGEventField::EventSourceUserData, PROBE_MAGIC);
        // Always explicit: otherwise the event inherits the session's modifier state.
        CGEvent::set_flags(Some(ev), flags.unwrap_or(CGEventFlags(0)));
        // A real keyboard reports modifier keys as flags-changed, never key down/up.
        if matches!(key, KEY_COMMAND | KEY_RIGHT_OPTION) {
            CGEvent::set_type(Some(ev), CGEventType::FlagsChanged);
        }
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(ev));
    }
    // Back-to-back posts can be coalesced; keep a keyboard-like gap (as Hex does).
    std::thread::sleep(Duration::from_millis(15));
}

// 3 · Active tap: created on its own CFRunLoop thread; observes a posted edge,
// suppresses a marked key, and (optionally) observes a physical edge.
fn probe_active_tap(
    mtm: MainThreadMarker,
    window: &TestWindow,
    physical_wait: Duration,
) -> Vec<Probe> {
    let stats: &'static TapStats = Box::leak(Box::default());
    let ready = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let created = Arc::new(AtomicBool::new(false));
    let (r, s, c) = (ready.clone(), stop.clone(), created.clone());
    let stats_addr = stats as *const TapStats as usize;
    let thread = std::thread::spawn(move || {
        let tap = create_tap(CGEventTapOptions::Default, stats_addr as *mut c_void);
        if let Some(tap) = &tap {
            c.store(true, Ordering::SeqCst);
            let src = CFMachPort::new_run_loop_source(None, Some(tap), 0);
            if let (Some(rl), Some(src)) = (CFRunLoop::current(), src) {
                // SAFETY: common-modes constant from CoreFoundation.
                rl.add_source(Some(&src), unsafe { kCFRunLoopCommonModes });
                r.store(true, Ordering::SeqCst);
                while !s.load(Ordering::SeqCst) {
                    // SAFETY: default-mode constant from CoreFoundation.
                    CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.05, false);
                }
                // Teardown order matters: a tap whose loop stops while it is still
                // enabled sits in the event path and WindowServer drops what it
                // routes there (S9 finding). Disable, remove, invalidate, then exit.
                CGEvent::tap_enable(tap, false);
                // SAFETY: common-modes constant from CoreFoundation.
                rl.remove_source(Some(&src), unsafe { kCFRunLoopCommonModes });
                src.invalidate();
            }
            tap.invalidate();
        }
        r.store(true, Ordering::SeqCst);
    });
    let t0 = Instant::now();
    while !ready.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut out = Vec::new();
    if !created.load(Ordering::SeqCst) {
        stop.store(true, Ordering::SeqCst);
        let _ = thread.join();
        out.push(probe(
            "active_tap",
            Some(false),
            "CGEventTapCreate(default) returned NULL",
        ));
        return out;
    }

    window.set_text("");
    window.focus(mtm);
    pump(mtm, Duration::from_millis(300));
    post_key(KEY_RIGHT_OPTION, true, Some(CGEventFlags::MaskAlternate));
    post_key(KEY_RIGHT_OPTION, false, None);
    post_key(KEY_X, true, None);
    post_key(KEY_X, false, None);
    post_key(KEY_Y, true, None);
    post_key(KEY_Y, false, None);
    pump(mtm, Duration::from_millis(500));
    let field_after = window.text();
    let synthetic = stats.synthetic_down.load(Ordering::Relaxed);
    let suppressed = stats.suppressed.load(Ordering::Relaxed);
    out.push(probe(
        "active_tap",
        Some(synthetic >= 1 && suppressed >= 2 && !field_after.contains('x') && field_after.contains('y')),
        format!(
            "posted edges seen={synthetic}, suppressed={suppressed}, field after posting suppressed 'x' then 'y' = {field_after:?}"
        ),
    ));

    if physical_wait.is_zero() {
        out.push(probe(
            "physical_edge",
            None,
            "skipped (pass --physical-wait <s>; needs a human key press)",
        ));
    } else {
        let before = stats.physical_edges.load(Ordering::Relaxed);
        pump(mtm, physical_wait);
        let seen = stats.physical_edges.load(Ordering::Relaxed) - before;
        out.push(probe(
            "physical_edge",
            Some(seen > 0),
            format!(
                "{seen} non-synthetic edges in {} s",
                physical_wait.as_secs()
            ),
        ));
    }
    stop.store(true, Ordering::SeqCst);
    let _ = thread.join();
    out
}

// 4 · Accessibility: trusted, plus a bounded focus read of our own test field.
fn probe_ax(mtm: MainThreadMarker, window: &TestWindow) -> Probe {
    let trusted = ax_trusted();
    if !trusted {
        return probe("accessibility", Some(false), "AXIsProcessTrusted=false");
    }
    window.focus(mtm);
    pump(mtm, Duration::from_millis(200));
    // SAFETY: CF ownership rules: Create/Copy results are released below.
    let role = unsafe {
        let sys = AXUIElementCreateSystemWide();
        let attr = CFString::from_str("AXFocusedUIElement");
        let mut focused: *mut c_void = std::ptr::null_mut();
        let rc = AXUIElementCopyAttributeValue(
            sys,
            CFRetained::as_ptr(&attr).as_ptr() as _,
            &mut focused,
        );
        let mut role = format!("focused read rc={rc}");
        if rc == 0 && !focused.is_null() {
            let rattr = CFString::from_str("AXRole");
            let mut val: *mut c_void = std::ptr::null_mut();
            let rc2 = AXUIElementCopyAttributeValue(
                focused,
                CFRetained::as_ptr(&rattr).as_ptr() as _,
                &mut val,
            );
            if rc2 == 0 && !val.is_null() {
                role = (*(val as *const CFString)).to_string();
                CFRelease(val);
            }
            CFRelease(focused);
        }
        CFRelease(sys);
        role
    };
    let ok = role == "AXTextField" || role == "AXTextArea";
    probe(
        "accessibility",
        Some(ok),
        format!("trusted=true, focused role {role:?}"),
    )
}

// 5 · Posting: a verified synthetic ⌘V into our own test field, clipboard restored.
fn probe_paste(mtm: MainThreadMarker, window: &TestWindow) -> Probe {
    let pre = CGPreflightPostEventAccess();
    let pb = NSPasteboard::generalPasteboard();
    // SAFETY: pasteboard calls on main with a valid type constant.
    let (saved, token, staged) = unsafe {
        let saved = pb
            .stringForType(NSPasteboardTypeString)
            .map(|s| s.to_string());
        let token = format!("parliq-s9-{}", std::process::id());
        pb.clearContents();
        pb.setString_forType(&NSString::from_str(&token), NSPasteboardTypeString);
        (saved, token, pb.changeCount())
    };
    window.set_text("");
    window.focus(mtm);
    pump(mtm, Duration::from_millis(300));
    // The full chord, as a keyboard sends it: ⌘ down, V down, V up, ⌘ up.
    post_key(KEY_COMMAND, true, Some(CGEventFlags::MaskCommand));
    post_key(KEY_V, true, Some(CGEventFlags::MaskCommand));
    post_key(KEY_V, false, Some(CGEventFlags::MaskCommand));
    post_key(KEY_COMMAND, false, None);
    pump(mtm, Duration::from_millis(600));
    let got = window.text();
    // Diagnostic only: does the responder chain paste at all without the key event?
    let direct = if got.contains(&token) {
        String::new()
    } else {
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: standard responder action with nil target/sender on main.
        let sent = unsafe { app.sendAction_to_from(objc2::sel!(paste:), None, None) };
        pump(mtm, Duration::from_millis(200));
        let menu_has_v = app.mainMenu().map(|m| m.numberOfItems()).unwrap_or(0);
        format!(
            ", direct paste: action sent={sent} field={:?} (main menu items {menu_has_v}; keydowns seen {} with cmd {}; tap saw cmd-v {})",
            window.text(),
            KEYDOWNS.load(Ordering::Relaxed),
            CMD_KEYDOWNS.load(Ordering::Relaxed),
            TAP_CMD_V.load(Ordering::Relaxed)
        )
    };
    // Restore only if nobody copied since (AGENTS.md · Clipboard).
    let restored = unsafe {
        if pb.changeCount() == staged {
            pb.clearContents();
            if let Some(s) = &saved {
                pb.setString_forType(&NSString::from_str(s), NSPasteboardTypeString);
            }
            true
        } else {
            false
        }
    };
    probe(
        "post_paste",
        Some(got.contains(&token)),
        format!("preflight={pre}, field={got:?}, clipboard restored={restored}{direct}"),
    )
}

/// The onboarding-style test field the probes type into.
struct TestWindow {
    window: Retained<NSWindow>,
    field: Retained<NSTextField>,
}

impl TestWindow {
    fn new(mtm: MainThreadMarker) -> Self {
        let rect = NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(420.0, 80.0));
        // SAFETY: standard AppKit construction on main.
        unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                NSWindowStyleMask::Titled,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window.setTitle(&NSString::from_str("Parliq S9 probe"));
            let field = NSTextField::initWithFrame(
                NSTextField::alloc(mtm),
                NSRect::new(NSPoint::new(20.0, 25.0), NSSize::new(380.0, 28.0)),
            );
            if let Some(content) = window.contentView() {
                content.addSubview(&field);
            }
            Self { window, field }
        }
    }

    fn focus(&self, mtm: MainThreadMarker) {
        let app = NSApplication::sharedApplication(mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        self.window.makeKeyAndOrderFront(None);
        self.window.makeFirstResponder(Some(&self.field));
    }

    fn set_text(&self, s: &str) {
        self.field.setStringValue(&NSString::from_str(s));
    }

    fn text(&self) -> String {
        self.field.stringValue().to_string()
    }

    fn close(&self) {
        self.window.close();
    }
}
