//! The daily worker engine (04 §5.2): a [`SpeechEngine`] whose model lives in a resident
//! `parliq-worker` (role `Daily`), so the agent links no optional runtime (AGENTS.md "agent
//! stays light") and still dictates with every model the worker can load (transcribe.cpp
//! GGUF, ONNX Runtime).
//!
//! It plugs into the agent's [`EngineHandle`](parliq_engine::EngineHandle) like the
//! in-process Core ML engine: the residency loader builds one (spawn, handshake, `Prepare`
//! with prewarm), and parking drops it, which ends the worker so its Metal or ORT memory is
//! reclaimed with the process. Takes cross as `TakeBegin` → `TakeSamples` (100 ms batches of
//! canonical `i16`, exact, 02b) → `TakeEnd`; the result is staged and digest-checked like a
//! bench unit's. The engine thread is the only reader: previews are drained without
//! blocking at each push, and a take's result is awaited at `finalize` (the same blocking
//! point as an in-process engine's terminal chunk).
//!
//! **Failure.** A worker that exits or stops answering fails the open takes with
//! [`EngineError::Inference`]; the engine thread then runs its one fenced replay
//! (`transcribe_batch`, 05 §7), and this engine respawns the worker for it. Every take's audio
//! is in the spool before the engine sees it (03), so a failed replay leaves the take to
//! recovery, which offers it and never pastes it (06).

