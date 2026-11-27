//! The agent's live permission probes and explicit requests (08 · Permissions, 13 §2.10).
//!
//! Every status here is a preflight query: no prompt, no AX message to another app, no
//! event posted, so the onboarding checklist can poll it once a second from an IPC thread.
//! Requests run only after a user action in Studio, from the agent, so TCC attributes them
//! to the agent's identity (only the agent asks for TCC, AGENTS.md · Platform).
//!
//! The active-tap capability is the agent's own tap; the agent reports it from
//! `hotkey::TapHotkey::running`, so [`MacPermissions::status`] answers `Unknown` for it.
//!
//! **Thread:** any (IPC connection threads). Nothing here touches main.

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_app_kit::NSWorkspace;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType, kCFBooleanTrue};
use objc2_core_graphics::{
    CGPreflightListenEventAccess, CGPreflightPostEventAccess, CGRequestListenEventAccess,
    CGRequestPostEventAccess,
};
use objc2_foundation::{NSString, NSURL};
use parliq_platform::{Capability, Grant, Permissions};
use std::ffi::c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

/// The macOS [`Permissions`] implementation.
#[derive(Clone, Copy, Debug, Default)]
pub struct MacPermissions;

fn mic() -> Grant {
    // SAFETY: AVMediaTypeAudio is a framework constant; the query has no side effects.
    let status =
        unsafe { AVMediaTypeAudio.map(|t| AVCaptureDevice::authorizationStatusForMediaType(t)) };
    match status {
        Some(AVAuthorizationStatus::Authorized) => Grant::Granted,
        Some(AVAuthorizationStatus::Denied) => Grant::Denied,
        Some(AVAuthorizationStatus::Restricted) => Grant::Restricted,
        Some(_) => Grant::NotDetermined,
        None => Grant::Unknown,
    }
}

/// AX, listen and post preflights can't tell "denied" from "never asked".
fn yes_or_undetermined(granted: bool) -> Grant {
    if granted {
        Grant::Granted
    } else {
        Grant::NotDetermined
    }
}

/// `x-apple.systempreferences` anchors for Privacy & Security (stable since macOS 10.14
/// and still honoured by System Settings).
fn pane(cap: Capability) -> &'static str {
    match cap {
        Capability::Microphone => "Privacy_Microphone",
        Capability::ListenEvents | Capability::ActiveTap => "Privacy_ListenEvent",
        Capability::Accessibility | Capability::PostEvents => "Privacy_Accessibility",
    }
}

impl Permissions for MacPermissions {
    fn status(&self, cap: Capability) -> Grant {
        match cap {
            Capability::Microphone => mic(),
            // SAFETY: no arguments; a pure query.
            Capability::Accessibility => yes_or_undetermined(unsafe { AXIsProcessTrusted() }),
            Capability::ListenEvents => yes_or_undetermined(CGPreflightListenEventAccess()),
            Capability::PostEvents => yes_or_undetermined(CGPreflightPostEventAccess()),
            Capability::ActiveTap => Grant::Unknown,
        }
    }

    fn request(&self, cap: Capability) {
        match cap {
            Capability::Microphone => {
                // SAFETY: framework constant.
                let Some(t) = (unsafe { AVMediaTypeAudio }) else {
                    return;
                };
                // The answer is read by the next probe; the block only logs.
                let block = RcBlock::new(|granted: Bool| {
                    tracing::info!(granted = granted.as_bool(), "microphone request answered");
                });
                // SAFETY: valid media type; the block is copied by the framework.
                unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(t, &block) };
            }
            Capability::Accessibility => {
                // SAFETY: a one-entry CFDictionary {kAXTrustedCheckOptionPrompt: true}; the
                // key is a CFString framework constant.
                unsafe {
                    let key = &*(kAXTrustedCheckOptionPrompt as *const CFString);
                    let val: &CFType = kCFBooleanTrue
                        .map(|b| b.as_ref())
                        .unwrap_or_else(|| key.as_ref());
                    let dict = CFDictionary::from_slices(&[key], &[val]);
                    AXIsProcessTrustedWithOptions(
                        CFRetained::as_ptr(&dict).as_ptr() as *const c_void
                    );
                }
            }
            Capability::ListenEvents => {
                CGRequestListenEventAccess();
            }
            Capability::PostEvents => {
                CGRequestPostEventAccess();
            }
            // The agent restarts its own tap; there is no OS prompt for it.
            Capability::ActiveTap => {}
        }
        tracing::info!(?cap, "permission requested");
    }

    fn open_settings(&self, cap: Capability) -> Result<(), String> {
        let url = format!(
            "x-apple.systempreferences:com.apple.preference.security?{}",
            pane(cap)
        );
        let Some(u) = NSURL::URLWithString(&NSString::from_str(&url)) else {
            return Err(format!("bad settings URL {url}"));
        };
        // NSWorkspace is safe to use from any thread.
        if NSWorkspace::sharedWorkspace().openURL(&u) {
            tracing::info!(?cap, "opened System Settings");
            Ok(())
        } else {
            Err("System Settings didn't open".into())
        }
    }
}
