//! macOS delivery (06): clipboard transaction, layout-correct ⌘V to the frozen
//! target, AX focus checks and bounded verification, behind one entry point.
//!
//! Threads (02):
//! - `Deliverer::prepare` and `Deliverer::deliver` may be called from any thread
//!   except the hotkey tap callback and the audio threads; neither blocks.
//! - The **delivery coordinator** thread (`parliq-deliver`) sequences each attempt
//!   and calls the receipt callback. Attempts are serialized, so one clipboard lease
//!   is outstanding at a time.
//! - The **AX worker** (`parliq-ax`) makes every AX call.
//! - A **snapshot reader** thread per read takes the board under the 150 ms deadline;
//!   at most one stalled reader may be outstanding. The press starts the first read; a
//!   `changeCount` poll every 250 ms on a utility dispatch queue starts another while the
//!   take is live and the board moved, and release starts one more (10 ms deadline) if it
//!   moved since (ADR-092).
//! - **Main** (the agent's Rune/winit loop, or the probe's pump) runs the TIS lookup,
//!   the final pre-post checks, staging, the post and the restore, through
//!   `DispatchQueue::main()`. Nothing here blocks main.

mod ax;
mod clipboard;
mod ffi;
pub(crate) mod keymap;
mod post;
pub mod probe;
mod route;
pub mod s10;

pub use clipboard::{ATTEMPT_MARKER, Flavor, MacClipboard, Snapshot};
pub use keymap::PasteChord;
pub use post::{FrozenTarget, MacPaste};

use ax::{AxWorker, FocusRead};
use block2::RcBlock;
use dispatch2::{DispatchQoS, DispatchQueue, DispatchTime, GlobalQueueIdentifier};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2_app_kit::{NSWorkspace, NSWorkspaceDidActivateApplicationNotification};
use objc2_core_graphics::CGPreflightPostEventAccess;
use objc2_foundation::NSNotification;
use parliq_core::{DeliveryAttemptId, GestureId};
use parliq_deliver::clipboard::{
    BASELINE_POLL, BaselineWatch, BoardRead, LEASE_FLOOR, MAX_STALLED_READS, Need,
    OBSERVE_DEADLINE, RELEASE_READ_DEADLINE, SNAPSHOT_DEADLINE, restore_due,
};
use parliq_deliver::outcome::{judge, unconfirmed_evidence};
use parliq_deliver::preflight::{modifier_grace, validate};
use parliq_deliver::{
    Attempt, AxFocusId, BaselineCheck, ClipboardDisposition, ClipboardLease, DeliveryEvidence,
    DeliveryOutcome, DeliveryReason, DeliveryReceipt, DispatchSlot, FocusCheck, FrontAppTracker,
    Grace, PasteRoute, Preflight, Saturated, SnapshotRead, StallGate, Step, Verdict, compare_focus,
    target_bundle_matches,
};
use parliq_platform::{
    ClipboardGeneration, ClipboardTxn, DeliverError, OwnedBoard, PasteSender, RestoreResult,
    StageFault,
};
use std::ops::Range;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::time::{Duration, Instant};

/// Overall AX preparation budget per read (06: bounded preparation).
const AX_PREP_BUDGET: Duration = Duration::from_millis(150);
/// Budget for one post-dispatch AX observation.
const AX_OBSERVE_BUDGET: Duration = Duration::from_millis(100);
/// The main-thread TIS lookup must have answered by then.
const KEYMAP_BUDGET: Duration = Duration::from_millis(250);
/// Main must run the final boundary within this, or the slot is abandoned (Draft).
const MAIN_BUDGET: Duration = Duration::from_millis(500);
/// Main must run a restore within this, or the restore is reported failed.
const RESTORE_BUDGET: Duration = Duration::from_secs(2);
/// Output dispatch deadline once delivery starts (review 2026-11-28 B5: wires `deadline_elapsed`).
const DISPATCH_DEADLINE: Duration = Duration::from_secs(3);
const OBSERVE_POLL: Duration = Duration::from_millis(8);

type SnapResult = BoardRead<Snapshot>;