use crate::{LabsError, WorkerControl};
use parliq_core::{AudioFrame, JobId, ReleaseFence, SampleIndex, TakeId, Transcript};
use parliq_engine::{
    BiasContext, CancelToken, EngineCapabilities, EngineError, EngineSession, InferencePriority,
    SpeechEngine, StreamCadence, StreamUpdate,
};
use parliq_ipc::worker::{
    MAX_SAMPLES_FRAMES, ResultAssembler, TakeKind, TimingMode, VerifiedModelInput, WorkerCmd,
    WorkerConfig, WorkerResp, WorkerRole, encode_pcm,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Samples batched into one `TakeSamples` (100 ms): a live take's pushes are ~10 ms blocks.
const SEND_BATCH: usize = 1_600;
/// How long a worker may take to load and prewarm its model.
const LOAD_TIMEOUT: Duration = Duration::from_secs(180);
/// A finalize's time limit: this much plus the take's own duration.
const FINALIZE_BASE: Duration = Duration::from_secs(30);
/// Grace for a parked worker to exit on `Shutdown` before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// What the agent hands the loader: the worker binary and the verified model.
#[derive(Clone, Debug)]
pub struct DailyWorkerSpec {
    pub exe: PathBuf,
    pub model: VerifiedModelInput,
    /// The model's capabilities from its manifest (the agent side reads them for traces).
    pub caps: EngineCapabilities,
    /// Encoder intra-op threads; `None` lets the backend choose.
    pub threads: Option<u16>,
    /// Extra environment for the worker (`PARLIQ_WORKER_LOG`, tests).
    pub env: Vec<(String, String)>,
}

/// One live worker process.
struct Conn {
    ctl: WorkerControl,
    /// The latest preview per open take.
    previews: HashMap<TakeId, StreamUpdate>,
    /// Takes the worker failed while another call was waiting.
    failed: HashMap<TakeId, String>,
}

impl Conn {
    fn spawn(spec: &DailyWorkerSpec) -> Result<Self, EngineError> {
        let t0 = Instant::now();
        let env: Vec<(&str, &str)> = spec
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let mut ctl = WorkerControl::spawn_role(&spec.exe, &env, WorkerRole::Daily, &|_| {})
            .map_err(|e| EngineError::Load(format!("daily worker: {e}")))?;
        if !ctl.capabilities().contains(&spec.model.adapter_id) {
            return Err(EngineError::Load(format!(
                "the worker build has no adapter {} ({:?})",
                spec.model.adapter_id,
                ctl.capabilities()
            )));
        }
        let (load_us, runtime) = ctl
            .prepare(
                JobId::new(),
                spec.model.clone(),
                WorkerConfig {
                    schema_version: 1,
                    timing_mode: TimingMode::Interactive,
                    engine_threads: spec.threads,
                    prewarm: true,
                    // Each take carries its own (`TakeBegin.language`).
                    language: None,
                },
                LOAD_TIMEOUT,
            )
            .map_err(|e| {
                EngineError::Load(format!("daily worker prepare: {e}; {}", ctl.stderr_tail()))
            })?;
        tracing::info!(
            pid = ctl.pid(),
            model = %spec.model.model,
            adapter = spec.model.adapter_id,
            runtime,
            worker_load_ms = load_us as f64 / 1e3,
            spawn_ms = t0.elapsed().as_secs_f64() * 1e3,
            "daily worker ready"
        );
        Ok(Self {
            ctl,
            previews: HashMap::new(),
            failed: HashMap::new(),
        })
    }

    fn gone(&self) -> bool {
        self.ctl.handle().is_gone()
    }

    fn send(&mut self, cmd: &WorkerCmd) -> Result<(), EngineError> {
        self.ctl.send(cmd).map_err(lost)
    }

    /// Files one reply that isn't what the caller waits for.
    fn file(&mut self, r: WorkerResp) {
        match r {
            WorkerResp::TakePreview {
                take,
                stable,
                tentative,
                stable_through,
            } => {
                self.previews.insert(
                    take,
                    StreamUpdate {
                        stable_preview: stable,
                        tentative_preview: tentative,
                        stable_through,
                    },
                );
            }
            WorkerResp::TakeFailed { take, detail, .. } => {
                self.failed.insert(take, detail);
            }
            other => tracing::debug!(?other, "daily worker reply ignored"),
        }
    }

    /// Files every reply already waiting.
    fn drain(&mut self) -> Result<(), EngineError> {
        while let Some(r) = self.ctl.try_recv().map_err(lost)? {
            self.file(r);
        }
        Ok(())
    }

    /// Streams `pcm` from `start` in frames the worker accepts.
    fn samples(&mut self, take: TakeId, start: u64, pcm: &[i16]) -> Result<(), EngineError> {
        let mut at = start;
        for chunk in pcm.chunks(MAX_SAMPLES_FRAMES as usize) {
            let b64 = encode_pcm(chunk).map_err(|e| EngineError::Inference(e.to_string()))?;
            self.send(&WorkerCmd::TakeSamples {
                take,
                start: SampleIndex(at),
                frames: chunk.len() as u32,
                pcm_s16le_base64: b64,
            })?;
            at += chunk.len() as u64;
        }
        Ok(())
    }

    /// Ends `take` at `fence` and waits for its staged result.
    fn end(
        &mut self,
        take: TakeId,
        fence: ReleaseFence,
        audio: u64,
    ) -> Result<Transcript, EngineError> {
        if let Some(detail) = self.failed.remove(&take) {
            return Err(EngineError::Inference(detail));
        }
        self.send(&WorkerCmd::TakeEnd { take, fence })?;
        let limit = FINALIZE_BASE + Duration::from_secs(audio / 16_000);
        let deadline = Instant::now() + limit;
        let mut staging: Option<ResultAssembler> = None;
        let codec = |e: parliq_ipc::worker::CodecError| EngineError::Inference(e.to_string());
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let r = match self.ctl.recv(left) {
                Ok(r) => r,
                Err(LabsError::Timeout(_)) => {
                    // A wedged worker: end it, so the replay starts a fresh one.
                    self.ctl.hard_stop();
                    return Err(EngineError::Inference(format!(
                        "daily worker gave no result within {limit:?}"
                    )));
                }
                Err(e) => return Err(lost(e)),
            };
            match r {
                WorkerResp::TakeResultBegin {
                    take: t,
                    length,
                    digest,
                } if t == take => {
                    staging = Some(ResultAssembler::begin(length, digest).map_err(codec)?)
                }
                WorkerResp::TakeResultChunk {
                    take: t,
                    offset,
                    utf8,
                } if t == take => staging
                    .as_mut()
                    .ok_or_else(|| EngineError::Inference("chunk before begin".into()))?
                    .chunk(offset, &utf8)
                    .map_err(codec)?,
                WorkerResp::TakeResultEnd { take: t } if t == take => {
                    let result = staging
                        .take()
                        .ok_or_else(|| EngineError::Inference("end before begin".into()))?
                        .finish()
                        .map_err(codec)?;
                    self.previews.remove(&take);
                    tracing::debug!(
                        worker_finalize_ms = result.timing.keyup_to_text_us as f64 / 1e3,
                        worker_footprint_mib =
                            result.footprint.current.unwrap_or(0) as f64 / 1_048_576.0,
                        "daily worker result"
                    );
                    return Ok(result.transcript);
                }
                WorkerResp::TakeFailed {
                    take: t, detail, ..
                } if t == take => {
                    self.previews.remove(&take);
                    return Err(EngineError::Inference(detail));
                }
                other => self.file(other),
            }
        }
    }
}

