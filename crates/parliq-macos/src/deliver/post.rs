//! Target freeze, the physical-modifier check and the ⌘V post (06 steps 1 and 3).

use super::ffi;
use super::keymap::{self, PasteChord};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSRunningApplication, NSWorkspace};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGPreflightPostEventAccess,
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

/// The prepared events of one ⌘V, built on main just before posting: the V
/// down/up pair, plus the Command key's own down/up for the HID route.
pub struct EventPair {
    down: CFRetained<CGEvent>,
    up: CFRetained<CGEvent>,
    cmd_down: CFRetained<CGEvent>,
    cmd_up: CFRetained<CGEvent>,
}

/// `kVK_Command` (left Command).
const COMMAND_KEYCODE: u16 = 55;

impl EventPair {
    pub fn new(keycode: u16) -> Option<Self> {
        // A private source: the events never inherit the session's modifier state.
        let source = CGEventSource::new(CGEventSourceStateID::Private);
        let make = |key, down, flags| {
            let ev = CGEvent::new_keyboard_event(source.as_deref(), key, down)?;
            CGEvent::set_flags(Some(&ev), flags);
            CGEvent::set_integer_value_field(
                Some(&ev),
                CGEventField::EventSourceUserData,
                SYNTHETIC_EVENT_TAG,
            );
            Some(ev)
        };
        let cmd = CGEventFlags::MaskCommand;
        let cmd_down = make(COMMAND_KEYCODE, true, cmd)?;
        let cmd_up = make(COMMAND_KEYCODE, false, CGEventFlags(0))?;
        for ev in [&cmd_down, &cmd_up] {
            CGEvent::set_type(Some(ev), CGEventType::FlagsChanged);
        }
        Some(Self {
            down: make(keycode, true, cmd)?,
            up: make(keycode, false, cmd)?,
            cmd_down,
            cmd_up,
        })
    }

    /// Posts down then up to `pid` (route `to_pid`). Void API: a return is dispatch
    /// evidence only.
    pub fn post_to(&self, pid: i32) {
        CGEvent::post_to_pid(pid, Some(&self.down));
        CGEvent::post_to_pid(pid, Some(&self.up));
    }

    /// Posts Command down, V down/up, Command up at the HID event tap (route `hid`).
    /// The event reaches whatever app is frontmost, so the caller checks the target
    /// first. The Command pair is required: HID-tap events update the system's
    /// modifier state, and a bare ⌘-flagged V pair leaves Command held there, so
    /// every later chord (and the next take's modifier check) sees ⌘ (S10 finding).
    pub fn post_hid(&self) {
        for ev in [&self.cmd_down, &self.down, &self.up, &self.cmd_up] {
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(ev));
        }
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
