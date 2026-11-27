//! The M7/M8 daily path, headless, on fixtures (04 §5, 14 M8): a fixture-playing 48 kHz
//! [`MicDriver`] → `parliq-audio`'s capture owner (pre-roll, resampler, PCM16, speech gate,
//! release fence) → `parliq-engine`'s engine thread running the `parliq-ort` engine on the
//! CPU or CUDA EP → `parliq-clean` with the agent's default settings → the
//! `parliq-deliver` attempt reducer against an in-memory target and clipboard.
//!
//! Nothing here registers a hotkey, opens a real device or posts input: key edges are
//! harness commands and "delivery" lands in a `String`, so it runs on a desktop someone is
//! using. Native posting is `parliq-linux`'s (M8). Timings are on one monotonic clock.

use anyhow::{Context, Result, anyhow, bail};
use parliq_audio::capture::{CaptureCmd, CaptureConfig, CaptureHandle, CaptureOutput, StartReport};
use parliq_audio::mel::MelConfig;
use parliq_audio::resample::Resampler;
use parliq_clean::{
    CleanConfig, CleanInput, CleanProfile, Rules, Scratch, StageSet, Style, Target, clean,
};
use parliq_core::settings::CleanupSettings;
use parliq_core::{
    DeliveryAttemptId, GestureId, OnsetEvidence, PasteRoute, ReleaseFence, SampleIndex, TakeId,
    Transcript,
};
use parliq_deliver::{
    Attempt, DeliveryEvidence, DeliveryReceipt, Observation, Step, Verdict, outcome,
    preflight::{self, BaselineCheck, FocusCheck, Preflight},
};
use parliq_engine::{
    BiasContext, Dwell, EngineHandle, FinalizeReply, InferencePriority, Loader, ResidentOptions,
    SpeechEngine,
};
use parliq_ort::{OrtNemotronEngine, OrtOptions};
use parliq_platform::{
    ClipboardGeneration, DeviceGeometry, DriverFormat, FrozenCapture, MicDriver, OwnedBoard,
    RawBlockMeta, RawBlockSinkHandle, SourceEpoch, SourceError,
};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Monotonic host nanoseconds: the key-event and audio clock of this harness.
pub fn clock() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    // Offset so host times are never near zero.
    1_000_000_000 + BASE.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicked harness thread already failed the run; the data is still usable.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------
// The fixture mic

/// PipeWire's usual rate; the capture owner resamples to 16 kHz as it does live.
const RATE: u32 = 48_000;
/// 10 ms blocks.
const BLOCK: u32 = 480;

/// What the fixture mic plays: quiet room noise, and queued speech when there is some.
#[derive(Default)]
pub struct Tape {
    speech: Mutex<VecDeque<f32>>,
    /// Host ns at which the last queued speech sample was delivered; 0 while speech is
    /// pending (or none was ever queued).
    drained_ns: AtomicU64,
}

impl Tape {
    /// Queues 48 kHz speech to start at the next block.
    pub fn play(&self, samples_48k: &[f32]) {
        let mut q = lock(&self.speech);
        self.drained_ns.store(0, Ordering::SeqCst);
        q.extend(samples_48k.iter().copied());
    }

    /// When the queued speech finished playing.
    pub fn drained(&self) -> Option<u64> {
        Some(self.drained_ns.load(Ordering::SeqCst)).filter(|&t| t != 0)
    }
}

/// Deterministic room noise, band RMS well under the speech gate's floor.
fn room(i: u64) -> f32 {
    let h = (i as u32).wrapping_mul(2_654_435_761) >> 8;
    0.000_4 * ((h & 0xFFFF) as f32 / 65_536.0 - 0.5)
}

/// A 48 kHz mono device that plays a [`Tape`] in real time, 10 ms per block.
pub struct FixtureMic {
    sink: Arc<Mutex<Option<RawBlockSinkHandle>>>,
    run: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    epoch: u64,
    tape: Arc<Tape>,
}