fn lost(e: LabsError) -> EngineError {
    EngineError::Inference(format!("daily worker: {e}"))
}

/// Canonical PCM is `i16 / 32768` (03), so this round trip is exact.
fn to_i16(s: f32) -> i16 {
    (s * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16
}

/// The engine: a worker spawned on load, respawned once when a take finds it gone.
pub struct DailyWorkerEngine {
    spec: DailyWorkerSpec,
    conn: RefCell<Option<Conn>>,
}

impl DailyWorkerEngine {
    /// Spawns the worker and loads (and prewarms) the model in it. Blocks the engine
    /// thread for the load, like an in-process load; takes queue behind it.
    pub fn load(spec: DailyWorkerSpec) -> Result<Self, EngineError> {
        let conn = Conn::spawn(&spec)?;
        Ok(Self {
            spec,
            conn: RefCell::new(Some(conn)),
        })
    }

    /// The worker's PID while it runs (perf traces).
    pub fn pid(&self) -> Option<u32> {
        self.conn.borrow().as_ref().map(|c| c.ctl.pid())
    }

    /// Runs `f` on a live worker, respawning a dead one first.
    fn with<R>(
        &self,
        f: impl FnOnce(&mut Conn) -> Result<R, EngineError>,
    ) -> Result<R, EngineError> {
        let mut slot = self.conn.borrow_mut();
        if slot.as_ref().is_none_or(Conn::gone) {
            if slot.is_some() {
                tracing::warn!("daily worker gone; starting a new one");
            }
            *slot = None;
            *slot = Some(Conn::spawn(&self.spec)?);
        }
        let conn = slot.as_mut().ok_or(EngineError::Disconnected)?;
        let r = f(conn);
        if r.is_err() && conn.gone() {
            *slot = None;
        }
        r
    }

    fn begin(&self, take: TakeId, kind: TakeKind, bias: &BiasContext) -> Result<(), EngineError> {
        self.with(|c| {
            c.send(&WorkerCmd::TakeBegin {
                take,
                kind,
                language: bias.language.clone(),
            })
        })
    }
}

impl SpeechEngine for DailyWorkerEngine {
    fn capabilities(&self) -> &EngineCapabilities {
        &self.spec.caps
    }

    /// The worker prewarmed at `Prepare`.
    fn prewarm(&self) -> Result<(), EngineError> {
        self.with(|_| Ok(()))
    }

    fn transcribe_batch(
        &self,
        samples_16k: &[f32],
        bias: &BiasContext,
        _priority: InferencePriority,
        cancel: &CancelToken,
    ) -> Result<Transcript, EngineError> {
        if cancel.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        let take = TakeId::new();
        let pcm: Vec<i16> = samples_16k.iter().map(|&s| to_i16(s)).collect();
        let end = SampleIndex(pcm.len() as u64);
        // Keep TakeBegin, TakeSamples and TakeEnd inside one `with` call so a dead worker
        // can never respawn between TakeBegin and TakeSamples without re-sending TakeBegin.
        self.with(|c| {
            c.send(&WorkerCmd::TakeBegin {
                take,
                kind: TakeKind::Batch,
                language: bias.language.clone(),
            })?;
            c.samples(take, 0, &pcm)?;
            c.end(
                take,
                ReleaseFence {
                    key_up_sample: end,
                    fence_sample: end,
                    key_up_host_ns: 0,
                    extended_for_speech: false,
                },
                end.0,
            )
        })
    }

    fn begin_session(
        self: Rc<Self>,
        bias: BiasContext,
        priority: InferencePriority,
    ) -> Result<Box<dyn EngineSession>, EngineError> {
        let take = TakeId::new();
        let kind = if priority == InferencePriority::Dictation {
            TakeKind::Dictation
        } else {
            TakeKind::Batch
        };
        self.begin(take, kind, &bias)?;
        Ok(Box::new(DailySession {
            engine: self,
            take,
            pending: Vec::with_capacity(SEND_BATCH * 2),
            sent: 0,
        }))
    }
}

impl Drop for DailyWorkerEngine {
    /// Park: the worker exits and its model memory goes with the process. Reaping can take
    /// up to the grace, so it happens off the engine thread. (A worker found dead is reaped
    /// by `WorkerControl`'s own drop, which kills and waits.)
    fn drop(&mut self) {
        let Some(Conn { ctl, .. }) = self.conn.get_mut().take() else {
            return;
        };
        let pid = ctl.pid();
        let reap = move || {
            let status = ctl.shutdown(EXIT_GRACE);
            tracing::info!(pid, ?status, "daily worker ended (parked)");
        };
        if let Err(e) = std::thread::Builder::new()
            .name("parliq-daily-reap".into())
            .spawn(reap)
        {
            tracing::warn!(error = %e, "no reaper thread; the worker is killed at once");
        }
    }
}

struct DailySession {
    engine: Rc<DailyWorkerEngine>,
    /// The worker's id for this take (fresh per session: a replay is another take).
    take: TakeId,
    pending: Vec<i16>,
    /// Samples already sent.
    sent: u64,
}

impl DailySession {
    fn flush(&mut self) -> Result<(), EngineError> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let (take, start) = (self.take, self.sent);
        let pcm = std::mem::take(&mut self.pending);
        // A worker that died mid-take is not respawned here: the take fails, and the engine
        // thread's replay starts a fresh worker with the whole take.
        let mut slot = self.engine.conn.borrow_mut();
        let conn = slot
            .as_mut()
            .filter(|c| !c.gone())
            .ok_or_else(|| EngineError::Inference("daily worker exited mid-take".into()))?;
        conn.samples(take, start, &pcm)?;
        if let Some(detail) = conn.failed.remove(&take) {
            return Err(EngineError::Inference(detail));
        }
        conn.drain()?;
        self.sent += pcm.len() as u64;
        self.pending = pcm;
        self.pending.clear();
        Ok(())
    }
}

