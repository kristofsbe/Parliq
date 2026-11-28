//! What residency needs from macOS (04 §7.2–7.3, 08 · memory pressure and QoS): the
//! `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` monitor, the startup check that clears an
//! inherited `PRIO_DARWIN_BG` policy, and the App Nap bracket held while the engine loads
//! or a take is active.

use dispatch2::{
    DispatchObject, DispatchQoS, DispatchQueue, DispatchRetained, DispatchSource, DispatchTime,
    GlobalQueueIdentifier, dispatch_source_memorypressure_flags_t as Flags,
};
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
use parliq_core::{PressureLevel, ResidencyState};
use parliq_platform::PressureMonitor;
use std::cell::RefCell;
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

// ---------------------------------------------------------------------------------------
// Memory pressure

type Handler = Box<dyn Fn(PressureLevel) + Send + Sync>;

/// `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` on the utility QoS queue (08). The handler
/// only reads the flags and calls `on_level`, which must just post.
#[derive(Default)]
pub struct DispatchPressure {
    source: Option<DispatchRetained<DispatchSource>>,
}

/// The highest level present in a `dispatch_source_get_data` value (08: process the
/// highest first).
pub fn level_from_flags(data: usize) -> Option<PressureLevel> {
    let data = data as std::ffi::c_ulong;
    if data & Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0 != 0 {
        Some(PressureLevel::Critical)
    } else if data & Flags::DISPATCH_MEMORYPRESSURE_WARN.0 != 0 {
        Some(PressureLevel::Warn)
    } else if data & Flags::DISPATCH_MEMORYPRESSURE_NORMAL.0 != 0 {
        Some(PressureLevel::Normal)
    } else {
        None
    }
}

/// The source's context: the source itself (to read its data) and the handler.
struct Context {
    source: *const DispatchSource,
    on_level: Handler,
}

extern "C" fn on_event(ctx: *mut c_void) {
    // SAFETY: `ctx` is the `Context` leaked in `start`, alive for the process; `source`
    // stays retained by it (see `start`).
    let ctx = unsafe { &*(ctx as *const Context) };
    let data = unsafe { &*ctx.source }.data();
    if let Some(level) = level_from_flags(data) {
        (ctx.on_level)(level);
    }
}

impl PressureMonitor for DispatchPressure {
    fn start(&mut self, on_level: Handler) {
        if self.source.is_some() {
            return;
        }
        // A source never runs its handler concurrently with itself, so the global utility
        // queue serializes it as well as a private queue would.
        let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            DispatchQoS::Utility,
        ));
        let mask = (Flags::DISPATCH_MEMORYPRESSURE_NORMAL.0
            | Flags::DISPATCH_MEMORYPRESSURE_WARN.0
            | Flags::DISPATCH_MEMORYPRESSURE_CRITICAL.0) as usize;
        // SAFETY: the memory-pressure source type takes handle 0 and a flags mask.
        let source = unsafe {
            DispatchSource::new(
                &raw const dispatch2::_dispatch_source_type_memorypressure as *mut _,
                0,
                mask,
                Some(&queue),
            )
        };
        // Leaked on purpose: one per process, and a cancelled source may still be running
        // its last handler, so freeing it on drop would race.
        let ctx = Box::into_raw(Box::new(Context {
            source: DispatchRetained::as_ptr(&source).as_ptr(),
            on_level,
        }));
        // SAFETY: `ctx` outlives the source (leaked); the handler reads it immutably.
        unsafe { source.set_context(ctx.cast()) };
        source.set_event_handler_f(on_event);
        source.activate();
        // Keep one extra retain for the leaked context's raw pointer.
        std::mem::forget(source.clone());
        self.source = Some(source);
    }
}

impl Drop for DispatchPressure {
    fn drop(&mut self) {
        // Stop the listener before its owner goes (08).
        if let Some(s) = self.source.take() {
            s.cancel();
        }
    }
}

// ---------------------------------------------------------------------------------------
// Process policy and thread QoS (04 §7.3)

unsafe extern "C" {
    fn getpriority(which: c_int, who: u32) -> c_int;
    fn setpriority(which: c_int, who: u32, prio: c_int) -> c_int;
    fn __error() -> *mut c_int;
}