impl FixtureMic {
    pub fn new(tape: Arc<Tape>) -> Self {
        Self {
            sink: Arc::default(),
            run: Arc::default(),
            worker: None,
            epoch: 0,
            tape,
        }
    }
}

impl MicDriver for FixtureMic {
    fn probe(&self, _: &FrozenCapture) -> Result<DeviceGeometry, SourceError> {
        Ok(DeviceGeometry {
            name: "fixture".into(),
            rate_hz: f64::from(RATE),
            channels: 1,
            slice_frames: BLOCK,
            bluetooth: false,
        })
    }

    fn prepare(
        &mut self,
        _: &FrozenCapture,
        sink: RawBlockSinkHandle,
    ) -> Result<(SourceEpoch, DriverFormat), SourceError> {
        *lock(&self.sink) = Some(sink);
        Ok((
            SourceEpoch(0),
            DriverFormat {
                native_rate_hz: f64::from(RATE),
                native_channels: 1,
            },
        ))
    }

    fn start(&mut self) -> Result<SourceEpoch, SourceError> {
        self.run.store(true, Ordering::SeqCst);
        let (sink, run, tape) = (self.sink.clone(), self.run.clone(), self.tape.clone());
        self.worker = Some(thread::spawn(move || {
            // A realistic cold open: the first block ~20 ms after start.
            thread::sleep(Duration::from_millis(20));
            let t0 = clock();
            let block_ns = |n: u64| n * u64::from(BLOCK) * 1_000_000_000 / u64::from(RATE);
            let mut buf = vec![0.0f32; BLOCK as usize];
            let mut n = 0u64;
            while run.load(Ordering::SeqCst) {
                let due = t0 + block_ns(n + 1);
                while clock() < due {
                    thread::sleep(Duration::from_micros(300));
                }
                let finished = {
                    let mut q = lock(&tape.speech);
                    let had = !q.is_empty();
                    for (i, s) in buf.iter_mut().enumerate() {
                        *s = q
                            .pop_front()
                            .unwrap_or_else(|| room(n * u64::from(BLOCK) + i as u64));
                    }
                    had && q.is_empty()
                };
                let meta = RawBlockMeta {
                    host_ns: t0 + block_ns(n),
                    device_sample: n * u64::from(BLOCK),
                    callback_ns: clock(),
                    frames: BLOCK,
                    channels: 1,
                    host_time_valid: true,
                    sample_time_valid: true,
                    discontinuity: false,
                };
                if let Some(s) = lock(&sink).as_mut() {
                    s.push(meta, &buf);
                }
                if finished {
                    tape.drained_ns.store(clock(), Ordering::SeqCst);
                }
                n += 1;
            }
        }));
        self.epoch += 1;
        Ok(SourceEpoch(self.epoch))
    }

    fn stop(&mut self) -> Result<(), SourceError> {
        self.run.store(false, Ordering::SeqCst);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        Ok(())
    }

    fn close(&mut self) -> Result<(), SourceError> {
        self.stop()
    }
}

/// 16 kHz fixture audio at the device rate, through the same polyphase resampler.
pub fn to_device_rate(pcm_16k: &[f32]) -> Vec<f32> {
    let mut r = Resampler::new(16_000, RATE);
    let mut out = Vec::with_capacity(pcm_16k.len() * 3 + 64);
    r.process(pcm_16k, &mut out);
    r.finish_to(pcm_16k.len() as u64 * u64::from(RATE / 16_000), &mut out);
    out
}

// ---------------------------------------------------------------------------------------
// Capture output → engine thread (the coordinator's forwarding, minus everything else)

enum Note {
    Ready(GestureId, StartReport, u64),
    Fence(GestureId, ReleaseFence, u64, FinalizeReply),
    Onset(GestureId, OnsetEvidence),
    Failed(String),
}

#[derive(Default)]
struct Shared {
    takes: Mutex<HashMap<GestureId, TakeId>>,
    /// `(host ns, take sample end)` of every push of the current take.
    pushes: Mutex<Vec<(u64, u64)>>,
    /// `(host ns, take, preview text)`.
    previews: Mutex<Vec<(u64, TakeId, String)>>,
}

