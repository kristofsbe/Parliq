//! `parliq-target`: the instrumented target app (10 §1.2, 08 · End-to-end harness).
//!
//! One window with a plain-text `NSTextView` and an Edit menu (⌘V reaches the view
//! through the menu's key equivalent, exactly as in a normal app). Every text change is
//! appended to `--out <file.jsonl>` with the full exact text and the Mach host time in ns
//! (`mach_absolute_time` × timebase: the agent's `now_ns` and key-event clock), stamped
//! first thing in the change notification. Focus changes are logged too, so a report can
//! tell when a paste could not have landed here. Needs no TCC permission.
//!
//! Lines: `{"event":"ready","t_ns":…,"pid":…}`, `{"event":"change","seq":…,"t_ns":…,
//! "text":"…"}`, `{"event":"focus","key":true|false,"t_ns":…}`,
//! `{"event":"active","active":true|false,"t_ns":…}`.

#[cfg(target_os = "macos")]
fn main() {
    if let Err(e) = mac::run() {
        eprintln!("parliq-target: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    let _ = serde_json::Value::Null;
    eprintln!("parliq-target runs on macOS (10 §1.2)");
    std::process::exit(2);
}

#[cfg(target_os = "macos")]
mod mac {
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, MainThreadOnly, sel};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSApplicationDidBecomeActiveNotification,
        NSApplicationDidFinishLaunchingNotification, NSApplicationDidResignActiveNotification,
        NSBackingStoreType, NSMenu, NSMenuItem, NSSecureTextField, NSTextDidChangeNotification,
        NSTextView, NSWindow, NSWindowDidBecomeKeyNotification, NSWindowDidResignKeyNotification,
        NSWindowStyleMask,
    };
    use objc2_foundation::{
        NSNotification, NSNotificationCenter, NSPoint, NSRect, NSSize, NSString, ns_string,
    };
    use serde_json::{Value, json};
    use std::cell::RefCell;
    use std::fs::File;
    use std::io::Write;
    use std::ptr::NonNull;
    use std::rc::Rc;

    #[repr(C)]
    #[derive(Default)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn mach_absolute_time() -> u64;
        fn mach_timebase_info(info: *mut Timebase) -> i32;
    }

    /// Mach host time in ns, computed exactly like `parliq_macos::audio::ffi::now_ns`.
    fn now_ns(tb: &Timebase) -> u64 {
        // SAFETY: no preconditions; reads the commpage clock.
        let ticks = unsafe { mach_absolute_time() };
        (u128::from(ticks) * u128::from(tb.numer) / u128::from(tb.denom.max(1))) as u64
    }

    struct Log {
        file: File,
        tb: Timebase,
        seq: u64,
    }

    impl Log {
        fn write(&mut self, mut v: Value) {
            if let Some(o) = v.as_object_mut() {
                o.entry("t_ns").or_insert(json!(now_ns(&self.tb)));
            }
            // Flushed per line (no fsync): the harness reads the file while we run.
            let _ = writeln!(self.file, "{v}");
            let _ = self.file.flush();
        }
    }

    fn arg(flag: &str) -> Option<String> {
        let args: Vec<String> = std::env::args().collect();
        let i = args.iter().position(|a| a == flag)?;
        args.get(i + 1).cloned()
    }

    fn menu_item(
        mtm: MainThreadMarker,
        title: &str,
        action: &str,
        key: &str,
    ) -> Retained<NSMenuItem> {
        let sel = match action {
            "paste" => sel!(paste:),
            "selectAll" => sel!(selectAll:),
            _ => sel!(terminate:),
        };
        // SAFETY: each selector is implemented by the responder chain (text view / app).
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(sel),
                &NSString::from_str(key),
            )
        }
    }

    fn main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
        let main = NSMenu::new(mtm);
        let app_item = NSMenuItem::new(mtm);
        let app_menu = NSMenu::new(mtm);
        app_menu.addItem(&menu_item(mtm, "Quit Parliq Target", "terminate", "q"));
        app_item.setSubmenu(Some(&app_menu));
        main.addItem(&app_item);
        let edit_item = NSMenuItem::new(mtm);
        let edit = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Edit"));
        edit.addItem(&menu_item(mtm, "Paste", "paste", "v"));
        edit.addItem(&menu_item(mtm, "Select All", "selectAll", "a"));
        edit_item.setSubmenu(Some(&edit));
        main.addItem(&edit_item);
        main
    }

    pub fn run() -> Result<(), String> {
        let out = arg("--out").ok_or("usage: parliq-target --out <file.jsonl>")?;
        let mtm = MainThreadMarker::new().ok_or("must start on the main thread")?;
        let file = File::create(&out).map_err(|e| format!("{out}: {e}"))?;
        let mut tb = Timebase::default();
        // SAFETY: valid out-pointer.
        unsafe { mach_timebase_info(&raw mut tb) };
        let log = Rc::new(RefCell::new(Log { file, tb, seq: 0 }));

        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        app.setMainMenu(Some(&main_menu(mtm)));

        let frame = NSRect::new(NSPoint::new(160.0, 240.0), NSSize::new(720.0, 300.0));
        let style =
            NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Resizable;
        // SAFETY: plain initializer on a fresh allocation, on main.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we keep `window` retained for the life of the process.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Parliq Target"));
        let text = NSTextView::initWithFrame(
            NSTextView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), frame.size),
        );
        // Plain text, no substitutions: the bytes we log are the bytes we were given.
        text.setRichText(false);
        text.setAutomaticQuoteSubstitutionEnabled(false);
        text.setAutomaticDashSubstitutionEnabled(false);
        text.setAutomaticTextReplacementEnabled(false);
        text.setAutomaticSpellingCorrectionEnabled(false);
        text.setContinuousSpellCheckingEnabled(false);
        text.setAutomaticTextCompletionEnabled(false);
        // `--secure`: a password field instead (06: secure fields are never pasted into;
        // nothing about its contents is logged).
        let secure = std::env::args().any(|a| a == "--secure");
        let field = secure.then(|| {
            let f = NSSecureTextField::initWithFrame(
                NSSecureTextField::alloc(mtm),
                NSRect::new(NSPoint::new(20.0, 130.0), NSSize::new(680.0, 24.0)),
            );
            f.setEditable(true);
            f
        });
        match &field {
            Some(f) => {
                let view = objc2_app_kit::NSView::initWithFrame(
                    objc2_app_kit::NSView::alloc(mtm),
                    NSRect::new(NSPoint::new(0.0, 0.0), frame.size),
                );
                view.addSubview(f);
                window.setContentView(Some(&view));
            }
            None => window.setContentView(Some(&text)),
        }
        let center = NSNotificationCenter::defaultCenter();
        let mut tokens = Vec::new();
        {
            let (log, view) = (log.clone(), text.clone());
            let block = RcBlock::new(move |_n: NonNull<NSNotification>| {
                let mut l = log.borrow_mut();
                let t = now_ns(&l.tb);
                l.seq += 1;
                let seq = l.seq;
                let s = view.string().to_string();
                l.write(json!({ "event": "change", "seq": seq, "t_ns": t, "text": s }));
            });
            let obj: &AnyObject = text.as_ref();
            // SAFETY: the name is AppKit's constant; the block lives as long as the token.
            tokens.push(unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(NSTextDidChangeNotification),
                    Some(obj),
                    None,
                    &block,
                )
            });
        }
        // Focus and activation, registered before the window is ordered front so the
        // first key change is logged too. `ready` follows launch completion.
        let win: &AnyObject = window.as_ref();
        let ap: &AnyObject = app.as_ref();
        for (name, obj, line) in [
            // SAFETY (all four): AppKit's notification-name constants.
            (
                unsafe { NSWindowDidBecomeKeyNotification },
                win,
                json!({ "event": "focus", "key": true }),
            ),
            (
                unsafe { NSWindowDidResignKeyNotification },
                win,
                json!({ "event": "focus", "key": false }),
            ),
            (
                unsafe { NSApplicationDidBecomeActiveNotification },
                ap,
                json!({ "event": "active", "active": true }),
            ),
            (
                unsafe { NSApplicationDidResignActiveNotification },
                ap,
                json!({ "event": "active", "active": false }),
            ),
            (
                unsafe { NSApplicationDidFinishLaunchingNotification },
                ap,
                json!({ "event": "ready", "pid": std::process::id() }),
            ),
        ] {
            let log = log.clone();
            let block = RcBlock::new(move |_n: NonNull<NSNotification>| {
                log.borrow_mut().write(line.clone());
            });
            // SAFETY: as above.
            tokens.push(unsafe {
                center.addObserverForName_object_queue_usingBlock(
                    Some(name),
                    Some(obj),
                    None,
                    &block,
                )
            });
        }
        window.makeKeyAndOrderFront(None);
        match &field {
            Some(f) => window.makeFirstResponder(Some(f)),
            None => window.makeFirstResponder(Some(&text)),
        };
        app.activate();
        app.run();
        drop(tokens);
        Ok(())
    }
}
