//! Dictation always wins (09 §1 rule 3, 02b §Worker protocol, 10 §3.1 #8).
//!
//! [`BenchGuard`] sits between the dictation side and a running bench:
//! - [`BenchGuard::dictation_begin`] (a physical or harness key-down) and
//!   [`BenchGuard::dictation_end`] (the take's work is done) are lock-free and
//!   allocation-free: two atomics and an unpark. The coordinator can call them inline.
//! - A guard thread, woken by `dictation_begin`, pauses the attached worker through its
//!   [`WorkerHandle`] within the grace (40 ms), falling back to the hard stop, and records
//!   which it was.
//! - The bench thread asks [`BenchGuard::admitted`] before every work unit and every
//!   `Samples` frame, and waits in [`BenchGuard::wait_admitted`] until no dictation lease
//!   is held and the quiet interval (5 s) has passed since the last release; any new press
//!   restarts that interval.

use crate::{PauseOutcome, WorkerHandle};
use parliq_core::JobId;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::Thread;
use std::time::{Duration, Instant};

/// 02b: the initial pause grace before a hard stop.
pub const PAUSE_GRACE: Duration = Duration::from_millis(40);
/// 09 §1 rule 3: the bench resumes this long after the last dictation lease is released.
pub const RESUME_QUIET: Duration = Duration::from_secs(5);

/// One pause the guard requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PauseRecord {
    /// Which press (1-based count of `dictation_begin` calls) caused it.
    pub press: u64,
    pub pid: u32,
    /// `None` when the pause request itself failed (the worker was already gone).
    pub outcome: Option<PauseOutcome>,
    /// `dictation_begin` → the guard thread picked the press up.
    pub wake_delay: Duration,
}

impl PauseRecord {
    pub fn cooperative(&self) -> bool {
        matches!(self.outcome, Some(PauseOutcome::Paused { .. }))
    }

    /// `dictation_begin` → acknowledgement or reaped child.
    pub fn total(&self) -> Option<Duration> {
        match self.outcome? {
            PauseOutcome::Paused { after, .. } | PauseOutcome::HardStopped { after } => {
                Some(self.wake_delay + after)
            }
        }
    }
}

/// The worker the bench is driving, with the pause generation it should use next.
struct Attached {
    handle: WorkerHandle,
    job: JobId,
    generation: u64,
    /// The last pause on this worker, until the bench thread takes it.
    paused: Option<PauseOutcome>,
}

struct Inner {
    base: Instant,
    /// Dictation leases held (press → take work done).
    leases: AtomicU32,
    presses: AtomicU64,
    /// `base`-relative ns of the last `dictation_begin`, for the guard's wake delay.
    last_press_ns: AtomicU64,
    /// `base`-relative ns of the last release; 0 = never.
    last_release_ns: AtomicU64,
    stop: AtomicBool,
    guard: OnceLock<Thread>,
    bench: Mutex<Option<Thread>>,
    attached: Mutex<Option<Attached>>,
    records: Mutex<Vec<PauseRecord>>,
    grace: Duration,
    quiet: Duration,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// `Clone + Send + Sync`. Dropping the last clone stops the guard thread.
#[derive(Clone)]
pub struct BenchGuard {
    inner: Arc<Inner>,
    _owner: Arc<Owner>,
}

/// Stops the guard thread when the last `BenchGuard` clone goes.
struct Owner(Weak<Inner>);

impl Drop for Owner {
    fn drop(&mut self) {
        if let Some(i) = self.0.upgrade() {
            i.stop.store(true, Ordering::Release);
            if let Some(t) = i.guard.get() {
                t.unpark();
            }
        }
    }
}

impl BenchGuard {
    /// A guard with the 02b grace and 09 quiet interval.
    pub fn new() -> std::io::Result<Self> {
        Self::with(PAUSE_GRACE, RESUME_QUIET)
    }

    pub fn with(grace: Duration, quiet: Duration) -> std::io::Result<Self> {
        let inner = Arc::new(Inner {
            base: Instant::now(),
            leases: AtomicU32::new(0),
            presses: AtomicU64::new(0),
            last_press_ns: AtomicU64::new(0),
            last_release_ns: AtomicU64::new(0),
            stop: AtomicBool::new(false),
            guard: OnceLock::new(),
            bench: Mutex::new(None),
            attached: Mutex::new(None),
            records: Mutex::new(Vec::new()),
            grace,
            quiet,
        });
        let weak = Arc::downgrade(&inner);
        let t = std::thread::Builder::new()
            .name("parliq-bench-guard".into())
            .spawn(move || guard_loop(&weak))?;
        let _ = inner.guard.set(t.thread().clone());
        Ok(Self {
            _owner: Arc::new(Owner(Arc::downgrade(&inner))),
            inner,
        })
    }

    fn now_ns(&self) -> u64 {
        // +1 so that 0 keeps meaning "never".
        self.inner.base.elapsed().as_nanos() as u64 + 1
    }

    /// Key-down (physical or harness): closes bench admission and wakes the guard thread
    /// to pause the worker. Lock-free and allocation-free; safe on the coordinator thread.
    pub fn dictation_begin(&self) {
        let i = &self.inner;
        i.leases.fetch_add(1, Ordering::AcqRel);
        i.last_press_ns.store(self.now_ns(), Ordering::Release);
        i.presses.fetch_add(1, Ordering::AcqRel);
        if let Some(t) = i.guard.get() {
            t.unpark();
        }
    }

