//! The talk-key event tap (06 · Hotkey state machine), the macOS [`HotkeySource`].
//!
//! An active session tap at the head of the event stream, on its own user-interactive
//! `CFRunLoop` thread. The callback only reduces sided physical key state and offers
//! timestamped edges to a bounded, non-blocking mailbox (constant time, no allocation, no
//! locks). It passes every event through except Esc while a gesture is active, whose
//! down/up pair it consumes. Events Parliq posts itself carry `kCGEventSourceUserData =
//! PARLIQ_EVENT_TAG` and are ignored.
//!
//! The talk key is the bare Right Option (06 default). A press with another modifier
//! already held is not bare and starts nothing; another key or modifier during a bare press
//! is a chord, which still reaches the focused app (Right ⌥ types `{ } [ ] | \` on AZERTY).

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType, CGPreflightListenEventAccess,
};
use parliq_core::settings::KeyName;
use parliq_platform::{Edge, EdgeMailbox, EdgeSource, HotkeyError, HotkeySource, KeyEdge};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// `kCGEventSourceUserData` on every event Parliq posts (shared with delivery).
pub use parliq_platform::SYNTHETIC_EVENT_TAG as PARLIQ_EVENT_TAG;

const KEY_ESCAPE: i64 = 53;
/// The physical V key (same position on ANSI QWERTY and Belgian AZERTY).
const KEY_V: i64 = 9;
/// `kVK_ANSI_E`, `kVK_ANSI_R`, `kVK_ANSI_Z`: physical positions, as for ⌃⌥V.
const KEY_E: i64 = 14;
const KEY_R: i64 = 15;
const KEY_Z: i64 = 6;
/// The talk key (02b `input.talk_key`): its virtual keycode, its sided `NX_DEVICE*KEYMASK`
/// bit in the event flags, and the modifiers that make its press non-bare (every other
/// modifier plus its own left-hand twin). Atomics, so a settings change never locks the
/// callback.
struct TalkSpec {
    code: AtomicI64,
    device: AtomicU64,
    others: AtomicU64,
    /// Set by a rebind: the callback forgets a press of the old key that is still down.
    rebound: AtomicBool,
}

impl TalkSpec {
    fn of(key: KeyName) -> (i64, u64, u64) {
        let (cmd, ctl, shift, alt, fnk) = (
            CGEventFlags::MaskCommand.0,
            CGEventFlags::MaskControl.0,
            CGEventFlags::MaskShift.0,
            CGEventFlags::MaskAlternate.0,
            CGEventFlags::MaskSecondaryFn.0,
        );
        match key {
            // NX_DEVICERALTKEYMASK 0x40; left option is 0x20.
            KeyName::RightOption => (61, 0x40, cmd | ctl | shift | fnk | 0x20),
            // NX_DEVICERCMDKEYMASK 0x10; left command is 0x08.
            KeyName::RightCommand => (54, 0x10, ctl | shift | alt | fnk | 0x08),
            // NX_DEVICERCTLKEYMASK 0x2000; left control is 0x01.
            KeyName::RightCtrl => (62, 0x2000, cmd | shift | alt | fnk | 0x01),
            // NX_DEVICERSHIFTKEYMASK 0x04; left shift is 0x02.
            KeyName::RightShift => (60, 0x04, cmd | ctl | alt | fnk | 0x02),
        }
    }

    fn new(key: KeyName) -> Self {
        let (code, device, others) = Self::of(key);
        Self {
            code: AtomicI64::new(code),
            device: AtomicU64::new(device),
            others: AtomicU64::new(others),
            rebound: AtomicBool::new(false),
        }
    }

    fn set(&self, key: KeyName) {
        let (code, device, others) = Self::of(key);
        self.code.store(code, Ordering::Relaxed);
        self.device.store(device, Ordering::Relaxed);
        self.others.store(others, Ordering::Relaxed);
        self.rebound.store(true, Ordering::Release);
    }
}

/// `Send + Sync` handle that rebinds the talk key live (02b `input.talk_key`), usable
/// before and after the tap starts. A press of the old key still down is forgotten: its
/// release no longer matches and produces no edge.
#[derive(Clone)]
pub struct TalkKeyHandle(Arc<TalkSpec>);

impl TalkKeyHandle {
    pub fn set(&self, key: KeyName) {
        self.0.set(key);
    }
}
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

