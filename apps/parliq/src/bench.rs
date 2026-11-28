//! The agent-side bench thread (09 §1 rule 3, 10 §3.1 #8): a looping Labs bench driven
//! through `parliq-worker`, which dictation always pre-empts.
//!
//! The coordinator's busy edge (key-down → every take's work done) feeds
//! [`parliq_labs::admission::BenchGuard`] through [`BenchHost::busy_hook`]: two atomics
//! and an unpark, off the release path. The guard's own thread pauses the worker within
//! the 40 ms grace, or freezes it (`SIGSTOP` through the platform's `ProcessSuspend`), or
//! hard-stops it without one; the worker is thawed and the bench resumes 5 s after the
//! last take. Memory pressure kills a frozen worker ([`BenchHost::pressure_hook`]).
//!
//! The loop keeps one worker for as long as it runs (`RunOptions::repeat`): the model
//! loads once, a cooperative pause or a freeze resumes on the same worker, and only a hard
//! stop, a kill past the freeze limit or memory pressure respawns it (ADR-088).
//!
//! The guard thread exists only once a bench has started. The harness starts and stops
//! this looping bench (`xtask perf dictation-during-bench`); Studio's Labs runs go through
//! `labs::LabsHost`, which takes the same guard ([`BenchHost::labs_guard`]).

use parliq_core::PressureLevel;
use parliq_ipc::worker::{TimingMode, VerifiedModelInput};
use parliq_labs::admission::{BenchGuard, FREEZE_LIMIT, FreezeEnd, PAUSE_GRACE, RESUME_QUIET};
use parliq_labs::bench::{
    BenchItem, Candidate, CleanupSpec, ResultSink, RunControl, RunOptions, TakeResult,
    load_wav_i16, run_candidate_with,
};
use parliq_platform::ProcessSuspend;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// What to loop: one candidate over a few clips, until stopped.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct LoopSpec {
    pub worker: PathBuf,
    pub model: VerifiedModelInput,
    pub backend: String,
    pub wavs: Vec<PathBuf>,
    #[serde(default)]
    pub threads: Option<u16>,
}

struct Running {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
    stats: Arc<Stats>,
    started: Instant,
}

#[derive(Default)]
struct Stats {
    loops: AtomicU64,
    units: AtomicU64,
    failures: AtomicU64,
    /// Workers the loop started (1 unless one failed, was hard-stopped or killed).
    workers: AtomicU64,
    last_error: Mutex<Option<String>>,
}

/// Counts the loop's units and passes; keeps nothing (a loop has no store).
struct LoopSink<'a> {
    stats: &'a Stats,
    last: u32,
}

