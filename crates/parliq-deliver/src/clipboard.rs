//! Clipboard transaction rules (06 · Clipboard transaction): snapshot deadlines and
//! the stalled-read cap, the lease floor and the restore-if-still-ours check.
//! Native reads and writes live in the platform clipboard owner.

use parliq_platform::{ClipboardGeneration, OwnedBoard};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Per-attempt snapshot read deadline (06: initial 150 ms).
pub const SNAPSHOT_DEADLINE: Duration = Duration::from_millis(150);
/// Abandoned (stalled) snapshot reads that may be outstanding (06: initial 1).
pub const MAX_STALLED_READS: usize = 1;
/// Snapshot size cap across all items and types (06: initial 32 MiB).
pub const SNAPSHOT_SIZE_CAP: usize = 32 * 1024 * 1024;
/// Restore after this long when the target gives no consumption evidence (06: initial 500 ms).
pub const LEASE_FLOOR: Duration = Duration::from_millis(500);
/// Post-dispatch observation deadline (06: initial 700 ms).
pub const OBSERVE_DEADLINE: Duration = Duration::from_millis(700);

/// The restore rule: restore only while the generation still matches and the board
/// still proves ownership (the attempt marker, or emptiness for an owned-empty board).
/// `proof` runs only when the generation matches, so a foreign provider is never read.
pub fn may_restore(
    owned: OwnedBoard,
    current: ClipboardGeneration,
    proof: impl FnOnce(OwnedBoard) -> bool,
) -> bool {
    current == owned.generation() && proof(owned)
}

/// Restore is due after consumption evidence, or at the lease floor.
pub fn restore_due(since_post: Duration, consumed: bool) -> bool {
    consumed || since_post >= LEASE_FLOOR
}

/// No new snapshot reader may start: one is still outstanding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a clipboard snapshot read is still outstanding")]
pub struct Saturated;

/// The read missed its deadline and was abandoned (or was already taken).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the clipboard snapshot read missed its deadline")]
pub struct ReadMissed;

/// Bounds snapshot reader threads. A reader that misses its deadline is abandoned
/// and counted as stalled until it returns; while `cap` readers are outstanding no new
/// reader starts and the take needing a baseline ends as Draft (06, acceptance 6).
///
/// M1 counts every outstanding reader against the cap, healthy or stalled, so at most
/// `cap` reader threads ever exist. A healthy read takes about a millisecond, so two
/// presses rarely overlap one.
#[derive(Debug)]
pub struct StallGate {
    outstanding: AtomicUsize,
    stalled: AtomicUsize,
    cap: usize,
}

impl StallGate {
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            outstanding: AtomicUsize::new(0),
            stalled: AtomicUsize::new(0),
            cap,
        })
    }

    /// Abandoned reads still outstanding.
    pub fn stalled(&self) -> usize {
        self.stalled.load(Ordering::SeqCst)
    }

    /// Starts one read with `deadline` from `now`, or refuses while saturated.
    pub fn begin<T>(
        self: &Arc<Self>,
        now: Instant,
        deadline: Duration,
    ) -> Result<Arc<SnapshotRead<T>>, Saturated> {
        let mut n = self.outstanding.load(Ordering::SeqCst);
        loop {
            if n >= self.cap {
                return Err(Saturated);
            }
            match self.outstanding.compare_exchange_weak(
                n,
                n + 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break,
                Err(seen) => n = seen,
            }
        }
        Ok(Arc::new(SnapshotRead {
            gate: self.clone(),
            state: Mutex::new(ReadState::Running),
            cv: Condvar::new(),
            deadline: now + deadline,
        }))
    }
}

#[derive(Debug)]
enum ReadState<T> {
    Running,
    Done(Option<T>),
    Abandoned,
    /// The abandoned reader returned late; its result was dropped.
    Late,
}

/// One snapshot read, shared by the reader thread and the attempt that waits on it.
#[derive(Debug)]
pub struct SnapshotRead<T> {
    gate: Arc<StallGate>,
    state: Mutex<ReadState<T>>,
    cv: Condvar,
    deadline: Instant,
}

impl<T> SnapshotRead<T> {
    fn lock(&self) -> MutexGuard<'_, ReadState<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Reader thread: publishes the result. Returns false when the read had already
    /// been abandoned (the result is dropped and the stall is cleared).
    pub fn complete(&self, value: T) -> bool {
        let mut s = self.lock();
        match *s {
            ReadState::Running => {
                *s = ReadState::Done(Some(value));
                self.gate.outstanding.fetch_sub(1, Ordering::SeqCst);
                self.cv.notify_all();
                true
            }
            ReadState::Abandoned => {
                *s = ReadState::Late;
                self.gate.stalled.fetch_sub(1, Ordering::SeqCst);
                self.gate.outstanding.fetch_sub(1, Ordering::SeqCst);
                false
            }
            ReadState::Done(_) | ReadState::Late => false,
        }
    }