/// State shared with the callback. Only atomics: the callback never locks.
struct Shared {
    mailbox: Box<dyn EdgeMailbox>,
    talk: Arc<TalkSpec>,
    /// The talk key is physically down.
    talk_down: AtomicBool,
    /// The current press is bare (no other modifier held at its down).
    bare: AtomicBool,
    gesture_active: AtomicBool,
    paste_last_eligible: AtomicBool,
    /// ⌃⌥Z is consumed only within 60 s of a recoverable cancel (13 §4.1).
    recover_eligible: AtomicBool,
    /// An Esc down was consumed; consume its up too.
    esc_held: AtomicBool,
    /// The key code of a consumed ⌃⌥ chord's down (V, E, R or Z), or -1; its up is
    /// consumed too (06: owned down/up pairs).
    chord_held: AtomicI64,
    /// ⌃⌥V pressed; defer firing `Edge::PasteLast` until `V` and all modifiers release so
    /// the post preflight doesn't immediately fail with `modifiers_held` (review #8).
    pending_paste_last: AtomicBool,
    ordinal: AtomicU64,
    overflow: AtomicU64,
    tap: AtomicPtr<CFMachPort>,
}

impl Shared {
    fn offer(&self, edge: Edge, host_ns: u64) {
        let ordinal = self.ordinal.fetch_add(1, Ordering::Relaxed);
        let ok = self.mailbox.offer(KeyEdge {
            edge,
            source: EdgeSource::Physical,
            host_ns,
            ordinal,
        });
        if !ok {
            self.overflow.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The macOS talk-key source.
pub struct TapHotkey {
    talk: Arc<TalkSpec>,
    shared: Option<Arc<Shared>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Default for TapHotkey {
    fn default() -> Self {
        Self {
            talk: Arc::new(TalkSpec::new(KeyName::RightOption)),
            shared: None,
            stop: Arc::default(),
            thread: None,
        }
    }
}

impl TapHotkey {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn talk_key(&self) -> TalkKeyHandle {
        TalkKeyHandle(self.talk.clone())
    }

    /// The session tap exists and its thread runs (08 · active tap probe). False before
    /// `start`, after a failed start (no Input Monitoring) and after `stop`.
    pub fn running(&self) -> bool {
        self.thread.is_some()
            && self
                .shared
                .as_ref()
                .is_some_and(|s| !s.tap.load(Ordering::Acquire).is_null())
    }

    /// Edges dropped because the mailbox was full.
    pub fn overflow(&self) -> u64 {
        self.shared
            .as_ref()
            .map_or(0, |s| s.overflow.load(Ordering::Relaxed))
    }
}

/// Modifiers that would turn a synthetic ⌘V into another chord.
const PASTE_BLOCKING_MODS: u64 = CGEventFlags::MaskCommand.0
    | CGEventFlags::MaskControl.0
    | CGEventFlags::MaskShift.0
    | CGEventFlags::MaskAlternate.0;

/// True when a deferred `⌃⌥V` is ready to fire: `V` is up and no paste-blocking modifier
/// remains physically held.
fn paste_last_ready(pending: bool, chord_held: i64, flags: u64) -> bool {
    pending && chord_held != KEY_V && (flags & PASTE_BLOCKING_MODS) == 0
}

unsafe extern "C-unwind" fn callback(
    _proxy: CGEventTapProxy,
    ty: CGEventType,
    event: NonNull<CGEvent>,
    user: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `user` is the `Shared` the tap thread keeps alive (an `Arc` it holds) for as
    // long as the tap exists.
    let s = unsafe { &*(user as *const Shared) };
    let pass = event.as_ptr();
    if ty.0 == TAP_DISABLED_BY_TIMEOUT || ty.0 == TAP_DISABLED_BY_USER_INPUT {
        // Re-enable once and tell the coordinator: the gesture can't trust its edges now.
        let tap = s.tap.load(Ordering::Acquire);
        if let Some(tap) = NonNull::new(tap) {
            // SAFETY: the tap outlives its callbacks.
            CGEvent::tap_enable(unsafe { tap.as_ref() }, true);
        }
        s.talk_down.store(false, Ordering::Relaxed);
        s.pending_paste_last.store(false, Ordering::Release);
        s.offer(Edge::Invalidated, crate::audio::ffi::now_ns());
        return pass;
    }
    // SAFETY: the event is valid for the duration of the callback.
    let ev = unsafe { event.as_ref() };
    if CGEvent::integer_value_field(Some(ev), CGEventField::EventSourceUserData) == PARLIQ_EVENT_TAG
    {
        return pass;
    }
    let key = CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventKeycode);
    let flags = CGEvent::flags(Some(ev)).0;
    let t = CGEvent::timestamp(Some(ev));
    if s.talk.rebound.swap(false, Ordering::Acquire) {
        s.talk_down.store(false, Ordering::Relaxed);
    }
    let talk = s.talk_down.load(Ordering::Relaxed);
    let bare = s.bare.load(Ordering::Relaxed);
    if ty == CGEventType::FlagsChanged {
        if key == s.talk.code.load(Ordering::Relaxed) {
            let down = flags & s.talk.device.load(Ordering::Relaxed) != 0;
            if down && !talk {
                s.talk_down.store(true, Ordering::Relaxed);
                let is_bare = flags & s.talk.others.load(Ordering::Relaxed) == 0;
                s.bare.store(is_bare, Ordering::Relaxed);
                if is_bare {
                    s.offer(Edge::TalkDown, t);
                }
            } else if !down && talk {
                s.talk_down.store(false, Ordering::Relaxed);
                if bare {
                    s.offer(Edge::TalkUp, t);
                }
            }
        } else if talk && bare {
            s.offer(Edge::Chord, t);
        }
        if paste_last_ready(
            s.pending_paste_last.load(Ordering::Acquire),
            s.chord_held.load(Ordering::Relaxed),
            flags,
        ) && s.pending_paste_last.swap(false, Ordering::AcqRel)
        {
            s.offer(Edge::PasteLast, t);
        }
        return pass;
    }
    if ty == CGEventType::KeyDown {
        let repeat =
            CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventAutorepeat) != 0;
        if key == KEY_ESCAPE && s.pending_paste_last.swap(false, Ordering::AcqRel) {
            return std::ptr::null_mut();
        }
        if key == KEY_ESCAPE && s.gesture_active.load(Ordering::Relaxed) {
            if !repeat {
                s.esc_held.store(true, Ordering::Relaxed);
                s.offer(Edge::Esc, t);
            }
            return std::ptr::null_mut();
        }
        // The ⌃⌥ globals exactly (either Option, no Command/Shift), 13 §4.1: ⌃⌥V only
        // with an eligible payload, ⌃⌥Z only within 60 s of a cancel, ⌃⌥E and ⌃⌥R always.
        let exact = CGEventFlags::MaskControl.0 | CGEventFlags::MaskAlternate.0;
        let extra = CGEventFlags::MaskCommand.0 | CGEventFlags::MaskShift.0;
        let global = match key {
            KEY_V if s.paste_last_eligible.load(Ordering::Relaxed) => Some(Edge::PasteLast),
            KEY_E => Some(Edge::ToggleEditor),
            KEY_R => Some(Edge::ToggleRealtime),
            KEY_Z if s.recover_eligible.load(Ordering::Relaxed) => Some(Edge::RecoverCancelled),
            _ => None,
        };
        if let Some(edge) = global
            && flags & exact == exact
            && flags & extra == 0
        {
            if !repeat {
                s.chord_held.store(key, Ordering::Relaxed);
                if edge == Edge::PasteLast {
                    // Wait for V and ⌃⌥ to be physically released before firing PasteLast.
                    s.pending_paste_last.store(true, Ordering::Release);
                } else {
                    s.offer(edge, t);
                }
            }
            return std::ptr::null_mut();
        }
        if talk && bare && !repeat {
            s.offer(Edge::Chord, t);
        }
        return pass;
    }
    if ty == CGEventType::KeyUp
        && s.chord_held
            .compare_exchange(key, -1, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        if key == KEY_V
            && paste_last_ready(s.pending_paste_last.load(Ordering::Acquire), -1, flags)
            && s.pending_paste_last.swap(false, Ordering::AcqRel)
        {
            s.offer(Edge::PasteLast, t);
        }
        return std::ptr::null_mut();
    }
    if ty == CGEventType::KeyUp && key == KEY_ESCAPE && s.esc_held.swap(false, Ordering::Relaxed) {
        return std::ptr::null_mut();
    }
    pass
}

fn mask(types: &[CGEventType]) -> u64 {
    types.iter().fold(0u64, |m, t| m | (1u64 << t.0))
}

impl HotkeySource for TapHotkey {
    fn start(&mut self, mailbox: Box<dyn EdgeMailbox>) -> Result<(), HotkeyError> {
        if self.thread.is_some() {
            return Ok(());
        }
        if !CGPreflightListenEventAccess() {
            return Err(HotkeyError::NotGranted);
        }
        let shared = Arc::new(Shared {
            mailbox,
            talk: self.talk.clone(),
            talk_down: AtomicBool::new(false),
            bare: AtomicBool::new(false),
            gesture_active: AtomicBool::new(false),
            paste_last_eligible: AtomicBool::new(false),
            recover_eligible: AtomicBool::new(false),
            esc_held: AtomicBool::new(false),
            chord_held: AtomicI64::new(-1),
            pending_paste_last: AtomicBool::new(false),
            ordinal: AtomicU64::new(0),
            overflow: AtomicU64::new(0),
            tap: AtomicPtr::new(std::ptr::null_mut()),
        });
        self.shared = Some(shared.clone());
        self.stop.store(false, Ordering::SeqCst);
        let stop = self.stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let thread = std::thread::Builder::new()
            .name("parliq-input".into())
            .spawn(move || run_tap(&shared, &stop, &ready_tx))
            .map_err(|e| HotkeyError::TapFailed(e.to_string()))?;
        self.thread = Some(thread);
        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                self.stop();
                Err(HotkeyError::TapFailed(e))
            }
            Err(_) => {
                self.stop();
                Err(HotkeyError::TapFailed("tap thread did not start".into()))
            }
        }
    }