/// Starts one snapshot read on its own reader thread, abandoned by generation at its
/// deadline (never joined), or refuses while a stalled read is outstanding.
fn start_read(
    gate: &Arc<StallGate>,
    deadline: Duration,
) -> Result<Arc<SnapshotRead<SnapResult>>, Saturated> {
    let read = gate.begin::<SnapResult>(Instant::now(), deadline)?;
    let reader = read.clone();
    let spawned = std::thread::Builder::new()
        .name("parliq-clip-snapshot".into())
        .spawn(move || {
            // Review 2026-11-28 B13: drop guard ensures unwinding releases the StallGate slot.
            let guard = reader.reader_guard();
            guard.complete(MacClipboard.snapshot());
        });
    if let Err(e) = spawned {
        read.complete(Err(DeliverError::Platform(e.to_string())));
    }
    let expiring = read.clone();
    if let Ok(when) = DispatchTime::try_from(deadline + Duration::from_millis(5)) {
        let q = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            DispatchQoS::UserInitiated,
        ));
        let _ = q.after(when, move || {
            expiring.expire(Instant::now());
        });
    }
    Ok(read)
}

/// One take's clipboard baseline, kept current while the take is live (ADR-092). The
/// poll stops when delivery takes the watch or the take is dropped.
struct Watch {
    gate: Arc<StallGate>,
    state: Mutex<Option<BaselineWatch<Snapshot>>>,
}

impl Watch {
    /// Polls the board's generation and starts a read if it moved. False once stopped.
    fn tick(&self, deadline: Duration) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(w) = st.as_mut() else {
            return false;
        };
        let generation = MacClipboard.generation().0;
        if w.poll(generation, Instant::now()) == Need::Read {
            match start_read(&self.gate, deadline) {
                Ok(read) => w.started(read, generation),
                Err(Saturated) => w.refused(),
            }
        }
        true
    }

    /// Delivery takes the watch: no poll runs after this.
    fn stop(&self) -> Option<BaselineWatch<Snapshot>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// The next poll, on a utility queue, holding the watch weakly.
    fn schedule(this: Weak<Self>) {
        let Ok(when) = DispatchTime::try_from(BASELINE_POLL) else {
            return;
        };
        let q = DispatchQueue::global_queue(GlobalQueueIdentifier::QualityOfService(
            DispatchQoS::Utility,
        ));
        let _ = q.after(when, move || {
            if this.upgrade().is_some_and(|w| w.tick(SNAPSHOT_DEADLINE)) {
                Self::schedule(this);
            }
        });
    }
}

/// Everything prepared at the physical press (06 steps 1–3), consumed once by
/// [`Deliverer::deliver`]. Dropping it cancels nothing: late results are ignored.
pub struct Prepared {
    gesture: GestureId,
    target: Option<FrozenTarget>,
    /// Explicit destination bundle ID (Editor Send, review 2026-11-28 B1): mismatched
    /// frontmost app drafts with `TargetChanged`.
    expected_bundle: Option<String>,
    /// Front-app activation generation frozen at preparation (review 2026-11-28 B2).
    prepared_front_gen: u64,
    watch: Arc<Watch>,
    focus: Option<mpsc::Receiver<FocusRead>>,
    keymap: mpsc::Receiver<Result<PasteChord, String>>,
    forced_route: Option<PasteRoute>,
    deadline: Option<Instant>,
}

impl Prepared {
    /// The frozen target's bundle identifier, for logs and History.
    pub fn target_bundle(&self) -> Option<&str> {
        self.target.as_ref().and_then(|t| t.bundle_id.as_deref())
    }

    /// Overrides the dispatch deadline for this attempt (tests / callers).
    pub fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
    }

    /// Overrides the route table for this attempt. S10 fixtures only.
    #[doc(hidden)]
    pub fn force_route(&mut self, route: PasteRoute) {
        self.forced_route = Some(route);
    }
}

/// Facts the probe and logs can use beside the receipt.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct AttemptFacts {
    /// Mach host ns at the attempt's start: `AttemptTimes` are µs from here, so the agent's
    /// physical-take log can place `posted`/`observed` on the key-event clock.
    pub started_ns: Option<u64>,
    pub target_bundle: Option<String>,
    pub target_pid: Option<i32>,
    pub focus_role: Option<String>,
    pub focus_subrole: Option<String>,
    pub focus_error: Option<i32>,
    pub selection_before: Option<(u64, u64)>,
    pub paste_keycode: Option<u16>,
    pub layout: Option<String>,
    /// The input source the chord was resolved for.
    pub input_source: Option<String>,
    pub route: Option<PasteRoute>,
    pub baseline_items: Option<usize>,
    /// Snapshot reads this take started: the press read plus one per board change seen
    /// during the hold or at release (ADR-092).
    pub baseline_reads: Option<u32>,
    /// The generation the restore snapshot was read at.
    pub baseline_generation: Option<i64>,
    pub staged_generation: Option<i64>,
    pub observations: u32,
}

