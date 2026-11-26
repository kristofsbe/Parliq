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
use parliq_platform::{Edge, EdgeMailbox, EdgeSource, HotkeyError, HotkeySource, KeyEdge};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// `kCGEventSourceUserData` on every event Parliq posts (shared with delivery).
pub use parliq_platform::SYNTHETIC_EVENT_TAG as PARLIQ_EVENT_TAG;

const KEY_RIGHT_OPTION: i64 = 61;
const KEY_ESCAPE: i64 = 53;
/// The physical V key (same position on ANSI QWERTY and Belgian AZERTY).
const KEY_V: i64 = 9;
/// `NX_DEVICERALTKEYMASK`: the sided bit for Right Option in the event flags.
const DEVICE_RIGHT_ALT: u64 = 0x0000_0040;
/// Modifiers that make a talk-key press non-bare (command, control, shift, left option,
/// fn); `NX_DEVICELALTKEYMASK` is 0x20.
const OTHER_MODIFIERS: u64 = CGEventFlags::MaskCommand.0
    | CGEventFlags::MaskControl.0
    | CGEventFlags::MaskShift.0
    | CGEventFlags::MaskSecondaryFn.0
    | 0x0000_0020;
const TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

/// State shared with the callback. Only atomics: the callback never locks.
struct Shared {
    mailbox: Box<dyn EdgeMailbox>,
    /// The talk key is physically down.
    talk_down: AtomicBool,
    /// The current press is bare (no other modifier held at its down).
    bare: AtomicBool,
    gesture_active: AtomicBool,
    paste_last_eligible: AtomicBool,
    /// An Esc down was consumed; consume its up too.
    esc_held: AtomicBool,
    /// A ⌃⌥V down was consumed; consume its up too (06: owned down/up pairs).
    v_held: AtomicBool,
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
#[derive(Default)]
pub struct TapHotkey {
    shared: Option<Arc<Shared>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TapHotkey {
    pub fn new() -> Self {
        Self::default()
    }

    /// Edges dropped because the mailbox was full.
    pub fn overflow(&self) -> u64 {
        self.shared
            .as_ref()
            .map_or(0, |s| s.overflow.load(Ordering::Relaxed))
    }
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
    let talk = s.talk_down.load(Ordering::Relaxed);
    let bare = s.bare.load(Ordering::Relaxed);
    if ty == CGEventType::FlagsChanged {
        if key == KEY_RIGHT_OPTION {
            let down = flags & DEVICE_RIGHT_ALT != 0;
            if down && !talk {
                s.talk_down.store(true, Ordering::Relaxed);
                let is_bare = flags & OTHER_MODIFIERS == 0;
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
        return pass;
    }
    if ty == CGEventType::KeyDown {
        let repeat =
            CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventAutorepeat) != 0;
        if key == KEY_ESCAPE && s.gesture_active.load(Ordering::Relaxed) {
            if !repeat {
                s.esc_held.store(true, Ordering::Relaxed);
                s.offer(Edge::Esc, t);
            }
            return std::ptr::null_mut();
        }
        // ⌃⌥V exactly (either Option, no Command/Shift), only when eligible.
        let exact = CGEventFlags::MaskControl.0 | CGEventFlags::MaskAlternate.0;
        let extra = CGEventFlags::MaskCommand.0 | CGEventFlags::MaskShift.0;
        if key == KEY_V
            && flags & exact == exact
            && flags & extra == 0
            && s.paste_last_eligible.load(Ordering::Relaxed)
        {
            if !repeat {
                s.v_held.store(true, Ordering::Relaxed);
                s.offer(Edge::PasteLast, t);
            }
            return std::ptr::null_mut();
        }
        if talk && bare && !repeat {
            s.offer(Edge::Chord, t);
        }
        return pass;
    }
    if ty == CGEventType::KeyUp && key == KEY_V && s.v_held.swap(false, Ordering::Relaxed) {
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
            talk_down: AtomicBool::new(false),
            bare: AtomicBool::new(false),
            gesture_active: AtomicBool::new(false),
            paste_last_eligible: AtomicBool::new(false),
            esc_held: AtomicBool::new(false),
            v_held: AtomicBool::new(false),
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
