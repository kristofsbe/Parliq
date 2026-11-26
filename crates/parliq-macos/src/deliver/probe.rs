//! `--deliver-probe <out.json>`: functional proof of delivery from the installed,
//! signed dev agent (M1 exit: clipboard transaction, layout-correct ⌘V, restore by
//! changeCount, outcomes; the clipboard survives 100 dictations; no double paste; a
//! secure-field take is a Draft with nothing posted).
//!
//! Launched by `cargo xtask deliver` through LaunchServices, like the S9 probe, so
//! TCC attributes posting and AX to the agent's own identity.

use super::{AttemptFacts, Deliverer, MacClipboard, Snapshot};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEventMask,
    NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem, NSPasteboard, NSPasteboardItem,
    NSPasteboardWriting, NSRunningApplication, NSSecureTextField, NSTextField, NSWindow,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_core_graphics::CGPreflightPostEventAccess;
use objc2_foundation::{
    NSArray, NSData, NSDate, NSDefaultRunLoopMode, NSPoint, NSRange, NSRect, NSSize, NSString,
};
use parliq_core::GestureId;
use parliq_deliver::{DeliveryEvidence, DeliveryOutcome, DeliveryReason, DeliveryReceipt};
use parliq_platform::ClipboardTxn;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const CYCLES: usize = 100;
const TEXTEDIT: &str = "com.apple.TextEdit";

pub(super) static CMD_V_SEEN: AtomicU64 = AtomicU64::new(0);

struct Check {
    name: &'static str,
    pass: bool,
    detail: Value,
}