struct Out {
    engine: EngineHandle,
    shared: Arc<Shared>,
    tx: Sender<Note>,
}

impl Out {
    fn take(&self, g: GestureId) -> Option<TakeId> {
        lock(&self.shared.takes).get(&g).copied()
    }
}

impl CaptureOutput for Out {
    fn ready(&mut self, g: GestureId, report: StartReport) {
        let t = clock();
        if let Some(take) = self.take(g)
            && let Err(e) =
                self.engine
                    .begin(take, BiasContext::default(), InferencePriority::Dictation)
        {
            let _ = self.tx.send(Note::Failed(format!("engine begin: {e}")));
        }
        let _ = self.tx.send(Note::Ready(g, report, t));
    }

    fn audio(&mut self, g: GestureId, start: SampleIndex, samples: &[f32]) {
        let Some(take) = self.take(g) else { return };
        let end = start.0 + samples.len() as u64;
        if let Err(e) = self.engine.push(take, start, samples.to_vec()) {
            let _ = self.tx.send(Note::Failed(format!("engine push: {e}")));
        }
        lock(&self.shared.pushes).push((clock(), end));
    }

    fn fence(&mut self, g: GestureId, fence: ReleaseFence) {
        let t = clock();
        let Some(take) = self.take(g) else { return };
        match self.engine.finalize(take, fence) {
            Ok(reply) => {
                let _ = self.tx.send(Note::Fence(g, fence, t, reply));
            }
            Err(e) => {
                let _ = self.tx.send(Note::Failed(format!("engine finalize: {e}")));
            }
        }
    }

    fn onset_suspected(&mut self, g: GestureId, evidence: OnsetEvidence) {
        let _ = self.tx.send(Note::Onset(g, evidence));
    }

    fn failed(&mut self, _: Option<GestureId>, error: String) {
        let _ = self.tx.send(Note::Failed(error));
    }

    fn mic(&mut self, _: bool) {}
}

// ---------------------------------------------------------------------------------------
// Delivery against an in-memory target

/// The in-memory paste target and clipboard: what a text field and the system board would
/// show, so the attempt reducer sees real observations.
#[derive(Debug, Default)]
pub struct VirtualDesk {
    pub field: String,
    pub board: String,
    pub generation: i64,
}

impl VirtualDesk {
    fn caret(&self) -> u64 {
        self.field.encode_utf16().count() as u64
    }

    /// One attempt through 06's steps: preflight, stage, post, observe, restore.
    pub fn deliver(&mut self, payload: &str, gesture: GestureId) -> Result<DeliveryReceipt> {
        let mut a = Attempt::new(DeliveryAttemptId::new(), gesture, true);
        let pre = preflight::validate(&Preflight {
            editor_requested: false,
            deadline_elapsed: false,
            target_alive: true,
            target_front: true,
            focus: FocusCheck::Same,
            secure_field: false,
            secure_input: false,
            post_permitted: true,
            layout_ready: true,
            baseline: BaselineCheck::Ready {
                generation: self.generation,
            },
            clipboard_generation: self.generation,
            modifiers_held: false,
        });
        if let Err(reason) = pre {
            a.apply(Step::ValidationFault(reason))?;
            return a.receipt().ok_or_else(|| anyhow!("unsettled attempt"));
        }
        a.apply(Step::SlotConsumed)?;
        let snapshot = std::mem::replace(&mut self.board, payload.to_owned());
        self.generation += 1;
        let owned = OwnedBoard::Staged(ClipboardGeneration(self.generation));
        a.apply(Step::Staged)?;
        let caret = self.caret();
        let sel = caret..caret;
        a.apply(Step::PostStarted(PasteRoute::VirtualKeyboard))?;
        let at = self.field.len();
        self.field.push_str(&self.board);
        let after = self.caret();
        let obs = Observation {
            same_element: true,
            selection: Some(after..after),
            inserted: Some(self.field[at..].to_owned()),
        };
        let evidence = match outcome::judge(Some(&sel), payload, &obs) {
            Verdict::Confirmed(e) => e,
            Verdict::Lost | Verdict::Pending => {
                outcome::unconfirmed_evidence(Some(&sel), payload, Some(&obs))
            }
        };
        a.apply(Step::Observed(evidence))?;
        let restored = parliq_deliver::clipboard::may_restore(
            owned,
            ClipboardGeneration(self.generation),
            |_| self.board == payload,
        );
        let disposition = if restored {
            self.board = snapshot;
            self.generation += 1;
            parliq_core::ClipboardDisposition::Restored
        } else {
            parliq_core::ClipboardDisposition::Superseded
        };
        a.apply(Step::ClipboardSettled(disposition))?;
        a.receipt().ok_or_else(|| anyhow!("unsettled attempt"))
    }
}

