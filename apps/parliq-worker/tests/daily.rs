//! The daily worker engine through its real process boundary (04 §5.2): the agent's
//! `EngineHandle` with a `parliq_labs::daily::DailyWorkerEngine` loader, driving the built
//! `parliq-worker` binary in the daily role with the `synthetic-stall` backend.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use parliq_core::{FallbackReason, ModelId, ReleaseFence, ResidencyState, SampleIndex, TakeId};
use parliq_engine::{
    BiasContext, Dwell, EngineCapabilities, EngineHandle, InferencePriority, Loader,
    PunctuationSupport, ResidentOptions, SpeechEngine, StreamingMode, VocabularySupport,
};
use parliq_ipc::worker::VerifiedModelInput;
use parliq_labs::daily::{DailyWorkerEngine, DailyWorkerSpec};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_parliq-worker");
const ROOT_SHA: &str = "00000000000000000000000000000000000000000000000000000000000000bb";

fn root(name: &str, exit_once: Option<&Path>) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pq-daily-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::json!({
            "id": "synthetic",
            "adapter_id": "synthetic-stall",
            "root_sha256": ROOT_SHA,
            "stall_ms": 0,
            "text": "daily words",
            "exit_once": exit_once,
        })
        .to_string(),
    )
    .unwrap();
    dir
}

fn spec(root: &Path) -> DailyWorkerSpec {
    DailyWorkerSpec {
        exe: EXE.into(),
        model: VerifiedModelInput {
            model: ModelId::new("synthetic").unwrap(),
            root_sha256: ROOT_SHA.parse().unwrap(),
            adapter_id: "synthetic-stall".into(),
            root: root.to_path_buf(),
        },
        caps: EngineCapabilities {
            model_id: "synthetic".into(),
            model_sha256: ROOT_SHA.into(),
            adapter_id: "synthetic-stall",
            backend: "synthetic",
            streaming: StreamingMode::None,
            languages: vec!["en".into()],
            auto_language_detect: false,
            vocabulary: VocabularySupport::None,
            emits_token_confidence: false,
            emits_alternates: false,
            emits_word_timestamps: false,
            supports_cadence_switch: false,
            concurrent_sessions: 1,
            punctuation: PunctuationSupport::None,
            lead_in_ms: 0,
        },
        threads: None,
        env: Vec::new(),
    }
}

/// A resident engine whose loader starts daily workers; returns it and every worker PID.
fn engine(spec: DailyWorkerSpec, dwell: Dwell) -> (EngineHandle, Arc<Mutex<Vec<u32>>>) {
    let pids: Arc<Mutex<Vec<u32>>> = Arc::default();
    let seen = pids.clone();
    let loader: Loader = Box::new(move || {
        let e = DailyWorkerEngine::load(spec.clone())?;
        seen.lock().unwrap().extend(e.pid());
        Ok(Rc::new(e) as Rc<dyn SpeechEngine>)
    });
    let h = EngineHandle::spawn_resident(
        loader,
        ResidentOptions {
            queue: 4096,
            dwell,
            thread_init: None,
        },
    )
    .unwrap();
    (h, pids)
}

/// One accepted take of `secs` seconds pushed in 10 ms blocks.
fn take(
    h: &EngineHandle,
    secs: usize,
) -> Result<parliq_core::Transcript, parliq_engine::EngineError> {
    let id = TakeId::new();
    h.begin(id, BiasContext::default(), InferencePriority::Dictation)?;
    let n = secs * 16_000;
    for start in (0..n).step_by(160) {
        h.push(id, SampleIndex(start as u64), vec![0.01; 160])?;
    }
    let end = SampleIndex(n as u64);
    h.finalize(
        id,
        ReleaseFence {
            key_up_sample: end,
            fence_sample: end,
            key_up_host_ns: 0,
            extended_for_speech: false,
        },
    )?
    .wait()
}

fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(10), "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// Protects 04 §5.2 residency for the daily worker: a press from Parked spawns the worker
// and the take comes back through it; parking (the dwell) ends the worker process, so its
// model memory is reclaimed; the next press starts a new one.
#[test]
fn daily_worker_follows_residency() {
    let (h, pids) = engine(
        spec(&root("residency", None)),
        Dwell::After(Duration::from_millis(300)),
    );
    assert_eq!(h.residency(), ResidencyState::Parked);
    let t = take(&h, 2).unwrap();
    assert_eq!((t.text.as_str(), t.fallback_reason), ("daily words", None));
    assert_eq!(t.audio_end, SampleIndex(32_000));
    let first = pids.lock().unwrap()[0];
    assert!(alive(first));
    wait_until("parked", || h.residency() == ResidencyState::Parked);
    wait_until("worker exited after the park", || !alive(first));
    assert_eq!(take(&h, 1).unwrap().text, "daily words");
    let all = pids.lock().unwrap().clone();
    assert_eq!(all.len(), 2, "the next press loaded a new worker");
    assert!(h.shutdown(Duration::from_secs(5)));
}

// Protects AGENTS.md "never lose a take" for the daily worker: the worker dies mid-take,
// the take still returns its text through the engine thread's one fenced replay on a fresh
// worker, marked BackendRecovery (never a silent loss, never a second delivery).
#[test]
fn worker_crash_mid_take_is_replayed() {
    let marker = std::env::temp_dir().join(format!("pq-daily-crash-marker-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let (h, pids) = engine(spec(&root("crash", Some(&marker))), Dwell::KeepHot);
    let t = take(&h, 3).unwrap();
    assert!(marker.exists(), "the first worker exited mid-take");
    assert_eq!(t.text, "daily words");
    assert_eq!(t.fallback_reason, Some(FallbackReason::BackendRecovery));
    let all = pids.lock().unwrap().clone();
    assert_eq!(
        all.len(),
        1,
        "the replay respawned inside the loaded engine"
    );
    // The engine stays usable: the next take runs on the respawned worker.
    assert_eq!(take(&h, 1).unwrap().fallback_reason, None);
    let _ = std::fs::remove_file(&marker);
    assert!(h.shutdown(Duration::from_secs(5)));
}
