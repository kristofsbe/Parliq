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
    if is_parliq_own(&bundle_id) {
        return None;
    }
    let name = app
        .localizedName()
        .map(|n| n.to_string())
        .unwrap_or_else(|| bundle_id.rsplit('.').next().unwrap_or_default().to_owned());
    Some(Destination { bundle_id, name })
}

/// The editor's destination picker (13 §3.2 `→ app ▾`): the running regular apps (the ones
/// with a Dock icon), not Parliq's own, by name. **Thread:** main (the picker opens on the
/// editor's UI thread), once per opening; no observer is kept.
pub fn running_apps() -> Vec<Destination> {
    use objc2_app_kit::NSApplicationActivationPolicy;
    let mut out: Vec<Destination> = NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter(|app| app.activationPolicy() == NSApplicationActivationPolicy::Regular)
        .filter_map(|app| {
            let bundle_id = app.bundleIdentifier()?.to_string();
            if is_parliq_own(&bundle_id) {
                return None;
            }
            let name = app
                .localizedName()
                .map(|n| n.to_string())
                .unwrap_or_else(|| bundle_id.rsplit('.').next().unwrap_or_default().to_owned());
            Some(Destination { bundle_id, name })
        })
        .collect();
    // Sort Finder last so a fallback selection after a target quits picks a real app first
    // (screen review 2026-11-28 #9).
    out.sort_by_key(|d| (d.bundle_id == "com.apple.finder", d.name.to_lowercase()));
    out.dedup_by(|a, b| a.bundle_id == b.bundle_id);
    out
}

/// The app the user was in before Studio (13 §3.3.4 "add the frontmost app"): the owner
/// of the frontmost ordinary (layer 0) on-screen window that isn't Parliq's own (Studio,
/// the agent), and only a regular app. Stateless: one window-list query when Studio asks,
/// no activation observer. Owner PIDs and layers need no Screen Recording grant (window
/// titles would; none are read). **Thread:** any.
pub fn app_behind_parliq() -> Option<Destination> {
    use objc2_app_kit::NSApplicationActivationPolicy;
    use objc2_core_foundation::{CFDictionary, CFNumber};
    use objc2_core_graphics::{
        CGWindowListCopyWindowInfo, CGWindowListOption, kCGWindowLayer, kCGWindowOwnerPID,
    };
    let list = CGWindowListCopyWindowInfo(
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements,
        0,
    )?;
    // SAFETY: the statics are CoreGraphics' constant keys, valid for the process.
    let (layer_key, pid_key) = unsafe { (kCGWindowLayer, kCGWindowOwnerPID) };
    let number = |d: &CFDictionary, key: &objc2_core_foundation::CFString| -> Option<i64> {
        // SAFETY: window-info dictionaries map CFString keys to CFType values; these two
        // keys hold CFNumbers. The list is retained for the whole loop.
        let v = unsafe { d.value((key as *const objc2_core_foundation::CFString).cast()) };
        let n = unsafe { v.cast::<CFNumber>().as_ref() }?;
        n.as_i64()
    };
    for i in 0..list.count() {
        // SAFETY: CGWindowListCopyWindowInfo returns an array of CFDictionary.
        let Some(d) = (unsafe { list.value_at_index(i).cast::<CFDictionary>().as_ref() }) else {
            continue;
        };
        if number(d, layer_key) != Some(0) {
            continue;
        }
        let Some(pid) = number(d, pid_key).and_then(|p| i32::try_from(p).ok()) else {
            continue;
        };
        let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
            continue;
        };
        if app.activationPolicy() != NSApplicationActivationPolicy::Regular {
            continue;
        }
        let Some(bundle_id) = app.bundleIdentifier().map(|b| b.to_string()) else {
            continue;
        };
        if is_parliq_own(&bundle_id) {
            continue;
        }
        let name = app
            .localizedName()
            .map(|n| n.to_string())
            .unwrap_or_else(|| bundle_id.rsplit('.').next().unwrap_or_default().to_owned());
        return Some(Destination { bundle_id, name });
    }
    None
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

/// Parliq's own processes (the agent and Studio, either profile), which are never a
/// destination. Other `app.parliq.*` bundles, such as the instrumented target app, are.
fn is_parliq_own(bundle_id: &str) -> bool {
    ["app.parliq.agent", "app.parliq.studio", "app.parliq.worker"]
        .iter()
        .any(|p| bundle_id.starts_with(p))
}