type ReceiptFn = Box<dyn FnOnce(DeliveryReceipt, AttemptFacts) + Send>;
/// Early post-observation callback fired as soon as the outcome/evidence is known, before
/// any deferred clipboard lease restore finishes (review 2026-11-28 B9).
type ObservedFn = Box<dyn FnOnce(DeliveryOutcome, DeliveryEvidence) + Send>;

struct Job {
    prepared: Prepared,
    text: String,
    deadline: Instant,
    on_observed: Option<ObservedFn>,
    done: ReceiptFn,
}

/// Observes `NSWorkspaceDidActivateApplicationNotification` to bump [`FrontAppTracker`]
/// (review 2026-11-28 B2).
struct FrontObserver {
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

// SAFETY: `token` is only removed on Drop; its block updates an Arc<FrontAppTracker>.
unsafe impl Send for FrontObserver {}
// SAFETY: `token` is never accessed concurrently; only removed on Drop of `Inner`.
unsafe impl Sync for FrontObserver {}

impl Drop for FrontObserver {
    fn drop(&mut self) {
        let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
        let obj: &AnyObject = self.token.as_ref();
        // SAFETY: token came from `ws_center.addObserverForName_object_queue_usingBlock`.
        unsafe { ws_center.removeObserver(obj) };
    }
}

struct Inner {
    jobs: Mutex<mpsc::Sender<Job>>,
    ax: AxWorker,
    gate: Arc<StallGate>,
    front: Arc<FrontAppTracker>,
    _front_observer: FrontObserver,
    posts: Arc<AtomicU64>,
}

/// The macOS delivery owner. Cheap to clone; usable from any thread.
#[derive(Clone)]
pub struct Deliverer {
    inner: Arc<Inner>,
}

impl Deliverer {
    /// Spawns the AX worker and the delivery coordinator.
    pub fn new() -> std::io::Result<Self> {
        let ax = AxWorker::spawn()?;
        let (tx, rx) = mpsc::channel::<Job>();
        let posts = Arc::new(AtomicU64::new(0));
        let front = Arc::new(FrontAppTracker::new());
        if let Some(t) = FrozenTarget::frontmost() {
            front.note_activated(t.pid);
        }
        let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
        let f_obs = front.clone();
        let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
            if let Some(app) = NSWorkspace::sharedWorkspace().frontmostApplication() {
                f_obs.note_activated(app.processIdentifier());
            }
        });
        // SAFETY: static notification name, nil object/queue, copied block.
        let token = unsafe {
            ws_center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidActivateApplicationNotification),
                None,
                None,
                &block,
            )
        };
        let lease = ClipboardLease::new();
        let (ax2, posts2, front2) = (ax.clone(), posts.clone(), front.clone());
        std::thread::Builder::new()
            .name("parliq-deliver".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    run_attempt(&ax2, &posts2, &front2, &lease, job);
                }
            })?;
        Ok(Self {
            inner: Arc::new(Inner {
                jobs: Mutex::new(tx),
                ax,
                gate: StallGate::new(MAX_STALLED_READS),
                front,
                _front_observer: FrontObserver { token },
                posts,
            }),
        })
    }

    /// Paste chords posted since start (each possible post counts once).
    pub fn posts(&self) -> u64 {
        self.inner.posts.load(Ordering::SeqCst)
    }

    /// The focused element's value in `pid`'s app, read on the AX worker. Probe only.
    #[doc(hidden)]
    pub fn read_focused_value(&self, pid: i32) -> Option<String> {
        self.inner
            .ax
            .call(Duration::from_millis(500), move |st| st.focused_value(pid))
            .flatten()
    }

    /// The focused window's title in `pid`'s app, read on the AX worker. S10 only.
    #[doc(hidden)]
    pub fn read_window_title(&self, pid: i32) -> Option<String> {
        self.inner
            .ax
            .call(Duration::from_millis(500), move |st| st.window_title(pid))
            .flatten()
    }

    /// Abandoned clipboard reads still outstanding.
    pub fn stalled_reads(&self) -> usize {
        self.inner.gate.stalled()
    }

    /// At the physical press: freezes the frontmost target, starts the clipboard
    /// snapshot (kept current while the take is live), the AX focus probe and the
    /// main-thread layout lookup. Non-blocking.
    pub fn prepare(&self, gesture: GestureId) -> Prepared {
        self.prepare_for(gesture, None)
    }

    /// Like [`prepare`](Self::prepare), additionally requiring the frozen frontmost target
    /// to match `expected_bundle` when `Some` (Editor Send, review 2026-11-28 B1).
    pub fn prepare_for(&self, gesture: GestureId, expected_bundle: Option<&str>) -> Prepared {
        let target = FrozenTarget::frontmost();
        let prepared_front_gen = match &target {
            Some(t) => self.inner.front.freeze_for(t.pid),
            None => self.inner.front.generation(),
        };
        let watch = Arc::new(Watch {
            gate: self.inner.gate.clone(),
            state: Mutex::new(Some(BaselineWatch::new())),
        });
        watch.tick(SNAPSHOT_DEADLINE);
        Watch::schedule(Arc::downgrade(&watch));
        let focus = target.as_ref().map(|t| {
            let pid = t.pid;
            self.inner.ax.submit(move |st| st.probe_focus(pid))
        });
        let (ktx, krx) = mpsc::sync_channel(1);
        DispatchQueue::main().exec_async(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                let _ = ktx.send(keymap::resolve(mtm));
            }
        });
        Prepared {
            gesture,
            target,
            expected_bundle: expected_bundle.map(str::to_owned),
            prepared_front_gen,
            watch,
            focus,
            keymap: krx,
            forced_route: None,
            deadline: None,
        }
    }

    /// Delivers `text` against `prepared`, exactly once. Non-blocking; `done` runs once
    /// the receipt and clipboard restore have settled.
    pub fn deliver(
        &self,
        prepared: Prepared,
        text: String,
        done: impl FnOnce(DeliveryReceipt, AttemptFacts) + Send + 'static,
    ) {
        self.deliver_with_notice(prepared, text, None, done);
    }

    /// Like [`deliver`](Self::deliver), with an optional `on_observed` callback invoked as
    /// soon as post-dispatch observation settles — before any 500 ms unconsumed clipboard
    /// lease restore runs — so the HUD leaves `processing` immediately (review 2026-11-28 B9).
    pub fn deliver_with_notice(
        &self,
        prepared: Prepared,
        text: String,
        on_observed: Option<ObservedFn>,
        done: impl FnOnce(DeliveryReceipt, AttemptFacts) + Send + 'static,
    ) {
        let deadline = prepared
            .deadline
            .unwrap_or_else(|| Instant::now() + DISPATCH_DEADLINE);
        let job = Job {
            prepared,
            text,
            deadline,
            on_observed,
            done: Box::new(done),
        };
        let sent = self
            .inner
            .jobs
            .lock()
            .map_err(|_| ())
            .and_then(|tx| tx.send(job).map_err(|_| ()));
        if sent.is_err() {
            tracing::error!("delivery coordinator is gone; the take stays a draft in History");
        }
    }
}