/// `PRIO_DARWIN_PROCESS` from `<sys/resource.h>`.
const PRIO_DARWIN_PROCESS: c_int = 4;

/// What the startup check found and did (04 §7.3 rule 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ProcessPolicy {
    /// `getpriority(PRIO_DARWIN_PROCESS, 0)` at entry; non-zero is a background policy.
    pub before: i32,
    /// The value after the clear attempt (or `before` when nothing needed clearing).
    pub after: i32,
    /// `setpriority` was called.
    pub cleared: bool,
}

fn darwin_process_priority() -> i32 {
    // SAFETY: `getpriority` can legitimately return -1, so errno is cleared first.
    unsafe {
        *__error() = 0;
        getpriority(PRIO_DARWIN_PROCESS, 0)
    }
}

/// Inspects the inherited Darwin background policy and clears it if set, so the engine
/// thread's user-interactive QoS isn't clamped to E-cores (Hex's finding, 04 §7.3).
pub fn clear_background_policy() -> ProcessPolicy {
    let before = darwin_process_priority();
    if before == 0 {
        return ProcessPolicy {
            before,
            after: before,
            cleared: false,
        };
    }
    // SAFETY: affects only this process's scheduling policy.
    let rc = unsafe { setpriority(PRIO_DARWIN_PROCESS, 0, 0) };
    let after = darwin_process_priority();
    if rc != 0 || after != 0 {
        tracing::warn!(before, after, rc, "background process policy did not clear");
    }
    ProcessPolicy {
        before,
        after,
        cleared: true,
    }
}

/// The engine thread's class (04 §7.3 rule 3: user-interactive for dictation).
pub fn engine_thread_qos() {
    crate::audio::ffi::set_user_interactive_qos();
}

/// A Labs worker's job thread (02b worker protocol, 09 §1 rule 4): background QoS for
/// normal runs, user-interactive only for explicit isolated timing runs. Set before the
/// backend creates its thread pools, which inherit it.
pub fn worker_thread_qos(interactive: bool) {
    if interactive {
        crate::audio::ffi::set_user_interactive_qos();
    } else {
        crate::audio::ffi::set_background_qos();
    }
}

/// The retention job's class (08, 04 §7.3 rule 3: utility for retention).
pub fn retention_thread_qos() {
    crate::audio::ffi::set_utility_qos();
}

// ---------------------------------------------------------------------------------------
// App Nap bracket (04 §7.3 rule 2)

/// How long the activity outlives `Active`, covering the delivery tail.
const DELIVERY_TAIL: Duration = Duration::from_secs(3);

thread_local! {
    /// The held activity token. **Thread:** main only.
    static ACTIVITY: RefCell<Option<Retained<ProtocolObject<dyn NSObjectProtocol>>>> =
        const { RefCell::new(None) };
}

/// Bumped by every residency change; a delayed end only runs if nothing changed since.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Feeds the App Nap bracket from residency changes (any thread): held during `Loading`
/// and `Active`, released `DELIVERY_TAIL` after the model goes idle, so `Warm` and
/// `Parked` idle sleep is unaffected.
pub fn activity_follow(state: ResidencyState) {
    let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    match state {
        ResidencyState::Loading | ResidencyState::Active => {
            DispatchQueue::main().exec_async(begin_activity);
        }
        _ => {
            let end = move || {
                if GENERATION.load(Ordering::Acquire) == generation {
                    end_activity();
                }
            };
            match DispatchTime::try_from(DELIVERY_TAIL) {
                Ok(when) => {
                    let _ = DispatchQueue::main().after(when, end);
                }
                Err(_) => DispatchQueue::main().exec_async(end),
            }
        }
    }
}

fn begin_activity() {
    ACTIVITY.with(|a| {
        let mut a = a.borrow_mut();
        if a.is_none() {
            let reason = NSString::from_str("Parliq dictation");
            *a = Some(
                NSProcessInfo::processInfo().beginActivityWithOptions_reason(
                    NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
                    &reason,
                ),
            );
        }
    });
}

fn end_activity() {
    ACTIVITY.with(|a| {
        if let Some(token) = a.borrow_mut().take() {
            // SAFETY: `token` came from `beginActivityWithOptions:reason:`.
            unsafe { NSProcessInfo::processInfo().endActivity(&token) };
        }
    });
}