// ---------------------------------------------------------------------------------------
// The pipeline

#[derive(Clone, Debug)]
pub struct Config {
    /// A verified model root (`manifest.json` + artifacts).
    pub model: PathBuf,
    pub ort: OrtOptions,
}

/// One-time costs and geometry, measured on the engine thread.
#[derive(Clone, Debug)]
pub struct LoadInfo {
    pub load_ms: f64,
    /// `SpeechEngine::prewarm`: one silent chunk through every graph (first-run kernel
    /// selection, allocator growth, CUDA's cuDNN algorithm search).
    pub prewarm_ms: f64,
    pub runtime: String,
    pub model_id: String,
    pub chunk_samples: usize,
    pub lead_in_samples: usize,
}

pub struct Pipeline {
    capture: CaptureHandle,
    engine: EngineHandle,
    tape: Arc<Tape>,
    rx: Receiver<Note>,
    shared: Arc<Shared>,
    next_gesture: u64,
    load: LoadInfo,
    scratch: Scratch,
    rules: Rules,
    settings: CleanupSettings,
    clean_cfg: CleanConfig,
    desk: VirtualDesk,
}

/// What one take did, as the report row `xtask perf ort-stream` reads.
pub struct TakeOutcome {
    pub transcript: Transcript,
    pub delivered: String,
    pub receipt: Option<DeliveryReceipt>,
    pub row: Value,
}

