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

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
    CGPreflightListenEventAccess,
};
use objc2_foundation::{NSDistributedNotificationCenter, NSNotification, NSString};
use parliq_core::settings::KeyName;
use parliq_platform::{Edge, EdgeMailbox, EdgeSource, HotkeyError, HotkeySource, KeyEdge};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU8, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// `kCGEventSourceUserData` on every event Parliq posts (shared with delivery).
pub use parliq_platform::SYNTHETIC_EVENT_TAG as PARLIQ_EVENT_TAG;

const KEY_ESCAPE: i64 = 53;
/// Default ANSI positions; updated live from the active keyboard layout (review 2026-11-28 B18).
const DEFAULT_KEY_V: i64 = 9;
const DEFAULT_KEY_E: i64 = 14;
const DEFAULT_KEY_R: i64 = 15;
const DEFAULT_KEY_Z: i64 = 6;

/// Lock-free pending critical edge when the coordinator's bounded mailbox was temporarily
/// full (review 2026-11-28 B4: never permanently drop `TalkUp`, `Esc`, `Invalidated`, `Chord`).
const PENDING_NONE: u8 = 0;
const PENDING_CHORD: u8 = 1;
const PENDING_TALK_UP: u8 = 2;
const PENDING_ESC: u8 = 3;
const PENDING_INVALIDATED: u8 = 4;

fn pending_code(edge: Edge) -> Option<u8> {
    match edge {
        Edge::Chord => Some(PENDING_CHORD),
        Edge::TalkUp => Some(PENDING_TALK_UP),
        Edge::Esc => Some(PENDING_ESC),
        Edge::Invalidated => Some(PENDING_INVALIDATED),
        _ => None,
    }
}

fn decode_pending(code: u8) -> Option<Edge> {
    match code {
        PENDING_CHORD => Some(Edge::Chord),
        PENDING_TALK_UP => Some(Edge::TalkUp),
        PENDING_ESC => Some(Edge::Esc),
        PENDING_INVALIDATED => Some(Edge::Invalidated),
        _ => None,
    }
}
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
    /// Active-layout keycodes for `⌃⌥V/E/R/Z`, updated on main when the input source changes
    /// (review 2026-11-28 B18).
    key_v: AtomicI64,
    key_e: AtomicI64,
    key_r: AtomicI64,
    key_z: AtomicI64,
    /// Pending critical edge retained when the bounded mailbox was full, retried from the
    /// tap thread until delivered (review 2026-11-28 B4).
    pending_kind: AtomicU8,
    pending_ns: AtomicU64,
    ordinal: AtomicU64,
    overflow: AtomicU64,
    tap: AtomicPtr<CFMachPort>,
}

impl Shared {
    fn try_send(&self, edge: Edge, host_ns: u64) -> bool {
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
        ok
    }

