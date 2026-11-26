//! The agent's main-thread shell: accessory activation and the `NSStatusItem`.
//!
//! Rune (through winit) owns `NSApplication` and the main loop; the status item
//! is scheduled onto that loop's first turn (13 §3.1.3 · Main thread).

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength};
use objc2_foundation::{NSBundle, NSString};
use parliq_core::Profile;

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

/// Main-thread-only menu bar item and its retained menu.
pub struct MenuBar {
    _item: Retained<NSStatusItem>,
    _menu: Retained<NSMenu>,
}

impl MenuBar {
    /// Builds the status item. **Thread:** main only (enforced by `MainThreadMarker`).
    pub fn new(mtm: MainThreadMarker, profile: Profile, build_id: &str) -> Self {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            let glyph = if profile == Profile::Dev {
                "◆ dev"
            } else {
                "◆"
            };
            button.setTitle(&NSString::from_str(glyph));
        }

        let menu = NSMenu::new(mtm);
        let header = format!("{} {}", profile.app_name(), env!("CARGO_PKG_VERSION"));
        menu.addItem(&menu_item(mtm, &header, None, ""));
        menu.addItem(&menu_item(mtm, &format!("build {build_id}"), None, ""));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        // `terminate:` with a nil target reaches NSApplication through the responder chain.
        menu.addItem(&menu_item(mtm, "Quit Parliq", Some(sel!(terminate:)), "q"));
        item.setMenu(Some(&menu));
        Self {
            _item: item,
            _menu: menu,
        }
    }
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
pub fn install_menu_bar(build_id: &str) -> Result<(), AgentError> {
    let mtm = MainThreadMarker::new().ok_or(AgentError::NotMainThread)?;
    let profile = running_profile();
    let bar = MenuBar::new(mtm, profile, build_id);
    MENU_BAR.with(|slot| *slot.borrow_mut() = Some(bar));
    tracing::info!(
        bundle_id = profile.agent_bundle_id(),
        build_id,
        "menu bar installed"
    );
    Ok(())
}
