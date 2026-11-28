//! The engine thread and its command handle (04 §2.2 engine-thread confinement).
//!
//! Native inference objects are created, used and dropped on one thread. Other threads post
//! owned commands over a bounded queue; takes are served in FIFO order.
//!
//! The thread also owns residency (04 §7.1): a resident engine starts `Parked` with no
//! weights, loads when a take begins (commands queue behind the load, so a press from
//! `Parked` loses nothing), and drops the model when the dwell runs out or memory pressure
//! says so. The state is published lock-free for the HUD and traces.
//!
//! The thread also owns 05 §7's one fenced replay: it keeps each live take's audio as
//! canonical `i16` (2 bytes a sample, freed at `finalize`/`cancel`), and when a session's
//! result can't be trusted ([`EngineError::Replay`], or a backend error during the take) it
//! runs `transcribe_batch` once over exactly `[0, fence_sample)` and marks the transcript's
//! `fallback_reason`. No retry beyond that one attempt.

use crate::residency::{Dwell, Residency, ResidencyAction, ResidencyEvent};
use crate::{BiasContext, CancelToken, EngineError, InferencePriority, SpeechEngine};
use parliq_core::{
    AudioFrame, FallbackReason, PressureLevel, ReleaseFence, ResidencyState, SampleIndex, TakeId,
    Transcript,
};
use parliq_platform::signpost;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Commands queued for the engine thread. Audio crosses as owned buffers.
enum EngineCmd {
    Prewarm,
    Begin {
        take: TakeId,
        bias: BiasContext,
        priority: InferencePriority,
        /// The gesture's signpost id for the backend's `engine.*` spans (0 = untraced).
        trace: u64,
    },
    Push {
        take: TakeId,
        start: SampleIndex,
        samples: Vec<f32>,
    },
    Finalize {
        take: TakeId,
        fence: ReleaseFence,
        reply: SyncSender<Result<Transcript, EngineError>>,
    },
    Cancel {
        take: TakeId,
    },
    /// A press abandoned below the intent threshold (never starts or extends the dwell).
    Abandon {
        take: TakeId,
    },
    SetDwell(Dwell),
    /// The selected model changed (04 §7.1 `Warm → Unloaded`, then verified again).
    ModelChanged,
    /// Re-reads the published pressure level.
    Wake,
    /// Ends the engine thread after the commands queued before it.
    Shutdown,
}

/// Receives the final transcript of one take.
pub struct FinalizeReply(Receiver<Result<Transcript, EngineError>>);

impl FinalizeReply {
    /// Blocks the calling thread (never the release path's tap or HAL threads).
    pub fn wait(self) -> Result<Transcript, EngineError> {
        self.0.recv().map_err(|_| EngineError::Disconnected)?
    }
}

/// Builds the model on the engine thread; called again after every park.
pub type Loader = Box<dyn FnMut() -> Result<Rc<dyn SpeechEngine>, EngineError> + Send>;

/// Called on the engine thread at every residency change. Must not block.
pub type ResidencyObserver = Box<dyn Fn(ResidencyState) + Send + Sync>;

/// Called on the engine thread with a live take's display-only preview (05 §6.2), at most
/// once per [`PREVIEW_INTERVAL`] and only while a subscriber asked for previews. Must not
/// block.
pub type PreviewObserver = Box<dyn Fn(TakeId, crate::StreamUpdate) + Send + Sync>;

/// Called once per live take with its first word's start (take samples), as soon as the
/// session knows it, so the coordinator can apply 03's engine-side onset rule during the
/// hold instead of after release (review 2026-11-28 A6).
pub type FirstWordObserver = Box<dyn Fn(TakeId, SampleIndex) + Send + Sync>;

/// 05 §6.1 step 5: previews are built at most this often.
pub const PREVIEW_INTERVAL: Duration = Duration::from_millis(160);

pub struct ResidentOptions {
    /// Must hold the pushes of a take made during a load.
    pub queue: usize,
    pub dwell: Dwell,
    /// Runs first on the engine thread (the platform's QoS class, 04 §7.3).
    pub thread_init: Option<Box<dyn FnOnce() + Send>>,
}

