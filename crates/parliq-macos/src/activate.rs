//! The editor's Send destination (13 §2.8 `⌘↩`, 06 · Editor Send): which app is frontmost,
//! and the one cooperative activation Parliq ever performs, on the user's explicit Send.

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSRunningApplication, NSWorkspace,
};
use objc2_foundation::NSString;
use parliq_platform::Destination;
use std::time::{Duration, Instant};

/// The frontmost app, as a destination (bundle id and its localized name). Any thread:
/// `frontmostApplication` is safe off main. Parliq itself is never a destination.
pub fn frontmost() -> Option<Destination> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    let bundle_id = app.bundleIdentifier()?.to_string();
    if bundle_id.starts_with("app.parliq.") {
        return None;
    }
    let name = app
        .localizedName()
        .map(|n| n.to_string())
        .unwrap_or_else(|| bundle_id.rsplit('.').next().unwrap_or_default().to_owned());
    Some(Destination { bundle_id, name })
}

/// The destination's display name, for a take's frozen target (`→ <name>`).
pub fn destination(bundle_id: &str) -> Option<Destination> {
    let apps = NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(
        bundle_id,
    ));
    let name = apps
        .firstObject()
        .and_then(|a| a.localizedName())?
        .to_string();
    Some(Destination {
        bundle_id: bundle_id.to_owned(),
        name,
    })
}

/// 06 Editor Send: yield activation to the destination and ask it to activate (no
/// ignoring-other-apps flag), scheduled on main; then wait at most `wait` for it to be the
/// frontmost app. **Thread:** any but main (it blocks for up to `wait`).
pub fn activate(bundle_id: &str, wait: Duration) -> bool {
    let id = bundle_id.to_owned();
    DispatchQueue::main().exec_async(move || {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let apps =
            NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(&id));
        let Some(app) = apps.firstObject() else {
            return;
        };
        NSApplication::sharedApplication(mtm).yieldActivationToApplication(&app);
        app.activateWithOptions(NSApplicationActivationOptions::empty());
    });
    let deadline = Instant::now() + wait;
    loop {
        let front = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .and_then(|a| a.bundleIdentifier())
            .is_some_and(|b| b.to_string() == bundle_id);
        if front {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