    fn set_gesture_active(&self, active: bool) {
        if let Some(s) = &self.shared {
            s.gesture_active.store(active, Ordering::Relaxed);
        }
    }

    fn set_paste_last_eligible(&self, eligible: bool) {
        if let Some(s) = &self.shared {
            s.paste_last_eligible.store(eligible, Ordering::Relaxed);
        }
    }

    fn set_recover_eligible(&self, eligible: bool) {
        if let Some(s) = &self.shared {
            s.recover_eligible.store(eligible, Ordering::Relaxed);
        }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for TapHotkey {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_tap(
    shared: &Arc<Shared>,
    stop: &AtomicBool,
    ready: &std::sync::mpsc::SyncSender<Result<(), String>>,
) {
    crate::audio::ffi::set_user_interactive_qos();
    let types = mask(&[
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ]);
    let user = Arc::as_ptr(shared) as *mut c_void;
    // SAFETY: valid callback; `user` points at `shared`, which this thread keeps alive
    // until after the tap is invalidated below.
    let tap: Option<CFRetained<CFMachPort>> = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            types,
            Some(callback),
            user,
        )
    };
    let Some(tap) = tap else {
        let _ = ready.send(Err(
            "CGEventTapCreate returned NULL (Input Monitoring / Accessibility?)".into(),
        ));
        return;
    };
    shared
        .tap
        .store(CFRetained::as_ptr(&tap).as_ptr(), Ordering::Release);
    let Some(src) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
        let _ = ready.send(Err("no run loop source for the tap".into()));
        tap.invalidate();
        return;
    };
    let Some(rl) = CFRunLoop::current() else {
        let _ = ready.send(Err("no run loop".into()));
        tap.invalidate();
        return;
    };
    // SAFETY: CoreFoundation mode constants.
    rl.add_source(Some(&src), unsafe { kCFRunLoopCommonModes });
    CGEvent::tap_enable(&tap, true);
    let _ = ready.send(Ok(()));
    while !stop.load(Ordering::SeqCst) {
        // SAFETY: CoreFoundation mode constant.
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.5, false);
    }
    // Teardown order matters (S9): a tap left enabled while its loop stops sits in the
    // event path and WindowServer drops what it routes there. Disable, remove, invalidate.
    CGEvent::tap_enable(&tap, false);
    // SAFETY: CoreFoundation mode constant.
    rl.remove_source(Some(&src), unsafe { kCFRunLoopCommonModes });
    src.invalidate();
    shared.tap.store(std::ptr::null_mut(), Ordering::Release);
    tap.invalidate();
}

#[cfg(test)]
mod tests {
    use super::*;

    // review 2026-11-28 #8: ⌃⌥V defers Edge::PasteLast until both V and all paste-blocking
    // modifiers are physically released, so preflight doesn't fail with modifiers_held.
    #[test]
    fn paste_last_waits_for_v_and_modifiers_to_clear() {
        let ctrl_opt = CGEventFlags::MaskControl.0 | CGEventFlags::MaskAlternate.0;
        assert!(!paste_last_ready(false, -1, 0));
        assert!(!paste_last_ready(true, KEY_V, ctrl_opt));
        assert!(!paste_last_ready(true, -1, ctrl_opt));
        assert!(!paste_last_ready(true, -1, CGEventFlags::MaskControl.0));
        assert!(!paste_last_ready(true, KEY_V, 0));
        assert!(paste_last_ready(true, -1, 0));
        // Non-blocking flags (e.g., CapsLock/Fn) don't block Paste Last.
        assert!(paste_last_ready(true, -1, CGEventFlags::MaskAlphaShift.0));
    }
}
