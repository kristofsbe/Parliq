//! Dictation always wins (09 §1 rule 3, 02b §Worker protocol, 10 §3.1 #8).
//!
//! [`BenchGuard`] sits between the dictation side and a running bench:
//! - [`BenchGuard::dictation_begin`] (a physical or harness key-down) and
//!   [`BenchGuard::dictation_end`] (the take's work is done) are lock-free and
//!   allocation-free: two atomics and an unpark. The coordinator can call them inline.
//! - A guard thread, woken by `dictation_begin`, pauses the attached worker through its
//!   [`WorkerHandle`] within the grace (40 ms). If the worker is mid-call and can't
//!   acknowledge in time, the guard freezes it (`SIGSTOP` through the agent's
//!   [`ProcessSuspend`]); without a suspender, or if the freeze fails, it hard-stops it. It
//!   records which it was.
//! - A frozen worker is thawed when admission reopens (by the guard, or by the bench thread
//!   in [`BenchGuard::take_pause`], whichever comes first), so the interrupted call finishes
//!   and the attempt continues on the same worker with its model loaded. It is killed
//!   instead once frozen longer than the freeze limit (60 s), or at once on memory
//!   pressure: a frozen worker still holds its model.
//! - The bench thread asks [`BenchGuard::admitted`] before every work unit and every
//!   `Samples` frame, and waits in [`BenchGuard::wait_admitted`] until no dictation lease
//!   is held and the quiet interval (5 s) has passed since the last release; any new press
//!   restarts that interval.

use crate::{PauseOutcome, WorkerHandle};
use parliq_core::{JobId, PressureLevel};
use parliq_platform::ProcessSuspend;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::Thread;
use std::time::{Duration, Instant};

/// 02b: the initial pause grace before a hard stop.
pub const PAUSE_GRACE: Duration = Duration::from_millis(40);
/// 09 §1 rule 3: the bench resumes this long after the last dictation lease is released.
pub const RESUME_QUIET: Duration = Duration::from_secs(5);
/// A frozen worker is killed (and later respawned) once frozen this long (ADR "bench
/// freeze"): it still holds its model (up to ~1 GiB for the ORT candidates), and a freeze
/// this long means back-to-back dictation, where a respawn's reload (≤ 2 s on mini-m4)
/// costs the bench little.
pub const FREEZE_LIMIT: Duration = Duration::from_secs(60);

/// How a freeze ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreezeEnd {
    /// Thawed when admission reopened; the attempt continued on the same worker.
    Thawed,
    /// Killed after [`FREEZE_LIMIT`].
    OverLimit,
    /// Killed on a Warn or Critical memory-pressure notification.
    MemoryPressure,
    /// The bench stopped or the worker went away while frozen.
    Detached,
    /// `SIGCONT` failed, so the worker was killed rather than left stopped.
    ThawFailed,
}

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
    /// For a freeze: how long it lasted, once it ended.
    pub frozen_for: Option<Duration>,
    pub freeze_end: Option<FreezeEnd>,
}

impl PauseRecord {
    pub fn cooperative(&self) -> bool {
        matches!(self.outcome, Some(PauseOutcome::Paused { .. }))
    }

    pub fn frozen(&self) -> bool {
        matches!(self.outcome, Some(PauseOutcome::Frozen { .. }))
    }

    /// `dictation_begin` → acknowledgement, suspended child or reaped child.
    pub fn total(&self) -> Option<Duration> {
        match self.outcome? {
            PauseOutcome::Paused { after, .. }
            | PauseOutcome::Frozen { after }
            | PauseOutcome::HardStopped { after } => Some(self.wake_delay + after),
        }
    }

    /// The bench attempt lost its in-flight work to this press: a hard stop, or a freeze
    /// that ended in a kill.
    pub fn lost_work(&self) -> bool {
        matches!(self.outcome, Some(PauseOutcome::HardStopped { .. }))
            || matches!(
                self.freeze_end,
                Some(FreezeEnd::OverLimit | FreezeEnd::MemoryPressure | FreezeEnd::ThawFailed)
            )
    }
}

/// The worker the bench is driving, with the pause generation it should use next.
struct Attached {
    handle: WorkerHandle,
    job: JobId,
    generation: u64,
    /// The last pause on this worker, until the bench thread takes it.
    paused: Option<PauseOutcome>,
    /// Its index in `records`.
    record: Option<usize>,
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
    freeze_limit: Duration,
    suspend: Option<Arc<dyn ProcessSuspend>>,
    /// Memory pressure asked to kill a frozen worker (Warn or Critical).
    shed: AtomicBool,
    /// Critical memory pressure (04 §7.2): kill any running bench worker and pause admission
    /// until pressure drops below Critical.
    critical: AtomicBool,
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
    /// A guard with the 02b grace and 09 quiet interval that hard-stops on a missed grace.
    pub fn new() -> std::io::Result<Self> {
        Self::with(PAUSE_GRACE, RESUME_QUIET)
    }

    /// Hard-stops on a missed grace (no suspender).
    pub fn with(grace: Duration, quiet: Duration) -> std::io::Result<Self> {
        Self::freezing(grace, quiet, FREEZE_LIMIT, None)
    }