    /// The take's work is done (or the press was abandoned): releases one lease and
    /// starts the quiet interval. Lock-free.
    pub fn dictation_end(&self) {
        let i = &self.inner;
        let _ = i
            .leases
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
        i.last_release_ns.store(self.now_ns(), Ordering::Release);
        if let Ok(b) = i.bench.try_lock()
            && let Some(t) = b.as_ref()
        {
            t.unpark();
        }
    }

    /// Time left before the bench may run again; zero when admitted.
    pub fn wait_left(&self) -> Option<Duration> {
        let i = &self.inner;
        if i.leases.load(Ordering::Acquire) > 0 {
            return None;
        }
        let last = i.last_release_ns.load(Ordering::Acquire);
        if last == 0 {
            return Some(Duration::ZERO);
        }
        let since = Duration::from_nanos(self.now_ns().saturating_sub(last));
        Some(i.quiet.saturating_sub(since))
    }

    /// No lease held and the quiet interval has passed.
    pub fn admitted(&self) -> bool {
        self.wait_left() == Some(Duration::ZERO)
    }

    /// Bench thread: blocks until admitted or `stop` is set. Returns false on stop.
    pub fn wait_admitted(&self, stop: &AtomicBool) -> bool {
        *lock(&self.inner.bench) = Some(std::thread::current());
        loop {
            if stop.load(Ordering::Acquire) {
                return false;
            }
            match self.wait_left() {
                Some(d) if d.is_zero() => return true,
                // A lost unpark costs at most a second while dictation is active.
                Some(d) => std::thread::park_timeout(d.min(Duration::from_secs(1))),
                None => std::thread::park_timeout(Duration::from_secs(1)),
            }
        }
    }

    /// Bench thread: the worker it is driving now, and the job it runs.
    pub fn attach(&self, handle: WorkerHandle, job: JobId) {
        *lock(&self.inner.attached) = Some(Attached {
            handle,
            job,
            generation: 0,
            paused: None,
        });
        // A press that came while no worker was attached still needs its pause.
        if self.inner.leases.load(Ordering::Acquire) > 0
            && let Some(t) = self.inner.guard.get()
        {
            t.unpark();
        }
    }

    pub fn detach(&self) {
        *lock(&self.inner.attached) = None;
    }

    /// Bench thread, once admitted again: the pause the guard made on the attached worker
    /// since the last call, with its generation (resume with it), if any.
    pub fn take_pause(&self) -> Option<(PauseOutcome, u64)> {
        let mut a = lock(&self.inner.attached);
        let a = a.as_mut()?;
        a.paused.take().map(|p| (p, a.generation))
    }

    /// Every pause the guard requested so far.
    pub fn records(&self) -> Vec<PauseRecord> {
        lock(&self.inner.records).clone()
    }

    pub fn presses(&self) -> u64 {
        self.inner.presses.load(Ordering::Acquire)
    }
}

fn guard_loop(weak: &Weak<Inner>) {
    loop {
        std::thread::park();
        let Some(i) = weak.upgrade() else {
            return;
        };
        if i.stop.load(Ordering::Acquire) {
            return;
        }
        // Any wake while a lease is held pauses an attached, unpaused worker: a press, or
        // a worker attached after the press (`attach` unparks too).
        let press = i.presses.load(Ordering::Acquire);
        if i.leases.load(Ordering::Acquire) == 0 {
            continue;
        }
        let woke = i.base.elapsed().as_nanos() as u64 + 1;
        let pressed = i.last_press_ns.load(Ordering::Acquire);
        // Pause outside the `attached` lock, so the bench thread never waits on it.
        let target = {
            let mut a = lock(&i.attached);
            match a.as_mut() {
                Some(a) if a.paused.is_none() && !a.handle.is_gone() => {
                    a.generation += 1;
                    Some((a.handle.clone(), a.job, a.generation))
                }
                // Already paused (an earlier press), or nothing attached yet: the bench
                // thread checks admission before its next unit or frame.
                _ => None,
            }
        };
        let Some((handle, job, generation)) = target else {
            continue;
        };
        let outcome = handle.pause(job, generation, i.grace).ok();
        if let Some(a) = lock(&i.attached).as_mut()
            && a.generation == generation
        {
            a.paused = outcome;
        }
        lock(&i.records).push(PauseRecord {
            press,
            pid: handle.pid(),
            outcome,
            wake_delay: Duration::from_nanos(woke.saturating_sub(pressed)),
        });
        tracing::info!(press, ?outcome, "bench paused for dictation");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // 09 §1 rule 3: admission closes on a press, stays closed while a lease is held, and
    // reopens only after the quiet interval since the last release (a new press restarts it).
    #[test]
    fn admission_follows_leases_and_quiet_interval() {
        let g = BenchGuard::with(PAUSE_GRACE, Duration::from_millis(80)).unwrap();
        assert!(g.admitted());
        g.dictation_begin();
        assert!(!g.admitted() && g.wait_left().is_none());
        g.dictation_end();
        assert!(!g.admitted());
        std::thread::sleep(Duration::from_millis(50));
        g.dictation_begin();
        g.dictation_end();
        std::thread::sleep(Duration::from_millis(50));
        assert!(!g.admitted(), "a new press restarts the quiet interval");
        let stop = AtomicBool::new(false);
        let t0 = Instant::now();
        assert!(g.wait_admitted(&stop));
        assert!(t0.elapsed() < Duration::from_millis(200));
        assert_eq!(g.presses(), 2);
    }
}
