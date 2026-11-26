//! The job thread: Prepare loads one engine, then units stream through it one at a time
//! (`Start` → credit-controlled `Samples` → `EndInput` → hashed result).

use crate::Inbox;
use crate::control::{Control, Out, Stop};
use crate::os;
use parliq_core::{AudioFrame, JobId, ReleaseFence, SampleIndex};
use parliq_engine::{BiasContext, EngineError, EngineSession, InferencePriority, SpeechEngine};
use parliq_ipc::worker::{
    MAX_SAMPLES_FRAMES, PcmDigest, RESULT_SCHEMA, TimingMode, UnitTiming, VerifiedModelInput,
    WorkInput, WorkUnit, WorkerCmd, WorkerConfig, WorkerError, WorkerResp, WorkerResult,
    decode_pcm, result_frames,
};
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

pub struct Worker {
    control: Arc<Control>,
    out: Out,
    job: Option<Prepared>,
    active: Option<Active>,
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
    pub fn new(control: Arc<Control>, out: Out) -> Self {
        Self {
            control,
            out,
            job: None,
            active: None,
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
            if let Err(Fail(code, detail)) = self.handle(cmd) {
                tracing::warn!(?code, "{detail}");
                let unit = self.active.take().map(|a| a.unit);
                self.control.set_through(None);
                if let Some(job) = self.job.as_ref().map(|j| j.job).or(unit.map(|u| u.job)) {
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
            _ => Ok(()),
        }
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
        self.job = Some(Prepared { job, engine, qos });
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
        let mut session = job
            .engine
            .clone()
            .begin_session(BiasContext::default(), InferencePriority::LabsBench)?;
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