    /// Retries any previously overflowed critical edge before offering a newer one.
    fn flush_pending(&self) -> bool {
        let code = self.pending_kind.load(Ordering::Acquire);
        let Some(edge) = decode_pending(code) else {
            return true;
        };
        let host_ns = self.pending_ns.load(Ordering::Acquire);
        if self.try_send(edge, host_ns) {
            let _ = self.pending_kind.compare_exchange(
                code,
                PENDING_NONE,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
            true
        } else {
            false
        }
    }

    fn has_pending(&self) -> bool {
        self.pending_kind.load(Ordering::Acquire) != PENDING_NONE
    }

    fn offer(&self, edge: Edge, host_ns: u64) -> bool {
        // A still-pending older edge goes first: a newer edge never overtakes it (the
        // reducer must see an overflowed TalkUp before the next TalkDown).
        if self.flush_pending() && self.try_send(edge, host_ns) {
            return true;
        }
        if let Some(code) = pending_code(edge) {
            let cur = self.pending_kind.load(Ordering::Acquire);
            // Higher priority wins (Invalidated > Esc > TalkUp > Chord); same priority keeps
            // the original physical timestamp of the first release/cancel.
            if code > cur {
                self.pending_ns.store(host_ns, Ordering::Release);
                self.pending_kind.store(code, Ordering::Release);
            }
        }
        false
    }

    fn set_shortcut_keys(&self, keys: crate::deliver::keymap::ShortcutKeys) {
        self.key_v.store(keys.v, Ordering::Relaxed);
        self.key_e.store(keys.e, Ordering::Relaxed);
        self.key_r.store(keys.r, Ordering::Relaxed);
        self.key_z.store(keys.z, Ordering::Relaxed);
    }

    /// Reconciles physical talk-key state after tap disable or system resume (06,
    /// review 2026-11-28 B7): if the key is physically up, emits a reconciled `TalkUp` so
    /// the reducer never stays stuck in `WaitUp`; if still down, keeps `talk_down = true`
    /// so the real release emits `TalkUp`.
    fn reconcile_key_state(&self, now_ns: u64) {
        let code = self.talk.code.load(Ordering::Relaxed);
        let physically_down = u16::try_from(code).ok().is_some_and(|k| {
            CGEventSource::key_state(CGEventSourceStateID::CombinedSessionState, k)
        });
        let (next_down, emit_up) = reconcile_after_invalidation(physically_down);
        self.talk_down.store(next_down, Ordering::Relaxed);
        self.bare.store(next_down, Ordering::Relaxed);
        if emit_up {
            self.offer(Edge::TalkUp, now_ns);
        }
    }
}

/// Pure reconciliation decision after tap disable / sleep resume (review 2026-11-28 B7).
/// Returns `(keep_talk_down, emit_reconciled_talk_up)`.
fn reconcile_after_invalidation(physically_down: bool) -> (bool, bool) {
    if physically_down {
        (true, false)
    } else {
        (false, true)
    }
}

/// The macOS talk-key source.
pub struct TapHotkey {
    talk: Arc<TalkSpec>,
    shared: Option<Arc<Shared>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    input_source_observer: Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

// SAFETY: `input_source_observer` is only removed on Stop/Drop; its block only dispatches
// to the main queue.
unsafe impl Send for TapHotkey {}

impl Default for TapHotkey {
    fn default() -> Self {
        Self {
            talk: Arc::new(TalkSpec::new(KeyName::RightOption)),
            shared: None,
            stop: Arc::default(),
            thread: None,
            input_source_observer: None,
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

    /// Reconciles physical talk-key state with the OS after wake/unlock (review 2026-11-28 B7).
    pub fn reconcile(&self) {
        if let Some(s) = &self.shared {
            s.reconcile_key_state(crate::audio::ffi::now_ns());
        }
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
fn paste_last_ready(pending: bool, chord_held: i64, key_v: i64, flags: u64) -> bool {
    pending && chord_held != key_v && (flags & PASTE_BLOCKING_MODS) == 0
}

fn match_global_shortcut(
    key: i64,
    keys: crate::deliver::keymap::ShortcutKeys,
    paste_last_eligible: bool,
    recover_eligible: bool,
) -> Option<Edge> {
    if key == keys.v && paste_last_eligible {
        Some(Edge::PasteLast)
    } else if key == keys.e {
        Some(Edge::ToggleEditor)
    } else if key == keys.r {
        Some(Edge::ToggleRealtime)
    } else if key == keys.z && recover_eligible {
        Some(Edge::RecoverCancelled)
    } else {
        None
    }
}

fn refresh_shortcuts_on_main(shared: Arc<Shared>) {
    DispatchQueue::main().exec_async(move || {
        if let Some(mtm) = MainThreadMarker::new() {
            shared.set_shortcut_keys(crate::deliver::keymap::resolve_shortcut_keys(mtm));
        }
    });
}

/// Re-enables a disabled tap and tells the coordinator: the gesture can't trust its edges
/// now. Runs on the tap thread (from the callback, or the health check in [`run_tap`]).
fn reenable(s: &Shared, tap: &CFMachPort) {
    CGEvent::tap_enable(tap, true);
    s.pending_paste_last.store(false, Ordering::Release);
    let now = crate::audio::ffi::now_ns();
    s.offer(Edge::Invalidated, now);
    // Reconcile physical key state so a key released while disabled doesn't leave
    // HoldReducer stuck in WaitUp (review 2026-11-28 B7).
    s.reconcile_key_state(now);
}

/// How often the tap thread checks that macOS hasn't disabled the tap without telling it.
const TAP_HEALTH_EVERY: Duration = Duration::from_secs(2);

unsafe extern "C-unwind" fn callback(
    _proxy: CGEventTapProxy,
    ty: CGEventType,
    event: NonNull<CGEvent>,
    user: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `user` is the `Shared` the tap thread keeps alive (an `Arc` it holds) for as
    // long as the tap exists.
    let s = unsafe { &*(user as *const Shared) };
    s.flush_pending();
    let pass = event.as_ptr();
    if ty.0 == TAP_DISABLED_BY_TIMEOUT || ty.0 == TAP_DISABLED_BY_USER_INPUT {
        let tap = s.tap.load(Ordering::Acquire);
        if let Some(tap) = NonNull::new(tap) {
            // SAFETY: the tap outlives its callbacks.
            reenable(s, unsafe { tap.as_ref() });
        }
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
    let key_v = s.key_v.load(Ordering::Relaxed);
    if s.talk.rebound.swap(false, Ordering::Acquire) {
        s.talk_down.store(false, Ordering::Relaxed);
    }
    let talk = s.talk_down.load(Ordering::Relaxed);
    let bare = s.bare.load(Ordering::Relaxed);
    if ty == CGEventType::FlagsChanged {
        if key == s.talk.code.load(Ordering::Relaxed) {
            let down = flags & s.talk.device.load(Ordering::Relaxed) != 0;
            if down && !talk {
                let is_bare = flags & s.talk.others.load(Ordering::Relaxed) == 0;
                if is_bare {
                    if s.offer(Edge::TalkDown, t) {
                        s.talk_down.store(true, Ordering::Relaxed);
                        s.bare.store(true, Ordering::Relaxed);
                    }
                } else {
                    s.talk_down.store(true, Ordering::Relaxed);
                    s.bare.store(false, Ordering::Relaxed);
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
            key_v,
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
        let keys = crate::deliver::keymap::ShortcutKeys {
            v: key_v,
            e: s.key_e.load(Ordering::Relaxed),
            r: s.key_r.load(Ordering::Relaxed),
            z: s.key_z.load(Ordering::Relaxed),
        };
        let global = match_global_shortcut(
            key,
            keys,
            s.paste_last_eligible.load(Ordering::Relaxed),
            s.recover_eligible.load(Ordering::Relaxed),
        );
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
        if key == key_v
            && paste_last_ready(
                s.pending_paste_last.load(Ordering::Acquire),
                -1,
                key_v,
                flags,
            )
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
            key_v: AtomicI64::new(DEFAULT_KEY_V),
            key_e: AtomicI64::new(DEFAULT_KEY_E),
            key_r: AtomicI64::new(DEFAULT_KEY_R),
            key_z: AtomicI64::new(DEFAULT_KEY_Z),
            pending_kind: AtomicU8::new(PENDING_NONE),
            pending_ns: AtomicU64::new(0),
            ordinal: AtomicU64::new(0),
            overflow: AtomicU64::new(0),
            tap: AtomicPtr::new(std::ptr::null_mut()),
        });
        refresh_shortcuts_on_main(shared.clone());
        let dist_center = NSDistributedNotificationCenter::defaultCenter();
        let name = NSString::from_str("AppleSelectedInputSourcesChangedNotification");
        let obs_shared = shared.clone();
        let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
            refresh_shortcuts_on_main(obs_shared.clone());
        });
        // SAFETY: valid distributed notification center, name, nil object/queue, copied block.
        let token = unsafe {
            dist_center.addObserverForName_object_queue_usingBlock(Some(&name), None, None, &block)
        };
        self.input_source_observer = Some(token);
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
        if let Some(token) = self.input_source_observer.take() {
            let dist_center = NSDistributedNotificationCenter::defaultCenter();
            let obj: &AnyObject = token.as_ref();
            // SAFETY: token came from `addObserverForName_object_queue_usingBlock`.
            unsafe { dist_center.removeObserver(obj) };
        }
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
    let mut checked = std::time::Instant::now();
    let mut found_disabled = false;
    while !stop.load(Ordering::SeqCst) {
        let timeout = if shared.has_pending() { 0.01 } else { 0.5 };
        // SAFETY: CoreFoundation mode constant.
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, timeout, false);
        shared.flush_pending();
        // macOS normally sends a "tap disabled" event, but a tap can also end up disabled
        // with no event at all (Hex 7737701), which left the talk key dead until a
        // restart. A cheap poll on the thread that already wakes every 0.5 s catches it.
        if checked.elapsed() >= TAP_HEALTH_EVERY {
            checked = std::time::Instant::now();
            if CGEvent::tap_is_enabled(&tap) {
                found_disabled = false;
            } else if !found_disabled {
                found_disabled = true;
                tracing::warn!("hotkey tap found disabled without an event; re-enabling");
                reenable(shared, &tap);
            } else {
                // Still disabled (e.g. a revoked grant): keep trying, quietly, without
                // interrupting the coordinator again every check.
                CGEvent::tap_enable(&tap, true);
            }
        }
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
        assert!(!paste_last_ready(false, -1, DEFAULT_KEY_V, 0));
        assert!(!paste_last_ready(
            true,
            DEFAULT_KEY_V,
            DEFAULT_KEY_V,
            ctrl_opt
        ));
        assert!(!paste_last_ready(true, -1, DEFAULT_KEY_V, ctrl_opt));
        assert!(!paste_last_ready(
            true,
            -1,
            DEFAULT_KEY_V,
            CGEventFlags::MaskControl.0
        ));
        assert!(!paste_last_ready(true, DEFAULT_KEY_V, DEFAULT_KEY_V, 0));
        assert!(paste_last_ready(true, -1, DEFAULT_KEY_V, 0));
        // Non-blocking flags (e.g., CapsLock/Fn) don't block Paste Last.
        assert!(paste_last_ready(
            true,
            -1,
            DEFAULT_KEY_V,
            CGEventFlags::MaskAlphaShift.0
        ));
    }

    // review 2026-11-28 B4: a TalkUp dropped when the bounded mailbox is full is retained
    // in the lock-free pending slot and delivered with its original timestamp once space opens.
    #[test]
    fn overflowed_talk_up_is_retried_without_loss() {
        use std::sync::Mutex;
        struct BoundedBox {
            cap: usize,
            items: Arc<Mutex<Vec<KeyEdge>>>,
        }
        impl EdgeMailbox for BoundedBox {
            fn offer(&self, edge: KeyEdge) -> bool {
                let mut g = self.items.lock().unwrap();
                if g.len() >= self.cap {
                    return false;
                }
                g.push(edge);
                true
            }
        }
        let items = Arc::new(Mutex::new(Vec::new()));
        let shared = Shared {
            mailbox: Box::new(BoundedBox {
                cap: 1,
                items: items.clone(),
            }),
            talk: Arc::new(TalkSpec::new(KeyName::RightOption)),
            talk_down: AtomicBool::new(true),
            bare: AtomicBool::new(true),
            gesture_active: AtomicBool::new(true),
            paste_last_eligible: AtomicBool::new(false),
            recover_eligible: AtomicBool::new(false),
            esc_held: AtomicBool::new(false),
            chord_held: AtomicI64::new(-1),
            pending_paste_last: AtomicBool::new(false),
            key_v: AtomicI64::new(DEFAULT_KEY_V),
            key_e: AtomicI64::new(DEFAULT_KEY_E),
            key_r: AtomicI64::new(DEFAULT_KEY_R),
            key_z: AtomicI64::new(DEFAULT_KEY_Z),
            pending_kind: AtomicU8::new(PENDING_NONE),
            pending_ns: AtomicU64::new(0),
            ordinal: AtomicU64::new(0),
            overflow: AtomicU64::new(0),
            tap: AtomicPtr::new(std::ptr::null_mut()),
        };
        assert!(shared.offer(Edge::TalkDown, 100));
        // Queue is now full: TalkUp fails to enqueue and stays pending.
        assert!(!shared.offer(Edge::TalkUp, 500));
        assert!(shared.has_pending());
        // Once the coordinator drains the queue, flush_pending delivers TalkUp with t=500.
        items.lock().unwrap().clear();
        assert!(shared.flush_pending());
        assert!(!shared.has_pending());
        let got = items.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].edge, Edge::TalkUp);
        assert_eq!(got[0].host_ns, 500);
    }

    // review 2026-11-28 B7: reconciliation after tap disable keeps talk_down when the key is
    // physically still held, and emits a reconciled TalkUp when the key is already up.
    #[test]
    fn reconcile_after_invalidation_matches_physical_state() {
        assert_eq!(reconcile_after_invalidation(true), (true, false));
        assert_eq!(reconcile_after_invalidation(false), (false, true));
    }

    // review 2026-11-28 B18: global ⌃⌥ shortcuts follow active layout keycodes (e.g. AZERTY Z=13).
    #[test]
    fn global_shortcuts_follow_active_layout_keycodes() {
        let azerty = crate::deliver::keymap::ShortcutKeys {
            v: 9,
            e: 14,
            r: 15,
            z: 13,
        };
        assert_eq!(
            match_global_shortcut(13, azerty, false, true),
            Some(Edge::RecoverCancelled)
        );
        // ANSI Z (6) is W on AZERTY and must not trigger RecoverCancelled.
        assert_eq!(match_global_shortcut(6, azerty, false, true), None);
    }
}