/// What the engine thread publishes to other threads.
struct Shared {
    state: AtomicU8,
    pressure: AtomicU8,
    observer: OnceLock<ResidencyObserver>,
    /// Realtime display is subscribed (13 §2.9). Read on the engine thread after a push; it
    /// never reaches a session's decoding (05 §1: RT is display-only).
    preview: AtomicBool,
    preview_observer: OnceLock<PreviewObserver>,
    first_word_observer: OnceLock<FirstWordObserver>,
    /// Disconnects when the engine thread has ended (its model, sessions and thread-locals
    /// dropped).
    exited: std::sync::Mutex<Option<Receiver<()>>>,
}

/// `Send + Clone` handle to the engine thread.
#[derive(Clone)]
pub struct EngineHandle {
    tx: SyncSender<EngineCmd>,
    shared: Arc<Shared>,
}

impl EngineHandle {
    /// Spawns the engine thread and builds the engine on it at once, keeping it hot (tools
    /// and examples; the agent uses [`spawn_resident`](Self::spawn_resident)). Returns at
    /// once: commands queue while the model loads, and a failed load answers every
    /// `finalize` with the load error. `queue` must hold the pushes of a take made during
    /// the load.
    pub fn spawn<F>(factory: F, queue: usize) -> Result<Self, EngineError>
    where
        F: FnOnce() -> Result<Rc<dyn SpeechEngine>, EngineError> + Send + 'static,
    {
        let mut factory = Some(factory);
        let loader: Loader = Box::new(move || match factory.take() {
            Some(f) => f(),
            None => Err(EngineError::Load("one-shot engine already built".into())),
        });
        let handle = Self::spawn_resident(
            loader,
            ResidentOptions {
                queue,
                dwell: Dwell::KeepHot,
                thread_init: None,
            },
        )?;
        handle.post(EngineCmd::Prewarm)?;
        Ok(handle)
    }

    /// Spawns the engine thread in `Parked`: no weights until the first `begin` or
    /// `prewarm`, then parked again after `options.dwell` without takes, or on memory
    /// pressure (04 §7.1–7.2).
    pub fn spawn_resident(loader: Loader, options: ResidentOptions) -> Result<Self, EngineError> {
        let (tx, rx) = mpsc::sync_channel::<EngineCmd>(options.queue);
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let shared = Arc::new(Shared {
            state: AtomicU8::new(ResidencyState::Parked as u8),
            pressure: AtomicU8::new(PressureLevel::Normal as u8),
            observer: OnceLock::new(),
            preview: AtomicBool::new(false),
            preview_observer: OnceLock::new(),
            first_word_observer: OnceLock::new(),
            exited: std::sync::Mutex::new(Some(done_rx)),
        });
        let thread_shared = shared.clone();
        let ResidentOptions {
            dwell, thread_init, ..
        } = options;
        std::thread::Builder::new()
            .name("parliq-engine".into())
            .spawn(move || {
                // Dropped last, after the thread's state: the end of the thread.
                let _done = done_tx;
                if let Some(init) = thread_init {
                    init();
                }
                Thread::new(loader, dwell, thread_shared).serve(&rx);
            })
            .map_err(|e| EngineError::Load(format!("engine thread: {e}")))?;
        Ok(Self { tx, shared })
    }

    /// The current residency state (lock-free; the HUD's `warming` reads this at a press).
    pub fn residency(&self) -> ResidencyState {
        ResidencyState::from_u8(self.shared.state.load(Ordering::Acquire))
            .unwrap_or(ResidencyState::Unloaded)
    }

    /// Installs the one residency observer. Returns false if one is already installed.
    pub fn observe_residency(&self, observer: ResidencyObserver) -> bool {
        self.shared.observer.set(observer).is_ok()
    }

    /// Installs the one preview observer. Returns false if one is already installed.
    pub fn observe_preview(&self, observer: PreviewObserver) -> bool {
        self.shared.preview_observer.set(observer).is_ok()
    }

    /// Installs the one first-word observer. Returns false if one is already installed.
    pub fn observe_first_word(&self, observer: FirstWordObserver) -> bool {
        self.shared.first_word_observer.set(observer).is_ok()
    }

