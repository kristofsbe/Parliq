//! The agent's main-thread shell: accessory activation and the `NSStatusItem`.
//!
//! Rune (through winit) owns `NSApplication` and the main loop; the status item
//! is scheduled onto that loop's first turn (13 §3.1.3 · Main thread).

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSMenu, NSMenuDelegate, NSMenuItem, NSStatusBar, NSStatusItem,
    NSVariableStatusItemLength,
};
use objc2_foundation::{NSBundle, NSObjectProtocol, NSString};
use parliq_core::Profile;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("the agent shell must start on the main thread")]
    NotMainThread,
}

/// The profile this process was packaged as, from its bundle identifier.
/// Unbundled runs (`cargo run`) count as development.
pub fn running_profile() -> Profile {
    NSBundle::mainBundle()
        .bundleIdentifier()
        .and_then(|id| Profile::from_agent_bundle_id(&id.to_string()))
        .unwrap_or(Profile::Dev)
}

/// What the menu's own items do. Called on main; keep them short (post and return).
pub struct MenuActions {
    /// Quit Parliq: drain the in-flight take, seal the spool, close the store, then
    /// [`terminate`] (06 Quit). Must not block main.
    pub quit: Box<dyn Fn()>,
    /// The recovered-take item: Paste Last (⌃⌥V) delivers the recovered draft.
    pub paste_recovered: Box<dyn Fn()>,
    /// Open Studio on History (13 §3.3.1): launches the embedded Studio bundle.
    pub open_studio: Box<dyn Fn()>,
    /// Editor mode on/off (13 §2.8 step 1, the menu twin of ⌃⌥E).
    pub toggle_editor: Box<dyn Fn()>,
    /// Realtime text on/off (13 §2.9, the menu twin of ⌃⌥R).
    pub toggle_realtime: Box<dyn Fn()>,
    /// Recover the cancelled take into the editor (13 §2.5, the menu twin of ⌃⌥Z).
    pub recover_cancelled: Box<dyn Fn()>,
    /// The status line while a bench runs (13 §3.4 `bench 33/50`), read when the menu
    /// opens (`menuNeedsUpdate:`); `None` hides it. Must be quick: no I/O, short locks.
    pub status_line: Box<dyn Fn() -> Option<String>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the class adds no Drop-sensitive
    // state beyond its Rust ivars.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PQMenuTarget"]
    #[ivars = MenuActions]
    struct MenuTarget;

    unsafe impl NSObjectProtocol for MenuTarget {}

    unsafe impl NSMenuDelegate for MenuTarget {
        /// 13 §3.4: the status line updates only when the menu opens.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _menu: &NSMenu) {
            refresh_status_line(self.ivars());
        }
    }

    impl MenuTarget {
        #[unsafe(method(pqQuit:))]
        fn pq_quit(&self, _sender: Option<&AnyObject>) {
            (self.ivars().quit)();
        }

        #[unsafe(method(pqPasteRecovered:))]
        fn pq_paste_recovered(&self, _sender: Option<&AnyObject>) {
            (self.ivars().paste_recovered)();
        }

        #[unsafe(method(pqOpenStudio:))]
        fn pq_open_studio(&self, _sender: Option<&AnyObject>) {
            (self.ivars().open_studio)();
        }

        #[unsafe(method(pqToggleEditor:))]
        fn pq_toggle_editor(&self, _sender: Option<&AnyObject>) {
            (self.ivars().toggle_editor)();
        }

        #[unsafe(method(pqToggleRealtime:))]
        fn pq_toggle_realtime(&self, _sender: Option<&AnyObject>) {
            (self.ivars().toggle_realtime)();
        }

        #[unsafe(method(pqRecoverCancelled:))]
        fn pq_recover_cancelled(&self, _sender: Option<&AnyObject>) {
            (self.ivars().recover_cancelled)();
        }
    }
);

