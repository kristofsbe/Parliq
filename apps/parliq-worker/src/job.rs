//! The job thread: Prepare loads one engine, then units stream through it one at a time
//! (`Start` → credit-controlled `Samples` → `EndInput` → hashed result). In the daily role
//! (04 §5.2) live takes stream through it instead (`TakeBegin` → `TakeSamples` → `TakeEnd`
//! → hashed result), with display-only previews on the way; several takes may be open at
//! once (a recovery take paused for live dictation), each with its own session.

use crate::Inbox;
use crate::control::{Control, Out, Stop};
use crate::os;
use parliq_core::{AudioFrame, JobId, ReleaseFence, SampleIndex, TakeId};
use parliq_engine::{
    BiasContext, EngineError, EngineSession, InferencePriority, PREVIEW_INTERVAL, SpeechEngine,
};
use parliq_ipc::worker::{
    MAX_SAMPLES_FRAMES, PcmDigest, RESULT_SCHEMA, TakeKind, TimingMode, UnitTiming,
    VerifiedModelInput, WorkInput, WorkUnit, WorkerCmd, WorkerConfig, WorkerError, WorkerResp,
    WorkerResult, WorkerRole, decode_pcm, result_frames, take_result_frames,
};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Frames of credit outstanding per unit (≈ 8 s of audio): bounds what the client may
/// have in flight, so a paused or slow worker never buffers a whole take.
const CREDIT_WINDOW: u32 = 4 * MAX_SAMPLES_FRAMES;

struct Prepared {
    job: JobId,
    engine: Rc<dyn SpeechEngine>,
    qos: &'static str,
    /// `WorkerConfig.language`: every unit's hint (daily takes carry their own).
    language: Option<String>,
}

struct Active {
    unit: WorkUnit,
    input: WorkInput,
    session: Box<dyn EngineSession>,
    cursor: u64,
    /// Frames granted and not yet received.
    credit: u64,
    digest: PcmDigest,
    compute: Duration,
    pcm: Vec<f32>,
}

/// One open daily take.
struct Take {
    session: Box<dyn EngineSession>,
    cursor: u64,
    compute: Duration,
    pcm: Vec<f32>,
    preview_at: Option<Instant>,
    /// The last preview sent, so an unchanged one isn't sent again.
    preview: (String, String),
}

pub struct Worker {
    control: Arc<Control>,
    out: Out,
    role: WorkerRole,
    job: Option<Prepared>,
    active: Option<Active>,
    takes: HashMap<TakeId, Take>,
}

struct Fail(WorkerError, String);

impl From<EngineError> for Fail {
    fn from(e: EngineError) -> Self {
        let code = match e {
            EngineError::Cancelled => WorkerError::Cancelled,
            EngineError::OutOfOrder { .. } => WorkerError::InvalidInput,
            EngineError::Load(_) => WorkerError::ModelLoad,
            EngineError::Unavailable(_) => WorkerError::Resource,
            _ => WorkerError::Runtime,
        };
        Fail(code, e.to_string())
    }
}

fn protocol(detail: impl Into<String>) -> Fail {
    Fail(WorkerError::Protocol, detail.into())
}

fn same_unit(a: &WorkUnit, b: &WorkUnit) -> bool {
    a.job == b.job
        && a.snapshot_ordinal == b.snapshot_ordinal
        && a.pass == b.pass
        && a.generation == b.generation
        && a.lease == b.lease
}

impl Worker {
    pub fn new(control: Arc<Control>, out: Out, role: WorkerRole) -> Self {
        Self {
            control,
            out,
            role,
            job: None,
            active: None,
            takes: HashMap::new(),
        }
    }