/// What main did at the final boundary.
enum MainOutcome {
    /// A validation fault; nothing was touched.
    Draft(DeliveryReason),
    /// The slot was consumed, then staging or a dispatch precondition failed.
    Faulted {
        reason: DeliveryReason,
        staged: bool,
        clipboard: ClipboardDisposition,
    },
    /// Staged, then a final check failed before the post; the board was unwound.
    DraftAfterStage {
        reason: DeliveryReason,
        clipboard: ClipboardDisposition,
    },
    Posted {
        owned: OwnedBoard,
        staged_us: u64,
        posted_us: u64,
        keycode: u16,
        layout: &'static str,
        source_id: String,
        route: PasteRoute,
    },
}

struct MainCtx {
    target: FrozenTarget,
    front: Arc<FrontAppTracker>,
    prepared_front_gen: u64,
    deadline: Instant,
    chord: Option<PasteChord>,
    snapshot: Option<Arc<Snapshot>>,
    baseline: BaselineCheck,
    focus: FocusCheck,
    secure_field: bool,
    modifiers_held: bool,
    forced_route: Option<PasteRoute>,
    text: String,
    marker: Vec<u8>,
    slot: Arc<DispatchSlot>,
    posts: Arc<AtomicU64>,
    t0: Instant,
    /// Signpost id (10 §2.4: the gesture).
    gesture: u64,
}

fn disposition(r: RestoreResult) -> ClipboardDisposition {
    match r {
        RestoreResult::Restored => ClipboardDisposition::Restored,
        RestoreResult::Superseded => ClipboardDisposition::Superseded,
        RestoreResult::Failed => ClipboardDisposition::RestoreFailed,
    }
}

fn micros(t0: Instant) -> u64 {
    t0.elapsed().as_micros() as u64
}

