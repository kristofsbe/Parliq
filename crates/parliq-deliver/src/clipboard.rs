//! Clipboard transaction rules (06 · Clipboard transaction): snapshot deadlines and
//! the stalled-read cap, the lease floor and the restore-if-still-ours check.
//! Native reads and writes live in the platform clipboard owner.

use crate::preflight::BaselineCheck;
use parliq_platform::{ClipboardGeneration, DeliverError, OwnedBoard};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Per-attempt snapshot read deadline (06: initial 150 ms).
pub const SNAPSHOT_DEADLINE: Duration = Duration::from_millis(150);
/// Abandoned (stalled) snapshot reads that may be outstanding (06: initial 1).
pub const MAX_STALLED_READS: usize = 1;
/// Snapshot size cap across all items and types (06: initial 32 MiB).
pub const SNAPSHOT_SIZE_CAP: usize = 32 * 1024 * 1024;
/// How often a live take checks the board's generation (ADR-092: initial 250 ms). A
/// `changeCount` read costs about 0.5 µs on mini-m4.
pub const BASELINE_POLL: Duration = Duration::from_millis(250);
/// Deadline for a catch-up read started after release because the board moved since the
/// newest snapshot (ADR-092: initial 10 ms; an eager 30 MiB board reads in ≤ 6 ms on
/// mini-m4, typical text in ~0.2 ms). A lazy provider misses it and the take is a Draft.
pub const RELEASE_READ_DEADLINE: Duration = Duration::from_millis(10);
/// Reads tried for one generation before the take gives up on that board (a provider
/// that fails or stalls each time). Refused reads (saturated gate) don't count.
pub const READS_PER_GENERATION: u32 = 3;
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

    /// Aborts a read that will never call [`complete`](Self::complete) (for example, a
    /// reader thread that panicked or exited early), releasing its gate slot and waking
    /// any waiter (review 2026-11-28 B13). Idempotent.
    pub fn abort(&self) {
        let mut s = self.lock();
        match *s {
            ReadState::Running => {
                *s = ReadState::Late;
                self.gate.outstanding.fetch_sub(1, Ordering::SeqCst);
                self.cv.notify_all();
            }
            ReadState::Abandoned => {
                *s = ReadState::Late;
                self.gate.stalled.fetch_sub(1, Ordering::SeqCst);
                self.gate.outstanding.fetch_sub(1, Ordering::SeqCst);
            }
            ReadState::Done(_) | ReadState::Late => {}
        }
    }

    /// Returns a drop guard for the reader thread: if the thread unwinds before calling
    /// [`ReadGuard::complete`], the guard calls [`Self::abort`] so the `StallGate` slot
    /// never leaks (review 2026-11-28 B13).
    pub fn reader_guard(self: &Arc<Self>) -> ReadGuard<T> {
        ReadGuard(self.clone())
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

    /// Takes the result without waiting: `None` while the read runs and is in time.
    /// A read past its deadline is abandoned here.
    pub fn try_take(&self, now: Instant) -> Option<Result<T, ReadMissed>> {
        if now >= self.deadline {
            self.expire(now);
        }
        let mut s = self.lock();
        match &mut *s {
            ReadState::Running => None,
            ReadState::Done(v) => Some(v.take().ok_or(ReadMissed)),
            ReadState::Abandoned | ReadState::Late => Some(Err(ReadMissed)),
        }
    }
}

impl<T> Drop for SnapshotRead<T> {
    fn drop(&mut self) {
        self.abort();
    }
}

/// Drop guard held by a snapshot reader thread; ensures unwinding releases the gate slot.
#[derive(Debug)]
pub struct ReadGuard<T>(Arc<SnapshotRead<T>>);

impl<T> ReadGuard<T> {
    pub fn complete(self, value: T) -> bool {
        self.0.complete(value)
    }
}

