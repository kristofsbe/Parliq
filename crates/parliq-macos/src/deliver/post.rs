//! Target freeze, the physical-modifier check and the ⌘V post (06 steps 1 and 3).

use super::ffi;
use super::keymap::{self, PasteChord};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGPreflightPostEventAccess,
};
use parliq_deliver::ProcessLaunchIdentity;
use parliq_platform::{DeliverError, PasteSender, SYNTHETIC_EVENT_TAG};

/// The target frozen at the physical press: the frontmost application.
#[derive(Clone, Debug)]
pub struct FrozenTarget {
    pub pid: i32,
    pub bundle_id: Option<String>,
    pub launch: ProcessLaunchIdentity,
    app: Retained<NSRunningApplication>,
}

fn launch_identity(app: &NSRunningApplication) -> ProcessLaunchIdentity {
    let us = app
        .launchDate()
        .map(|d| (d.timeIntervalSince1970() * 1e6) as i64)
        .unwrap_or(0);
    ProcessLaunchIdentity(us)
}

impl FrozenTarget {
    /// Any thread: `frontmostApplication` is safe to read off main.
    pub fn frontmost() -> Option<Self> {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        Some(Self {
            pid: app.processIdentifier(),
            bundle_id: app.bundleIdentifier().map(|s| s.to_string()),
            launch: launch_identity(&app),
            app,
        })
    }

    /// The process still runs with the same launch identity (PID reuse fails).
    pub fn alive(&self) -> bool {
        !self.app.isTerminated() && launch_identity(&self.app) == self.launch
    }

    /// The target is still the frontmost application.
    pub fn front(&self) -> bool {
        NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .is_some_and(|a| {
                a.processIdentifier() == self.pid && launch_identity(&a) == self.launch
            })
    }
}

/// Physical modifiers that would turn ⌘V into another chord (caps lock and Fn excluded).
pub fn modifiers_held() -> bool {
    let held = CGEventSource::flags_state(CGEventSourceStateID::HIDSystemState);
    let mask = CGEventFlags::MaskCommand
        | CGEventFlags::MaskAlternate
        | CGEventFlags::MaskControl
        | CGEventFlags::MaskShift;
    held.0 & mask.0 != 0
}

pub fn secure_input() -> bool {
    // SAFETY: argument-free query.
    unsafe { ffi::IsSecureEventInputEnabled() }
}

/// The two prepared events of one ⌘V, built on main just before posting.
pub struct EventPair {
    down: CFRetained<CGEvent>,
    up: CFRetained<CGEvent>,
}

impl EventPair {
    pub fn new(keycode: u16) -> Option<Self> {
        // A private source: the events never inherit the session's modifier state.
        let source = CGEventSource::new(CGEventSourceStateID::Private);
        let make = |down| {
            let ev = CGEvent::new_keyboard_event(source.as_deref(), keycode, down)?;
            CGEvent::set_flags(Some(&ev), CGEventFlags::MaskCommand);
            CGEvent::set_integer_value_field(
                Some(&ev),
                CGEventField::EventSourceUserData,
                SYNTHETIC_EVENT_TAG,
            );
            Some(ev)
        };
        Some(Self {
            down: make(true)?,
            up: make(false)?,
        })
    }

    /// Posts down then up to `pid` (route `to_pid`). Void API: a return is dispatch
    /// evidence only.
    pub fn post_to(&self, pid: i32) {
        CGEvent::post_to_pid(pid, Some(&self.down));
        CGEvent::post_to_pid(pid, Some(&self.up));
    }

    /// Posts down then up at the HID event tap (route `hid`): the event reaches
    /// whatever app is frontmost, so the caller checks the target first.
    pub fn post_hid(&self) {
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&self.down));
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&self.up));
    }
}

/// The CGEvent `PasteSender`. **Thread:** main (holds a `MainThreadMarker`).
#[derive(Clone, Copy)]
pub struct MacPaste {
    pub mtm: MainThreadMarker,
}

impl PasteSender for MacPaste {
    type Prepared = PasteChord;
    type Destination = i32;

    fn prepare(&self) -> Result<PasteChord, DeliverError> {
        keymap::resolve(self.mtm).map_err(DeliverError::LayoutUnavailable)
    }

    fn is_current(&self, op: &PasteChord) -> bool {
        keymap::current_source_id(self.mtm).unwrap_or_default() == op.source_id
    }

    fn post_paste(&self, op: &PasteChord, pid: &i32) -> Result<(), DeliverError> {
        if !CGPreflightPostEventAccess() {
            return Err(DeliverError::PostNotPermitted);
        }
        let pair = EventPair::new(op.keycode)
            .ok_or_else(|| DeliverError::Platform("CGEventCreateKeyboardEvent failed".into()))?;
        pair.post_to(*pid);
        Ok(())
    }
}