    pub fn run(mut self, rx: &Receiver<Inbox>, idle: Duration) {
        loop {
            let msg = match rx.recv_timeout(idle) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    tracing::info!("idle for {idle:?}; exiting");
                    self.out.send(&WorkerResp::Exiting);
                    return;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let cmd = match msg {
                Inbox::Cmd(c) => c,
                Inbox::Closed(why) => {
                    tracing::info!("{why}; exiting");
                    return;
                }
            };
            match cmd {
                WorkerCmd::Shutdown => {
                    self.out.send(&WorkerResp::Exiting);
                    return;
                }
                // Applied by the reader; nothing queued to do (a resume only wakes the
                // job thread, which waits inside `checkpoint`).
                WorkerCmd::Pause { .. } | WorkerCmd::Resume { .. } => continue,
                WorkerCmd::Cancel { job, generation } => {
                    if self.control.take_cancel().is_some() {
                        self.active = None;
                        self.control.set_through(None);
                        self.out.send(&WorkerResp::Cancelled { job, generation });
                    }
                    continue;
                }
                WorkerCmd::ResultCommitted { unit } => {
                    tracing::debug!(ordinal = unit.snapshot_ordinal, "result committed");
                    continue;
                }
                _ => {}
            }
            match self.control.checkpoint(&self.out) {
                Ok(()) => {}
                Err(Stop::Closed) => return,
                Err(Stop::Cancelled) => {
                    // Acknowledged when the queued Cancel arrives; drop the unit now.
                    self.active = None;
                    self.control.idle(&self.out);
                    continue;
                }
            }
            let cmd_job = match &cmd {
                WorkerCmd::Prepare { job, .. } => Some(*job),
                WorkerCmd::Start { unit, .. }
                | WorkerCmd::Samples { unit, .. }
                | WorkerCmd::EndInput { unit, .. } => Some(unit.job),
                _ => None,
            };
            if let Err(Fail(code, detail)) = self.handle(cmd) {
                tracing::warn!(?code, "{detail}");
                let unit = self.active.take().map(|a| a.unit);
                self.control.set_through(None);
                if let Some(job) = self
                    .job
                    .as_ref()
                    .map(|j| j.job)
                    .or(unit.map(|u| u.job))
                    .or(cmd_job)
                {
                    self.out.send(&WorkerResp::Failed {
                        job,
                        unit,
                        code,
                        detail,
                    });
                }
            }
            self.control.idle(&self.out);
        }
    }