impl<T> Drop for ReadGuard<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Serializes an active post-paste clipboard lease across consecutive deliveries (06: "The
/// next delivery may prepare meanwhile, but cannot overwrite staged bytes before
/// consumption/expiry"; review 2026-11-28 B9).
///
/// When an unobservable paste schedules its clipboard restore on the main run loop timer,
/// it keeps a [`LeasePermit`] alive until restoration finishes. The next attempt waits on
/// [`ClipboardLease::wait_idle`] before reading/staging the board so it always sees the
/// restored clipboard rather than the previous attempt's staged text.
#[derive(Debug, Default)]
pub struct ClipboardLease {
    active: Mutex<bool>,
    cv: Condvar,
}

impl ClipboardLease {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Waits until no previous clipboard lease is outstanding, then acquires the lease.
    pub fn acquire(self: &Arc<Self>) -> LeasePermit {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        while *active {
            active = self.cv.wait(active).unwrap_or_else(|e| e.into_inner());
        }
        *active = true;
        LeasePermit(self.clone())
    }

    /// Waits until any active lease settles, without acquiring one.
    pub fn wait_idle(&self) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        while *active {
            active = self.cv.wait(active).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn is_active(&self) -> bool {
        *self.active.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Held while staged bytes own the clipboard; dropping it releases the lease.
#[derive(Debug)]
pub struct LeasePermit(Arc<ClipboardLease>);

impl Drop for LeasePermit {
    fn drop(&mut self) {
        let mut active = self.0.active.lock().unwrap_or_else(|e| e.into_inner());
        *active = false;
        self.0.cv.notify_all();
    }
}

/// What one snapshot read yields: the board and the generation it was read at.
pub type BoardRead<S> = Result<(S, ClipboardGeneration), DeliverError>;

/// What the live take should do about the board now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// The newest snapshot is current, a read is running, or this board was given up on.
    Nothing,
    /// The board moved since the newest snapshot: start a read.
    Read,
}

/// Keeps a take's clipboard baseline current while it is live (ADR-092, 06 step 4
/// "clipboard change (refresh snapshot)"). The press starts the first read; each poll of
/// the board's generation during the hold, and once more at release, starts another read
/// when the board moved. At release the newest snapshot is the baseline, so a copy made
/// during the hold is what the restore puts back, and the take is still delivered.
///
/// Pure bookkeeping: the platform owner reads the generation, starts readers through the
/// [`StallGate`] and reports back. One take owns one watch.
#[derive(Debug)]
pub struct BaselineWatch<S> {
    ready: Option<(Arc<S>, i64)>,
    inflight: Option<(Arc<SnapshotRead<BoardRead<S>>>, i64)>,
    /// Newest generation polled.
    seen: Option<i64>,
    /// Generation whose reads failed, and how many did.
    failed: Option<(i64, u32)>,
    /// The last read we wanted was refused: a stalled reader is outstanding.
    saturated: bool,
    /// Reads started (the press read included).
    pub reads: u32,
}

impl<S> Default for BaselineWatch<S> {
    fn default() -> Self {
        Self {
            ready: None,
            inflight: None,
            seen: None,
            failed: None,
            saturated: false,
            reads: 0,
        }
    }
}

impl<S> BaselineWatch<S> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a finished read (never waits).
    pub fn harvest(&mut self, now: Instant) {
        let Some((read, generation)) = &self.inflight else {
            return;
        };
        let Some(result) = read.try_take(now) else {
            return;
        };
        let generation = *generation;
        self.inflight = None;
        self.settle_read(result, generation);
    }

    fn settle_read(&mut self, result: Result<BoardRead<S>, ReadMissed>, generation: i64) {
        match result {
            Ok(Ok((snap, g))) => {
                if self.ready.as_ref().is_none_or(|(_, r)| g.0 >= *r) {
                    self.ready = Some((Arc::new(snap), g.0));
                }
                self.failed = self.failed.filter(|(f, _)| *f > g.0);
                self.seen = Some(self.seen.map_or(g.0, |s| s.max(g.0)));
            }
            Ok(Err(_)) | Err(ReadMissed) => {
                let tries = match self.failed {
                    Some((f, n)) if f == generation => n + 1,
                    _ => 1,
                };
                self.failed = Some((generation, tries));
            }
        }
    }

    /// Given the board's generation now, decides whether a read should start.
    pub fn poll(&mut self, generation: i64, now: Instant) -> Need {
        self.harvest(now);
        self.seen = Some(self.seen.map_or(generation, |s| s.max(generation)));
        if self.inflight.is_some() {
            return Need::Nothing;
        }
        if self.ready.as_ref().is_some_and(|(_, g)| *g >= generation) {
            self.saturated = false;
            return Need::Nothing;
        }
        if matches!(self.failed, Some((g, n)) if g == generation && n >= READS_PER_GENERATION) {
            return Need::Nothing;
        }
        Need::Read
    }

    /// A read started for `generation` (the one passed to [`poll`](Self::poll)).
    pub fn started(&mut self, read: Arc<SnapshotRead<BoardRead<S>>>, generation: i64) {
        self.saturated = false;
        self.reads += 1;
        self.inflight = Some((read, generation));
    }

    /// The gate refused the read: a stalled reader is outstanding.
    pub fn refused(&mut self) {
        self.saturated = true;
    }

    /// Release: waits for a running read (bounded by its own deadline, never joined).
    pub fn wait(&mut self) {
        if let Some((read, generation)) = self.inflight.take() {
            let result = read.wait();
            self.settle_read(result, generation);
        }
    }

    /// The baseline for the final boundary. `Ready` only when the newest snapshot covers
    /// the newest generation seen; main still compares it with the board just before
    /// staging, so a change after this point is a Draft (`clipboard_changed`).
    pub fn baseline(&self) -> (Option<Arc<S>>, BaselineCheck) {
        match (&self.ready, self.seen) {
            (Some((snap, g)), seen) if seen.is_none_or(|s| *g >= s) => {
                (Some(snap.clone()), BaselineCheck::Ready { generation: *g })
            }
            _ if self.saturated => (None, BaselineCheck::Saturated),
            _ => (None, BaselineCheck::Missing),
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

    /// A fake general pasteboard: one text item, a generation, and our attempt marker.
    struct Board {
        generation: i64,
        text: String,
        marker: Option<u32>,
        unreadable: bool,
    }

    impl Board {
        fn copy(&mut self, text: &str) {
            self.generation += 1;
            self.text = text.into();
            self.marker = None;
        }
        fn read(&self) -> BoardRead<String> {
            if self.unreadable {
                return Err(DeliverError::Unsnapshotable("promised".into()));
            }
            Ok((self.text.clone(), ClipboardGeneration(self.generation)))
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Ev {
        /// Something else writes the board (a copy, Universal Clipboard, a manager).
        Copy(&'static str),
        /// New reads fail (a promised board that can't be materialized).
        Unreadable,
        /// The next read never returns before its deadline.
        Stall,
        /// The watch's poll during the hold.
        Poll,
    }

    #[derive(Debug, PartialEq)]
    enum End {
        /// Pasted, then the restore left `board` on the clipboard.
        Delivered {
            restored: bool,
            board: String,
        },
        Draft(crate::DeliveryReason),
    }

    /// Runs one take: the press read, the hold's events, release (poll + wait), the final
    /// boundary (`validate` against the board), staging and the restore. `before_stage`
    /// and `before_restore` are copies racing those steps.
    fn take(
        hold: &[Ev],
        before_stage: Option<&'static str>,
        before_restore: Option<&'static str>,
    ) -> End {
        use crate::preflight::{FocusCheck, Preflight, validate};
        let gate = StallGate::new(MAX_STALLED_READS);
        let mut board = Board {
            generation: 10,
            text: "before the take".into(),
            marker: None,
            unreadable: false,
        };
        let mut w = BaselineWatch::<String>::new();
        let mut t = Instant::now();
        let mut stall_next = false;
        let mut stalled = Vec::new();
        let mut tick = |w: &mut BaselineWatch<String>,
                        board: &Board,
                        stall_next: &mut bool,
                        t: Instant,
                        deadline: Duration| {
            if w.poll(board.generation, t) == Need::Read {
                match gate.begin::<BoardRead<String>>(t, deadline) {
                    Ok(read) => {
                        w.started(read.clone(), board.generation);
                        if std::mem::take(stall_next) {
                            read.expire(t + deadline);
                            stalled.push(read);
                        } else {
                            read.complete(board.read());
                        }
                    }
                    Err(Saturated) => w.refused(),
                }
            }
        };
        // The press.
        tick(&mut w, &board, &mut stall_next, t, SNAPSHOT_DEADLINE);
        for ev in hold {
            t += BASELINE_POLL;
            match ev {
                Ev::Copy(s) => board.copy(s),
                Ev::Unreadable => board.unreadable = true,
                Ev::Stall => stall_next = true,
                Ev::Poll => tick(&mut w, &board, &mut stall_next, t, SNAPSHOT_DEADLINE),
            }
        }
        // Release: one more poll (a catch-up read), then wait for any read.
        tick(&mut w, &board, &mut stall_next, t, RELEASE_READ_DEADLINE);
        w.wait();
        let (snap, baseline) = w.baseline();
        if let Some(s) = before_stage {
            board.copy(s);
        }
        let pre = Preflight {
            editor_requested: false,
            deadline_elapsed: false,
            target_alive: true,
            target_front: true,
            focus: FocusCheck::Same,
            secure_field: false,
            secure_input: false,
            post_permitted: true,
            layout_ready: true,
            baseline,
            clipboard_generation: board.generation,
            modifiers_held: false,
        };
        if let Err(r) = validate(&pre) {
            assert_ne!(board.text, "the transcript", "a draft never stages");
            return End::Draft(r);
        }
        let snap = snap.unwrap_or_else(|| panic!("Ready without a snapshot"));
        // Stage (clear + write bumps the generation once) and paste.
        board.generation += 1;
        board.text = "the transcript".into();
        board.marker = Some(7);
        let owned = OwnedBoard::Staged(ClipboardGeneration(board.generation));
        if let Some(s) = before_restore {
            board.copy(s);
        }
        let ours = may_restore(owned, ClipboardGeneration(board.generation), |_| {
            board.marker == Some(7)
        });
        if ours {
            board.generation += 1;
            board.text = (*snap).clone();
            board.marker = None;
        }
        End::Delivered {
            restored: ours,
            board: board.text,
        }
    }

    // Protects the M1 Pro bug of 2026-11-27 (5 of 9 long takes kept as drafts with
    // `clipboard_changed`: Universal Clipboard wrote the board during the hold) and
    // AGENTS.md · Clipboard (restore exactly what the user copied last, never clobber a
    // copy made after we staged). ADR-092.
    #[test]
    fn clipboard_changed_during_the_hold() {
        use crate::DeliveryReason as R;
        use Ev::*;
        let delivered = |board: &str| End::Delivered {
            restored: true,
            board: board.into(),
        };
        // (name, hold, copy before staging, copy before the restore, outcome)
        type Case<'a> = (&'a str, &'a [Ev], Option<&'a str>, Option<&'a str>, End);
        let cases: &[Case] = &[
            (
                "no change",
                &[Poll, Poll],
                None,
                None,
                delivered("before the take"),
            ),
            (
                "copy mid-hold, polled: the latest copy is restored",
                &[Poll, Copy("mid-hold copy"), Poll, Poll],
                None,
                None,
                delivered("mid-hold copy"),
            ),
            (
                "two copies, the second just before release: the release read catches it",
                &[Copy("first"), Poll, Copy("second")],
                None,
                None,
                delivered("second"),
            ),
            (
                "copy after the baseline, before staging: nothing touched",
                &[Copy("mid-hold copy"), Poll],
                Some("late copy"),
                None,
                End::Draft(R::ClipboardChanged),
            ),
            (
                "copy after staging: the restore yields to it",
                &[Copy("mid-hold copy"), Poll],
                None,
                Some("copy after the paste"),
                End::Delivered {
                    restored: false,
                    board: "copy after the paste".into(),
                },
            ),
            (
                "new board can't be read: no baseline, nothing touched",
                &[Unreadable, Copy("promised"), Poll, Poll, Poll, Poll],
                None,
                None,
                End::Draft(R::NoBaseline),
            ),
            (
                "the read of the new board stalls: saturated, nothing touched",
                &[Stall, Copy("lazy"), Poll, Poll],
                None,
                None,
                End::Draft(R::BaselineSaturated),
            ),
        ];
        for (name, hold, before_stage, before_restore, want) in cases {
            assert_eq!(take(hold, *before_stage, *before_restore), *want, "{name}");
        }
    }

    // review 2026-11-28 B13: if a snapshot reader thread panics (before or after deadline),
    // its ReadGuard releases the StallGate slot so later takes are not permanently saturated.
    #[test]
    fn reader_panic_releases_stall_gate_slot() {
        let gate = StallGate::new(MAX_STALLED_READS);
        let t0 = Instant::now();
        let read = gate
            .begin::<u32>(t0, Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("begin 1"));
        let guard = read.reader_guard();
        let h = std::thread::spawn(move || {
            let _g = guard;
            panic!("simulated reader panic");
        });
        assert!(h.join().is_err());
        assert_eq!(read.wait(), Err(ReadMissed));
        assert_eq!(gate.stalled(), 0);

        // Also cover panic after the read was already expired (stalled == 1).
        let read2 = gate
            .begin::<u32>(t0, Duration::from_millis(1))
            .unwrap_or_else(|_| panic!("begin 2"));
        assert!(read2.expire(t0 + Duration::from_millis(5)));
        assert_eq!(gate.stalled(), 1);
        let guard2 = read2.reader_guard();
        let h2 = std::thread::spawn(move || {
            let _g = guard2;
            panic!("simulated late reader panic");
        });
        assert!(h2.join().is_err());
        assert_eq!(gate.stalled(), 0);
        // Next press is admitted cleanly.
        let read3 = gate
            .begin::<u32>(Instant::now(), SNAPSHOT_DEADLINE)
            .unwrap_or_else(|_| panic!("begin 3"));
        assert!(read3.complete(42));
        assert_eq!(read3.wait(), Ok(42));
    }

    // review 2026-11-28 B9: ClipboardLease serializes deferred clipboard restores so the next
    // attempt waits for the prior restore before reading/staging.
    #[test]
    fn clipboard_lease_blocks_until_restore_drops_permit() {
        let lease = ClipboardLease::new();
        let permit = lease.acquire();
        assert!(lease.is_active());
        let l2 = lease.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _p2 = l2.acquire();
            let _ = tx.send(());
        });
        assert!(rx.recv_timeout(Duration::from_millis(30)).is_err());
        drop(permit);
        assert!(rx.recv_timeout(Duration::from_secs(1)).is_ok());
        assert!(waiter.join().is_ok());
        assert!(!lease.is_active());
    }

    // review 2026-11-28 B3: if clipboard ownership changes immediately before clear or post,
    // restore yields without touching the new board and may_restore never reads foreign data.
    #[test]
    fn ownership_recheck_yields_on_late_external_copy() {
        let owned = OwnedBoard::Staged(ClipboardGeneration(50));
        let mut proof_called = false;
        // Board generation moved to 51 right before clear/restore/post → must yield immediately.
        assert!(!may_restore(owned, ClipboardGeneration(51), |_| {
            proof_called = true;
            true
        }));
        assert!(!proof_called, "never probe a foreign clipboard generation");
    }
}