    /// Subscribes (or unsubscribes) the realtime display. Lock-free; takes effect at the
    /// next push. Decoding is the same either way: a preview is a read of what the session
    /// already decoded (05 §1, AC-9.2).
    pub fn set_preview(&self, on: bool) {
        self.shared.preview.store(on, Ordering::Release);
    }

    /// Reports system memory pressure. Callable from any thread, including a dispatch
    /// handler: it stores the level and nudges the engine thread, never blocks.
    pub fn memory_pressure(&self, level: PressureLevel) {
        self.shared.pressure.store(level as u8, Ordering::Release);
        match self.tx.try_send(EngineCmd::Wake) {
            // A full queue means the engine thread is busy and re-reads the level first.
            Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
        }
    }

    pub fn set_dwell(&self, dwell: Dwell) -> Result<(), EngineError> {
        self.post(EngineCmd::SetDwell(dwell))
    }

    fn post(&self, cmd: EngineCmd) -> Result<(), EngineError> {
        self.tx.send(cmd).map_err(|_| EngineError::Disconnected)
    }

    pub fn prewarm(&self) -> Result<(), EngineError> {
        self.post(EngineCmd::Prewarm)
    }

    /// The daily model changed (the loader now builds another one): a `Warm` model is
    /// dropped now, an `Active` one when its last take ends, and the next take or prewarm
    /// loads the new model. Live takes finish on the model they began with.
    pub fn model_changed(&self) -> Result<(), EngineError> {
        self.post(EngineCmd::ModelChanged)
    }

    /// Ends the engine thread once the commands queued before this one are served, and
    /// waits up to `timeout` for it to finish. The model, live sessions and the thread's
    /// thread-locals are dropped on the engine thread before the process exits: the CUDA
    /// EP aborts when its per-thread state outlives the CUDA driver at exit (desk-1).
    /// Returns whether the thread ended in time. Every handle is dead afterwards.
    pub fn shutdown(&self, timeout: Duration) -> bool {
        let Some(done) = self.shared.exited.lock().ok().and_then(|mut g| g.take()) else {
            return false;
        };
        if self.post(EngineCmd::Shutdown).is_err() {
            // The thread is already gone.
            return true;
        }
        matches!(
            done.recv_timeout(timeout),
            Err(RecvTimeoutError::Disconnected)
        )
    }

    pub fn begin(
        &self,
        take: TakeId,
        bias: BiasContext,
        priority: InferencePriority,
    ) -> Result<(), EngineError> {
        self.begin_traced(take, bias, priority, 0)
    }

    /// [`begin`](Self::begin), with the gesture's signpost id: the backend's `engine.*`
    /// spans for this take carry it (10 §2.4), so `xtask perf` can split `I1`.
    pub fn begin_traced(
        &self,
        take: TakeId,
        bias: BiasContext,
        priority: InferencePriority,
        trace: u64,
    ) -> Result<(), EngineError> {
        self.post(EngineCmd::Begin {
            take,
            bias,
            priority,
            trace,
        })
    }

    /// Queues take audio. Blocks only if the engine is a full queue behind.
    pub fn push(
        &self,
        take: TakeId,
        start: SampleIndex,
        samples: Vec<f32>,
    ) -> Result<(), EngineError> {
        self.post(EngineCmd::Push {
            take,
            start,
            samples,
        })
    }

    pub fn finalize(
        &self,
        take: TakeId,
        fence: ReleaseFence,
    ) -> Result<FinalizeReply, EngineError> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.post(EngineCmd::Finalize { take, fence, reply })?;
        Ok(FinalizeReply(rx))
    }

    /// Cancels an accepted take (its release restarts the dwell).
    pub fn cancel(&self, take: TakeId) -> Result<(), EngineError> {
        self.post(EngineCmd::Cancel { take })
    }

    /// Drops a press abandoned before acceptance: a warm-up it started from `Parked`
    /// returns to `Parked`, and it never starts or extends the dwell (04 §7.1, R2b).
    pub fn abandon(&self, take: TakeId) -> Result<(), EngineError> {
        self.post(EngineCmd::Abandon { take })
    }
}

/// Sets the engine thread's signpost trace id for one command; cleared on drop.
struct Trace;

