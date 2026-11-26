//! The engine thread and its command handle (04 §2.2 engine-thread confinement).
//!
//! Native inference objects are created, used and dropped on one thread. Other threads post
//! owned commands over a bounded queue; takes are served in FIFO order.

use crate::{BiasContext, EngineError, InferencePriority, SpeechEngine};
use parliq_core::{AudioFrame, ReleaseFence, SampleIndex, TakeId, Transcript};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, SyncSender};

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
}

/// Receives the final transcript of one take.
pub struct FinalizeReply(Receiver<Result<Transcript, EngineError>>);

impl FinalizeReply {
    /// Blocks the calling thread (never the release path's tap or HAL threads).
    pub fn wait(self) -> Result<Transcript, EngineError> {
        self.0.recv().map_err(|_| EngineError::Disconnected)?
    }
}

/// `Send + Clone` handle to the engine thread.
#[derive(Clone)]
pub struct EngineHandle {
    tx: SyncSender<EngineCmd>,
}

impl EngineHandle {
    /// Spawns the engine thread and builds the engine on it. Returns at once: commands
    /// queue while the model loads (a first press during start-up is transcribed when the
    /// load finishes), and a failed load answers every `finalize` with the load error.
    /// `queue` must hold the pushes of a take made during the load.
    pub fn spawn<F>(factory: F, queue: usize) -> Result<Self, EngineError>
    where
        F: FnOnce() -> Result<Rc<dyn SpeechEngine>, EngineError> + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel::<EngineCmd>(queue);
        std::thread::Builder::new()
            .name("parliq-engine".into())
            .spawn(move || match factory() {
                Ok(engine) => serve(&engine, &rx),
                Err(e) => {
                    tracing::error!(error = %e, "engine failed to load");
                    let msg = e.to_string();
                    while let Ok(cmd) = rx.recv() {
                        if let EngineCmd::Finalize { reply, .. } = cmd {
                            let _ = reply.send(Err(EngineError::Load(msg.clone())));
                        }
                    }
                }
            })
            .map_err(|e| EngineError::Load(format!("engine thread: {e}")))?;
        Ok(Self { tx })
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

    pub fn cancel(&self, take: TakeId) -> Result<(), EngineError> {
        self.post(EngineCmd::Cancel { take })
    }
}

struct Live {
    session: Box<dyn crate::EngineSession>,
    /// The first push error; reported by `finalize`.
    failed: Option<EngineError>,
}

fn serve(engine: &Rc<dyn SpeechEngine>, rx: &Receiver<EngineCmd>) {
    let mut live: HashMap<TakeId, Live> = HashMap::new();
    let mut begin_errors: HashMap<TakeId, EngineError> = HashMap::new();
    while let Ok(cmd) = rx.recv() {
        match cmd {
            EngineCmd::Prewarm => {
                if let Err(e) = engine.prewarm() {
                    tracing::warn!(error = %e, "engine prewarm failed");
                }
            }
            EngineCmd::Begin {
                take,
                bias,
                priority,
            } => {
                let started = engine
                    .clone()
                    .begin_session(bias, priority)
                    .and_then(|mut s| {
                        s.push_lead_in()?;
                        Ok(s)
                    });
                match started {
                    Ok(session) => {
                        live.insert(
                            take,
                            Live {
                                session,
                                failed: None,
                            },
                        );
                    }
                    Err(e) => {
                        begin_errors.insert(take, e);
                    }
                }
            }
            EngineCmd::Push {
                take,
                start,
                samples,
            } => {
                if let Some(l) = live.get_mut(&take)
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
                let result = match (live.remove(&take), begin_errors.remove(&take)) {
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
                let _ = reply.send(result);
            }
            EngineCmd::Cancel { take } => {
                if let Some(l) = live.remove(&take) {
                    l.session.cancel();
                }
                begin_errors.remove(&take);
            }
        }
    }
}