/// Entry point for `--deliver-probe <out>`; returns the process exit code.
pub fn run(out: &std::path::Path, build_id: &str) -> i32 {
    let Some(mtm) = MainThreadMarker::new() else {
        return 2;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();
    install_edit_menu(mtm);

    let mut checks = Vec::new();
    let report = match Deliverer::new() {
        Ok(d) => run_checks(mtm, &d, &mut checks),
        Err(e) => json!({ "error": format!("deliverer did not start: {e}") }),
    };
    let pass = !checks.is_empty() && checks.iter().all(|c| c.pass);
    let bundle = objc2_foundation::NSBundle::mainBundle();
    let doc = json!({
        "probe": "deliver",
        "pass": pass,
        "build_id": build_id,
        "bundle_path": bundle.bundlePath().to_string(),
        "bundle_id": bundle.bundleIdentifier().map(|s| s.to_string()),
        "unix_time": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "checks": checks.iter().map(|c| json!({"name": c.name, "pass": c.pass, "detail": c.detail})).collect::<Vec<_>>(),
        "summary": report,
    });
    let _ = std::fs::write(out, serde_json::to_string_pretty(&doc).unwrap_or_default());
    if pass { 0 } else { 1 }
}

fn run_checks(mtm: MainThreadMarker, d: &Deliverer, checks: &mut Vec<Check>) -> Value {
    let ax = unsafe { super::ffi::AXIsProcessTrusted() };
    let post = CGPreflightPostEventAccess();
    let secure_at_start = super::post::secure_input();
    let window = ProbeWindow::new(mtm);
    window.focus_plain(mtm);
    pump(mtm, Duration::from_millis(400));

    let sentinel = write_sentinel();
    let before = board_snapshot();
    checks.push(Check {
        name: "sentinel_written",
        pass: before.as_ref().is_some_and(|s| s.items.len() == 2),
        detail: json!({ "items": before.as_ref().map(describe) }),
    });

    // 1 · Exact text into our own field: surrogate pairs and combining marks.
    let payload = "Parliq — naïve café 😀 e\u{301} ok";
    window.set_plain(mtm, "");
    let (r, f) = deliver(mtm, d, 1, payload);
    let got = window.plain();
    checks.push(Check {
        name: "exact_text_own_field",
        pass: inserted_exact(&r) && got == payload,
        detail: json!({ "receipt": r, "facts": f, "field": got }),
    });

    // 2 · A selection inside existing text is replaced.
    window.set_plain(mtm, "hello world");
    window.select_plain(6, 5);
    pump(mtm, Duration::from_millis(50));
    let (r, f) = deliver(mtm, d, 2, "Parliq");
    let got = window.plain();
    checks.push(Check {
        name: "selection_replaced",
        pass: inserted_exact(&r) && got == "hello Parliq",
        detail: json!({ "receipt": r, "facts": f, "field": got }),
    });

    // 3 · 100 dictations against the sentinel board.
    let posts0 = d.posts();
    let seen0 = CMD_V_SEEN.load(Ordering::SeqCst);
    let mut exact = 0usize;
    let mut restored = 0usize;
    let mut failures = Vec::new();
    let mut post_to_observed = Vec::new();
    let mut post_to_restored = Vec::new();
    let mut last_payload = String::new();
    let t = Instant::now();
    for i in 0..CYCLES {
        let payload = format!(
            "take {i:03} · {}",
            ["ok", "ünïcödé", "😀👍", "a\u{301}"][i % 4]
        );
        window.set_plain(mtm, "");
        let (r, f) = deliver(mtm, d, 10 + i as u64, &payload);
        let got = window.plain();
        if inserted_exact(&r) && got == payload {
            exact += 1;
        } else if failures.len() < 5 {
            failures.push(json!({ "cycle": i, "receipt": r, "facts": f, "field": got }));
        }
        if r.clipboard == parliq_deliver::ClipboardDisposition::Restored {
            restored += 1;
        }
        if let (Some(p), Some(o), Some(c)) =
            (r.times.posted_us, r.times.observed_us, r.times.clipboard_us)
        {
            post_to_observed.push(o.saturating_sub(p));
            post_to_restored.push(c.saturating_sub(p));
        }
        last_payload = payload;
    }
    pump(mtm, Duration::from_millis(400)); // a late duplicate would land now
    let tail = window.plain();
    let posts = d.posts() - posts0;
    let seen = CMD_V_SEEN.load(Ordering::SeqCst) - seen0;
    checks.push(Check {
        name: "hundred_dictations",
        pass: exact == CYCLES
            && posts == CYCLES as u64
            && seen == CYCLES as u64
            && tail == last_payload,
        detail: json!({
            "cycles": CYCLES, "inserted_exact": exact, "restored": restored,
            "posts": posts, "cmd_v_keydowns_seen": seen, "field_after_settle": tail,
            "seconds": t.elapsed().as_secs_f64(),
            "post_to_observed_us": stats(&mut post_to_observed),
            "post_to_restored_us": stats(&mut post_to_restored),
            "failures": failures,
        }),
    });
    let after = board_snapshot();
    checks.push(clipboard_check(
        "clipboard_unchanged_after_100",
        &before,
        &after,
    ));

    // 4 · Secure field: Draft, nothing posted, board untouched.
    window.focus_secure(mtm);
    pump(mtm, Duration::from_millis(300));
    let posts0 = d.posts();
    let seen0 = CMD_V_SEEN.load(Ordering::SeqCst);
    let count0 = MacClipboard.generation();
    let (r, f) = deliver(mtm, d, 500, "secret-payload");
    pump(mtm, Duration::from_millis(300));
    let secure_now = super::post::secure_input();
    let field_empty = window.secure.stringValue().length() == 0;
    let untouched = MacClipboard.generation() == count0;
    let posts = d.posts() - posts0;
    let seen = CMD_V_SEEN.load(Ordering::SeqCst) - seen0;
    checks.push(Check {
        name: "secure_field_draft",
        pass: r.outcome == DeliveryOutcome::Draft
            && r.draft
            && matches!(
                r.reason,
                Some(DeliveryReason::SecureField | DeliveryReason::SecureInput)
            )
            && posts == 0
            && seen == 0
            && field_empty
            && untouched,
        detail: json!({
            "receipt": r, "facts": f, "posts": posts, "cmd_v_keydowns_seen": seen,
            "secure_field_empty": field_empty, "clipboard_generation_unchanged": untouched,
            "secure_event_input_during_take": secure_now,
        }),
    });
    window.focus_plain(mtm);
    pump(mtm, Duration::from_millis(200));

    // 5 · An external app through CGEventPostToPid: TextEdit.
    checks.push(textedit(mtm, d));
    window.close();

    let end = board_snapshot();
    checks.push(clipboard_check("clipboard_unchanged_final", &before, &end));
    drop(sentinel);
    json!({
        "ax_trusted": ax,
        "post_event_access": post,
        "secure_event_input_at_start": secure_at_start,
        "stalled_reads": d.stalled_reads(),
    })
}

pub(super) fn inserted_exact(r: &DeliveryReceipt) -> bool {
    r.outcome == DeliveryOutcome::Inserted && r.evidence == DeliveryEvidence::ExactText
}

pub(super) fn stats(v: &mut [u64]) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_unstable();
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    json!({ "n": v.len(), "p50": at(0.5), "p95": at(0.95), "max": v[v.len() - 1] })
}

/// One press-to-receipt cycle, pumping main throughout (as the agent's loop would).
pub(super) fn deliver(
    mtm: MainThreadMarker,
    d: &Deliverer,
    g: u64,
    text: &str,
) -> (DeliveryReceipt, AttemptFacts) {
    deliver_with(mtm, d, g, text, None, &mut || ())
}