impl MenuTarget {
    fn new(mtm: MainThreadMarker, actions: MenuActions) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(actions);
        // SAFETY: NSObject's designated initializer on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

/// Main-thread-only menu bar item and its retained menu.
pub struct MenuBar {
    item: Retained<NSStatusItem>,
    menu: Retained<NSMenu>,
    recovered: Retained<NSMenuItem>,
    status: Retained<NSMenuItem>,
    _target: Retained<MenuTarget>,
    glyph: &'static str,
}

impl MenuBar {
    /// Builds the status item. **Thread:** main only (enforced by `MainThreadMarker`).
    pub fn new(
        mtm: MainThreadMarker,
        profile: Profile,
        build_id: &str,
        actions: MenuActions,
    ) -> Self {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let glyph = if profile == Profile::Dev {
            "◆ dev"
        } else {
            "◆"
        };
        if let Some(button) = item.button(mtm) {
            button.setTitle(&NSString::from_str(glyph));
        }
        let target = MenuTarget::new(mtm, actions);

        let menu = NSMenu::new(mtm);
        let header = format!("{} {}", profile.app_name(), env!("CARGO_PKG_VERSION"));
        menu.addItem(&menu_item(mtm, &header, None, ""));
        menu.addItem(&menu_item(mtm, &format!("build {build_id}"), None, ""));
        // The status line (13 §3.4): shown only while a bench runs, set on open.
        let status = menu_item(mtm, "", None, "");
        status.setHidden(true);
        menu.addItem(&status);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        // Hidden until startup recovery offers a draft (ADR: recovered takes are shown in
        // the menu bar, not the HUD).
        let recovered = menu_item(
            mtm,
            "⌁ Paste recovered take   ⌃⌥V",
            Some(sel!(pqPasteRecovered:)),
            "",
        );
        // SAFETY: the target is retained by `MenuBar` for as long as the menu exists.
        unsafe { recovered.setTarget(Some(&target)) };
        recovered.setHidden(true);
        menu.addItem(&recovered);
        let studio = menu_item(mtm, "Open Studio…", Some(sel!(pqOpenStudio:)), "1");
        // SAFETY: as above.
        unsafe { studio.setTarget(Some(&target)) };
        menu.addItem(&studio);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        // AC-19.3 quick toggles and Recover (13 §2.5, §2.8, §2.9); the keys are global
        // shortcuts through the tap, so the menu shows them without key equivalents.
        for (title, action) in [
            ("Editor mode   ⌃⌥E", sel!(pqToggleEditor:)),
            ("Realtime text   ⌃⌥R", sel!(pqToggleRealtime:)),
            ("Recover cancelled take   ⌃⌥Z", sel!(pqRecoverCancelled:)),
        ] {
            let item = menu_item(mtm, title, Some(action), "");
            // SAFETY: as above.
            unsafe { item.setTarget(Some(&target)) };
            menu.addItem(&item);
        }
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let quit = menu_item(mtm, "Quit Parliq", Some(sel!(pqQuit:)), "q");
        // SAFETY: as above.
        unsafe { quit.setTarget(Some(&target)) };
        menu.addItem(&quit);
        menu.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*target)));
        item.setMenu(Some(&menu));
        Self {
            item,
            menu,
            recovered,
            status,
            _target: target,
            glyph,
        }
    }

    /// Shows (count > 0) or hides the recovered-take item, and marks the status glyph with
    /// the draft sign `⌁` while one is on offer. **Thread:** main only.
    fn show_recovered(&self, mtm: MainThreadMarker, count: usize) {
        self.recovered.setHidden(count == 0);
        let title = if count == 0 {
            self.glyph.to_owned()
        } else {
            format!("{} ⌁", self.glyph)
        };
        if let Some(button) = self.item.button(mtm) {
            button.setTitle(&NSString::from_str(&title));
        }
    }
}

