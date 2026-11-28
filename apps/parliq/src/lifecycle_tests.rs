//! The agent lifecycle through real crate boundaries (fake `MicDriver` → capture owner →
//! coordinator → engine thread, with the spool writing every take):
//!
//! - lead-in parity (03 acceptance 6c, 10 "Deterministic lead-in parity", M1 exit "the
//!   same zero lead-in is used on live, recovered and worker paths"): a fixture through
//!   the live path and the same take replayed from its sealed spool by startup recovery's
//!   `replay` feed the engine identical input and give an identical transcript (text,
//!   words and their sample spans);
//! - crash recovery of a killed take, and the Quit drain.
//!
//! The portable test uses a hashing engine, so it proves the front-end input is
//! bit-identical (lead-in included). `nemotron_tokens_match` runs the Core ML engine on
//! mini-m4 (`cargo xtask mini-sh 'cargo test --release -p parliq nemotron -- --ignored'`).
#![allow(clippy::unwrap_used, clippy::expect_used)] // test harness

use crate::coordinator::{Coordinator, Delivered, Event, Outcome, OutputSink, SpoolBridge};
use crate::recovery;
use parliq_audio::capture::{CaptureConfig, CaptureHandle};
use parliq_audio::spool::{self, RecoveredState, ScanEntry, SpoolConfig, SpoolWriter};
use parliq_core::{AudioFrame, GestureId, ReleaseFence, SampleIndex, TakeId, Transcript};
use parliq_engine::{
    BiasContext, CancelToken, EngineCapabilities, EngineError, EngineHandle, EngineSession,
    InferencePriority, PunctuationSupport, SpeechEngine, StreamCadence, StreamUpdate,
    StreamingMode, VocabularySupport,
};
use parliq_platform::{
    DeviceGeometry, DriverFormat, Edge, EdgeSource, FrozenCapture, HudPhase, HudSurface, KeyEdge,
    MeterLevel, MicDriver, RawBlockMeta, RawBlockSinkHandle, SourceEpoch, SourceError,
};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const RATE: u32 = 16_000;
const BLOCK: u32 = 160;
/// Room noise before the speech starts (device samples).
const LEAD: usize = 4_800;

fn clock() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    1_000_000_000 + BASE.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

fn fixture() -> &'static [f32] {
    static F: OnceLock<Vec<f32>> = OnceLock::new();
    F.get_or_init(|| {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/e2e/hello.wav");
        parliq_audio::wav::read_mono_16k(&p).expect("fixtures/e2e/hello.wav")
    })
}

/// Room noise, then the fixture, then room noise.
fn signal(i: u64) -> f32 {
    let h = (i as u32).wrapping_mul(2_654_435_761) >> 8;
    let room = 0.000_4 * ((h & 0xFFFF) as f32 / 65_536.0 - 0.5);
    let f = fixture();
    match (i as usize).checked_sub(LEAD) {
        Some(j) if j < f.len() => f[j] + room,
        _ => room,
    }
}

/// A 16 kHz device that delivers 10 ms blocks of [`signal`] in real time.
struct FixtureDriver {
    sink: Arc<Mutex<Option<RawBlockSinkHandle>>>,
    run: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    epoch: u64,
}

