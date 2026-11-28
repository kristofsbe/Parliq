//! The resident engine thread end to end, with a stand-in model that counts the audio it
//! hears and how many copies of itself are alive (04 §7.1, S5).
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

use parliq_core::{
    AudioFrame, InferenceStats, ReleaseFence, ResidencyState, SampleIndex, TakeId, Transcript,
};
use parliq_engine::{
    BiasContext, CancelToken, Dwell, EngineCapabilities, EngineError, EngineHandle, EngineSession,
    InferencePriority, Loader, PunctuationSupport, ResidentOptions, SpeechEngine, StreamCadence,
    StreamUpdate, StreamingMode, VocabularySupport,
};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Counting {
    caps: EngineCapabilities,
    alive: Arc<AtomicUsize>,
}

impl Drop for Counting {
    fn drop(&mut self) {
        self.alive.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Session {
    _engine: Rc<Counting>,
    heard: u64,
}

impl SpeechEngine for Counting {
    fn capabilities(&self) -> &EngineCapabilities {
        &self.caps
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
        Ok(Box::new(Session {
            _engine: self,
            heard: 0,
        }))
    }
}

impl EngineSession for Session {
    fn push_lead_in(&mut self) -> Result<(), EngineError> {
        Ok(())
    }
    fn push(&mut self, f: AudioFrame<'_>) -> Result<Option<StreamUpdate>, EngineError> {
        self.heard += f.samples.len() as u64;
        Ok(None)
    }
    fn first_word_start(&self) -> Option<SampleIndex> {
        None
    }
    fn set_cadence(&mut self, _: StreamCadence) {}
    fn finalize(self: Box<Self>, _: ReleaseFence) -> Result<Transcript, EngineError> {
        Ok(Transcript {
            text: self.heard.to_string(),
            words: Vec::new(),
            language: None,
            audio_end: SampleIndex(self.heard),
            fallback_reason: None,
            stats: InferenceStats::default(),
        })
    }
    fn cancel(self: Box<Self>) {}
}

fn caps() -> EngineCapabilities {
    EngineCapabilities {
        model_id: "counting".into(),
        model_sha256: String::new(),
        adapter_id: "counting",
        backend: "test",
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
        lead_in_ms: 0,
    }
}

fn spawn(alive: &Arc<AtomicUsize>, loads: &Arc<AtomicUsize>, dwell: Dwell) -> EngineHandle {
    let (alive, loads) = (alive.clone(), loads.clone());
    let loader: Loader = Box::new(move || {
        loads.fetch_add(1, Ordering::SeqCst);
        alive.fetch_add(1, Ordering::SeqCst);
        // A slow load: the take's audio must queue behind it.
        std::thread::sleep(Duration::from_millis(30));
        Ok(Rc::new(Counting {
            caps: caps(),
            alive: alive.clone(),
        }) as Rc<dyn SpeechEngine>)
    });
    EngineHandle::spawn_resident(
        loader,
        ResidentOptions {
            queue: 64,
            dwell,
            thread_init: None,
        },
    )
    .expect("engine thread")
}

fn take(engine: &EngineHandle, blocks: u64) -> Transcript {
    let id = TakeId::new();
    engine
        .begin(id, BiasContext::default(), InferencePriority::Dictation)
        .expect("begin");
    for i in 0..blocks {
        engine
            .push(id, SampleIndex(i * 160), vec![0.0; 160])
            .expect("push");
    }
    let fence = ReleaseFence {
        key_up_sample: SampleIndex(blocks * 160),
        fence_sample: SampleIndex(blocks * 160),
        key_up_host_ns: 0,
        extended_for_speech: false,
    };
    engine
        .finalize(id, fence)
        .expect("finalize")
        .wait()
        .expect("transcript")
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

// Protects 04 §7.1 "Launch into Parked" and the S5 park/reload cycle: 0 weights at launch,
// a take from Parked keeps every sample pushed during the load, the dwell drops the model,
// and the next take reloads it.
#[test]
fn parked_take_reload_cycle() {
    let alive = Arc::new(AtomicUsize::new(0));
    let loads = Arc::new(AtomicUsize::new(0));
    let engine = spawn(&alive, &loads, Dwell::After(Duration::from_millis(150)));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    assert!(engine.observe_residency(Box::new(move |st| {
        s.lock().expect("observer log").push(st)
    })));
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(engine.residency(), ResidencyState::Parked);
    assert_eq!(alive.load(Ordering::SeqCst), 0, "no weights at launch");

    assert_eq!(take(&engine, 50).text, "8000");
    wait_for("warm", || engine.residency() == ResidencyState::Warm);
    assert_eq!(alive.load(Ordering::SeqCst), 1);

    wait_for("park", || engine.residency() == ResidencyState::Parked);
    assert_eq!(alive.load(Ordering::SeqCst), 0, "park drops the model");

    assert_eq!(take(&engine, 10).text, "1600");
    assert_eq!(loads.load(Ordering::SeqCst), 2);
    use ResidencyState::*;
    wait_for("second warm", || seen.lock().expect("log").len() >= 7);
    assert_eq!(
        seen.lock().expect("log")[..7],
        [Loading, Active, Warm, Parked, Loading, Active, Warm]
    );
}

// Protects R2b: an abandoned press from Parked returns to Parked after the load, and a
// memory-pressure Warn parks a Warm model with Keep hot (04 §7.2).
#[test]
fn abandon_and_pressure_park() {
    let alive = Arc::new(AtomicUsize::new(0));
    let loads = Arc::new(AtomicUsize::new(0));
    let engine = spawn(&alive, &loads, Dwell::KeepHot);
    let id = TakeId::new();
    engine
        .begin(id, BiasContext::default(), InferencePriority::Dictation)
        .expect("begin");
    engine.abandon(id).expect("abandon");
    wait_for("load", || loads.load(Ordering::SeqCst) == 1);
    wait_for("park after abandon", || {
        engine.residency() == ResidencyState::Parked && alive.load(Ordering::SeqCst) == 0
    });

    assert_eq!(take(&engine, 5).text, "800");
    wait_for("warm", || engine.residency() == ResidencyState::Warm);
    engine.memory_pressure(parliq_core::PressureLevel::Warn);
    wait_for("park on warn", || {
        engine.residency() == ResidencyState::Parked && alive.load(Ordering::SeqCst) == 0
    });
}

// Protects the desk-1 CUDA exit abort (ADR-095): `shutdown` returns only after the engine
// thread has ended, with the Keep-hot model and a live take's session dropped on it, and
// every handle is dead afterwards.
#[test]
fn shutdown_drops_the_model_on_the_engine_thread_before_returning() {
    let alive = Arc::new(AtomicUsize::new(0));
    let loads = Arc::new(AtomicUsize::new(0));
    let engine = spawn(&alive, &loads, Dwell::KeepHot);
    assert_eq!(take(&engine, 5).text, "800");
    let open = TakeId::new();
    engine
        .begin(open, BiasContext::default(), InferencePriority::Dictation)
        .expect("begin");
    let other = engine.clone();
    assert!(engine.shutdown(Duration::from_secs(5)), "thread ended");
    assert_eq!(alive.load(Ordering::SeqCst), 0, "model and session dropped");
    assert!(matches!(other.prewarm(), Err(EngineError::Disconnected)));
    assert!(
        !other.shutdown(Duration::from_millis(10)),
        "only one shutdown waits"
    );
}

// Protects the daily-model switch (04 §7.1 `Warm → Unloaded`, ADR-108): a switch drops a
// Warm model at once, a take that is using the model finishes on it and the model goes when
// it ends, and in both cases the engine is Parked again and the next take loads anew.
#[test]
fn model_switch_drops_the_old_model() {
    let alive = Arc::new(AtomicUsize::new(0));
    let loads = Arc::new(AtomicUsize::new(0));
    let engine = spawn(&alive, &loads, Dwell::KeepHot);
    assert_eq!(take(&engine, 5).text, "800");
    wait_for("warm", || engine.residency() == ResidencyState::Warm);
    engine.model_changed().expect("switch");
    wait_for("dropped while warm", || {
        engine.residency() == ResidencyState::Parked && alive.load(Ordering::SeqCst) == 0
    });
    // A switch mid-take: the take finishes on the model it began with.
    let id = TakeId::new();
    engine
        .begin(id, BiasContext::default(), InferencePriority::Dictation)
        .expect("begin");
    engine
        .push(id, SampleIndex(0), vec![0.0; 160])
        .expect("push");
    engine.model_changed().expect("switch");
    engine
        .push(id, SampleIndex(160), vec![0.0; 160])
        .expect("push");
    let fence = ReleaseFence {
        key_up_sample: SampleIndex(320),
        fence_sample: SampleIndex(320),
        key_up_host_ns: 0,
        extended_for_speech: false,
    };
    let t = engine
        .finalize(id, fence)
        .expect("finalize")
        .wait()
        .expect("text");
    assert_eq!(t.text, "320");
    wait_for("dropped after the take", || {
        engine.residency() == ResidencyState::Parked && alive.load(Ordering::SeqCst) == 0
    });
    assert_eq!(take(&engine, 1).text, "160");
    assert_eq!(loads.load(Ordering::SeqCst), 3);
}