/// Sets the status line from [`MenuActions::status_line`]. **Thread:** main only.
fn refresh_status_line(actions: &MenuActions) {
    let line = (actions.status_line)();
    MENU_BAR.with(|slot| {
        if let Ok(slot) = slot.try_borrow()
            && let Some(bar) = slot.as_ref()
        {
            bar.status.setHidden(line.is_none());
            bar.status
                .setTitle(&NSString::from_str(line.as_deref().unwrap_or("")));
        }
    });
}

fn menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<objc2::runtime::Sel>,
    key: &str,
) -> Retained<NSMenuItem> {
    // SAFETY: plain initializer; `action` is either None or a selector NSApplication implements.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    };
    if action.is_none() {
        item.setEnabled(false);
    }
    item
}

thread_local! {
    /// The status item lives on main for the life of the process.
    static MENU_BAR: std::cell::RefCell<Option<MenuBar>> = const { std::cell::RefCell::new(None) };
}

/// Installs the status item. Call from the Rune loop's first turn (an
/// `AppHandle::update`), once AppKit has started. **Thread:** main only.
pub fn install_menu_bar(build_id: &str, actions: MenuActions) -> Result<(), AgentError> {
    let mtm = MainThreadMarker::new().ok_or(AgentError::NotMainThread)?;
    let profile = running_profile();
    let bar = MenuBar::new(mtm, profile, build_id, actions);
    MENU_BAR.with(|slot| *slot.borrow_mut() = Some(bar));
    tracing::info!(
        bundle_id = profile.agent_bundle_id(),
        build_id,
        "menu bar installed"
    );
    Ok(())
}

/// Shows or hides the recovered-take indicator. **Thread:** any (runs on main).
pub fn set_recovered(count: usize) {
    DispatchQueue::main().exec_async(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        MENU_BAR.with(|slot| {
            if let Some(bar) = slot.borrow().as_ref() {
                bar.show_recovered(mtm, count);
            }
        });
    });
}

/// Harness only (`{"menu":"open"}`): opens the status item's menu as a click would, so
/// an e2e recording shows it. The click starts from a run-loop timer, not from this
/// main-queue block, so the main queue keeps draining while the menu tracks.
/// **Thread:** any.
pub fn open_menu_for_harness() {
    DispatchQueue::main().exec_async(|| {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        MENU_BAR.with(|slot| {
            if let Some(bar) = slot.borrow().as_ref()
                && let Some(button) = bar.item.button(mtm)
            {
                let none: Option<&AnyObject> = None;
                // SAFETY: `performClick:` is an NSControl action taking a sender; the
                // button is retained by the status item for the life of the process.
                let _: () = unsafe {
                    msg_send![&*button, performSelector: sel!(performClick:), withObject: none, afterDelay: 0.0f64]
                };
            }
        });
    });
}

/// Harness only (`{"menu":"close"}`): closes the menu [`open_menu_for_harness`] opened.
/// **Thread:** any.
pub fn close_menu_for_harness() {
    DispatchQueue::main().exec_async(|| {
        MENU_BAR.with(|slot| {
            if let Some(bar) = slot.borrow().as_ref() {
                bar.menu.cancelTracking();
            }
        });
    });
}

/// `-[NSApplication terminate:]` on main: the process exits there. **Thread:** any.
pub fn terminate() {
    DispatchQueue::main().exec_async(terminate_on_main);
}

/// The Quit bound (06: never hang quit): terminates after `after` whatever the drain is
/// doing. **Thread:** any.
pub fn terminate_after(after: Duration) {
    match DispatchTime::try_from(after) {
        Ok(when) => {
            let _ = DispatchQueue::main().after(when, terminate_on_main);
        }
        Err(_) => terminate(),
    }
}

fn terminate_on_main() {
    if let Some(mtm) = MainThreadMarker::new() {
        tracing::info!("terminating");
        NSApplication::sharedApplication(mtm).terminate(None);
    }
}