    /// Freezes through `suspend` on a missed grace, killing a worker frozen longer than
    /// `freeze_limit`; `None` hard-stops instead.
    pub fn freezing(
        grace: Duration,
        quiet: Duration,
        freeze_limit: Duration,
        suspend: Option<Arc<dyn ProcessSuspend>>,
    ) -> std::io::Result<Self> {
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
            freeze_limit,
            suspend,
            shed: AtomicBool::new(false),
            critical: AtomicBool::new(false),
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

    /// Memory pressure (04 §7.2): at Warn a frozen worker is killed; at Critical any
    /// bench worker (frozen or running) is killed immediately and admission pauses until
    /// pressure drops below Critical. Lock-free; the guard thread does the kill.
    pub fn memory_pressure(&self, level: PressureLevel) {
        let was_critical = self
            .inner
            .critical
            .swap(level == PressureLevel::Critical, Ordering::AcqRel);
        if level != PressureLevel::Normal {
            self.inner.shed.store(true, Ordering::Release);
            if let Some(t) = self.inner.guard.get() {
                t.unpark();
            }
        } else if was_critical
            && let Ok(b) = self.inner.bench.try_lock()
            && let Some(t) = b.as_ref()
        {
            t.unpark();
        }
    }

    /// Whether this guard was constructed with a [`ProcessSuspend`] handler so a missed
    /// pause grace freezes the worker instead of hard-stopping it.
    pub fn can_freeze(&self) -> bool {
        self.inner.suspend.is_some()
    }

    /// Time left before the bench may run again; zero when admitted.
    pub fn wait_left(&self) -> Option<Duration> {
        self.inner.wait_left()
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
            record: None,
        });
        // A press that came while no worker was attached still needs its pause.
        if self.inner.leases.load(Ordering::Acquire) > 0
            && let Some(t) = self.inner.guard.get()
        {
            t.unpark();
        }
    }

    pub fn detach(&self) {
        let mut a = lock(&self.inner.attached);
        if let Some(a) = a.as_mut() {
            self.inner.end_freeze(a, FreezeEnd::Detached);
        }
        *a = None;
    }

    /// Bench thread, once admitted again: the pause the guard made on the attached worker
    /// since the last call, with its generation (resume with it), if any. A frozen worker
    /// is thawed here first (if the guard hasn't already); one whose thaw fails is
    /// hard-stopped and reported so.
    pub fn take_pause(&self) -> Option<(PauseOutcome, u64)> {
        let mut a = lock(&self.inner.attached);
        let a = a.as_mut()?;
        if matches!(a.paused, Some(PauseOutcome::Frozen { .. })) {
            self.inner.end_freeze(a, FreezeEnd::Thawed);
        }
        a.paused.take().map(|p| (p, a.generation))
    }

    /// Every pause the guard requested so far.
    pub fn records(&self) -> Vec<PauseRecord> {
        lock(&self.inner.records).clone()
    }

    pub fn presses(&self) -> u64 {
        self.inner.presses.load(Ordering::Acquire)
    }

    /// Configures a worker command before spawning, so a worker this guard may freeze
    /// can't outlive the agent while stopped ([`ProcessSuspend::isolate_child`]).
    pub fn prepare_spawn(&self, cmd: &mut std::process::Command) {
        if let Some(s) = self.inner.suspend.as_deref() {
            s.isolate_child(cmd);
        }
    }
}

impl Inner {
    fn wait_left(&self) -> Option<Duration> {
        if self.leases.load(Ordering::Acquire) > 0 || self.critical.load(Ordering::Acquire) {
            return None;
        }
        let last = self.last_release_ns.load(Ordering::Acquire);
        if last == 0 {
            return Some(Duration::ZERO);
        }
        let now = self.base.elapsed().as_nanos() as u64 + 1;
        let since = Duration::from_nanos(now.saturating_sub(last));
        Some(self.quiet.saturating_sub(since))
    }

    /// Ends a freeze on the attached worker: thaw it (`Thawed`) or kill it (any other
    /// end), and complete its record. A no-op unless the worker is frozen now. A failed
    /// thaw kills too, so nothing is ever left stopped.
    fn end_freeze(&self, a: &mut Attached, end: FreezeEnd) {
        if a.handle.frozen_since().is_none() {
            return;
        }
        let kill = |a: &Attached| {
            let since = a.handle.frozen_since();
            a.handle.hard_stop();
            since.map(|t| t.elapsed())
        };
        let mut end = end;
        let frozen_for = match (end, self.suspend.as_deref()) {
            (FreezeEnd::Thawed, Some(s)) => match a.handle.thaw(s) {
                Ok(d) => d,
                Err(e) => {
                    tracing::warn!(error = %e, "thaw failed; hard stop");
                    end = FreezeEnd::ThawFailed;
                    kill(a)
                }
            },
            _ => kill(a),
        };
        if end != FreezeEnd::Thawed
            && let Some(PauseOutcome::Frozen { after }) = a.paused
        {
            // The bench thread sees a hard stop and respawns.
            a.paused = Some(PauseOutcome::HardStopped { after });
        }
        if let Some(k) = a.record
            && let Some(r) = lock(&self.records).get_mut(k)
        {
            r.frozen_for = frozen_for;
            r.freeze_end = Some(end);
        }
        tracing::info!(?end, ?frozen_for, "bench worker freeze ended");
    }