    fn handle(&mut self, cmd: WorkerCmd) -> Result<(), Fail> {
        match cmd {
            WorkerCmd::Prepare { job, model, config } => self.prepare(job, &model, &config),
            WorkerCmd::Start { unit, input } => self.start(unit, input),
            WorkerCmd::Samples {
                unit,
                start,
                frames,
                pcm_s16le_base64,
            } => self.samples(&unit, start, frames, &pcm_s16le_base64),
            WorkerCmd::EndInput { unit, fence } => self.end_input(&unit, fence),
            WorkerCmd::TextInputChunk { .. } | WorkerCmd::EndTextInput { .. } => Err(Fail(
                WorkerError::Unsupported,
                "cleanup A/B input is not built yet".into(),
            )),
            WorkerCmd::TakeBegin { .. }
            | WorkerCmd::TakeSamples { .. }
            | WorkerCmd::TakeEnd { .. }
            | WorkerCmd::TakeCancel { .. } => {
                if self.role != WorkerRole::Daily {
                    return Err(protocol("take commands need the daily role"));
                }
                self.take_cmd(cmd);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Daily role: one take command. A failure ends only that take (`TakeFailed`).
    fn take_cmd(&mut self, cmd: WorkerCmd) {
        let (take, result) = match cmd {
            WorkerCmd::TakeBegin {
                take,
                kind,
                language,
            } => (take, self.take_begin(take, kind, language)),
            WorkerCmd::TakeSamples {
                take,
                start,
                frames,
                pcm_s16le_base64,
            } => (
                take,
                self.take_samples(take, start, frames, &pcm_s16le_base64),
            ),
            WorkerCmd::TakeEnd { take, fence } => (take, self.take_end(take, fence)),
            WorkerCmd::TakeCancel { take } => {
                if let Some(t) = self.takes.remove(&take) {
                    t.session.cancel();
                }
                return;
            }
            _ => return,
        };
        if let Err(Fail(code, detail)) = result {
            tracing::warn!(?code, %take, "take failed: {detail}");
            if let Some(t) = self.takes.remove(&take) {
                t.session.cancel();
            }
            self.out
                .send(&WorkerResp::TakeFailed { take, code, detail });
        }
    }

    fn take_begin(
        &mut self,
        take: TakeId,
        kind: TakeKind,
        language: Option<String>,
    ) -> Result<(), Fail> {
        let job = self
            .job
            .as_ref()
            .ok_or_else(|| protocol("TakeBegin before Prepare"))?;
        if self.takes.contains_key(&take) {
            return Err(protocol("TakeBegin for an open take"));
        }
        let priority = match kind {
            TakeKind::Dictation => InferencePriority::Dictation,
            TakeKind::Batch => InferencePriority::BatchFile,
        };
        let t0 = Instant::now();
        let bias = BiasContext {
            language,
            ..BiasContext::default()
        };
        let mut session = job.engine.clone().begin_session(bias, priority)?;
        session.push_lead_in()?;
        self.takes.insert(
            take,
            Take {
                session,
                cursor: 0,
                compute: t0.elapsed(),
                pcm: Vec::with_capacity(MAX_SAMPLES_FRAMES as usize),
                preview_at: None,
                preview: Default::default(),
            },
        );
        Ok(())
    }

    fn take_samples(
        &mut self,
        take: TakeId,
        start: SampleIndex,
        frames: u32,
        b64: &str,
    ) -> Result<(), Fail> {
        // A take failed or cancelled with frames still in flight: drop them quietly.
        let Some(t) = self.takes.get_mut(&take) else {
            return Ok(());
        };
        if start.0 != t.cursor {
            return Err(Fail(
                WorkerError::InvalidInput,
                format!("TakeSamples at {}, cursor is {}", start.0, t.cursor),
            ));
        }
        let pcm =
            decode_pcm(b64, frames).map_err(|e| Fail(WorkerError::InvalidInput, e.to_string()))?;
        t.pcm.clear();
        t.pcm.extend(pcm.iter().map(|&s| f32::from(s) / 32768.0));
        let t0 = Instant::now();
        t.session.push(AudioFrame {
            start,
            samples: &t.pcm,
        })?;
        t.compute += t0.elapsed();
        t.cursor += u64::from(frames);
        // Display-only preview (05 §6.2): a read of the session, at most every 160 ms.
        let now = Instant::now();
        if t.preview_at.is_none_or(|at| now >= at + PREVIEW_INTERVAL) {
            t.preview_at = Some(now);
            if let Some(u) = t.session.preview()
                && (u.stable_preview != t.preview.0 || u.tentative_preview != t.preview.1)
            {
                t.preview = (u.stable_preview.clone(), u.tentative_preview.clone());
                self.out.send(&WorkerResp::TakePreview {
                    take,
                    stable: u.stable_preview,
                    tentative: u.tentative_preview,
                    stable_through: u.stable_through,
                });
            }
        }
        Ok(())
    }

    fn take_end(&mut self, take: TakeId, fence: ReleaseFence) -> Result<(), Fail> {
        let t = self
            .takes
            .remove(&take)
            .ok_or_else(|| Fail(WorkerError::InvalidInput, "TakeEnd for no open take".into()))?;
        let qos = self.job.as_ref().map_or("", |j| j.qos);
        let t0 = Instant::now();
        let transcript = t.session.finalize(fence)?;
        let finalize = t0.elapsed();
        let compute = t.compute + finalize;
        let audio_s = t.cursor as f64 / f64::from(parliq_core::CANONICAL_RATE_HZ);
        let result = WorkerResult {
            schema_version: RESULT_SCHEMA,
            transcript,
            timing: UnitTiming {
                audio_samples: t.cursor,
                compute_us: compute.as_micros() as u64,
                keyup_to_text_us: finalize.as_micros() as u64,
                rtf: if audio_s > 0.0 {
                    compute.as_secs_f64() / audio_s
                } else {
                    0.0
                },
            },
            footprint: os::footprint(),
            effective_qos: qos.to_owned(),
        };
        for f in take_result_frames(take, &result)
            .map_err(|e| Fail(WorkerError::Resource, e.to_string()))?
        {
            self.out.send(&f);
        }
        Ok(())
    }

    fn prepare(
        &mut self,
        job: JobId,
        model: &VerifiedModelInput,
        config: &WorkerConfig,
    ) -> Result<(), Fail> {
        if self.job.is_some() {
            return Err(protocol("one job per worker process"));
        }
        self.control.set_job(job);
        let manifest: serde_json::Value = std::fs::read_to_string(model.root.join("manifest.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .ok_or_else(|| Fail(WorkerError::ModelLoad, "model root has no manifest".into()))?;
        let pinned = manifest["root_sha256"].as_str() == Some(&model.root_sha256.to_string())
            && manifest["adapter_id"].as_str() == Some(model.adapter_id.as_str());
        if !pinned {
            return Err(Fail(
                WorkerError::ModelLoad,
                "model root does not match the verified input".into(),
            ));
        }
        let qos = os::set_job_qos(config.timing_mode == TimingMode::Interactive);
        let t0 = Instant::now();
        let engine = parliq_backends::load(
            &model.adapter_id,
            &model.root,
            &parliq_backends::BackendOptions {
                engine_threads: config.engine_threads.map(usize::from),
            },
        )?;
        if config.prewarm {
            engine.prewarm()?;
        }
        let load_us = t0.elapsed().as_micros() as u64;
        tracing::info!(adapter = model.adapter_id, load_us, qos, "prepared");
        self.job = Some(Prepared {
            job,
            engine,
            qos,
            language: config.language.clone().filter(|l| !l.is_empty()),
        });
        self.out.send(&WorkerResp::Prepared {
            job,
            load_us,
            runtime: parliq_backends::runtime_info(&model.adapter_id),
        });
        Ok(())
    }

    fn start(&mut self, unit: WorkUnit, input: WorkInput) -> Result<(), Fail> {
        let job = self
            .job
            .as_ref()
            .filter(|j| j.job == unit.job)
            .ok_or_else(|| protocol("Start before Prepare"))?;
        if self.active.is_some() {
            return Err(protocol("Start while a unit is active"));
        }
        let t0 = Instant::now();
        let bias = BiasContext {
            language: job.language.clone(),
            ..BiasContext::default()
        };
        let mut session = job
            .engine
            .clone()
            .begin_session(bias, InferencePriority::LabsBench)?;
        session.push_lead_in()?;
        let audio_samples = input.audio_samples;
        self.active = Some(Active {
            unit,
            input,
            session,
            cursor: 0,
            credit: u64::from(CREDIT_WINDOW),
            digest: PcmDigest::default(),
            compute: t0.elapsed(),
            pcm: Vec::with_capacity(MAX_SAMPLES_FRAMES as usize),
        });
        self.control.set_through(Some(SampleIndex(0)));
        self.out.send(&WorkerResp::Credit {
            unit,
            frames: CREDIT_WINDOW.min(u32::try_from(audio_samples).unwrap_or(u32::MAX)),
        });
        Ok(())
    }

    fn active_for(&mut self, unit: &WorkUnit) -> Result<Option<&mut Active>, Fail> {
        match &mut self.active {
            Some(a) if same_unit(&a.unit, unit) => Ok(Some(a)),
            Some(_) => Err(protocol("frame for a stale or unknown unit")),
            // A unit cancelled or failed with frames still in flight: drop them quietly.
            None => Ok(None),
        }
    }

    fn samples(
        &mut self,
        unit: &WorkUnit,
        start: SampleIndex,
        frames: u32,
        b64: &str,
    ) -> Result<(), Fail> {
        let out = self.out.clone();
        let Some(a) = self.active_for(unit)? else {
            return Ok(());
        };
        if start.0 != a.cursor {
            return Err(Fail(
                WorkerError::InvalidInput,
                format!("Samples at {}, cursor is {}", start.0, a.cursor),
            ));
        }
        if u64::from(frames) > a.credit {
            return Err(protocol(format!(
                "{frames} frames exceed the {} granted",
                a.credit
            )));
        }
        let pcm =
            decode_pcm(b64, frames).map_err(|e| Fail(WorkerError::InvalidInput, e.to_string()))?;
        a.digest.update(&pcm);
        a.pcm.clear();
        a.pcm.extend(pcm.iter().map(|&s| f32::from(s) / 32768.0));
        let t0 = Instant::now();
        a.session.push(AudioFrame {
            start,
            samples: &a.pcm,
        })?;
        a.compute += t0.elapsed();
        a.cursor += u64::from(frames);
        a.credit -= u64::from(frames);
        let left = a.input.audio_samples.saturating_sub(a.cursor + a.credit);
        let grant = u64::from(frames).min(left) as u32;
        a.credit += u64::from(grant);
        let unit = a.unit;
        let through = SampleIndex(a.cursor);
        self.control.set_through(Some(through));
        out.send(&WorkerResp::Progress { unit, through });
        if grant > 0 {
            out.send(&WorkerResp::Credit {
                unit,
                frames: grant,
            });
        }
        Ok(())
    }

    fn end_input(&mut self, unit: &WorkUnit, fence: ReleaseFence) -> Result<(), Fail> {
        if self.active_for(unit)?.is_none() {
            return Ok(());
        }
        let Some(a) = self.active.take() else {
            return Ok(());
        };
        let qos = self.job.as_ref().map_or("", |j| j.qos);
        if fence.fence_sample.0 != a.cursor || a.cursor != a.input.audio_samples {
            return Err(Fail(
                WorkerError::InvalidInput,
                format!(
                    "fence {} / admitted {} / declared {}",
                    fence.fence_sample.0, a.cursor, a.input.audio_samples
                ),
            ));
        }
        if a.digest.finish() != a.input.audio_sha256 {
            return Err(Fail(
                WorkerError::InvalidInput,
                "audio digest mismatch".into(),
            ));
        }
        let t0 = Instant::now();
        let transcript = a.session.finalize(fence)?;
        let finalize = t0.elapsed();
        let compute = a.compute + finalize;
        let audio_s = a.cursor as f64 / f64::from(parliq_core::CANONICAL_RATE_HZ);
        let result = WorkerResult {
            schema_version: RESULT_SCHEMA,
            transcript,
            timing: UnitTiming {
                audio_samples: a.cursor,
                compute_us: compute.as_micros() as u64,
                keyup_to_text_us: finalize.as_micros() as u64,
                rtf: if audio_s > 0.0 {
                    compute.as_secs_f64() / audio_s
                } else {
                    0.0
                },
            },
            footprint: os::footprint(),
            effective_qos: qos.to_owned(),
        };
        self.control.set_through(None);
        for f in result_frames(a.unit, &result)
            .map_err(|e| Fail(WorkerError::Resource, e.to_string()))?
        {
            self.out.send(&f);
        }
        Ok(())
    }
}