impl EngineSession for DailySession {
    /// The worker's session generates the manifest's lead-in itself (02b `TakeBegin`).
    fn push_lead_in(&mut self) -> Result<(), EngineError> {
        Ok(())
    }

    fn push(&mut self, frames: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError> {
        let expected = self.sent + self.pending.len() as u64;
        if frames.start.0 != expected {
            return Err(EngineError::OutOfOrder {
                expected,
                got: frames.start.0,
            });
        }
        self.pending
            .extend(frames.samples.iter().map(|&s| to_i16(s)));
        if self.pending.len() >= SEND_BATCH {
            self.flush()?;
        }
        Ok(None)
    }

    fn first_word_start(&self) -> Option<SampleIndex> {
        None
    }

    fn preview(&self) -> Option<StreamUpdate> {
        let mut slot = self.engine.conn.borrow_mut();
        let conn = slot.as_mut()?;
        let _ = conn.drain();
        conn.previews.get(&self.take).cloned()
    }

    fn set_cadence(&mut self, _cadence: StreamCadence) {}

    fn finalize(mut self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError> {
        self.flush()?;
        let (take, audio) = (self.take, self.sent);
        let mut slot = self.engine.conn.borrow_mut();
        let conn = slot
            .as_mut()
            .filter(|c| !c.gone())
            .ok_or_else(|| EngineError::Inference("daily worker exited mid-take".into()))?;
        let r = conn.end(take, fence, audio);
        if r.is_err() && conn.gone() {
            *slot = None;
        }
        r
    }

    fn cancel(self: Box<Self>) {
        if let Some(c) = self.engine.conn.borrow_mut().as_mut() {
            let _ = c.send(&WorkerCmd::TakeCancel { take: self.take });
            c.previews.remove(&self.take);
            c.failed.remove(&self.take);
        }
    }
}