// ---------------------------------------------------------------------------------------
// Sleep, wake, session activity and screen-lock observers (03, 08 §System notifications)

/// System lifecycle transition reported to the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemEvent {
    /// System will sleep, session resigned active, or screen locked: close hardware and
    /// invalidate automatic delivery immediately.
    Suspend,
    /// System woke or session became active: refresh devices on demand.
    Resume,
}

/// Observes `NSWorkspace` sleep/wake/session notifications plus the supplemental
/// `com.apple.screenIsLocked` distributed notification (08 §System notifications).
/// **Thread:** register and drop on the main thread (or keep alive for the process).
pub struct SystemLifecycleMonitor {
    ws_tokens: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    dist_tokens: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

// SAFETY: tokens are only removed on Drop; callbacks invoke a Send+Sync closure.
unsafe impl Send for SystemLifecycleMonitor {}

impl SystemLifecycleMonitor {
    pub fn start(on_event: impl Fn(SystemEvent) + Send + Sync + 'static) -> Self {
        use block2::RcBlock;
        use objc2_app_kit::{
            NSWorkspace, NSWorkspaceDidWakeNotification,
            NSWorkspaceSessionDidBecomeActiveNotification,
            NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
        };
        use objc2_foundation::{NSDistributedNotificationCenter, NSNotification};
        use std::ptr::NonNull;
        use std::sync::Arc;

        let cb = Arc::new(on_event);
        let mut ws_tokens = Vec::new();
        let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: `NSWorkspace*Notification` are static framework notification names.
        let ws_pairs: [(&objc2_foundation::NSNotificationName, SystemEvent); 4] = unsafe {
            [
                (NSWorkspaceWillSleepNotification, SystemEvent::Suspend),
                (
                    NSWorkspaceSessionDidResignActiveNotification,
                    SystemEvent::Suspend,
                ),
                (NSWorkspaceDidWakeNotification, SystemEvent::Resume),
                (
                    NSWorkspaceSessionDidBecomeActiveNotification,
                    SystemEvent::Resume,
                ),
            ]
        };
        for (name, ev) in ws_pairs {
            let cb = cb.clone();
            let block = RcBlock::new(move |_note: NonNull<NSNotification>| cb(ev));
            // SAFETY: valid center, static name, nil object/queue, copied block.
            let token = unsafe {
                ws_center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
            };
            ws_tokens.push(token);
        }

        let mut dist_tokens = Vec::new();
        let dist_center = NSDistributedNotificationCenter::defaultCenter();
        let locked_name = NSString::from_str("com.apple.screenIsLocked");
        let cb_lock = cb;
        let lock_block =
            RcBlock::new(move |_note: NonNull<NSNotification>| cb_lock(SystemEvent::Suspend));
        // SAFETY: valid distributed center, name string, nil object/queue, copied block.
        let token = unsafe {
            dist_center.addObserverForName_object_queue_usingBlock(
                Some(&locked_name),
                None,
                None,
                &lock_block,
            )
        };
        dist_tokens.push(token);

        Self {
            ws_tokens,
            dist_tokens,
        }
    }
}

impl Drop for SystemLifecycleMonitor {
    fn drop(&mut self) {
        use objc2::runtime::AnyObject;
        use objc2_app_kit::NSWorkspace;
        use objc2_foundation::NSDistributedNotificationCenter;
        let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
        for t in self.ws_tokens.drain(..) {
            let obj: &AnyObject = t.as_ref();
            // SAFETY: token came from `ws_center.addObserverForName_object_queue_usingBlock`.
            unsafe { ws_center.removeObserver(obj) };
        }
        let dist_center = NSDistributedNotificationCenter::defaultCenter();
        for t in self.dist_tokens.drain(..) {
            let obj: &AnyObject = t.as_ref();
            // SAFETY: token came from `dist_center.addObserverForName_object_queue_usingBlock`.
            unsafe { dist_center.removeObserver(obj) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 08's "process the highest severity first" for coalesced pressure flags.
    #[test]
    fn highest_flag_wins() {
        assert_eq!(level_from_flags(0x1), Some(PressureLevel::Normal));
        assert_eq!(level_from_flags(0x3), Some(PressureLevel::Warn));
        assert_eq!(level_from_flags(0x7), Some(PressureLevel::Critical));
        assert_eq!(level_from_flags(0), None);
    }
}