/// Main: fresh facts, validation, the slot, staging, the final checks and the post.
fn final_boundary(mtm: MainThreadMarker, c: MainCtx) -> MainOutcome {
    // 10: `deliver.paste` = focus recheck + stage → the ⌘V post (a subspan of `I2`).
    let _span = parliq_platform::signpost::SignpostSpan::begin(
        parliq_platform::signpost::Name::DeliverPaste,
        c.gesture,
    );
    let sender = MacPaste { mtm };
    // An input-source change since preparation rebuilds the chord (a pre-post decision).
    let chord = match c.chord {
        Some(ch) if sender.is_current(&ch) => Some(ch),
        _ => sender.prepare().ok(),
    };
    let pre = Preflight {
        editor_requested: false,
        deadline_elapsed: Instant::now() >= c.deadline,
        target_alive: c.target.alive(),
        target_front: c.target.front() && c.front.generation() == c.prepared_front_gen,
        focus: c.focus,
        secure_field: c.secure_field,
        secure_input: post::secure_input(),
        post_permitted: CGPreflightPostEventAccess(),
        layout_ready: chord.is_some(),
        baseline: c.baseline,
        clipboard_generation: MacClipboard.generation().0,
        modifiers_held: c.modifiers_held || post::modifiers_held(),
    };
    if let Err(r) = validate(&pre) {
        return MainOutcome::Draft(r);
    }
    let (
        Some(chord),
        Some(snapshot),
        BaselineCheck::Ready {
            generation: expected_gen,
        },
    ) = (chord, c.snapshot, c.baseline)
    else {
        return MainOutcome::Draft(DeliveryReason::NoBaseline);
    };
    // A pre-post decision: the other route is never tried after this one starts.
    // macOS posts only `ToPid` or `Hid`.
    let route = match c
        .forced_route
        .unwrap_or_else(|| route::route_for(c.target.bundle_id.as_deref(), &chord.source_id))
    {
        PasteRoute::Hid => PasteRoute::Hid,
        _ => PasteRoute::ToPid,
    };
    let Some(pair) = post::EventPair::new(chord.keycode) else {
        if !c.slot.claim() {
            return MainOutcome::Draft(DeliveryReason::MainUnavailable);
        }
        return MainOutcome::Faulted {
            reason: DeliveryReason::EventUnavailable,
            staged: false,
            clipboard: ClipboardDisposition::Unchanged,
        };
    };
    if !c.slot.claim() {
        return MainOutcome::Draft(DeliveryReason::MainUnavailable);
    }
    let restore = |owned| disposition(MacClipboard.restore_if_owned(&snapshot, owned, &c.marker));
    // Re-check clipboard generation immediately before `clearContents` (review 2026-11-28 B3).
    let owned =
        match MacClipboard.stage_text_at(ClipboardGeneration(expected_gen), &c.text, &c.marker) {
            Ok(owned) => owned,
            Err(None) => return MainOutcome::Draft(DeliveryReason::ClipboardChanged),
            Err(Some(StageFault::ClearLost)) => {
                return MainOutcome::Faulted {
                    reason: DeliveryReason::ClearLost,
                    staged: false,
                    clipboard: ClipboardDisposition::Superseded,
                };
            }
            Err(Some(StageFault::WriteFailed(owned))) => {
                return MainOutcome::Faulted {
                    reason: DeliveryReason::WriteFailed,
                    staged: true,
                    clipboard: restore(owned),
                };
            }
            Err(Some(StageFault::MarkerMismatch(owned))) => {
                return MainOutcome::Faulted {
                    reason: DeliveryReason::MarkerMismatch,
                    staged: true,
                    clipboard: restore(owned),
                };
            }
        };
    let staged_us = micros(c.t0);
    // Final target, deadline, clipboard-ownership and input checks immediately before posting.
    let late = if Instant::now() >= c.deadline {
        Some(DeliveryReason::DeadlineElapsed)
    } else if !c.target.front() || c.front.generation() != c.prepared_front_gen {
        Some(DeliveryReason::TargetChanged)
    } else if MacClipboard.generation() != owned.generation() {
        Some(DeliveryReason::ClipboardChanged)
    } else if post::modifiers_held() {
        Some(DeliveryReason::ModifiersHeld)
    } else if !c.slot.mark_post() {
        Some(DeliveryReason::MainUnavailable)
    } else {
        None
    };
    if let Some(reason) = late {
        return MainOutcome::DraftAfterStage {
            reason,
            clipboard: restore(owned),
        };
    }
    c.posts.fetch_add(1, Ordering::SeqCst);
    if route == PasteRoute::Hid {
        // The target was checked frontmost just above; HID goes to the key window.
        pair.post_hid();
    } else {
        pair.post_to(c.target.pid);
    }
    // `I2` ends here: the native post returned (dispatch evidence, not acknowledgment).
    parliq_platform::signpost::event(parliq_platform::signpost::Name::DeliveryPost, c.gesture);
    MainOutcome::Posted {
        owned,
        staged_us,
        posted_us: micros(c.t0),
        keycode: chord.keycode,
        layout: chord.layout,
        source_id: chord.source_id,
        route,
    }
}