impl ResultSink for LoopSink<'_> {
    fn commit(&mut self, r: &TakeResult) -> Result<(), String> {
        self.stats.units.fetch_add(1, Ordering::Relaxed);
        if r.ordinal == self.last {
            self.stats.loops.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct BenchHost {
    guard: Arc<OnceLock<BenchGuard>>,
    /// Serializes lazy `BenchGuard` creation so concurrent callers never spawn a duplicate thread.
    guard_init: Mutex<()>,
    run: Mutex<Option<Running>>,
    /// Freezes the worker on a missed pause grace; `None` hard-stops instead.
    suspend: Option<Arc<dyn ProcessSuspend>>,
    /// A Studio Labs run holds the bench (one bench at a time, `labs::LabsHost`).
    labs: AtomicBool,
}

impl BenchHost {
    pub fn new(suspend: Option<Arc<dyn ProcessSuspend>>) -> Self {
        Self {
            suspend,
            ..Self::default()
        }
    }

    /// Initializes or returns the shared `BenchGuard`, always wired with `self.suspend`
    /// regardless of whether a Studio Labs run or the harness loop initializes it first
    /// (review 2026-11-28 B12).
    fn ensure_guard(&self) -> Result<BenchGuard, String> {
        if let Some(g) = self.guard.get() {
            return Ok(g.clone());
        }
        let _init = self
            .guard_init
            .lock()
            .map_err(|_| "bench guard init poisoned")?;
        if let Some(g) = self.guard.get() {
            return Ok(g.clone());
        }
        let g = BenchGuard::freezing(
            PAUSE_GRACE,
            RESUME_QUIET,
            FREEZE_LIMIT,
            self.suspend.clone(),
        )
        .map_err(|e| e.to_string())?;
        let _ = self.guard.set(g.clone());
        Ok(g)
    }

    /// For the memory-pressure monitor: lock-free, a no-op until a bench has started.
    pub fn pressure_hook(&self) -> impl Fn(PressureLevel) + Send + Sync + 'static {
        let cell = self.guard.clone();
        move |level| {
            if let Some(g) = cell.get() {
                g.memory_pressure(level);
            }
        }
    }

    /// For `Coordinator::set_busy_hook`: lock-free, allocation-free, a no-op until a bench
    /// has started.
    pub fn busy_hook(&self) -> Box<dyn FnMut(bool) + Send> {
        let cell = self.guard.clone();
        Box::new(move |busy| {
            if let Some(g) = cell.get() {
                if busy {
                    g.dictation_begin();
                } else {
                    g.dictation_end();
                }
            }
        })
    }

    pub fn start(&self, spec: LoopSpec) -> Result<(), String> {
        let mut run = self.run.lock().map_err(|_| "bench state poisoned")?;
        if run.is_some() || self.labs.load(Ordering::SeqCst) {
            return Err("a bench is already running".into());
        }
        let guard = self.ensure_guard()?;
        let items = spec
            .wavs
            .iter()
            .map(|p| {
                let id = p
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                load_wav_i16(p).map(|pcm| BenchItem::external(id, pcm, None))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        if items.is_empty() {
            return Err("no clips".into());
        }
        let opts = RunOptions {
            worker_exe: spec.worker.clone(),
            worker_env: vec![("PARLIQ_WORKER_LOG".into(), "warn".into())],
            passes: 1,
            timing_mode: TimingMode::Background,
            engine_threads: spec.threads,
            prepare_timeout: Duration::from_secs(120),
            unit_timeout: Duration::from_secs(600),
            warmup: false,
            cleanup: CleanupSpec::default(),
            vocab: Vec::new(),
            repeat: true,
        };
        let cand = Candidate {
            model: spec.model,
            backend: spec.backend,
            runtime: String::new(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Stats::default());
        let (s, st) = (stop.clone(), stats.clone());
        let thread = std::thread::Builder::new()
            .name("parliq-bench".into())
            .spawn(move || {
                let last = items.len() as u32 - 1;
                // One worker for the whole loop; a new one only after a failure.
                while !s.load(Ordering::Acquire) {
                    let mut sink = LoopSink { stats: &st, last };
                    let r = run_candidate_with(
                        &opts,
                        &cand,
                        &items,
                        RunControl {
                            guard: Some(&guard),
                            stop: Some(&s),
                            sink: Some(&mut sink),
                        },
                    );
                    st.workers
                        .fetch_add(r.worker_pids.len() as u64, Ordering::Relaxed);
                    if r.status != "cancelled" {
                        st.failures.fetch_add(1, Ordering::Relaxed);
                        tracing::warn!(error = ?r.error, "bench loop failed");
                        if let Ok(mut e) = st.last_error.lock() {
                            *e = r.error.clone();
                        }
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        *run = Some(Running {
            stop,
            thread,
            stats,
            started: Instant::now(),
        });
        tracing::info!("bench started");
        Ok(())
    }

    /// The guard for a Studio Labs run (`labs::LabsHost`): the one the busy hook feeds, so
    /// dictation pre-empts that run the same way (including `self.suspend` freeze signals).
    pub fn labs_guard(&self) -> Result<BenchGuard, String> {
        self.ensure_guard()
    }

    /// A Labs run takes (`true`) or gives back the bench. Taking it fails while the
    /// looping bench runs; [`Self::start`] fails while a Labs run holds it.
    pub fn set_labs_running(&self, on: bool) -> bool {
        self.labs.store(on, Ordering::SeqCst);
        if on && self.looping() {
            self.labs.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// The harness's looping bench is running (one bench at a time).
    pub fn looping(&self) -> bool {
        self.run.lock().map(|r| r.is_some()).unwrap_or(true)
    }

    /// Stops the loop (a unit in flight is cancelled at its next gate) and summarises it.
    pub fn stop(&self) -> Value {
        let running = self.run.lock().ok().and_then(|mut r| r.take());
        let Some(r) = running else {
            return json!({ "running": false });
        };
        r.stop.store(true, Ordering::Release);
        let _ = r.thread.join();
        let mut v = self.summary(&r.stats, r.started);
        v["running"] = json!(false);
        v
    }

    pub fn status(&self) -> Value {
        match self.run.lock().ok().as_deref() {
            Some(Some(r)) => {
                let mut v = self.summary(&r.stats, r.started);
                v["running"] = json!(true);
                v
            }
            _ => json!({ "running": false }),
        }
    }

    fn summary(&self, st: &Stats, started: Instant) -> Value {
        let pauses: Vec<Value> = self
            .guard
            .get()
            .map(|g| g.records())
            .unwrap_or_default()
            .iter()
            .map(|p| {
                json!({
                    "press": p.press,
                    "pid": p.pid,
                    "cooperative": p.cooperative(),
                    "outcome": match p.outcome {
                        Some(parliq_labs::PauseOutcome::Paused { .. }) => "paused",
                        Some(parliq_labs::PauseOutcome::Frozen { .. }) => "frozen",
                        Some(parliq_labs::PauseOutcome::HardStopped { .. }) => "hard_stopped",
                        None => "worker_gone",
                    },
                    "wake_ms": p.wake_delay.as_secs_f64() * 1e3,
                    "total_ms": p.total().map(|d| d.as_secs_f64() * 1e3),
                    "frozen_ms": p.frozen_for.map(|d| d.as_secs_f64() * 1e3),
                    "freeze_end": p.freeze_end.map(|e| match e {
                        FreezeEnd::Thawed => "thawed",
                        FreezeEnd::OverLimit => "killed_over_limit",
                        FreezeEnd::MemoryPressure => "killed_memory_pressure",
                        FreezeEnd::Detached => "detached",
                        FreezeEnd::ThawFailed => "killed_thaw_failed",
                    }),
                    "lost_work": p.lost_work(),
                })
            })
            .collect();
        json!({
            "seconds": started.elapsed().as_secs_f64(),
            "loops": st.loops.load(Ordering::Relaxed),
            "units": st.units.load(Ordering::Relaxed),
            "failures": st.failures.load(Ordering::Relaxed),
            "workers": st.workers.load(Ordering::Relaxed),
            "last_error": st.last_error.lock().ok().and_then(|e| e.clone()),
            "presses": self.guard.get().map_or(0, |g| g.presses()),
            "pauses": pauses,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeSuspend;
    impl ProcessSuspend for FakeSuspend {
        fn suspend(&self, _pid: u32) -> std::io::Result<()> {
            Ok(())
        }
        fn resume(&self, _pid: u32) -> std::io::Result<()> {
            Ok(())
        }
    }

    // review 2026-11-28 B12: creating the guard via `labs_guard()` first must still wire
    // the platform `ProcessSuspend` handler so dictation freezes the worker instead of killing it.
    #[test]
    fn labs_guard_preserves_suspend_handler() {
        let host = BenchHost::new(Some(Arc::new(FakeSuspend)));
        let g = host.labs_guard().expect("labs_guard");
        assert!(g.can_freeze(), "labs_guard must carry suspend signals");
        let g2 = host.ensure_guard().expect("ensure_guard");
        assert!(g2.can_freeze());
    }
}