impl Pipeline {
    /// Spawns the engine thread (kept hot) and the capture owner, and loads + prewarms the
    /// model before returning, like the agent after its first press.
    pub fn start(cfg: &Config) -> Result<Self> {
        let slot: Arc<Mutex<Option<Result<LoadInfo, String>>>> = Arc::default();
        let (model, ort, out_slot) = (cfg.model.clone(), cfg.ort.clone(), slot.clone());
        let loader: Loader = Box::new(move || {
            let t0 = Instant::now();
            let loaded = OrtNemotronEngine::load(&model, &ort);
            let e = match loaded {
                Ok(e) => e,
                Err(err) => {
                    *lock(&out_slot) = Some(Err(err.to_string()));
                    return Err(err);
                }
            };
            let load_ms = t0.elapsed().as_secs_f64() * 1e3;
            let t1 = Instant::now();
            if let Err(err) = e.prewarm() {
                *lock(&out_slot) = Some(Err(err.to_string()));
                return Err(err);
            }
            let caps = e.capabilities();
            *lock(&out_slot) = Some(Ok(LoadInfo {
                load_ms,
                prewarm_ms: t1.elapsed().as_secs_f64() * 1e3,
                runtime: parliq_ort::runtime_label(ort.provider),
                model_id: caps.model_id.clone(),
                chunk_samples: e.chunk_samples(),
                lead_in_samples: caps.lead_in_samples(),
            }));
            Ok(Rc::new(e) as Rc<dyn SpeechEngine>)
        });
        let engine = EngineHandle::spawn_resident(
            loader,
            ResidentOptions {
                queue: 8192,
                dwell: Dwell::KeepHot,
                thread_init: None,
            },
        )?;
        let shared = Arc::new(Shared::default());
        let previews = shared.clone();
        engine.observe_preview(Box::new(move |take, u| {
            let text = format!("{} {}", u.stable_preview, u.tentative_preview);
            lock(&previews.previews).push((clock(), take, text.trim().to_owned()));
        }));
        engine.prewarm()?;
        let deadline = Instant::now() + Duration::from_secs(900);
        let load = loop {
            if let Some(r) = lock(&slot).take() {
                break r.map_err(|e| anyhow!("engine load: {e}"))?;
            }
            if Instant::now() > deadline {
                bail!("engine load timed out");
            }
            thread::sleep(Duration::from_millis(5));
        };
        while engine.residency() != parliq_core::ResidencyState::Warm {
            if Instant::now() > deadline {
                bail!("engine never became Warm ({:?})", engine.residency());
            }
            thread::sleep(Duration::from_millis(1));
        }

        let tape = Arc::new(Tape::default());
        let (tx, rx) = mpsc::channel();
        let mic_tape = tape.clone();
        let capture = CaptureHandle::spawn(
            move || FixtureMic::new(mic_tape),
            CaptureConfig::new(clock),
            Box::new(Out {
                engine: engine.clone(),
                shared: shared.clone(),
                tx,
            }),
        )
        .context("capture owner")?;

        let settings = CleanupSettings::default();
        let clean_cfg =
            CleanProfile::default().to_config(StageSet::from_settings(&settings.stages));
        let mut p = Self {
            capture,
            engine,
            tape,
            rx,
            shared,
            next_gesture: 1,
            load,
            scratch: Scratch::new(),
            rules: Rules::default(),
            settings,
            clean_cfg,
            desk: VirtualDesk {
                board: "the user's clipboard".into(),
                ..VirtualDesk::default()
            },
        };
        p.warm_cleanup();
        Ok(p)
    }

    pub fn load_info(&self) -> &LoadInfo {
        &self.load
    }

    /// The agent cleans one sentence at startup so the first take doesn't pay the
    /// pipeline's page faults on the release path.
    fn warm_cleanup(&mut self) {
        let tr = Transcript {
            text: "Um, so I think we should, uh, ship it on Friday, not twenty five.".into(),
            words: Vec::new(),
            language: None,
            audio_end: SampleIndex(0),
            fallback_reason: None,
            stats: Default::default(),
        };
        let input = CleanInput {
            transcript: &tr,
            style: Style::Light,
            target: Target::Standalone { single_line: false },
            screen_terms: &[],
            lists: None,
        };
        let _ = clean(&input, &self.rules, &self.clean_cfg, &mut self.scratch);
    }