/// [`deliver`] with an optional forced route, calling `tick` on every pump turn
/// until the receipt arrives (S10 polls its independent readback there).
pub(super) fn deliver_with(
    mtm: MainThreadMarker,
    d: &Deliverer,
    g: u64,
    text: &str,
    route: Option<parliq_deliver::PasteRoute>,
    tick: &mut dyn FnMut(),
) -> (DeliveryReceipt, AttemptFacts) {
    let mut prepared = d.prepare(GestureId(g));
    if let Some(route) = route {
        prepared.force_route(route);
    }
    pump(mtm, Duration::from_millis(20));
    let (tx, rx) = mpsc::channel();
    d.deliver(prepared, text.to_owned(), move |r, f| {
        let _ = tx.send((r, f));
    });
    let t = Instant::now();
    loop {
        pump(mtm, Duration::from_millis(4));
        tick();
        if let Ok(x) = rx.try_recv() {
            return x;
        }
        if t.elapsed() > Duration::from_secs(10) {
            // The coordinator never answered: report it as a failed probe cycle.
            let r = parliq_deliver::outcome::recovered_receipt(
                parliq_core::DeliveryAttemptId::new(),
                GestureId(g),
                true,
                true,
            );
            return (r, AttemptFacts::default());
        }
    }
}

fn textedit(mtm: MainThreadMarker, d: &Deliverer) -> Check {
    let was_running = !NSRunningApplication::runningApplicationsWithBundleIdentifier(
        &NSString::from_str(TEXTEDIT),
    )
    .is_empty();
    let path =
        std::env::temp_dir().join(format!("parliq-deliver-probe-{}.txt", std::process::id()));
    let _ = std::fs::write(&path, "");
    let opened = std::process::Command::new("open")
        .args(["-a", "TextEdit"])
        .arg(&path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let t = Instant::now();
    let front = || {
        NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .and_then(|a| a.bundleIdentifier())
            .is_some_and(|b| b.to_string() == TEXTEDIT)
    };
    while !front() && t.elapsed() < Duration::from_secs(10) {
        pump(mtm, Duration::from_millis(50));
    }
    pump(mtm, Duration::from_millis(800));
    let mut receipts = Vec::new();
    let mut expected = String::new();
    let mut all_exact = front();
    for (i, payload) in ["Hello from Parliq. ", "Naïve café 😀 ", "e\u{301}nd"]
        .iter()
        .enumerate()
    {
        let (r, f) = deliver(mtm, d, 900 + i as u64, payload);
        all_exact &= inserted_exact(&r) && f.target_bundle.as_deref() == Some(TEXTEDIT);
        expected.push_str(payload);
        receipts.push(json!({ "receipt": r, "facts": f }));
    }
    pump(mtm, Duration::from_millis(400));
    let pid = NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|a| a.processIdentifier());
    let document = pid.and_then(|pid| d.read_focused_value(pid));
    let doc_ok = document.as_deref() == Some(expected.as_str());
    if !was_running {
        for app in NSRunningApplication::runningApplicationsWithBundleIdentifier(
            &NSString::from_str(TEXTEDIT),
        ) {
            app.forceTerminate();
        }
    }
    let _ = std::fs::remove_file(&path);
    Check {
        name: "textedit_exact_text",
        pass: opened && all_exact && doc_ok,
        detail: json!({
            "opened": opened, "was_running": was_running, "frontmost": front(),
            "document": document, "expected": expected, "attempts": receipts,
        }),
    }
}

fn clipboard_check(
    name: &'static str,
    before: &Option<Snapshot>,
    after: &Option<Snapshot>,
) -> Check {
    let markers = after.as_ref().is_some_and(|s| {
        s.items.iter().flatten().any(|f| {
            f.ty == super::ATTEMPT_MARKER
                || super::clipboard::MANAGER_MARKERS.contains(&f.ty.as_str())
        })
    });
    Check {
        name,
        pass: before.is_some() && before == after && !markers,
        detail: json!({
            "identical_items_types_and_bytes": before.is_some() && before == after,
            "parliq_markers_left": markers,
            "after": after.as_ref().map(describe),
        }),
    }
}

pub(super) fn describe(s: &Snapshot) -> Value {
    json!(
        s.items
            .iter()
            .map(|item| item
                .iter()
                .map(|f| json!({"type": f.ty, "bytes": f.data.len()}))
                .collect::<Vec<_>>())
            .collect::<Vec<_>>()
    )
}

pub(super) fn board_snapshot() -> Option<Snapshot> {
    // The probe owns the board's content here, so a main-thread read cannot stall.
    MacClipboard.snapshot().ok().map(|(s, _)| s)
}