    /// Guard thread: thaws a frozen worker once admission reopens (so a bench thread
    /// blocked writing to it is released), kills a frozen worker past the freeze limit or on
    /// Warn/Critical memory pressure, and kills any running worker on Critical memory
    /// pressure (04 §7.2). Returns when to look again, or `None` with nothing frozen.
    fn frozen_upkeep(&self) -> Option<Duration> {
        let shed = self.shed.swap(false, Ordering::AcqRel);
        let critical = self.critical.load(Ordering::Acquire);
        let mut a = lock(&self.attached);
        let a = a.as_mut()?;
        if !matches!(a.paused, Some(PauseOutcome::Frozen { .. })) {
            if critical && !a.handle.is_gone() {
                a.handle.hard_stop();
                a.paused = Some(PauseOutcome::HardStopped {
                    after: Duration::ZERO,
                });
                tracing::info!(
                    pid = a.handle.pid(),
                    "bench worker killed on critical memory pressure"
                );
            }
            return None;
        }
        let since = a.handle.frozen_since()?;
        let left = self.freeze_limit.saturating_sub(since.elapsed());
        if shed || critical {
            self.end_freeze(a, FreezeEnd::MemoryPressure);
            return None;
        }
        if left.is_zero() {
            self.end_freeze(a, FreezeEnd::OverLimit);
            return None;
        }
        match self.wait_left() {
            Some(d) if d.is_zero() => {
                self.end_freeze(a, FreezeEnd::Thawed);
                None
            }
            // A held lease has no deadline yet: look again within a second.
            d => Some(d.unwrap_or(Duration::from_secs(1)).min(left)),
        }
    }
}

fn guard_loop(weak: &Weak<Inner>) {
    let mut next: Option<Duration> = None;
    loop {
        match next {
            Some(d) => std::thread::park_timeout(d),
            None => std::thread::park(),
        }
        let Some(i) = weak.upgrade() else {
            return;
        };
        if i.stop.load(Ordering::Acquire) {
            return;
        }
        pause_on_press(&i);
        next = i.frozen_upkeep();
    }
}

/// Any wake while a lease is held pauses an attached, unpaused worker: a press, or a
/// worker attached after the press (`attach` unparks too).
fn pause_on_press(i: &Inner) {
    let press = i.presses.load(Ordering::Acquire);
    if i.leases.load(Ordering::Acquire) == 0 {
        return;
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
            // Thawed at admission, but the bench thread hasn't resumed it yet: its pause
            // is still pending in the worker, which may be finishing the interrupted
            // call. Freeze it again at once rather than let that call overlap the take.
            Some(a)
                if matches!(a.paused, Some(PauseOutcome::Frozen { .. }))
                    && a.handle.frozen_since().is_none()
                    && !a.handle.is_gone() =>
            {
                let t0 = Instant::now();
                let outcome = match i.suspend.as_deref().map(|s| a.handle.freeze(s)) {
                    Some(Ok(())) => PauseOutcome::Frozen {
                        after: t0.elapsed(),
                    },
                    _ => {
                        a.handle.hard_stop();
                        PauseOutcome::HardStopped {
                            after: t0.elapsed(),
                        }
                    }
                };
                a.paused = Some(outcome);
                let mut r = lock(&i.records);
                r.push(PauseRecord {
                    press,
                    pid: a.handle.pid(),
                    outcome: Some(outcome),
                    wake_delay: Duration::from_nanos(woke.saturating_sub(pressed)),
                    frozen_for: None,
                    freeze_end: None,
                });
                a.record = Some(r.len() - 1);
                None
            }
            // Already paused or frozen (an earlier press), or nothing attached yet: the
            // bench thread checks admission before its next unit or frame.
            _ => None,
        }
    };
    let Some((handle, job, generation)) = target else {
        return;
    };
    let outcome = match i.suspend.as_deref() {
        Some(s) => handle.pause_or_freeze(job, generation, i.grace, s),
        None => handle.pause(job, generation, i.grace),
    }
    .ok();
    let record = {
        let mut r = lock(&i.records);
        r.push(PauseRecord {
            press,
            pid: handle.pid(),
            outcome,
            wake_delay: Duration::from_nanos(woke.saturating_sub(pressed)),
            frozen_for: None,
            freeze_end: None,
        });
        r.len() - 1
    };
    let mut a = lock(&i.attached);
    match a.as_mut() {
        Some(a) if a.generation == generation => {
            a.paused = outcome;
            a.record = Some(record);
        }
        // Detached while pausing: never leave a worker stopped.
        _ => {
            if matches!(outcome, Some(PauseOutcome::Frozen { .. })) {
                handle.hard_stop();
            }
        }
    }
    tracing::info!(press, ?outcome, "bench paused for dictation");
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
