//! The engine thread and its command handle (04 §2.2 engine-thread confinement).
//!
//! Native inference objects are created, used and dropped on one thread. Other threads post
//! owned commands over a bounded queue; takes are served in FIFO order.
//!
//! The thread also owns residency (04 §7.1): a resident engine starts `Parked` with no
//! weights, loads when a take begins (commands queue behind the load, so a press from
//! `Parked` loses nothing), and drops the model when the dwell runs out or memory pressure
//! says so. The state is published lock-free for the HUD and traces.

use crate::residency::{Dwell, Residency, ResidencyAction, ResidencyEvent};
use crate::{BiasContext, EngineError, InferencePriority, SpeechEngine};
use parliq_core::{
    AudioFrame, PressureLevel, ReleaseFence, ResidencyState, SampleIndex, TakeId, Transcript,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU8, Ordering};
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
    /// Re-reads the published pressure level.
    Wake,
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

pub struct ResidentOptions {
    /// Must hold the pushes of a take made during a load.
    pub queue: usize,
    pub dwell: Dwell,
    /// Runs first on the engine thread (the platform's QoS class, 04 §7.3).
    pub thread_init: Option<Box<dyn FnOnce() + Send>>,
    /// Runs on the engine thread after a park drops the model: hand freed pages back to the
    /// OS (04 §7.1 "zero scratch ratcheting"). Never on the release path.
    pub after_unload: Option<Box<dyn Fn() + Send>>,
}

/// What the engine thread publishes to other threads.
struct Shared {
    state: AtomicU8,
    pressure: AtomicU8,
    observer: OnceLock<ResidencyObserver>,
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
                after_unload: None,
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
        let shared = Arc::new(Shared {
            state: AtomicU8::new(ResidencyState::Parked as u8),
            pressure: AtomicU8::new(PressureLevel::Normal as u8),
            observer: OnceLock::new(),
        });
        let thread_shared = shared.clone();
        let ResidentOptions {
            dwell,
            thread_init,
            after_unload,
            ..
        } = options;
        std::thread::Builder::new()
            .name("parliq-engine".into())
            .spawn(move || {
                if let Some(init) = thread_init {
                    init();
                }
                let mut thread = Thread::new(loader, dwell, thread_shared);
                thread.after_unload = after_unload;
                thread.serve(&rx);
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

    pub fn begin(
        &self,
        take: TakeId,
        bias: BiasContext,
        priority: InferencePriority,
    ) -> Result<(), EngineError> {
        self.post(EngineCmd::Begin {
            take,
            bias,
            priority,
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

struct Live {
    session: Box<dyn crate::EngineSession>,
    /// The first push error; reported by `finalize`.
    failed: Option<EngineError>,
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
    after_unload: Option<Box<dyn Fn() + Send>>,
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
            after_unload: None,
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
                if let Some(relieve) = &self.after_unload {
                    relieve();
                }
                tracing::info!(?event, "engine parked: model dropped");
            }
            Some(ResidencyAction::Deferred) | None => {}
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
            EngineCmd::Wake => {}
            EngineCmd::Begin {
                take,
                bias,
                priority,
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
                let started = engine.begin_session(bias, priority).and_then(|mut s| {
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
                if let Some(l) = self.live.get_mut(&take)
                    && l.failed.is_none()
                    && let Err(e) = l.session.push(AudioFrame {
                        start,
                        samples: &samples,
                    })
                {
                    l.failed = Some(e);
                }
            }
            EngineCmd::Finalize { take, fence, reply } => {
                let result = match (self.live.remove(&take), self.begin_errors.remove(&take)) {
                    (Some(l), _) => match l.failed {
                        Some(e) => {
                            l.session.cancel();
                            Err(e)
                        }
                        None => l.session.finalize(fence),
                    },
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
