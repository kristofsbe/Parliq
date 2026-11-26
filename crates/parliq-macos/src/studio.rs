//! Opening Studio from the agent (08 · Packaging: the agent opens the embedded bundle by
//! URL through LaunchServices; 13 §3.3.1 launch).
//!
//! Studio is its own process and bundle (`Contents/Helpers/<Studio>.app`). LaunchServices
//! reuses a running instance (it comes to the front); the tab switch for an already running
//! Studio is an IPC `Navigate` event once IPC lands (02b). The agent keeps no handle on
//! Studio: nothing here stays resident, so the agent's footprint doesn't change while
//! Studio runs.

use objc2_app_kit::{NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_foundation::{NSArray, NSBundle, NSString};
use parliq_core::Profile;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum StudioError {
    #[error("Studio isn't in this bundle ({0}); run the packaged app")]
    Missing(PathBuf),
}

/// `Contents/Helpers/<Studio>.app` inside the running agent bundle.
pub fn bundle_path(profile: Profile) -> PathBuf {
    let app = NSBundle::mainBundle().bundlePath().to_string();
    Path::new(&app)
        .join("Contents/Helpers")
        .join(format!("{}.app", profile.studio_name()))
}

/// Opens Studio with `args` (e.g. `--data-dir <store> --tab history`). Returns at once;
/// LaunchServices launches or activates it asynchronously. **Thread:** any.
pub fn open(profile: Profile, args: &[String]) -> Result<(), StudioError> {
    let path = bundle_path(profile);
    if !path.is_dir() {
        return Err(StudioError::Missing(path));
    }
    let url =
        objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let config = NSWorkspaceOpenConfiguration::configuration();
    config.setActivates(true);
    config.setCreatesNewApplicationInstance(false);
    let args: Vec<_> = args.iter().map(|a| NSString::from_str(a)).collect();
    config.setArguments(&NSArray::from_retained_slice(&args));
    NSWorkspace::sharedWorkspace()
        .openApplicationAtURL_configuration_completionHandler(&url, &config, None);
    tracing::info!(path = %path.display(), "opening Studio");
    Ok(())
}