    fn wait<T>(
        &self,
        what: &str,
        timeout: Duration,
        mut f: impl FnMut(Note) -> Option<T>,
    ) -> Result<T> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(Note::Failed(e)) => bail!("{what}: {e}"),
                Ok(n) => {
                    if let Some(v) = f(n) {
                        return Ok(v);
                    }
                }
                Err(RecvTimeoutError::Timeout) => bail!("timed out waiting for {what}"),
                Err(RecvTimeoutError::Disconnected) => bail!("capture owner gone ({what})"),
            }
        }
    }

    /// One held take: press → `listening` → speech plays → key-up when it ends → fence →
    /// transcript → cleanup → delivery. `preview` subscribes the realtime display.
    pub fn take(&mut self, speech_16k: &[f32], preview: bool) -> Result<TakeOutcome> {
        let g = GestureId(self.next_gesture);
        self.next_gesture += 1;
        let take = TakeId::new();
        lock(&self.shared.takes).insert(g, take);
        lock(&self.shared.pushes).clear();
        lock(&self.shared.previews).clear();
        self.engine.set_preview(preview);
        let speech = to_device_rate(speech_16k);

        let t_press = clock();
        self.capture.send(CaptureCmd::Arm {
            gesture: g,
            take,
            press_ns: t_press,
        });
        let mut onset = None;
        let (report, t_ready) = self.wait("listening", Duration::from_secs(5), |n| match n {
            Note::Ready(rg, r, t) if rg == g => Some((r, t)),
            Note::Onset(og, e) if og == g => {
                onset = Some(e);
                None
            }
            _ => None,
        })?;
        self.capture.send(CaptureCmd::Accept { gesture: g });
        self.tape.play(&speech);
        let speech_s = speech_16k.len() as f64 / 16_000.0;
        let until = Instant::now() + Duration::from_secs_f64(speech_s + 5.0);
        let t_drained = loop {
            if let Some(t) = self.tape.drained() {
                break t;
            }
            if Instant::now() > until {
                bail!("the fixture mic never finished playing");
            }
            thread::sleep(Duration::from_micros(500));
        };
        let t_up = clock();
        self.capture.send(CaptureCmd::Release {
            gesture: g,
            key_up_ns: t_up,
        });
        let (fence, t_fence, reply) = self.wait("fence", Duration::from_secs(5), |n| match n {
            Note::Fence(fg, f, t, r) if fg == g => Some((f, t, r)),
            Note::Onset(og, e) if og == g => {
                onset = Some(e);
                None
            }
            _ => None,
        })?;
        let tr = reply.wait().map_err(|e| anyhow!("finalize: {e}"))?;
        let t_tr = clock();
        self.engine.set_preview(false);

        let style = self.settings.style_for(None);
        let input = CleanInput {
            transcript: &tr,
            style,
            target: Target::Standalone { single_line: false },
            screen_terms: &[],
            lists: Some(self.settings.lists_for(style)),
        };
        let t_c0 = clock();
        let cleaned = clean(&input, &self.rules, &self.clean_cfg, &mut self.scratch);
        let t_clean = clock();
        let delivered = cleaned.text.to_string();
        let applied = cleaned.applied.len();
        let held = cleaned.held_back.len();
        drop(cleaned);

        self.desk.field.clear();
        let receipt = if delivered.is_empty() {
            None
        } else {
            Some(self.desk.deliver(&delivered, g)?)
        };
        let t_done = clock();
        lock(&self.shared.takes).remove(&g);

        let pushes = std::mem::take(&mut *lock(&self.shared.pushes));
        let previews: Vec<(u64, String)> = lock(&self.shared.previews)
            .drain(..)
            .filter(|(_, t, _)| *t == take)
            .map(|(t, _, s)| (t, s))
            .collect();
        let (cadence, lag, changes) = preview_timing(&self.load, &pushes, &previews);
        let s = &tr.stats;
        let chunks = s.encoder_frames.unwrap_or(0) as f64 / 14.0;
        let compute_us =
            s.frontend_us.unwrap_or(0) + s.encode_us.unwrap_or(0) + s.decode_us.unwrap_or(0);
        let row = json!({
            "speech_s": speech_s,
            "take_samples": fence.fence_sample.0,
            "coverage": format!("{:?}", report.coverage),
            "capture_start": format!("{:?}", report.start),
            "onset": onset.map(|e| format!("{e:?}")),
            "fence": {
                "key_up_sample": fence.key_up_sample.0,
                "fence_sample": fence.fence_sample.0,
                "tail_ms": (fence.fence_sample.0 as f64 - fence.key_up_sample.0 as f64) / 16.0,
                "extended_for_speech": fence.extended_for_speech,
            },
            "press_to_listening_ms": ms(t_ready - t_press),
            "speech_end_to_key_up_ms": ms(t_up.saturating_sub(t_drained)),
            "key_up_to_fence_ms": ms(t_fence - t_up),
            "fence_to_transcript_ms": ms(t_tr - t_fence),
            "key_up_to_transcript_ms": ms(t_tr - t_up),
            "clean_ms": ms(t_clean - t_c0),
            "deliver_sim_ms": ms(t_done - t_clean),
            "key_up_to_text_ready_ms": ms(t_done - t_up),
            "preview": preview,
            "preview_updates": previews.len(),
            "preview_changes": changes,
            "preview_cadence_ms": cadence,
            "preview_lag_ms": lag,
            "chunks": chunks,
            "chunk_compute_mean_ms": if chunks > 0.0 { compute_us as f64 / 1e3 / chunks } else { 0.0 },
            "stats": {
                "frontend_us": s.frontend_us,
                "encode_us": s.encode_us,
                "decode_us": s.decode_us,
                "encoder_frames": s.encoder_frames,
                "replay_us": s.replay_us,
            },
            "fallback_reason": tr.fallback_reason.map(|r| format!("{r:?}")),
            "transcript": tr.text,
            "delivered": delivered,
            "clean_applied": applied,
            "clean_held": held,
            "receipt": receipt.as_ref().map(|r| json!({
                "outcome": format!("{:?}", r.outcome),
                "evidence": format!("{:?}", r.evidence),
                "clipboard": format!("{:?}", r.clipboard),
                "route": r.route.map(|x| format!("{x:?}")),
            })),
            "field_after": self.desk.field,
            "board_after_is_users": self.desk.board == "the user's clipboard",
        });
        Ok(TakeOutcome {
            transcript: tr,
            delivered,
            receipt,
            row,
        })
    }

    /// Stops capture and parks the model so its sessions drop on the engine thread before
    /// the process exits. Exiting with live CUDA sessions on another thread aborts in the
    /// CUDA EP's teardown (desk-1), so an agent quit on Linux has to park first too.
    /// Returns whether the model parked in time.
    pub fn shutdown(self) -> bool {
        self.capture.send(CaptureCmd::Shutdown);
        self.engine
            .memory_pressure(parliq_core::PressureLevel::Warn);
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.engine.residency() != parliq_core::ResidencyState::Parked
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(2));
        }
        self.engine.residency() == parliq_core::ResidencyState::Parked
    }
}