/// Two items, several types, binary bytes: the board the user "had copied".
pub(super) fn write_sentinel() -> Retained<NSPasteboard> {
    let pb = NSPasteboard::generalPasteboard();
    let a = NSPasteboardItem::new();
    a.setString_forType(
        &NSString::from_str("parliq sentinel · keep me"),
        &NSString::from_str("public.utf8-plain-text"),
    );
    a.setData_forType(
        &NSData::with_bytes(&[0, 1, 2, 254, 255, 0, 7]),
        &NSString::from_str("app.parliq.test.binary"),
    );
    let b = NSPasteboardItem::new();
    b.setData_forType(
        &NSData::with_bytes(br"{\rtf1\ansi second {\b item}}"),
        &NSString::from_str("public.rtf"),
    );
    b.setString_forType(
        &NSString::from_str("second item"),
        &NSString::from_str("public.utf8-plain-text"),
    );
    pb.clearContents();
    let objs: Vec<&ProtocolObject<dyn NSPasteboardWriting>> =
        vec![ProtocolObject::from_ref(&*a), ProtocolObject::from_ref(&*b)];
    pb.writeObjects(&NSArray::from_slice(&objs));
    pb
}

/// Pumps the main run loop (AppKit events and the main dispatch queue) for `dur`,
/// counting ⌘V key-downs that reach this app.
pub(super) fn pump(mtm: MainThreadMarker, dur: Duration) {
    let app = NSApplication::sharedApplication(mtm);
    let deadline = Instant::now() + dur;
    while Instant::now() < deadline {
        let until = NSDate::dateWithTimeIntervalSinceNow(0.002);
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
            if ev.r#type() == NSEventType::KeyDown
                && ev.modifierFlags().contains(NSEventModifierFlags::Command)
                && ev
                    .charactersIgnoringModifiers()
                    .is_some_and(|c| c.to_string() == "v")
            {
                CMD_V_SEEN.fetch_add(1, Ordering::SeqCst);
            }
            app.sendEvent(&ev);
        }
    }
}

/// An accessory app has no menu bar, so ⌘V needs an Edit menu whose Paste item
/// carries the key equivalent (S9 finding).
pub(super) fn install_edit_menu(mtm: MainThreadMarker) {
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
    edit_item.setSubmenu(Some(&edit));
    main.addItem(&edit_item);
    NSApplication::sharedApplication(mtm).setMainMenu(Some(&main));
}

pub(super) struct ProbeWindow {
    window: Retained<NSWindow>,
    plain: Retained<NSTextField>,
    pub(super) secure: Retained<NSSecureTextField>,
}

impl ProbeWindow {
    pub(super) fn new(mtm: MainThreadMarker) -> Self {
        let rect = NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(520.0, 120.0));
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
            window.setTitle(&NSString::from_str("Parliq delivery probe"));
            let plain = NSTextField::initWithFrame(
                NSTextField::alloc(mtm),
                NSRect::new(NSPoint::new(20.0, 70.0), NSSize::new(480.0, 28.0)),
            );
            let secure = NSSecureTextField::initWithFrame(
                NSSecureTextField::alloc(mtm),
                NSRect::new(NSPoint::new(20.0, 25.0), NSSize::new(480.0, 28.0)),
            );
            if let Some(content) = window.contentView() {
                content.addSubview(&plain);
                content.addSubview(&secure);
            }
            Self {
                window,
                plain,
                secure,
            }
        }
    }

    fn activate(&self, mtm: MainThreadMarker) {
        let app = NSApplication::sharedApplication(mtm);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        self.window.makeKeyAndOrderFront(None);
    }

    pub(super) fn focus_plain(&self, mtm: MainThreadMarker) {
        self.activate(mtm);
        self.window.makeFirstResponder(Some(&self.plain));
    }

    fn focus_secure(&self, mtm: MainThreadMarker) {
        self.activate(mtm);
        self.window.makeFirstResponder(Some(&self.secure));
    }

    /// Replaces the text and puts the caret at its end, as a user would.
    pub(super) fn set_plain(&self, mtm: MainThreadMarker, s: &str) {
        self.plain.setStringValue(&NSString::from_str(s));
        self.focus_plain(mtm);
        let len = s.encode_utf16().count();
        self.select_plain(len, 0);
    }

    fn select_plain(&self, start: usize, len: usize) {
        if let Some(editor) = self.plain.currentEditor() {
            editor.setSelectedRange(NSRange::new(start, len));
        }
    }

    pub(super) fn plain(&self) -> String {
        self.plain.stringValue().to_string()
    }

    pub(super) fn close(&self) {
        self.window.close();
    }
}