    /// Abandons the read if it is still running at or after its deadline. Returns
    /// whether this call abandoned it. Never joins or waits on the reader.
    pub fn expire(&self, now: Instant) -> bool {
        let mut s = self.lock();
        if matches!(*s, ReadState::Running) && now >= self.deadline {
            *s = ReadState::Abandoned;
            self.gate.stalled.fetch_add(1, Ordering::SeqCst);
            self.cv.notify_all();
            true
        } else {
            false
        }
    }

    /// Waits until the result arrives or the deadline passes (then abandons the
    /// read), and takes the result once.
    pub fn wait(&self) -> Result<T, ReadMissed> {
        let mut s = self.lock();
        loop {
            match &mut *s {
                ReadState::Done(v) => return v.take().ok_or(ReadMissed),
                ReadState::Abandoned | ReadState::Late => return Err(ReadMissed),
                ReadState::Running => {
                    let now = Instant::now();
                    if now >= self.deadline {
                        drop(s);
                        self.expire(now);
                        s = self.lock();
                        continue;
                    }
                    s = self
                        .cv
                        .wait_timeout(s, self.deadline - now)
                        .map(|(g, _)| g)
                        .unwrap_or_else(|e| e.into_inner().0);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 06 acceptance 6: a provider stalled across five consecutive presses
    // leaves exactly one abandoned reader; every take while it is outstanding gets no
    // baseline (→ Draft); the cap clears when the stalled read returns.
    #[test]
    fn stalled_reads_are_capped() {
        let gate = StallGate::new(MAX_STALLED_READS);
        let t0 = Instant::now();
        let stuck = gate
            .begin::<u32>(t0, SNAPSHOT_DEADLINE)
            .unwrap_or_else(|_| panic!("first read"));
        // Before the deadline nothing is abandoned.
        assert!(!stuck.expire(t0 + Duration::from_millis(100)));
        assert!(stuck.expire(t0 + SNAPSHOT_DEADLINE));
        assert_eq!(gate.stalled(), 1);
        for press in 2..=5 {
            assert_eq!(
                gate.begin::<u32>(t0, SNAPSHOT_DEADLINE).err(),
                Some(Saturated),
                "press {press}"
            );
        }
        assert_eq!(stuck.wait(), Err(ReadMissed));
        // The stalled read returns late: its result is dropped and the cap clears.
        assert!(!stuck.complete(7));
        assert_eq!(gate.stalled(), 0);
        let fresh = gate
            .begin::<u32>(t0, SNAPSHOT_DEADLINE)
            .unwrap_or_else(|_| panic!("after clear"));
        assert!(fresh.complete(9));
        assert_eq!(fresh.wait(), Ok(9));
        // A completed read cannot be abandoned, and its value is taken once.
        assert!(!fresh.expire(t0 + Duration::from_secs(5)));
        assert_eq!(fresh.wait(), Err(ReadMissed));
        assert_eq!(gate.stalled(), 0);
    }

    // Protects 06: the attempt waits for a slow-but-in-time read, and gives up at the
    // deadline without joining a reader that never returns.
    #[test]
    fn wait_honours_the_deadline() {
        let gate = StallGate::new(MAX_STALLED_READS);
        let read = gate
            .begin::<&'static str>(Instant::now(), Duration::from_millis(200))
            .unwrap_or_else(|_| panic!("begin"));
        let r = read.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            r.complete("board")
        });
        assert_eq!(read.wait(), Ok("board"));
        assert_eq!(t.join().ok(), Some(true));

        let never = gate
            .begin::<&'static str>(Instant::now(), Duration::from_millis(30))
            .unwrap_or_else(|_| panic!("begin"));
        let started = Instant::now();
        assert_eq!(never.wait(), Err(ReadMissed));
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(gate.stalled(), 1);
    }

    // Protects AGENTS.md · Clipboard: restore only if the generation still matches,
    // and never read the board (the proof) once it has changed hands.
    #[test]
    fn restore_rule() {
        let staged = OwnedBoard::Staged(ClipboardGeneration(41));
        let empty = OwnedBoard::Empty(ClipboardGeneration(40));
        let cases: &[(&str, OwnedBoard, i64, Option<bool>, bool)] = &[
            ("ours, marker matches", staged, 41, Some(true), true),
            (
                "ours by count, marker differs",
                staged,
                41,
                Some(false),
                false,
            ),
            ("someone copied since", staged, 42, None, false),
            ("owned empty, still empty", empty, 40, Some(true), true),
            ("owned empty, count moved", empty, 43, None, false),
        ];
        for (name, lease, current, proof, want) in cases {
            let mut asked = false;
            let got = may_restore(*lease, ClipboardGeneration(*current), |_| {
                asked = true;
                proof.unwrap_or(true)
            });
            assert_eq!(got, *want, "{name}");
            assert_eq!(asked, proof.is_some(), "{name}: proof read");
        }
        assert!(restore_due(Duration::from_millis(20), true));
        assert!(!restore_due(Duration::from_millis(499), false));
        assert!(restore_due(LEASE_FLOOR, false));
    }
}
