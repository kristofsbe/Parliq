//! The release clock boost (ADR-0XX, 10 §1.2 `I1`): one prespawned thread that busy-spins
//! from key-up until the take's text goes to delivery, capped, so the CPU cluster and the SoC
//! fabric are clocked up while the engine runs the terminal chunk.
//!
//! Why: on an idle Apple-silicon host the engine thread's short bursts between ANE calls
//! never ramp the clocks, and the same finalize takes 2–3× longer than on a busy host
//! (mini-m4: 36 ms quiet vs 14 ms with one busy core; `finalize_probe`). Thread QoS and the
//! Mach time-constraint policy don't change that; a busy core does. The spin is bounded by
//! the transcript hand-off and by `cap`, so it costs one core for `I0 + I1 + cleanup` per take
//! (tens of ms after a quiet release, up to ~250 ms mid-speech) and nothing while idle or
//! while the key is held.
//!
//! `start`/`stop` are constant-time (two atomics and an unpark) and never block: they are
//! called on the coordinator thread at key-up and once the text is handed to delivery.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

struct Shared {
    epoch: Instant,
    /// Spin until this many ns after `epoch`; 0 = parked.
    until_ns: AtomicU64,
}

impl Shared {
    fn now_ns(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// Handle to the boost thread. Dropping it leaves the thread parked for the process's life
/// (it holds no resources beyond its stack).
pub struct ClockBoost {
    shared: Arc<Shared>,
    thread: Thread,
    cap: Duration,
}

impl ClockBoost {
    /// Spawns the parked boost thread. `thread_init` runs first on it (the platform sets the
    /// same QoS class as the engine thread, so the spin lands on the engine's cluster).
    pub fn spawn(
        cap: Duration,
        thread_init: Option<Box<dyn FnOnce() + Send>>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            epoch: Instant::now(),
            until_ns: AtomicU64::new(0),
        });
        let s = shared.clone();
        let handle = thread::Builder::new()
            .name("parliq-boost".into())
            .spawn(move || {
                if let Some(init) = thread_init {
                    init();
                }
                loop {
                    let until = s.until_ns.load(Ordering::Acquire);
                    if until == 0 || s.now_ns() >= until {
                        // Only clear the deadline we saw; a `start` racing in keeps its own.
                        let _ = s.until_ns.compare_exchange(
                            until,
                            0,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                        if s.until_ns.load(Ordering::Acquire) == 0 {
                            thread::park();
                        }
                        continue;
                    }
                    for _ in 0..256 {
                        std::hint::spin_loop();
                    }
                }
            })?;
        Ok(Self {
            shared,
            thread: handle.thread().clone(),
            cap,
        })
    }

    /// Spins for at most `cap` from now (a running boost is extended).
    pub fn start(&self) {
        let until = self
            .shared
            .now_ns()
            .saturating_add(u64::try_from(self.cap.as_nanos()).unwrap_or(u64::MAX))
            .max(1);
        self.shared.until_ns.store(until, Ordering::Release);
        self.thread.unpark();
    }

    /// Stops spinning now.
    pub fn stop(&self) {
        self.shared.until_ns.store(0, Ordering::Release);
    }

    /// True while the thread is asked to spin (diagnostics and tests).
    pub fn active(&self) -> bool {
        let until = self.shared.until_ns.load(Ordering::Acquire);
        until != 0 && self.shared.now_ns() < until
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // Protects ADR-0XX's energy bound: the boost ends at `stop` or at the cap, whichever is
    // first, and a later `start` works again.
    #[test]
    fn boost_ends_at_stop_or_cap() {
        let b = ClockBoost::spawn(Duration::from_millis(30), None).unwrap();
        assert!(!b.active());
        b.start();
        assert!(b.active());
        b.stop();
        assert!(!b.active());
        b.start();
        thread::sleep(Duration::from_millis(60));
        assert!(!b.active());
    }
}