impl Trace {
    fn set(id: u64) -> Self {
        signpost::set_thread_trace(id);
        Self
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        signpost::set_thread_trace(0);
    }
}

struct Live {
    session: Box<dyn crate::EngineSession>,
    /// The first push error; reported by `finalize`.
    failed: Option<EngineError>,
    bias: BiasContext,
    priority: InferencePriority,
    /// The take's audio from `SampleIndex(0)`, for the one fenced replay; `None` once a push
    /// arrived out of order (the copy would not be the take).
    audio: Option<Vec<i16>>,
    /// When this take last emitted a preview.
    preview_at: Option<Instant>,
    /// The first word's start was reported to the first-word observer.
    first_word_sent: bool,
    /// The gesture's signpost id (0 = untraced).
    trace: u64,
}

/// Canonical PCM is `i16 / 32768` (03), so this round trip is exact.
fn to_i16(s: f32) -> i16 {
    (s * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
}

/// Which failures the fenced replay may answer (05 §7 table).
fn replay_reason(e: &EngineError) -> Option<FallbackReason> {
    match e {
        EngineError::Replay(r) => Some(*r),
        EngineError::Inference(_) | EngineError::Decode(_) => Some(FallbackReason::BackendRecovery),
        _ => None,
    }
}

/// Finalizes a live take, replaying `[0, fence_sample)` once if the stream result is
/// rejected.
fn finish(
    engine: Option<&Rc<dyn SpeechEngine>>,
    l: Live,
    fence: ReleaseFence,
) -> Result<Transcript, EngineError> {
    let streamed = match l.failed {
        Some(e) => {
            l.session.cancel();
            Err(e)
        }
        None => l.session.finalize(fence),
    };
    let e = match streamed {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    let Some(reason) = replay_reason(&e) else {
        return Err(e);
    };
    let end = fence.fence_sample.0 as usize;
    let Some(audio) = l.audio.filter(|a| a.len() >= end) else {
        tracing::warn!(error = %e, "no exact fenced audio for a replay");
        return Err(e);
    };
    tracing::warn!(error = %e, ?reason, samples = end, "replaying the fenced take once");
    let t0 = std::time::Instant::now();
    let samples: Vec<f32> = audio[..end]
        .iter()
        .map(|&s| f32::from(s) / 32_768.0)
        .collect();
    drop(audio);
    // A leased take keeps its engine loaded; without one there is nothing to replay on.
    let Some(engine) = engine else {
        return Err(e);
    };
    let mut t = engine.transcribe_batch(&samples, &l.bias, l.priority, &CancelToken::default())?;
    t.fallback_reason = Some(reason);
    t.stats.replay_us = Some(t0.elapsed().as_micros() as u64);
    Ok(t)
}

/// The engine thread's state: the model (when loaded), residency and the live takes.
struct Thread {
    loader: Loader,
    engine: Option<Rc<dyn SpeechEngine>>,
    residency: Residency,
    shared: Arc<Shared>,
    epoch: Instant,
    live: HashMap<TakeId, Live>,
    begin_errors: HashMap<TakeId, EngineError>,
    /// Takes that hold a residency lease (began while a model was or became available).
    leased: HashSet<TakeId>,
    /// Why the last load failed, for the takes that asked for it.
    load_error: Option<String>,
    /// A model switch is waiting for `Unloaded` to verify the new model (`→ Parked`).
    reverify: bool,
}

impl Thread {
    fn new(loader: Loader, dwell: Dwell, shared: Arc<Shared>) -> Self {
        Self {
            loader,
            engine: None,
            residency: Residency::new(dwell, true),
            shared,
            epoch: Instant::now(),
            live: HashMap::new(),
            begin_errors: HashMap::new(),
            leased: HashSet::new(),
            load_error: None,
            reverify: false,
        }
    }

    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    /// Feeds the reducer, performs its action and publishes the new state. Returns the
    /// action for the caller's bookkeeping (`Deferred`) after `Load`/`Unload` are done.
    fn apply(&mut self, event: ResidencyEvent) -> Option<ResidencyAction> {
        let before = self.residency.state();
        let action = self.residency.on_event(event, self.now_ns());
        self.publish(before);
        match action {
            Some(ResidencyAction::Load) => self.load(),
            Some(ResidencyAction::Unload) => {
                // Sessions hold the engine too, but no lease means no live session.
                self.engine = None;
                tracing::info!(?event, "engine parked: model dropped");
            }
            Some(ResidencyAction::Deferred) | None => {}
        }
        // A switched model is verified once the old one is gone (at once when it was idle,
        // at the end of its last lease when a take was using it).
        if self.reverify && self.residency.state() == ResidencyState::Unloaded {
            self.reverify = false;
            let before = self.residency.state();
            self.residency
                .on_event(ResidencyEvent::ModelVerified, self.now_ns());
            self.publish(before);
        }
        action
    }

    fn publish(&self, before: ResidencyState) {
        let now = self.residency.state();
        if now == before {
            return;
        }
        self.shared.state.store(now as u8, Ordering::Release);
        if let Some(observe) = self.shared.observer.get() {
            observe(now);
        }
    }

    fn load(&mut self) {
        let t0 = Instant::now();
        let ok = match (self.loader)() {
            Ok(engine) => {
                self.engine = Some(engine);
                true
            }
            Err(e) => {
                tracing::error!(error = %e, "engine failed to load");
                self.load_error = Some(e.to_string());
                false
            }
        };
        tracing::info!(
            ok,
            load_ms = t0.elapsed().as_secs_f64() * 1e3,
            "engine load"
        );
        self.apply(ResidencyEvent::LoadFinished { ok });
    }

    fn sync_pressure(&mut self) {
        let level = PressureLevel::from_u8(self.shared.pressure.load(Ordering::Acquire))
            .unwrap_or(PressureLevel::Normal);
        if level != self.residency.pressure() {
            tracing::info!(level = level.name(), "memory pressure");
            self.apply(ResidencyEvent::Pressure(level));
        }
    }

    /// Ends a take's lease, if it had one.
    fn release(&mut self, take: TakeId, accepted: bool) {
        if self.leased.remove(&take) {
            self.apply(if accepted {
                ResidencyEvent::Release
            } else {
                ResidencyEvent::Abandon
            });
        }
    }

    fn serve(mut self, rx: &Receiver<EngineCmd>) {
        loop {
            self.sync_pressure();
            let cmd = match self.residency.next_deadline() {
                Some(deadline) => {
                    let now = self.now_ns();
                    if now >= deadline {
                        self.apply(ResidencyEvent::Tick);
                        continue;
                    }
                    match rx.recv_timeout(Duration::from_nanos(deadline - now)) {
                        Ok(cmd) => cmd,
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match rx.recv() {
                    Ok(cmd) => cmd,
                    Err(_) => break,
                },
            };
            if matches!(cmd, EngineCmd::Shutdown) {
                break;
            }
            self.handle(cmd);
        }
    }

    fn handle(&mut self, cmd: EngineCmd) {
        match cmd {
            EngineCmd::Prewarm => {
                self.apply(ResidencyEvent::WarmRequest);
            }
            EngineCmd::SetDwell(dwell) => {
                self.residency.set_dwell(dwell);
            }
            EngineCmd::ModelChanged => {
                self.reverify = true;
                self.apply(ResidencyEvent::ModelRemoved);
            }
            EngineCmd::Wake | EngineCmd::Shutdown => {}
            EngineCmd::Begin {
                take,
                bias,
                priority,
                trace,
            } => {
                self.load_error = None;
                if self.apply(ResidencyEvent::Lease) == Some(ResidencyAction::Deferred) {
                    self.begin_errors.insert(
                        take,
                        EngineError::Unavailable(match self.residency.state() {
                            ResidencyState::Unloaded => "no verified model",
                            _ => "critical memory pressure blocks loading the model",
                        }),
                    );
                    return;
                }
                let Some(engine) = self.engine.clone() else {
                    // The load this lease asked for failed.
                    let msg = self
                        .load_error
                        .take()
                        .unwrap_or_else(|| "not loaded".into());
                    self.begin_errors.insert(take, EngineError::Load(msg));
                    return;
                };
                self.leased.insert(take);
                let started = engine
                    .begin_session(bias.clone(), priority)
                    .and_then(|mut s| {
                        s.push_lead_in()?;
                        Ok(s)
                    });
                match started {
                    Ok(session) => {
                        self.live.insert(
                            take,
                            Live {
                                session,
                                failed: None,
                                bias,
                                priority,
                                audio: Some(Vec::new()),
                                preview_at: None,
                                first_word_sent: false,
                                trace,
                            },
                        );
                    }
                    Err(e) => {
                        self.begin_errors.insert(take, e);
                    }
                }
            }
            EngineCmd::Push {
                take,
                start,
                samples,
            } => {
                if let Some(l) = self.live.get_mut(&take) {
                    let _trace = Trace::set(l.trace);
                    // Kept even after a session error: the replay needs the whole take.
                    match &mut l.audio {
                        Some(a) if a.len() as u64 == start.0 => {
                            a.extend(samples.iter().map(|&s| to_i16(s)));
                        }
                        _ => l.audio = None,
                    }
                    if l.failed.is_none()
                        && let Err(e) = l.session.push(AudioFrame {
                            start,
                            samples: &samples,
                        })
                    {
                        l.failed = Some(e);
                    }
                    // 03's engine-side onset evidence, once per live take, during the hold.
                    if l.failed.is_none()
                        && !l.first_word_sent
                        && l.priority == InferencePriority::Dictation
                        && let Some(observe) = self.shared.first_word_observer.get()
                        && let Some(at) = l.session.first_word_start()
                    {
                        l.first_word_sent = true;
                        observe(take, at);
                    }
                    // Display-only preview (05 §6.2): a read after the push, live takes only.
                    if l.failed.is_none()
                        && l.priority == InferencePriority::Dictation
                        && self.shared.preview.load(Ordering::Acquire)
                        && let Some(observe) = self.shared.preview_observer.get()
                    {
                        let now = Instant::now();
                        if l.preview_at.is_none_or(|at| now >= at + PREVIEW_INTERVAL)
                            && let Some(update) = l.session.preview()
                        {
                            l.preview_at = Some(now);
                            observe(take, update);
                        }
                    }
                }
            }
            EngineCmd::Finalize { take, fence, reply } => {
                let result = match (self.live.remove(&take), self.begin_errors.remove(&take)) {
                    (Some(l), _) => {
                        let _trace = Trace::set(l.trace);
                        finish(self.engine.as_ref(), l, fence)
                    }
                    (None, Some(e)) => Err(e),
                    (None, None) => Err(EngineError::NoSession),
                };
                // The coordinator waits on this reply; answer before any park.
                let _ = reply.send(result);
                self.release(take, true);
            }
            EngineCmd::Cancel { take } | EngineCmd::Abandon { take } => {
                let accepted = matches!(cmd, EngineCmd::Cancel { .. });
                if let Some(l) = self.live.remove(&take) {
                    l.session.cancel();
                }
                self.begin_errors.remove(&take);
                self.release(take, accepted);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::{
        EngineCapabilities, EngineSession, PunctuationSupport, StreamCadence, StreamUpdate,
        StreamingMode, VocabularySupport,
    };
    use parliq_core::InferenceStats;

    /// How the fake session ends a take.
    #[derive(Clone, Copy)]
    enum End {
        Ok,
        Finalize(fn() -> EngineError),
        Push(fn() -> EngineError),
    }

    /// A backend stand-in that records what `transcribe_batch` was given; the logic under
    /// test is the engine thread's replay policy, not the backend.
    struct Fake {
        end: End,
        batch_calls: Arc<std::sync::Mutex<Vec<Vec<f32>>>>,
        caps: EngineCapabilities,
    }

    struct FakeSession {
        end: End,
        pushed: u64,
    }

    fn transcript(text: &str, end: u64) -> Transcript {
        Transcript {
            text: text.into(),
            words: Vec::new(),
            language: None,
            audio_end: SampleIndex(end),
            fallback_reason: None,
            stats: InferenceStats::default(),
        }
    }

    impl SpeechEngine for Fake {
        fn capabilities(&self) -> &EngineCapabilities {
            &self.caps
        }
        fn prewarm(&self) -> Result<(), EngineError> {
            Ok(())
        }
        fn transcribe_batch(
            &self,
            samples: &[f32],
            _: &BiasContext,
            _: InferencePriority,
            _: &CancelToken,
        ) -> Result<Transcript, EngineError> {
            self.batch_calls.lock().unwrap().push(samples.to_vec());
            Ok(transcript("batch", samples.len() as u64))
        }
        fn begin_session(
            self: Rc<Self>,
            _: BiasContext,
            _: InferencePriority,
        ) -> Result<Box<dyn EngineSession>, EngineError> {
            Ok(Box::new(FakeSession {
                end: self.end,
                pushed: 0,
            }))
        }
    }

    impl EngineSession for FakeSession {
        fn push_lead_in(&mut self) -> Result<(), EngineError> {
            Ok(())
        }
        fn push(&mut self, f: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError> {
            self.pushed += f.samples.len() as u64;
            match self.end {
                End::Push(e) if self.pushed > 320 => Err(e()),
                _ => Ok(None),
            }
        }
        fn first_word_start(&self) -> Option<SampleIndex> {
            // The session places its first word once it has seen some audio.
            (self.pushed > 320).then_some(SampleIndex(100))
        }
        fn set_cadence(&mut self, _: StreamCadence) {}
        fn finalize(self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError> {
            match self.end {
                End::Finalize(e) => Err(e()),
                _ => Ok(transcript("stream", fence.fence_sample.0)),
            }
        }
        fn cancel(self: Box<Self>) {}
    }

    fn caps() -> EngineCapabilities {
        EngineCapabilities {
            model_id: "fake".into(),
            model_sha256: String::new(),
            adapter_id: "fake",
            backend: "fake",
            streaming: StreamingMode::CacheAware,
            languages: vec!["en".into()],
            auto_language_detect: false,
            vocabulary: VocabularySupport::None,
            emits_token_confidence: false,
            emits_alternates: false,
            emits_word_timestamps: false,
            supports_cadence_switch: false,
            concurrent_sessions: 1,
            punctuation: PunctuationSupport::Full,
            lead_in_ms: 160,
        }
    }

    /// Runs one take of 1,000 samples in 160-sample pushes (one out of order when asked)
    /// with the fence at 900, and returns the result and every batch call's input.
    fn run(end: End, out_of_order: bool) -> (Result<Transcript, EngineError>, Vec<Vec<f32>>) {
        let calls: Arc<std::sync::Mutex<Vec<Vec<f32>>>> = Arc::default();
        let audio: Vec<f32> = (0..1_000).map(|i| (i as f32 - 500.0) / 32_768.0).collect();
        let batch_calls = calls.clone();
        let loader: Loader = Box::new(move || {
            Ok(Rc::new(Fake {
                end,
                batch_calls: batch_calls.clone(),
                caps: caps(),
            }) as Rc<dyn SpeechEngine>)
        });
        let shared = Arc::new(Shared {
            state: AtomicU8::new(ResidencyState::Parked as u8),
            pressure: AtomicU8::new(PressureLevel::Normal as u8),
            observer: OnceLock::new(),
            preview: AtomicBool::new(false),
            preview_observer: OnceLock::new(),
            first_word_observer: OnceLock::new(),
            exited: std::sync::Mutex::new(None),
        });
        let (tx, rx) = mpsc::sync_channel(64);
        let take = TakeId::new();
        tx.send(EngineCmd::Begin {
            take,
            bias: BiasContext::default(),
            priority: InferencePriority::Dictation,
            trace: 0,
        })
        .unwrap();
        for (i, b) in audio.chunks(160).enumerate() {
            let start = if out_of_order && i == 2 { 999 } else { i * 160 };
            tx.send(EngineCmd::Push {
                take,
                start: SampleIndex(start as u64),
                samples: b.to_vec(),
            })
            .unwrap();
        }
        let (reply, result) = mpsc::sync_channel(1);
        let fence = ReleaseFence {
            key_up_sample: SampleIndex(900),
            fence_sample: SampleIndex(900),
            key_up_host_ns: 0,
            extended_for_speech: false,
        };
        tx.send(EngineCmd::Finalize { take, fence, reply }).unwrap();
        drop(tx);
        Thread::new(loader, Dwell::KeepHot, shared).serve(&rx);
        let r = result.recv().unwrap();
        let c = calls.lock().unwrap().clone();
        (r, c)
    }

    // review 2026-11-28 A6: a live take's first-word start reaches the observer once,
    // during the pushes (the hold), not only at finalization.
    #[test]
    fn first_word_is_reported_once_during_the_hold() {
        let seen: Arc<std::sync::Mutex<Vec<(TakeId, SampleIndex)>>> = Arc::default();
        let loader: Loader = Box::new(move || {
            Ok(Rc::new(Fake {
                end: End::Ok,
                batch_calls: Arc::default(),
                caps: caps(),
            }) as Rc<dyn SpeechEngine>)
        });
        let shared = Arc::new(Shared {
            state: AtomicU8::new(ResidencyState::Parked as u8),
            pressure: AtomicU8::new(PressureLevel::Normal as u8),
            observer: OnceLock::new(),
            preview: AtomicBool::new(false),
            preview_observer: OnceLock::new(),
            first_word_observer: OnceLock::new(),
            exited: std::sync::Mutex::new(None),
        });
        let sink = seen.clone();
        assert!(
            shared
                .first_word_observer
                .set(Box::new(move |t, at| sink.lock().unwrap().push((t, at))))
                .is_ok()
        );
        let (tx, rx) = mpsc::sync_channel(64);
        let take = TakeId::new();
        tx.send(EngineCmd::Begin {
            take,
            bias: BiasContext::default(),
            priority: InferencePriority::Dictation,
            trace: 0,
        })
        .unwrap();
        for i in 0..6u64 {
            tx.send(EngineCmd::Push {
                take,
                start: SampleIndex(i * 160),
                samples: vec![0.0; 160],
            })
            .unwrap();
        }
        drop(tx);
        Thread::new(loader, Dwell::KeepHot, shared).serve(&rx);
        assert_eq!(*seen.lock().unwrap(), [(take, SampleIndex(100))]);
    }

    // Protects 05 §7's scheduler invariants: at most one replay per take, over exactly
    // [0, fence_sample) of the take's own samples, with the reason recorded; failures the
    // table doesn't cover, or a take whose copy isn't contiguous, are never replayed.
    #[test]
    fn fenced_replay_policy() {
        let expect: Vec<f32> = (0..900).map(|i| (i as f32 - 500.0) / 32_768.0).collect();
        let cases: [(&str, End, bool, Option<FallbackReason>, usize); 6] = [
            ("trusted stream", End::Ok, false, None, 0),
            (
                "fence overshoot",
                End::Finalize(|| EngineError::Replay(FallbackReason::FenceOvershoot)),
                false,
                Some(FallbackReason::FenceOvershoot),
                1,
            ),
            (
                "backend error mid-take",
                End::Push(|| EngineError::Inference("ANE went away".into())),
                false,
                Some(FallbackReason::BackendRecovery),
                1,
            ),
            (
                "backend error at finalize",
                End::Finalize(|| EngineError::Inference("timeout".into())),
                false,
                Some(FallbackReason::BackendRecovery),
                1,
            ),
            (
                "cancelled is not replayed",
                End::Finalize(|| EngineError::Cancelled),
                false,
                None,
                0,
            ),
            (
                "no contiguous copy, no replay",
                End::Finalize(|| EngineError::Replay(FallbackReason::FenceOvershoot)),
                true,
                None,
                0,
            ),
        ];
        for (name, end, ooo, reason, replays) in cases {
            let (r, calls) = run(end, ooo);
            assert_eq!(calls.len(), replays, "{name}");
            match (reason, replays) {
                (Some(want), 1) => {
                    let t = r.expect(name);
                    assert_eq!(t.text, "batch", "{name}");
                    assert_eq!(t.fallback_reason, Some(want), "{name}");
                    assert_eq!(calls[0], expect, "{name}: replay input");
                }
                (None, 0) if name == "trusted stream" => {
                    let t = r.expect(name);
                    assert_eq!((t.text.as_str(), t.fallback_reason), ("stream", None));
                }
                _ => assert!(r.is_err(), "{name}"),
            }
        }
    }
}