/// Preview cadence and lag from the push and preview logs (05 §6.2):
/// - cadence: intervals between successive preview text changes;
/// - lag: from the push that completed the encoder chunk behind a change to the change
///   reaching the preview observer (chunk compute + the 160 ms preview throttle).
///
/// Chunk `k` (the lead-in counts as stream audio) needs mel frame `(k+1)·chunk_mel − 1`,
/// i.e. `that·hop + n_fft/2` stream samples (`StatefulMel::samples_for_frame`).
fn preview_timing(
    load: &LoadInfo,
    pushes: &[(u64, u64)],
    previews: &[(u64, String)],
) -> (Vec<f64>, Vec<f64>, usize) {
    let mel = MelConfig::nemo_128();
    let chunk_mel = (load.chunk_samples / mel.hop) as u64;
    let mut boundaries = Vec::new();
    for k in 0u64.. {
        let stream = ((k + 1) * chunk_mel - 1) * mel.hop as u64 + (mel.n_fft / 2) as u64;
        let Some(take_sample) = stream.checked_sub(load.lead_in_samples as u64) else {
            continue;
        };
        match pushes.iter().find(|(_, end)| *end >= take_sample) {
            Some(&(t, _)) => boundaries.push(t),
            None => break,
        }
    }
    let mut changes: Vec<u64> = Vec::new();
    let mut last: Option<&str> = None;
    for (t, text) in previews {
        if last != Some(text.as_str()) {
            changes.push(*t);
            last = Some(text.as_str());
        }
    }
    let cadence = changes.windows(2).map(|w| ms(w[1] - w[0])).collect();
    let lag = changes
        .iter()
        .filter_map(|&t| {
            boundaries
                .iter()
                .rev()
                .find(|&&b| b <= t)
                .map(|&b| ms(t - b))
        })
        .collect();
    (cadence, lag, changes.len())
}

/// The evidence a confirmed in-memory paste must carry.
pub fn confirmed(r: &DeliveryReceipt) -> bool {
    r.outcome == parliq_core::DeliveryOutcome::Inserted && r.evidence == DeliveryEvidence::ExactText
}
