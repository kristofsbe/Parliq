//! The agent's main-thread shell: accessory activation and the `NSStatusItem`.
//!
//! Rune (through winit) owns `NSApplication` and the main loop; the status item
//! is scheduled onto that loop's first turn (13 §3.1.3 · Main thread).

use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSMenu, NSMenuDelegate,
    NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSBundle, NSInteger, NSObjectProtocol, NSString};
use parliq_core::Profile;
use parliq_core::settings::OutputStyle;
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

/// One model row in the menu bar's `Model ▸` submenu (13 §3.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuModelEntry {
    pub id: String,
    pub name: String,
    pub active: bool,
}

/// Live state read when the menu opens (`menuNeedsUpdate:`, 13 §3.4).
#[derive(Clone, Debug)]
pub struct MenuSnapshot {
    pub status_line: Option<String>,
    pub editor_mode: bool,
    pub realtime: bool,
    pub style: OutputStyle,
    pub models: Vec<MenuModelEntry>,
}

impl Default for MenuSnapshot {
    fn default() -> Self {
        Self {
            status_line: None,
            editor_mode: false,
            realtime: false,
            style: OutputStyle::Light,
            models: Vec::new(),
        }
    }
}

/// What the menu's own items do. Called on main; keep them short (post and return).
pub struct MenuActions {
    /// Quit Parliq: drain the in-flight take, seal the spool, close the store, then
    /// [`terminate`] (06 Quit). Must not block main.
    pub quit: Box<dyn Fn()>,
    /// Paste Last (⌃⌥V) and the recovered-take item.
    pub paste_last: Box<dyn Fn()>,
    /// Open Studio on a tab (`"history"`, `"vocabulary"`, `"labs"`, `"settings"`, 13 §3.4).
    pub open_studio_tab: Box<dyn Fn(&'static str)>,
    /// Editor mode on/off (13 §2.8 step 1, the menu twin of ⌃⌥E).
    pub toggle_editor: Box<dyn Fn()>,
    /// Realtime text on/off (13 §2.9, the menu twin of ⌃⌥R).
    pub toggle_realtime: Box<dyn Fn()>,
    /// Recover the cancelled take into the editor (13 §2.5, the menu twin of ⌃⌥Z).
    pub recover_cancelled: Box<dyn Fn()>,
    /// Change the default cleanup style (`Style ▸`, 13 §3.4).
    pub select_style: Box<dyn Fn(OutputStyle)>,
    /// Switch the daily model by registry id (`Model ▸`, 13 §3.4).
    pub select_model: Box<dyn Fn(String)>,
    /// Live state read when the menu opens (`menuNeedsUpdate:`). Must be quick.
    pub snapshot: Box<dyn Fn() -> MenuSnapshot>,
}

const STUDIO_TABS: [&str; 4] = ["history", "vocabulary", "labs", "settings"];
const STYLES: [(OutputStyle, &str); 3] = [
    (OutputStyle::Light, "Light"),
    (OutputStyle::AsIType, "As I type"),
    (OutputStyle::Verbatim, "Verbatim"),
];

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
        /// 13 §3.4: the status line, checkmarks and Model submenu update only on open.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, _menu: &NSMenu) {
            refresh_menu(self.ivars());
        }
    }

    impl MenuTarget {
        #[unsafe(method(pqQuit:))]
        fn pq_quit(&self, _sender: Option<&AnyObject>) {
            (self.ivars().quit)();
        }

        #[unsafe(method(pqPasteLast:))]
        fn pq_paste_last(&self, _sender: Option<&AnyObject>) {
            (self.ivars().paste_last)();
        }

        #[unsafe(method(pqOpenStudioTab:))]
        fn pq_open_studio_tab(&self, sender: Option<&AnyObject>) {
            let tab = sender
                .and_then(|s| s.downcast_ref::<NSMenuItem>())
                .and_then(|i| usize::try_from(i.tag()).ok())
                .and_then(|t| STUDIO_TABS.get(t).copied())
                .unwrap_or("history");
            (self.ivars().open_studio_tab)(tab);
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

        #[unsafe(method(pqSelectStyle:))]
        fn pq_select_style(&self, sender: Option<&AnyObject>) {
            let Some(style) = sender
                .and_then(|s| s.downcast_ref::<NSMenuItem>())
                .and_then(|i| usize::try_from(i.tag()).ok())
                .and_then(|t| STYLES.get(t).map(|(s, _)| *s))
            else {
                return;
            };
            (self.ivars().select_style)(style);
        }

        #[unsafe(method(pqSelectModel:))]
        fn pq_select_model(&self, sender: Option<&AnyObject>) {
            let Some(id) = sender
                .and_then(|s| s.downcast_ref::<NSMenuItem>())
                .and_then(|i| i.representedObject())
                .and_then(|o| o.downcast_ref::<NSString>().map(|s| s.to_string()))
            else {
                return;
            };
            (self.ivars().select_model)(id);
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
    editor_item: Retained<NSMenuItem>,
    realtime_item: Retained<NSMenuItem>,
    style_items: Vec<(OutputStyle, Retained<NSMenuItem>)>,
    model_menu: Retained<NSMenu>,
    target: Retained<MenuTarget>,
    glyph: &'static str,
}

impl MenuBar {
    /// Builds the status item (13 §3.4, AC-19.3). **Thread:** main only.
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
        // The status line (13 §3.4): bench progress, stale permissions, or active model.
        let status = menu_item(mtm, "", None, "");
        status.setHidden(true);
        menu.addItem(&status);
        menu.addItem(&NSMenuItem::separatorItem(mtm));

        // Mode toggles & Style submenu (13 §3.4, AC-19.3).
        let editor_item = menu_item(mtm, "Editor mode   ⌃⌥E", Some(sel!(pqToggleEditor:)), "");
        // SAFETY: `target` is retained by `MenuBar` for as long as the menu exists.
        unsafe { editor_item.setTarget(Some(&target)) };
        menu.addItem(&editor_item);

        let realtime_item = menu_item(
            mtm,
            "Realtime text   ⌃⌥R",
            Some(sel!(pqToggleRealtime:)),
            "",
        );
        // SAFETY: as above.
        unsafe { realtime_item.setTarget(Some(&target)) };
        menu.addItem(&realtime_item);

        let style_parent = menu_item(mtm, "Style", None, "");
        style_parent.setEnabled(true);
        let style_menu = NSMenu::new(mtm);
        let mut style_items = Vec::with_capacity(STYLES.len());
        for (tag, &(style, label)) in STYLES.iter().enumerate() {
            let si = menu_item(mtm, label, Some(sel!(pqSelectStyle:)), "");
            si.setTag(tag as NSInteger);
            // SAFETY: as above.
            unsafe { si.setTarget(Some(&target)) };
            style_menu.addItem(&si);
            style_items.push((style, si));
        }
        style_parent.setSubmenu(Some(&style_menu));
        menu.addItem(&style_parent);

        menu.addItem(&NSMenuItem::separatorItem(mtm));

        // Paste last, recovered take (when present), and recover cancelled (13 §3.4).
        let paste_last = menu_item(mtm, "Paste last   ⌃⌥V", Some(sel!(pqPasteLast:)), "");
        // SAFETY: as above.
        unsafe { paste_last.setTarget(Some(&target)) };
        menu.addItem(&paste_last);

        let recovered = menu_item(
            mtm,
            "⌁ Paste recovered take   ⌃⌥V",
            Some(sel!(pqPasteLast:)),
            "",
        );
        // SAFETY: as above.
        unsafe { recovered.setTarget(Some(&target)) };
        recovered.setHidden(true);
        menu.addItem(&recovered);

        let recover_cancelled = menu_item(
            mtm,
            "Recover cancelled take   ⌃⌥Z",
            Some(sel!(pqRecoverCancelled:)),
            "",
        );
        // SAFETY: as above.
        unsafe { recover_cancelled.setTarget(Some(&target)) };
        menu.addItem(&recover_cancelled);

        menu.addItem(&NSMenuItem::separatorItem(mtm));

        // Per-tab Studio items (13 §3.4: History ⌘1, Vocabulary ⌘2, Labs ⌘3, Settings ⌘,).
        for (tag, (title, key)) in [
            ("History…", "1"),
            ("Vocabulary…", "2"),
            ("Labs…", "3"),
            ("Settings…", ","),
        ]
        .into_iter()
        .enumerate()
        {
            let ti = menu_item(mtm, title, Some(sel!(pqOpenStudioTab:)), key);
            ti.setTag(tag as NSInteger);
            // SAFETY: as above.
            unsafe { ti.setTarget(Some(&target)) };
            menu.addItem(&ti);
        }

        // Model submenu (rebuilt on open from installed runnable models, 13 §3.4).
        let model_parent = menu_item(mtm, "Model", None, "");
        model_parent.setEnabled(true);
        let model_menu = NSMenu::new(mtm);
        model_parent.setSubmenu(Some(&model_menu));
        menu.addItem(&model_parent);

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
            editor_item,
            realtime_item,
            style_items,
            model_menu,
            target,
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

/// Refreshes status line, checkmarks and the `Model ▸` submenu on menu open. **Thread:** main.
fn refresh_menu(actions: &MenuActions) {
    let snap = (actions.snapshot)();
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    MENU_BAR.with(|slot| {
        if let Ok(slot) = slot.try_borrow()
            && let Some(bar) = slot.as_ref()
        {
            bar.status.setHidden(snap.status_line.is_none());
            bar.status.setTitle(&NSString::from_str(
                snap.status_line.as_deref().unwrap_or(""),
            ));
            let state = |on: bool| {
                if on {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                }
            };
            bar.editor_item.setState(state(snap.editor_mode));
            bar.realtime_item.setState(state(snap.realtime));
            for (style, item) in &bar.style_items {
                item.setState(state(*style == snap.style));
            }
            bar.model_menu.removeAllItems();
            if snap.models.is_empty() {
                bar.model_menu
                    .addItem(&menu_item(mtm, "No installed models", None, ""));
            } else {
                for m in &snap.models {
                    let mi = menu_item(mtm, &m.name, Some(sel!(pqSelectModel:)), "");
                    mi.setState(state(m.active));
                    let id_obj = NSString::from_str(&m.id);
                    let any: &AnyObject = &id_obj;
                    // SAFETY: `NSMenuItem` retains `representedObject` (`NSString`).
                    unsafe {
                        mi.setTarget(Some(&bar.target));
                        mi.setRepresentedObject(Some(any));
                    }
                    bar.model_menu.addItem(&mi);
                }
            }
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