fn on_main<R: Send + 'static>(
    budget: Duration,
    f: impl FnOnce(MainThreadMarker) -> R + Send + 'static,
) -> (mpsc::Receiver<R>, Option<R>) {
    let (tx, rx) = mpsc::sync_channel(1);
    DispatchQueue::main().exec_async(move || {
        if let Some(mtm) = MainThreadMarker::new() {
            let _ = tx.send(f(mtm));
        }
    });
    let got = rx.recv_timeout(budget).ok();
    (rx, got)
}

fn apply(a: &mut Attempt, steps: &[Step]) {
    for s in steps {
        if let Err(e) = a.apply(*s) {
            // A bug in this owner, never a reason to post: log and keep going.
            tracing::error!(%e, "delivery reducer refused a step");
        }
    }
}

fn run_attempt(
    ax: &AxWorker,
    posts: &Arc<AtomicU64>,
    front: &Arc<FrontAppTracker>,
    lease: &Arc<ClipboardLease>,
    job: Job,
) {
    let Job {
        prepared: p,
        text,
        deadline,
        on_observed,
        done,
    } = job;
    let text = text.as_str();
    let t0 = Instant::now();
    let started_ns = crate::audio::ffi::now_ns();
    let id = DeliveryAttemptId::new();
    let mut a = Attempt::new(id, p.gesture, !text.is_empty());
    let mut facts = AttemptFacts {
        started_ns: Some(started_ns),
        target_bundle: p.target.as_ref().and_then(|t| t.bundle_id.clone()),
        target_pid: p.target.as_ref().map(|t| t.pid),
        ..AttemptFacts::default()
    };
    let finish_draft = |mut a: Attempt, r, facts, done: ReceiptFn| {
        apply(&mut a, &[Step::ValidationFault(r)]);
        let (receipt, facts) = finish(a, facts);
        done(receipt, facts);
    };
    let Some(target) = p.target else {
        finish_draft(a, DeliveryReason::TargetGone, facts, done);
        return;
    };
    // Review 2026-11-28 B1: explicit Send must match the activated destination bundle.
    if !target_bundle_matches(p.expected_bundle.as_deref(), target.bundle_id.as_deref()) {
        finish_draft(a, DeliveryReason::TargetChanged, facts, done);
        return;
    }
    if text.is_empty() {
        // Silence/no usable text acquires no clipboard lease (06).
        finish_draft(a, DeliveryReason::Interrupted, facts, done);
        return;
    }

    // Preparation results, each bounded.
    let focus0 = p.focus.and_then(|rx| rx.recv_timeout(AX_PREP_BUDGET).ok());
    let chord = p
        .keymap
        .recv_timeout(KEYMAP_BUDGET)
        .ok()
        .and_then(Result::ok);
    // Review 2026-11-28 B9: wait for any prior deferred clipboard restore to settle before
    // running this take's catch-up clipboard read and staging so we never snapshot or
    // overwrite the previous attempt's staged bytes.
    let permit = lease.acquire();
    // The newest snapshot is the baseline. If the board moved since it, one catch-up
    // read with a short deadline (ADR-092); main still compares the generation just
    // before staging.
    let (snapshot, baseline) = match p.watch.stop() {
        Some(mut w) => {
            w.wait();
            let generation = MacClipboard.generation().0;
            if w.poll(generation, Instant::now()) == Need::Read {
                match start_read(&p.watch.gate, RELEASE_READ_DEADLINE) {
                    Ok(read) => w.started(read, generation),
                    Err(Saturated) => w.refused(),
                }
                w.wait();
            }
            facts.baseline_reads = Some(w.reads);
            w.baseline()
        }
        None => (None, BaselineCheck::Missing),
    };
    facts.baseline_items = snapshot.as_ref().map(|s| s.items.len());
    if let BaselineCheck::Ready { generation } = baseline {
        facts.baseline_generation = Some(generation);
    }

    // Field recheck near dispatch, on the AX worker (review 2026-11-28 B2: compare both
    // element identity and prepared selection against current selection).
    let mut focus_id: Option<AxFocusId> = None;
    let mut pre_selection: Option<Range<u64>> = None;
    let (focus, secure_field) = match &focus0 {
        Some(f) => {
            facts.focus_role = f.role.clone();
            facts.focus_subrole = f.subrole.clone();
            facts.focus_error = f.error;
            match f.id {
                Some(fid) => match ax.call(AX_PREP_BUDGET, move |st| st.recheck(fid)).flatten() {
                    Some(rc) => {
                        focus_id = Some(fid);
                        let check =
                            compare_focus(rc.same, f.selection.as_ref(), rc.selection.as_ref());
                        pre_selection = f.selection.clone().or(rc.selection);
                        (check, f.secure || rc.secure)
                    }
                    // The field identity is now uncertain: draft (06 step 4).
                    None => (FocusCheck::Changed, f.secure),
                },
                None => (FocusCheck::Opaque, f.secure),
            }
        }
        None => (FocusCheck::Opaque, false),
    };
    facts.selection_before = pre_selection.as_ref().map(|r| (r.start, r.end));

    // Physical modifier grace, then main rechecks without waiting.
    let g0 = Instant::now();
    let modifiers_held = loop {
        match modifier_grace(post::modifiers_held(), g0.elapsed()) {
            Grace::Clear => break false,
            Grace::Expired => break true,
            Grace::Wait => std::thread::sleep(Duration::from_millis(2)),
        }
    };

    let slot = Arc::new(DispatchSlot::new());
    let ctx = MainCtx {
        target: target.clone(),
        front: front.clone(),
        prepared_front_gen: p.prepared_front_gen,
        deadline,
        chord,
        snapshot: snapshot.clone(),
        baseline,
        focus,
        secure_field,
        modifiers_held,
        forced_route: p.forced_route,
        text: text.to_owned(),
        marker: id.to_string().into_bytes(),
        slot: slot.clone(),
        posts: posts.clone(),
        t0,
        gesture: p.gesture.0,
    };
    let (rx, got) = on_main(MAIN_BUDGET, move |mtm| final_boundary(mtm, ctx));
    let outcome = match got {
        Some(o) => o,
        // Main is late: abandon if it never claimed; otherwise it is mid-dispatch.
        None if slot.abandon() => MainOutcome::Draft(DeliveryReason::MainUnavailable),
        None => match rx.recv() {
            Ok(o) => o,
            Err(_) => MainOutcome::Draft(DeliveryReason::MainUnavailable),
        },
    };
    let (owned, posted_us) = match outcome {
        MainOutcome::Draft(r) => {
            drop(permit);
            finish_draft(a, r, facts, done);
            return;
        }
        MainOutcome::Faulted {
            reason,
            staged,
            clipboard,
        } => {
            drop(permit);
            a.times.slot_us = Some(micros(t0));
            let mut steps = vec![Step::SlotConsumed];
            if staged {
                steps.push(Step::Staged);
            }
            steps.extend([Step::Fault(reason), Step::ClipboardSettled(clipboard)]);
            apply(&mut a, &steps);
            let (receipt, facts) = finish(a, facts);
            done(receipt, facts);
            return;
        }
        MainOutcome::DraftAfterStage { reason, clipboard } => {
            drop(permit);
            apply(
                &mut a,
                &[
                    Step::SlotConsumed,
                    Step::Staged,
                    Step::ValidationFault(reason),
                    Step::ClipboardSettled(clipboard),
                ],
            );
            let (receipt, facts) = finish(a, facts);
            done(receipt, facts);
            return;
        }
        MainOutcome::Posted {
            owned,
            staged_us,
            posted_us,
            keycode,
            layout,
            source_id,
            route,
        } => {
            facts.paste_keycode = Some(keycode);
            facts.layout = Some(layout.to_string());
            facts.input_source = Some(source_id);
            facts.route = Some(route);
            facts.staged_generation = Some(owned.generation().0);
            a.times.slot_us = Some(staged_us);
            a.times.staged_us = Some(staged_us);
            a.times.posted_us = Some(posted_us);
            apply(
                &mut a,
                &[Step::SlotConsumed, Step::Staged, Step::PostStarted(route)],
            );
            (owned, posted_us)
        }
    };

    // Observe on the AX worker (bounded). For AX-opaque targets `observable` is None, so
    // observation settles immediately with zero sleep (review 2026-11-28 B9).
    let posted_at = t0 + Duration::from_micros(posted_us);
    let len16 = text.encode_utf16().count() as u64;
    let observable = focus_id.zip(pre_selection.clone());
    let mut evidence: Option<DeliveryEvidence> = None;
    let mut last = None;
    let mut restored: Option<ClipboardDisposition> = None;
    while evidence.is_none() && observable.is_some() && posted_at.elapsed() < OBSERVE_DEADLINE {
        if let Some((fid, pre)) = observable.as_ref() {
            let (fid, start) = (*fid, pre.start);
            let obs = ax
                .call(AX_OBSERVE_BUDGET, move |st| st.observe(fid, start, len16))
                .flatten();
            if let Some(obs) = obs {
                facts.observations += 1;
                match judge(Some(pre), text, &obs) {
                    Verdict::Confirmed(e) => evidence = Some(e),
                    Verdict::Lost => {
                        evidence = Some(unconfirmed_evidence(Some(pre), text, Some(&obs)))
                    }
                    Verdict::Pending => {}
                }
                if evidence.is_some() {
                    a.times.observed_us = Some(micros(t0));
                }
                last = Some(obs);
            }
        }
        let consumed = matches!(
            evidence,
            Some(DeliveryEvidence::ExactText | DeliveryEvidence::CaretAndSelection)
        );
        if restored.is_none() && restore_due(posted_at.elapsed(), consumed) {
            let (snap, marker) = (snapshot.clone(), id.to_string().into_bytes());
            let (_rx, got) = on_main(RESTORE_BUDGET, move |_| match snap {
                Some(s) => disposition(MacClipboard.restore_if_owned(&s, owned, &marker)),
                None => ClipboardDisposition::RestoreFailed,
            });
            restored = Some(got.unwrap_or(ClipboardDisposition::RestoreFailed));
            a.times.clipboard_us = Some(micros(t0));
        }
        if evidence.is_some() {
            break;
        }
        std::thread::sleep(OBSERVE_POLL);
    }
    let pre = observable.as_ref().map(|(_, pre)| pre);
    let evidence = evidence.unwrap_or_else(|| unconfirmed_evidence(pre, text, last.as_ref()));
    if evidence != DeliveryEvidence::ExactText && evidence != DeliveryEvidence::CaretAndSelection {
        a.times.observed_us = Some(micros(t0));
    }
    if let Some(fid) = focus_id {
        drop(ax.submit(move |st| st.forget(fid)));
    }
    apply(&mut a, &[Step::Observed(evidence)]);
    let consumed = matches!(
        evidence,
        DeliveryEvidence::ExactText | DeliveryEvidence::CaretAndSelection
    );
    if restored.is_none() && restore_due(posted_at.elapsed(), consumed) {
        let (snap, marker) = (snapshot.clone(), id.to_string().into_bytes());
        let (_rx, got) = on_main(RESTORE_BUDGET, move |_| match snap {
            Some(s) => disposition(MacClipboard.restore_if_owned(&s, owned, &marker)),
            None => ClipboardDisposition::RestoreFailed,
        });
        restored = Some(got.unwrap_or(ClipboardDisposition::RestoreFailed));
        a.times.clipboard_us = Some(micros(t0));
    }
    if let Some(disp) = restored {
        drop(permit);
        apply(&mut a, &[Step::ClipboardSettled(disp)]);
        let (receipt, facts) = finish(a, facts);
        done(receipt, facts);
        return;
    }
    // Unconsumed target: notify the HUD immediately so "processing" does not linger for
    // the 500 ms clipboard lease floor, then schedule restoration on the main run loop
    // timer while holding `permit` until it completes (06, review 2026-11-28 B9).
    if let Some(cb) = on_observed {
        let outcome = if consumed {
            DeliveryOutcome::Inserted
        } else {
            DeliveryOutcome::Unconfirmed
        };
        cb(outcome, evidence);
    }
    let remaining = LEASE_FLOOR.saturating_sub(posted_at.elapsed());
    let marker = id.to_string().into_bytes();
    let finish_on_main = move || {
        let disp = match snapshot {
            Some(s) => disposition(MacClipboard.restore_if_owned(&s, owned, &marker)),
            None => ClipboardDisposition::RestoreFailed,
        };
        drop(permit);
        a.times.clipboard_us = Some(micros(t0));
        apply(&mut a, &[Step::ClipboardSettled(disp)]);
        let (receipt, facts) = finish(a, facts);
        done(receipt, facts);
    };
    match DispatchTime::try_from(remaining) {
        Ok(when) => {
            if DispatchQueue::main().after(when, finish_on_main).is_err() {
                // Unreachable in practice; fall back cleanly.
                tracing::warn!("main queue timer rejected deferred clipboard restore");
            }
        }
        Err(_) => DispatchQueue::main().exec_async(finish_on_main),
    }
}

fn finish(a: Attempt, facts: AttemptFacts) -> (DeliveryReceipt, AttemptFacts) {
    let receipt = a.receipt().unwrap_or_else(|| {
        // Unreachable by construction; report the safest truthful outcome.
        tracing::error!("delivery attempt ended unsettled");
        parliq_deliver::outcome::recovered_receipt(a.id(), a.gesture(), a.possible_post(), true)
    });
    (receipt, facts)
}