impl MicDriver for FixtureDriver {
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
        *self.sink.lock().unwrap() = Some(sink);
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
        let (sink, run) = (self.sink.clone(), self.run.clone());
        self.worker = Some(thread::spawn(move || {
            let t0 = clock();
            let mut n = 0u64;
            let mut buf = vec![0.0f32; BLOCK as usize];
            let block_ns = |n: u64| n * u64::from(BLOCK) * 1_000_000_000 / u64::from(RATE);
            while run.load(Ordering::SeqCst) {
                while clock() < t0 + block_ns(n + 1) {
                    thread::sleep(Duration::from_micros(500));
                }
                for (i, s) in buf.iter_mut().enumerate() {
                    *s = signal(n * u64::from(BLOCK) + i as u64);
                }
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
                if let Some(s) = sink.lock().unwrap().as_mut() {
                    s.push(meta, &buf);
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

#[derive(Default)]
struct NullHud(Arc<MeterLevel>);

impl HudSurface for NullHud {
    fn set_phase(&self, _: HudPhase, _: u64) {}
    fn meter(&self) -> Arc<MeterLevel> {
        self.0.clone()
    }
    fn listening_presented(&self, _: u64) -> Option<Instant> {
        None
    }
}

/// Records (text, draft_only) per delivery; posts nothing.
struct TextSink(Arc<Mutex<Vec<(String, bool)>>>);

impl OutputSink for TextSink {
    fn deliver(
        &mut self,
        _: GestureId,
        text: String,
        draft_only: bool,
        done: Box<dyn FnOnce(Delivered) + Send>,
    ) {
        self.0.lock().unwrap().push((text, draft_only));
        done(Delivered {
            outcome: if draft_only {
                Outcome::Draft
            } else {
                Outcome::Inserted
            },
            receipt: None,
            facts: serde_json::Value::Null,
        });
    }
}

/// What one engine session was fed (lead-in included, cut at the fence) and returned.
#[derive(Clone, Debug)]
struct Fed {
    input: Vec<f32>,
    transcript: Transcript,
}

type Feeds = Arc<Mutex<Vec<Fed>>>;

/// Wraps an engine and records every finalized session.
struct Recording<E> {
    inner: Rc<E>,
    feeds: Feeds,
}

struct RecordingSession {
    inner: Box<dyn EngineSession>,
    lead_in: usize,
    input: Vec<f32>,
    feeds: Feeds,
}

impl<E: SpeechEngine + 'static> SpeechEngine for Recording<E> {
    fn capabilities(&self) -> &EngineCapabilities {
        self.inner.capabilities()
    }
    fn prewarm(&self) -> Result<(), EngineError> {
        self.inner.prewarm()
    }
    fn transcribe_batch(
        &self,
        s: &[f32],
        b: &BiasContext,
        p: InferencePriority,
        c: &CancelToken,
    ) -> Result<Transcript, EngineError> {
        self.inner.transcribe_batch(s, b, p, c)
    }
    fn begin_session(
        self: Rc<Self>,
        bias: BiasContext,
        priority: InferencePriority,
    ) -> Result<Box<dyn EngineSession>, EngineError> {
        Ok(Box::new(RecordingSession {
            inner: self.inner.clone().begin_session(bias, priority)?,
            lead_in: self.inner.capabilities().lead_in_samples(),
            input: Vec::new(),
            feeds: self.feeds.clone(),
        }))
    }
}

impl EngineSession for RecordingSession {
    fn push_lead_in(&mut self) -> Result<(), EngineError> {
        // The contract the engine implements: `lead_in_ms` of digital zeros.
        self.input.extend(std::iter::repeat_n(0.0, self.lead_in));
        self.inner.push_lead_in()
    }
    fn push(&mut self, f: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError> {
        self.input.extend_from_slice(f.samples);
        self.inner.push(f)
    }
    fn first_word_start(&self) -> Option<SampleIndex> {
        self.inner.first_word_start()
    }
    fn set_cadence(&mut self, c: StreamCadence) {
        self.inner.set_cadence(c);
    }
    fn finalize(mut self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError> {
        self.input
            .truncate(self.lead_in + fence.fence_sample.0 as usize);
        let t = self.inner.finalize(fence)?;
        self.feeds.lock().unwrap().push(Fed {
            input: std::mem::take(&mut self.input),
            transcript: t.clone(),
        });
        Ok(t)
    }
    fn cancel(self: Box<Self>) {
        self.inner.cancel();
    }
}

/// A deterministic stand-in engine: its "transcript" is a digest of exactly what it was
/// fed, including the lead-in it generates itself.
pub(crate) struct HashEngine(pub(crate) EngineCapabilities);

struct HashSession {
    lead_in: usize,
    input: Vec<f32>,
}

impl SpeechEngine for HashEngine {
    fn capabilities(&self) -> &EngineCapabilities {
        &self.0
    }
    fn prewarm(&self) -> Result<(), EngineError> {
        Ok(())
    }
    fn transcribe_batch(
        &self,
        _: &[f32],
        _: &BiasContext,
        _: InferencePriority,
        _: &CancelToken,
    ) -> Result<Transcript, EngineError> {
        Err(EngineError::NoSession)
    }
    fn begin_session(
        self: Rc<Self>,
        _: BiasContext,
        _: InferencePriority,
    ) -> Result<Box<dyn EngineSession>, EngineError> {
        Ok(Box::new(HashSession {
            lead_in: self.0.lead_in_samples(),
            input: Vec::new(),
        }))
    }
}

impl EngineSession for HashSession {
    fn push_lead_in(&mut self) -> Result<(), EngineError> {
        self.input.extend(std::iter::repeat_n(0.0, self.lead_in));
        Ok(())
    }
    fn push(&mut self, f: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError> {
        self.input.extend_from_slice(f.samples);
        Ok(None)
    }
    fn first_word_start(&self) -> Option<SampleIndex> {
        None
    }
    fn set_cadence(&mut self, _: StreamCadence) {}
    fn finalize(mut self: Box<Self>, fence: ReleaseFence) -> Result<Transcript, EngineError> {
        self.input
            .truncate(self.lead_in + fence.fence_sample.0 as usize);
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for s in &self.input {
            h = (h ^ u64::from(s.to_bits())).wrapping_mul(0x0100_0000_01b3);
        }
        Ok(Transcript {
            text: format!("{h:016x} {}", self.input.len()),
            words: Vec::new(),
            language: None,
            audio_end: fence.fence_sample,
            fallback_reason: None,
            stats: Default::default(),
        })
    }
    fn cancel(self: Box<Self>) {}
}

pub(crate) fn caps(lead_in_ms: u32) -> EngineCapabilities {
    EngineCapabilities {
        model_id: "hash".into(),
        model_sha256: String::new(),
        adapter_id: "hash",
        backend: "test",
        streaming: StreamingMode::None,
        languages: vec!["en".into()],
        auto_language_detect: false,
        vocabulary: VocabularySupport::None,
        emits_token_confidence: false,
        emits_alternates: false,
        emits_word_timestamps: false,
        supports_cadence_switch: false,
        concurrent_sessions: 4,
        punctuation: PunctuationSupport::None,
        lead_in_ms,
    }
}

fn tmp_root(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("parliq-parity-{name}-{}", TakeId::new()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn wait<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn edge(e: Edge) -> Event {
    Event::Edge(KeyEdge {
        edge: e,
        source: EdgeSource::Harness,
        host_ns: clock(),
        ordinal: 0,
    })
}

/// The live dictation path: coordinator, capture owner on the fixture device, spool.
struct Rig {
    mailbox: crate::coordinator::Mailbox,
    run: JoinHandle<()>,
    writer: SpoolWriter,
    texts: Arc<Mutex<Vec<(String, bool)>>>,
}

impl Rig {
    fn start(engine: EngineHandle, root: &Path) -> Self {
        let texts = Arc::new(Mutex::new(Vec::new()));
        let mut coord = Coordinator::new(
            engine,
            Arc::new(NullHud::default()),
            Box::new(|_| {}),
            Box::new(TextSink(texts.clone())),
            clock,
        );
        let (writer, handle, feed) = SpoolWriter::spawn(
            SpoolConfig::new(root),
            Box::new(SpoolBridge(coord.mailbox())),
        )
        .unwrap();
        coord.set_spool(handle);
        let capture = CaptureHandle::spawn_with_spool(
            || FixtureDriver {
                sink: Arc::default(),
                run: Arc::default(),
                worker: None,
                epoch: 0,
            },
            CaptureConfig::new(clock),
            Box::new(coord.capture_bridge()),
            Some(feed),
        )
        .unwrap();
        coord.set_capture(capture);
        let mailbox = coord.mailbox();
        let run = thread::spawn(move || coord.run());
        Self {
            mailbox,
            run,
            writer,
            texts,
        }
    }

    /// Posts `make(done)` and waits up to `secs` for `done`; true if it came.
    fn call(&self, secs: u64, make: impl FnOnce(Box<dyn FnOnce() + Send>) -> Event) -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        self.mailbox.post(make(Box::new(move || {
            let _ = tx.send(());
        })));
        rx.recv_timeout(Duration::from_secs(secs)).is_ok()
    }

    fn stop(self) {
        self.call(5, |done| Event::Exit { done });
        let _ = self.run.join();
        self.writer.shutdown();
    }
}

/// One held take through the live path, then the same take replayed from its spool.
/// Returns (live, replay) as the engine saw them.
fn live_then_replay(engine: EngineHandle, feeds: &Feeds, root: &Path) -> (Fed, Fed) {
    let rig = Rig::start(engine.clone(), root);
    rig.mailbox.post(edge(Edge::TalkDown));
    let speech_ms = ((LEAD + fixture().len()) * 1000 / RATE as usize) as u64;
    thread::sleep(Duration::from_millis(speech_ms + 400));
    rig.mailbox.post(edge(Edge::TalkUp));
    wait("live transcript", 60, || {
        rig.texts.lock().unwrap().first().cloned()
    });
    let live = feeds.lock().unwrap()[0].clone();

    // The coordinator seals the take after its post; replay reads the sealed spool.
    let (dir, through) = wait("sealed spool", 10, || {
        spool::scan(root)
            .unwrap()
            .into_iter()
            .find_map(|e| match e {
                ScanEntry::Recovered(r) => match r.state {
                    RecoveredState::Sealed { audio, .. } => Some((r.dir.clone(), audio.through)),
                    _ => None,
                },
                _ => None,
            })
    });
    rig.stop();

    let replayed = recovery::replay(&engine, TakeId::new(), &dir, through, None, None).unwrap();
    let replay = feeds.lock().unwrap()[1].clone();
    assert_eq!(replay.transcript.text, replayed.text);
    (live, replay)
}

// Protects 06 Quit: a take still held at Quit is finished as a draft (never pasted), the
// drain settles well inside the 2 s bound, and its audio is sealed rather than lost.
#[test]
fn quit_keeps_a_held_take_as_a_draft() {
    let engine = EngineHandle::spawn(
        || Ok(Rc::new(HashEngine(caps(160))) as Rc<dyn SpeechEngine>),
        8192,
    )
    .unwrap();
    let root = tmp_root("quit");
    let rig = Rig::start(engine, &root);
    rig.mailbox.post(edge(Edge::TalkDown));
    thread::sleep(Duration::from_millis(900)); // accepted and speaking
    let t0 = Instant::now();
    assert!(rig.call(2, |done| Event::Quit { done }), "drain settled");
    assert!(
        t0.elapsed() < Duration::from_millis(1_500),
        "{:?}",
        t0.elapsed()
    );
    let texts = rig.texts.lock().unwrap().clone();
    assert_eq!(texts.len(), 1);
    assert!(
        texts[0].1,
        "draft only: an interrupted take is never pasted"
    );
    // A press after Quit starts nothing.
    rig.mailbox.post(edge(Edge::TalkDown));
    thread::sleep(Duration::from_millis(400));
    assert_eq!(rig.texts.lock().unwrap().len(), 1);
    let writer_root = root.clone();
    rig.stop();
    let sealed = spool::scan(&writer_root)
        .unwrap()
        .into_iter()
        .filter(|e| matches!(e, ScanEntry::Recovered(r) if matches!(r.state, RecoveredState::Sealed { .. })))
        .count();
    assert_eq!(sealed, 1, "the interrupted take's audio is sealed");
    let _ = std::fs::remove_dir_all(&root);
}

// Protects ADR-107 (`cargo xtask update`): QuitWhenIdle never cuts a take short. Asked
// while a take is held, the quit waits; once the take is released and delivered (pasted,
// not kept as a draft) the quit runs, exactly once.
#[test]
fn quit_when_idle_waits_for_the_take() {
    let engine = EngineHandle::spawn(
        || Ok(Rc::new(HashEngine(caps(160))) as Rc<dyn SpeechEngine>),
        8192,
    )
    .unwrap();
    let root = tmp_root("quit-idle");
    let rig = Rig::start(engine, &root);
    rig.mailbox.post(edge(Edge::TalkDown));
    thread::sleep(Duration::from_millis(900)); // accepted and speaking
    let (tx, rx) = std::sync::mpsc::channel();
    rig.mailbox.post(Event::QuitWhenIdle {
        quit: Box::new(move || {
            let _ = tx.send(());
        }),
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(600)).is_err(),
        "no quit while the take is held"
    );
    rig.mailbox.post(edge(Edge::TalkUp));
    let texts = wait("delivered", 30, || {
        let t = rig.texts.lock().unwrap().clone();
        (!t.is_empty()).then_some(t)
    });
    assert!(!texts[0].1, "delivered normally, not kept as a draft");
    assert!(
        rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "quit once idle"
    );
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "only once"
    );
    rig.stop();
    let _ = std::fs::remove_dir_all(&root);
}

fn assert_parity(live: &Fed, replay: &Fed, lead_in: usize) {
    assert!(
        live.input.len() > lead_in + fixture().len(),
        "the take holds the whole fixture"
    );
    assert!(
        live.input[..lead_in].iter().all(|s| s.to_bits() == 0),
        "lead-in is digital zeros"
    );
    assert_eq!(live.input.len(), replay.input.len(), "same extent");
    let first_diff = live
        .input
        .iter()
        .zip(&replay.input)
        .position(|(a, b)| a.to_bits() != b.to_bits());
    assert_eq!(first_diff, None, "identical front-end input, bit for bit");
    assert_eq!(live.transcript.text, replay.transcript.text);
    let spans = |t: &Transcript| -> Vec<(String, Option<(u64, u64)>)> {
        t.words
            .iter()
            .map(|w| {
                (
                    w.text.clone(),
                    w.samples.as_ref().map(|r| (r.start.0, r.end.0)),
                )
            })
            .collect()
    };
    assert_eq!(
        spans(&live.transcript),
        spans(&replay.transcript),
        "same tokens and timestamp map"
    );
}

// Protects 03 acceptance 6c / M1 "the same zero lead-in is used on live, recovered and
// worker paths (parity test)": live capture and spool replay feed the engine identical
// input, starting with the manifest's 160 ms of zeros.
#[test]
fn live_and_recovered_paths_feed_identical_input() {
    let feeds: Feeds = Arc::default();
    let f = feeds.clone();
    let engine = EngineHandle::spawn(
        move || {
            Ok(Rc::new(Recording {
                inner: Rc::new(HashEngine(caps(160))),
                feeds: f,
            }) as Rc<dyn SpeechEngine>)
        },
        8192,
    )
    .unwrap();
    let root = tmp_root("hash");
    let (live, replay) = live_then_replay(engine, &feeds, &root);
    assert_parity(&live, &replay, 160 * 16);
    let _ = std::fs::remove_dir_all(&root);
}

// Protects the same criterion with the real Core ML encoder and TDT decoder: identical
// token sequence and timestamp map on mini-m4 (needs the S1 model fetch).
#[cfg(target_os = "macos")]
#[test]
#[ignore = "Core ML: run on mini-m4 with `-- --ignored`"]
fn nemotron_tokens_match() {
    let models = std::env::var_os("PARLIQ_MODELS")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("parliq-models")))
        .unwrap()
        .join("nemotron-en");
    assert!(models.is_dir(), "no models at {}", models.display());
    let feeds: Feeds = Arc::default();
    let f = feeds.clone();
    let engine = EngineHandle::spawn(
        move || {
            let e = parliq_coreml::nemotron::NemotronEngine::load(&models, 160)?;
            e.prewarm()?;
            Ok(Rc::new(Recording {
                inner: Rc::new(e),
                feeds: f,
            }) as Rc<dyn SpeechEngine>)
        },
        8192,
    )
    .unwrap();
    let root = tmp_root("nemotron");
    let (live, replay) = live_then_replay(engine, &feeds, &root);
    assert_parity(&live, &replay, 160 * 16);
    let words: Vec<String> = live
        .transcript
        .text
        .split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .collect();
    assert_eq!(words, ["hello", "world"], "{:?}", live.transcript.text);
    let _ = std::fs::remove_dir_all(&root);
}

/// Collects spool notices (tests only).
struct Notices(std::sync::mpsc::Sender<parliq_audio::spool::SpoolNotice>);

impl parliq_audio::spool::SpoolOutput for Notices {
    fn notice(&mut self, n: parliq_audio::spool::SpoolNotice) {
        let _ = self.0.send(n);
    }
}

// Protects M1 "killing the agent mid-take recovers its valid checkpointed prefix" and 06 /
// 03 "recovered takes are offered, never auto-pasted": after a kill, the checkpointed
// prefix is sealed, replayed with the same zero lead-in, stored and saved as a draft that
// Paste Last offers with a duplicate warning; the take stays Unconfirmed. An orphan spool
// take (its TakeAccepted lost) is recovered the same way, and a second start recovers
// nothing twice. The orphan's recreated row keeps its press time (bug: recovery stamped it
// with the recovery time, so recovered takes jumped to the top of History on every launch).
#[test]
fn killed_take_is_recovered_as_an_offered_draft() {
    use parliq_audio::spool::{SealKind, SpoolNotice};
    use parliq_core::{DumpId, ModelId, Sha256};
    use parliq_store::{
        AudioRowState, ModelRef, NewTake, OutputRowState, PasteLastSource, Store, StoreCmd,
        StoreOptions, TakeRowState, TargetApp,
    };

    let root = tmp_root("recover");
    let spool_root = root.join("takes");
    let model = ModelRef {
        id: ModelId::new("hash-test").unwrap(),
        sha256: Sha256([1; 32]),
    };
    // Session 1: two takes accepted and checkpointed, then the process dies.
    let (store, report) = Store::open(&root, StoreOptions::default()).unwrap();
    assert!(report.takes.is_empty());
    let h = store.handle();
    h.try_post(StoreCmd::RegisterModel {
        model: model.clone(),
        manifest: serde_json::json!({ "lead_in_ms": 160 }),
        at_ms: 1,
    })
    .unwrap();
    let (take, orphan) = (TakeId::new(), TakeId::new());
    h.try_post(StoreCmd::TakeAccepted(Box::new(NewTake {
        take,
        dump: DumpId::new(),
        audio_artifact: parliq_core::AudioArtifactId::new(),
        accepted_at_ms: 2,
        key_down_host_ns: clock(),
        settings_revision: None,
        rules_revision: None,
        resolved_settings: serde_json::json!({}),
        model: Some(model.clone()),
        target: TargetApp::default(),
    })))
    .unwrap();
    h.flush_blocking().unwrap();
    let (tx, notices) = std::sync::mpsc::channel();
    let mut cfg = SpoolConfig::new(&spool_root);
    cfg.queue_samples = 1 << 20; // both takes are fed at once, faster than real time
    let (writer, _handle, mut feed) = SpoolWriter::spawn(cfg, Box::new(Notices(tx))).unwrap();
    // Whole 100 ms blocks, so the checkpoint covers everything fed.
    let n = (LEAD + fixture().len()).div_ceil(1_600) * 1_600;
    let pcm: Vec<i16> = (0..n as u64)
        .map(|i| (signal(i) * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16)
        .collect();
    for (g, t) in [(1, take), (2, orphan)] {
        feed.open(t, GestureId(g), clock(), "fixture");
        feed.pcm(t, 0, &pcm);
        feed.accept(t);
    }
    let mut checkpointed = 0;
    while checkpointed < 2 {
        match notices.recv_timeout(Duration::from_secs(5)).unwrap() {
            SpoolNotice::AcceptedCheckpoint { through, .. } if through.0 == n as u64 => {
                checkpointed += 1;
            }
            _ => {}
        }
    }
    // The kill: nothing is drained, sealed, joined or checkpointed from here on.
    std::mem::forget(writer);
    std::mem::forget(feed);
    std::mem::forget(store);

    // Session 2: startup recovery.
    let (store, report) = Store::open(&root, StoreOptions::default()).unwrap();
    assert_eq!(report.takes.len(), 1, "the store knew only `take`");
    let feeds: Feeds = Arc::default();
    let f = feeds.clone();
    let engine = EngineHandle::spawn(
        move || {
            Ok(Rc::new(Recording {
                inner: Rc::new(HashEngine(caps(160))),
                feeds: f,
            }) as Rc<dyn SpeechEngine>)
        },
        8192,
    )
    .unwrap();
    let job = |report| recovery::RecoveryJob {
        dirs: parliq_audio::spool::take_dirs(&spool_root).unwrap(),
        report,
        store: store.handle(),
        reader: store.reader().unwrap(),
        engine: engine.clone(),
        model: Some(model.clone()),
        language: None,
        busy: Arc::default(),
    };
    let texts: Vec<String> = job(report).run().into_iter().map(|(_, t)| t).collect();
    store.handle().flush_blocking().unwrap();
    assert_eq!(texts.len(), 2, "both takes offered as drafts");

    // The engine saw the lead-in zeros, then exactly the checkpointed prefix.
    let mut want: Vec<f32> = vec![0.0; 160 * 16];
    want.extend(pcm.iter().map(|&q| parliq_audio::capture::pcm16_to_f32(q)));
    for fed in feeds.lock().unwrap().iter() {
        assert!(
            fed.input
                .iter()
                .zip(&want)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        assert_eq!(fed.input.len(), want.len());
    }
    // Sealed to the prefix, never complete.
    for e in spool::scan(&spool_root).unwrap() {
        let ScanEntry::Recovered(r) = e else {
            panic!("unexpected {e:?}")
        };
        assert!(matches!(
            r.state,
            RecoveredState::Sealed {
                kind: SealKind::Partial,
                ..
            }
        ));
        assert_eq!(r.through.0, n as u64);
    }
    let reader = store.reader().unwrap();
    for t in [take, orphan] {
        let row = reader.take(t).unwrap().expect("take row");
        assert_eq!(
            (row.state, row.output, row.audio),
            (
                TakeRowState::Partial,
                OutputRowState::Unconfirmed,
                AudioRowState::Partial
            ),
            "possible-post, never rewritten to draft"
        );
    }
    // History order (13 §3.3.2): the orphan's recreated row keeps its press time (the
    // TakeId's ULID), not the recovery time, so old takes don't jump to the top.
    let orphan_row = reader.take_detail(orphan).unwrap().expect("orphan row");
    assert_eq!(orphan_row.accepted_at_ms, orphan.0.timestamp_ms() as i64);
    let last = reader
        .paste_last()
        .unwrap()
        .expect("recovered draft offered");
    assert!(matches!(last.source, PasteLastSource::Draft { .. }));
    assert!(last.may_duplicate);
    assert!(texts.contains(&last.text));

    // Another start: nothing left to recover, nothing offered twice.
    drop(reader);
    drop(store);
    let (store2, report2) = Store::open(&root, StoreOptions::default()).unwrap();
    assert!(report2.takes.is_empty());
    let again = recovery::RecoveryJob {
        dirs: parliq_audio::spool::take_dirs(&spool_root).unwrap(),
        report: report2,
        store: store2.handle(),
        reader: store2.reader().unwrap(),
        engine: engine.clone(),
        model: Some(model.clone()),
        language: None,
        busy: Arc::default(),
    }
    .run();
    assert!(again.is_empty());
    let _ = std::fs::remove_dir_all(&root);
}

// Protects the 14 M4 row "settings changes without a restart" and 02b's "a change governs
// the next take": a revision committed during a press leaves that gesture alone, and the
// next press uses it (a 2 s hold threshold turns a 0.9 s press into a short press).
#[test]
fn settings_apply_to_the_next_take() {
    let engine = EngineHandle::spawn(
        || Ok(Rc::new(HashEngine(caps(160))) as Rc<dyn SpeechEngine>),
        8192,
    )
    .unwrap();
    let root = tmp_root("settings");
    let rig = Rig::start(engine, &root);
    let mut slow = parliq_core::SettingsV1::default();
    slow.input.hold_ms = 2_000;
    rig.mailbox.post(edge(Edge::TalkDown));
    // Committed while the press is still arming: applied now, it would make this 1.2 s
    // press short; it must wait for the next press.
    thread::sleep(Duration::from_millis(100));
    rig.mailbox.post(Event::Settings {
        revision: parliq_core::SettingsRevision::new(2).unwrap(),
        settings: Arc::new(slow),
    });
    thread::sleep(Duration::from_millis(1_100));
    rig.mailbox.post(edge(Edge::TalkUp));
    wait("first take", 30, || {
        rig.texts.lock().unwrap().first().cloned()
    });
    thread::sleep(Duration::from_millis(500));
    rig.mailbox.post(edge(Edge::TalkDown));
    thread::sleep(Duration::from_millis(900));
    rig.mailbox.post(edge(Edge::TalkUp));
    thread::sleep(Duration::from_millis(1_500));
    assert_eq!(
        rig.texts.lock().unwrap().len(),
        1,
        "0.9 s is a short press under the new 2 s threshold"
    );
    rig.stop();
    let _ = std::fs::remove_dir_all(&root);
}

// review 2026-11-28 B10: Quit while a take is held with an async EditorSurface installed
// must persist the interrupted take's draft synchronously into History before Quit drain
// completes (never exiting before an async UI autosave arrives).
#[test]
fn quit_saves_interrupted_draft_synchronously_even_with_editor() {
    use parliq_core::{ModelId, Sha256};
    use parliq_platform::{
        Destination, EditorAvailability, EditorCommand, EditorContext, EditorSink, EditorSurface,
        EditorTake, Preview,
    };
    use parliq_store::{ModelRef, Store, StoreOptions};

    struct SilentEditor;
    impl EditorSurface for SilentEditor {
        fn set_sink(&self, _: EditorSink) {}
        // Intentionally never emits EditorEvent::Saved (simulating Rune main thread not
        // getting a turn before Quit terminates the process).
        fn insert_take(&self, _: EditorTake) {}
        fn set_visible(&self, _: bool, _: Option<Destination>) {}
        fn restore(&self, _: String, _: u64) {}
        fn preview(&self, _: Option<Preview>) {}
        fn command(&self, _: EditorCommand) {}
        fn send_result(&self, _: bool) {}
        fn context(&self) -> Option<EditorContext> {
            None
        }
        fn availability(&self) -> EditorAvailability {
            EditorAvailability::Available
        }
    }

    let engine = EngineHandle::spawn(
        || Ok(Rc::new(HashEngine(caps(160))) as Rc<dyn SpeechEngine>),
        8192,
    )
    .unwrap();
    let root = tmp_root("quit-editor-draft");
    let (store, _) = Store::open(&root, StoreOptions::default()).unwrap();
    let model = ModelRef {
        id: ModelId::new("hash-test").unwrap(),
        sha256: Sha256([2; 32]),
    };
    let texts = Arc::new(Mutex::new(Vec::new()));
    let mut coord = Coordinator::new(
        engine,
        Arc::new(NullHud::default()),
        Box::new(|_| {}),
        Box::new(TextSink(texts)),
        clock,
    );
    coord.set_editor(Arc::new(SilentEditor));
    coord.set_store(
        store.handle(),
        store.reader().ok(),
        model,
        serde_json::json!({}),
    );
    let (writer, handle, feed) = SpoolWriter::spawn(
        SpoolConfig::new(root.join("takes")),
        Box::new(SpoolBridge(coord.mailbox())),
    )
    .unwrap();
    coord.set_spool(handle);
    let capture = CaptureHandle::spawn_with_spool(
        || FixtureDriver {
            sink: Arc::default(),
            run: Arc::default(),
            worker: None,
            epoch: 0,
        },
        CaptureConfig::new(clock),
        Box::new(coord.capture_bridge()),
        Some(feed),
    )
    .unwrap();
    coord.set_capture(capture);
    let mailbox = coord.mailbox();
    let run = thread::spawn(move || coord.run());

    mailbox.post(edge(Edge::TalkDown));
    thread::sleep(Duration::from_millis(900));
    let (tx, rx) = std::sync::mpsc::channel();
    mailbox.post(Event::Quit {
        done: Box::new(move || {
            let _ = tx.send(());
        }),
    });
    assert!(
        rx.recv_timeout(Duration::from_secs(3)).is_ok(),
        "quit drain must settle promptly"
    );
    let (ex_tx, ex_rx) = std::sync::mpsc::channel();
    mailbox.post(Event::Exit {
        done: Box::new(move || {
            let _ = ex_tx.send(());
        }),
    });
    let _ = ex_rx.recv_timeout(Duration::from_secs(3));
    let _ = run.join();
    writer.shutdown();
    store.handle().flush_blocking().unwrap();

    let drafts = store.reader().unwrap().recent_drafts(10).unwrap();
    assert_eq!(
        drafts.len(),
        1,
        "interrupted take's draft must be durably stored during Quit even if editor didn't autosave"
    );
    assert!(!drafts[0].text.is_empty());
    drop(store);
    let _ = std::fs::remove_dir_all(&root);
}
