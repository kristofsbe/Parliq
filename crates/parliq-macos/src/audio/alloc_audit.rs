//! Counts heap allocations made on the audio callback thread while a callback
//! runs (12 §S8 pass criterion 1: "0 RT-callback allocations").
//!
//! libmalloc calls the exported `malloc_logger` hook for every allocation and
//! free in every zone (it is what `MallocStackLogging` uses). S8 installs a
//! hook that compares the calling thread with the one currently inside a
//! capture callback. That catches allocations from Apple's own code inside
//! `AudioUnitRender` as well as ours. The hook is installed only in S8 mode;
//! the daily agent never touches it. Callbacks mark themselves with
//! [`enter`]/[`exit`], which are two relaxed atomic stores when no audit runs.

use super::ffi::thread_id;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

type MallocLogger = unsafe extern "C" fn(u32, usize, usize, usize, usize, u32);

unsafe extern "C" {
    static mut malloc_logger: Option<MallocLogger>;
}

const MALLOC_LOG_TYPE_ALLOCATE: u32 = 2;
const MALLOC_LOG_TYPE_DEALLOCATE: u32 = 4;

static ACTIVE: AtomicBool = AtomicBool::new(false);
/// True while our hook occupies `malloc_logger`.
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// Thread currently inside a capture callback (0 = none).
static IN_CALLBACK: AtomicUsize = AtomicUsize::new(0);
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static FREES: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn hook(kind: u32, _a1: usize, _a2: usize, _a3: usize, _res: usize, _skip: u32) {
    let t = IN_CALLBACK.load(Ordering::Relaxed);
    if t == 0 || t != thread_id() {
        return;
    }
    if kind & MALLOC_LOG_TYPE_ALLOCATE != 0 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
    }
    if kind & MALLOC_LOG_TYPE_DEALLOCATE != 0 {
        FREES.fetch_add(1, Ordering::Relaxed);
    }
}

/// Marks the calling thread as inside a capture callback.
#[inline]
pub fn enter() {
    if ACTIVE.load(Ordering::Relaxed) {
        IN_CALLBACK.store(thread_id(), Ordering::Relaxed);
    }
}

#[inline]
pub fn exit() {
    if ACTIVE.load(Ordering::Relaxed) {
        IN_CALLBACK.store(0, Ordering::Relaxed);
    }
}

/// Result of an audit window.
#[derive(Clone, Copy, Debug, Default)]
pub struct AuditCounts {
    pub allocs: u64,
    pub frees: u64,
}

/// Installs the hook. Returns `false` (and installs nothing) when another
/// logger is already present, e.g. under `MallocStackLogging`.
pub fn install() -> bool {
    // SAFETY: `malloc_logger` is a plain exported function pointer in
    // libsystem_malloc; S8 installs it once from the main thread before any
    // capture starts and removes it after every capture stopped.
    unsafe {
        let slot = &raw mut malloc_logger;
        if slot.read().is_some() {
            return false;
        }
        slot.write(Some(hook));
    }
    INSTALLED.store(true, Ordering::Release);
    ALLOCS.store(0, Ordering::Relaxed);
    FREES.store(0, Ordering::Relaxed);
    ACTIVE.store(true, Ordering::Release);
    true
}

pub fn uninstall() {
    ACTIVE.store(false, Ordering::Release);
    IN_CALLBACK.store(0, Ordering::Relaxed);
    if INSTALLED.swap(false, Ordering::AcqRel) {
        // SAFETY: as in `install`; the slot still holds our hook.
        unsafe { (&raw mut malloc_logger).write(None) };
    }
}

pub fn counts() -> AuditCounts {
    AuditCounts {
        allocs: ALLOCS.load(Ordering::Relaxed),
        frees: FREES.load(Ordering::Relaxed),
    }
}

/// Proves the hook sees allocations: marks this thread, allocates through the
/// Rust global allocator, and checks the counter moved. Returns the count.
pub fn self_test() -> u64 {
    let before = counts().allocs;
    enter();
    let v: Vec<u8> = Vec::with_capacity(4096);
    std::hint::black_box(&v);
    drop(v);
    exit();
    let after = counts();
    // Reset so the self-test never pollutes the capture count.
    ALLOCS.store(0, Ordering::Relaxed);
    FREES.store(0, Ordering::Relaxed);
    after.allocs - before
}
