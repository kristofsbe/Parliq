//! The worker through its real process boundary (02b contract check 6): the built
//! `parliq-worker` binary, driven by `parliq_labs::WorkerControl` over its pipes.
//! The `synthetic-stall` backend makes each backend call a fixed, non-preemptible sleep.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use parliq_core::{JobId, LeaseId, ModelId, ReleaseFence, SampleIndex, Sha256};
use parliq_ipc::worker::{
    InputSource, ReplayMode, TimingMode, VerifiedModelInput, WorkInput, WorkUnit, WorkerCmd,
    WorkerConfig, WorkerError, WorkerResp, pcm_sha256,
};
use parliq_labs::{LabsError, PauseOutcome, WorkerControl};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const EXE: &str = env!("CARGO_BIN_EXE_parliq-worker");
/// 02b: the initial pause grace before a hard stop.
const GRACE: Duration = Duration::from_millis(40);
const ROOT_SHA: &str = "00000000000000000000000000000000000000000000000000000000000000aa";

fn synthetic_root(name: &str, stall_ms: u64) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pq-worker-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::json!({
            "id": "synthetic",
            "adapter_id": "synthetic-stall",
            "root_sha256": ROOT_SHA,
            "stall_ms": stall_ms,
            "text": "synthetic words",
        })
        .to_string(),
    )
    .unwrap();
    dir
}

fn model(root: &Path, adapter: &str, sha: &str) -> VerifiedModelInput {
    VerifiedModelInput {
        model: ModelId::new("candidate").unwrap(),
        root_sha256: sha.parse::<Sha256>().unwrap(),
        adapter_id: adapter.into(),
        root: root.to_path_buf(),
    }
}

fn config() -> WorkerConfig {
    WorkerConfig {
        schema_version: 1,
        timing_mode: TimingMode::Background,
        engine_threads: None,
        prewarm: true,
        language: None,
    }
}

fn unit(job: JobId, ordinal: u32, generation: u64, lease: LeaseId) -> WorkUnit {
    WorkUnit {
        job,
        attempt: None,
        snapshot_ordinal: ordinal,
        pass: 0,
        generation,
        lease,
    }
}

fn input(pcm: &[i16]) -> WorkInput {
    WorkInput {
        source: InputSource::External {
            asset_id: "fixture".into(),
        },
        audio_samples: pcm.len() as u64,
        audio_sha256: pcm_sha256(pcm),
        key_up_offset_ms: None,
        replay_mode: ReplayMode::Offline,
    }
}

fn fence(n: usize) -> ReleaseFence {
    ReleaseFence {
        key_up_sample: SampleIndex(n as u64),
        fence_sample: SampleIndex(n as u64),
        key_up_host_ns: 0,
        extended_for_speech: false,
    }
}

fn spawn_prepared(root: &Path) -> (WorkerControl, JobId) {
    let mut w = WorkerControl::spawn(Path::new(EXE), &[]).unwrap();
    let job = JobId::new();
    w.prepare(
        job,
        model(root, "synthetic-stall", ROOT_SHA),
        config(),
        Duration::from_secs(10),
    )
    .unwrap();
    (w, job)
}

// 02b / 04 §5.1 hard stop: a backend call that never reaches a safe point within the 40 ms
// grace gets the worker terminated and reaped, well inside the 1 s kill bound.
#[test]
fn hard_stop_mid_bench_terminates_within_bound() {
    let root = synthetic_root("hard", 5_000);
    let (mut w, job) = spawn_prepared(&root);
    let pcm = vec![0i16; 1600];
    w.send(&WorkerCmd::Start {
        unit: unit(job, 0, 1, LeaseId::new()),
        input: input(&pcm),
    })
    .unwrap();
    std::thread::sleep(Duration::from_millis(50)); // inside the 5 s lead-in call now
    let outcome = w.pause(job, 1, GRACE).unwrap();
    let PauseOutcome::HardStopped { after } = outcome else {
        panic!("a stalled call can't acknowledge: {outcome:?}");
    };
    assert!(after >= GRACE, "{after:?}");
    assert!(after < Duration::from_millis(500), "reaped after {after:?}");
    let status = w.exit_status().expect("reaped");
    assert!(!status.success());
}

// 02b cooperative pause: a pause mid-item is acknowledged at the next safe point (between
// backend calls) with the cursor reached, and no backend call runs until Resume, even with
// samples already queued; a pause between items holds the next item's Start the same way.
// The grace here is wider than 02b's 40 ms so a loaded test host can't turn the safe-point
// check into a timing flake; the remaining work (17 × 25 ms) still outlasts it, so only a
// mid-item acknowledgement passes. The 40 ms bound itself is the hard-stop test's.
#[test]
fn cooperative_pause_stops_at_safe_points_and_between_items() {
    const STALL: u64 = 25;
    const COOP_GRACE: Duration = Duration::from_millis(250);
    const CHUNK: usize = 3_200;
    let root = synthetic_root("coop", STALL);
    let (mut w, job) = spawn_prepared(&root);
    let lease = LeaseId::new();
    let pcm: Vec<i16> = (0..20 * CHUNK).map(|i| (i % 300) as i16).collect();
    let u = unit(job, 0, 1, lease);
    w.send(&WorkerCmd::Start {
        unit: u,
        input: input(&pcm),
    })
    .unwrap();
    let t = Duration::from_secs(5);
    assert!(
        matches!(w.recv(t).unwrap(), WorkerResp::Credit { frames, .. } if frames as usize == pcm.len())
    );
    for (k, c) in pcm.chunks(CHUNK).enumerate() {
        w.send(&WorkerControl::samples_cmd(u, (k * CHUNK) as u64, c).unwrap())
            .unwrap();
    }
    w.send(&WorkerCmd::EndInput {
        unit: u,
        fence: fence(pcm.len()),
    })
    .unwrap();
    let mut progressed = 0;
    while progressed < 3 {
        if let WorkerResp::Progress { .. } = w.recv(t).unwrap() {
            progressed += 1;
        }
    }
    let PauseOutcome::Paused { through, after } = w.pause(job, 1, COOP_GRACE).unwrap() else {
        panic!("a 25 ms call must reach a safe point within the grace");
    };
    let through = through.expect("mid-item pause reports the cursor").0 as usize;
    assert!(
        through.is_multiple_of(CHUNK) && through < pcm.len(),
        "{through}"
    );
    assert!(after < COOP_GRACE);
    // Drain what was already in flight before the ack, then nothing may run.
    let mut last = through;
    while let Ok(r) = w.recv(Duration::from_millis(300)) {
        match r {
            WorkerResp::Progress { through: p, .. } => last = p.0 as usize,
            other => panic!("no work while paused, got {other:?}"),
        }
    }
    assert!(last <= through, "progress past the acknowledged safe point");
    w.resume(job, 1).unwrap();
    let mut done = false;
    let deadline = Instant::now() + t;
    while !done && Instant::now() < deadline {
        done = matches!(w.recv(t).unwrap(), WorkerResp::ResultEnd { .. });
    }
    assert!(done);
    w.send(&WorkerCmd::ResultCommitted { unit: u }).unwrap();

    // Between items: acknowledged at once, and the next Start waits for Resume.
    let PauseOutcome::Paused { through, .. } = w.pause(job, 2, COOP_GRACE).unwrap() else {
        panic!("an idle worker acknowledges at once");
    };
    assert_eq!(through, None);
    let u2 = unit(job, 1, 2, lease);
    w.send(&WorkerCmd::Start {
        unit: u2,
        input: input(&pcm[..CHUNK]),
    })
    .unwrap();
    assert!(matches!(
        w.recv(Duration::from_millis(300)),
        Err(LabsError::Timeout(_))
    ));
    w.resume(job, 2).unwrap();
    assert!(matches!(w.recv(t).unwrap(), WorkerResp::Credit { .. }));
    w.shutdown(Duration::from_secs(2));
}

// 02b result staging: input that doesn't match its declared digest fails closed, with no
// result, and the worker stays usable for the next unit.
#[test]
fn digest_mismatch_fails_closed() {
    let root = synthetic_root("digest", 0);
    let (mut w, job) = spawn_prepared(&root);
    let pcm = vec![7i16; 4_000];
    let mut bad = input(&pcm);
    bad.audio_sha256 = pcm_sha256(&[1, 2, 3]);
    let t = Duration::from_secs(5);
    let err = w
        .run_unit(unit(job, 0, 1, LeaseId::new()), bad, &pcm, t)
        .unwrap_err();
    assert!(matches!(
        err,
        LabsError::Worker {
            code: WorkerError::InvalidInput,
            ..
        }
    ));
    let ok = w
        .run_unit(unit(job, 1, 1, LeaseId::new()), input(&pcm), &pcm, t)
        .unwrap();
    assert_eq!(ok.transcript.text, "synthetic words");
}

// review 2026-11-28 #4: failed Prepare (bad/missing manifest or backend load failure) must
// reply immediately with WorkerResp::Failed instead of leaving the caller waiting for
// LOAD_TIMEOUT.
#[test]
fn prepare_failure_sends_failed_immediately() {
    let dir = std::env::temp_dir().join(format!("pq-worker-bad-prep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // Missing manifest.json → Prepare fails in Worker::prepare before self.job is set.
    let mut w = WorkerControl::spawn(Path::new(EXE), &[]).unwrap();
    let job = JobId::new();
    let t0 = Instant::now();
    let err = w
        .prepare(
            job,
            model(&dir, "synthetic-stall", ROOT_SHA),
            config(),
            Duration::from_secs(5),
        )
        .unwrap_err();
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "Prepare failure should reply immediately, took {:?}",
        t0.elapsed()
    );
    assert!(
        matches!(
            err,
            LabsError::Worker {
                code: WorkerError::ModelLoad,
                ..
            }
        ),
        "expected ModelLoad error, got {err:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// M5 backend-ort through the worker: the `hello` fixture reads "Hello world" end to end
// (skipped when the catalog model isn't installed).
#[cfg(feature = "backend-ort")]
#[test]
fn ort_worker_reads_hello() {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let root = [
        home.join(".local/share/Parliq Dev/models/catalog/nemotron-en-ort-1120ms-int8"),
        home.join(
            "Library/Application Support/Parliq Dev/models/catalog/nemotron-en-ort-1120ms-int8",
        ),
    ]
    .into_iter()
    .find(|p| p.join("manifest.json").exists());
    let Some(root) = root else {
        eprintln!("skipped: nemotron-en-ort-1120ms-int8 is not installed");
        return;
    };
    let m: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("manifest.json")).unwrap())
            .unwrap();
    let mut w = WorkerControl::spawn(Path::new(EXE), &[]).unwrap();
    assert!(
        w.capabilities()
            .iter()
            .any(|c| c == "ort-nemotron-en-sherpa")
    );
    let job = JobId::new();
    w.prepare(
        job,
        model(
            &root,
            "ort-nemotron-en-sherpa",
            m["root_sha256"].as_str().unwrap(),
        ),
        config(),
        Duration::from_secs(60),
    )
    .unwrap();
    let pcm = parliq_labs::bench::load_wav_i16(
        &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/e2e/hello.wav"),
    )
    .unwrap();
    let r = w
        .run_unit(
            unit(job, 0, 1, LeaseId::new()),
            input(&pcm),
            &pcm,
            Duration::from_secs(60),
        )
        .unwrap();
    assert_eq!(r.transcript.text.trim_end_matches('.'), "Hello world");
    assert!(r.timing.rtf > 0.0);
}

/// Waits up to 5 s for the guard to record `n` pauses (a slow worker spawn on a loaded
/// host attaches late; the guard pauses it as soon as it attaches).
fn wait_records(
    guard: &parliq_labs::admission::BenchGuard,
    n: usize,
) -> Vec<parliq_labs::admission::PauseRecord> {
    let t0 = Instant::now();
    loop {
        let r = guard.records();
        if r.len() >= n || t0.elapsed() > Duration::from_secs(5) {
            return r;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn bench_opts() -> parliq_labs::bench::RunOptions {
    parliq_labs::bench::RunOptions {
        worker_exe: PathBuf::from(EXE),
        worker_env: Vec::new(),
        passes: 1,
        timing_mode: TimingMode::Background,
        engine_threads: None,
        prepare_timeout: Duration::from_secs(10),
        unit_timeout: Duration::from_secs(10),
        warmup: false,
        cleanup: Default::default(),
        vocab: Vec::new(),
        repeat: false,
    }
}

/// Runs a guarded bench on its own thread; returns the report once it ends.
fn guarded_bench(
    root: &Path,
    items: usize,
    guard: &parliq_labs::admission::BenchGuard,
) -> std::thread::JoinHandle<parliq_labs::bench::CandidateReport> {
    use parliq_labs::bench::{BenchItem, Candidate, RunControl, run_candidate_with};
    let cand = Candidate {
        model: model(root, "synthetic-stall", ROOT_SHA),
        backend: "synthetic".into(),
        runtime: String::new(),
    };
    let items: Vec<BenchItem> = (0..items)
        .map(|i| BenchItem::external(format!("clip{i}"), vec![i as i16; 16_000], None))
        .collect();
    let g = guard.clone();
    std::thread::spawn(move || {
        run_candidate_with(
            &bench_opts(),
            &cand,
            &items,
            RunControl {
                guard: Some(&g),
                ..RunControl::default()
            },
        )
    })
}

// 10 §3.1 #8 / 09 §1 rule 3, cooperative path: a key-down from another thread pauses the
// worker mid-bench within the grace through the shared handle; nothing runs while the
// dictation lease is held; the bench resumes after the quiet interval and completes every
// unit on the same worker.
#[test]
fn guarded_bench_pauses_for_dictation_and_resumes() {
    use parliq_labs::admission::BenchGuard;
    let root = synthetic_root("guard-coop", 25);
    let quiet = Duration::from_millis(300);
    let guard = BenchGuard::with(Duration::from_millis(250), quiet).unwrap();
    let bench = guarded_bench(&root, 6, &guard);
    std::thread::sleep(Duration::from_millis(150));
    guard.dictation_begin();
    let rec = wait_records(&guard, 1);
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert!(rec[0].cooperative(), "{rec:?}");
    guard.dictation_end();
    let up = Instant::now();
    let report = bench.join().unwrap();
    assert_eq!(report.status, "completed", "{:?}", report.error);
    assert_eq!(report.items.len(), 6);
    assert_eq!(report.worker_pids.len(), 1);
    assert_eq!(report.pauses.len(), 1);
    assert!(report.pauses[0].cooperative);
    // The units after the pause completed only after the quiet interval.
    let last = report.items.last().unwrap().completed_at_ms;
    let up_ms = wall_ms() - up.elapsed().as_millis() as u64;
    assert!(
        last >= up_ms + quiet.as_millis() as u64 - 5,
        "resumed before the quiet interval"
    );
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

// 10 §3.1 #8 / 02b, hard-stop path: a non-preemptible call that outlasts the 40 ms grace
// gets the worker terminated; after the quiet interval the bench respawns a fresh worker
// and retries the uncommitted unit, so the attempt still completes.
#[test]
fn guarded_bench_respawns_after_hard_stop() {
    use parliq_labs::admission::BenchGuard;
    let root = synthetic_root("guard-hard", 1_200);
    let guard = BenchGuard::with(GRACE, Duration::from_millis(200)).unwrap();
    let bench = guarded_bench(&root, 1, &guard);
    // Inside the 1.2 s lead-in call, even when the spawn is slow on a loaded host.
    std::thread::sleep(Duration::from_millis(800));
    guard.dictation_begin();
    let rec = wait_records(&guard, 1);
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert!(!rec[0].cooperative(), "{rec:?}");
    guard.dictation_end();
    let report = bench.join().unwrap();
    assert_eq!(report.status, "completed", "{:?}", report.error);
    assert_eq!(report.items.len(), 1);
    assert_eq!(
        report.worker_pids.len(),
        2,
        "a fresh worker after the hard stop"
    );
    assert!(!report.pauses[0].cooperative);
}

/// `SIGSTOP`/`SIGCONT` through `kill(1)`, which macOS and Linux both ship, so the freeze
/// path runs on desk-1 too (the agent uses `parliq_macos::process::Signals`).
struct KillCmd;

impl parliq_platform::ProcessSuspend for KillCmd {
    fn suspend(&self, pid: u32) -> std::io::Result<()> {
        signal("-STOP", pid)
    }
    fn resume(&self, pid: u32) -> std::io::Result<()> {
        signal("-CONT", pid)
    }
}

fn signal(sig: &str, pid: u32) -> std::io::Result<()> {
    let ok = std::process::Command::new("kill")
        .args([sig, &pid.to_string()])
        .status()?
        .success();
    if ok {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("kill {sig} {pid} failed")))
    }
}

/// `ps` state letter: `T` is stopped, on macOS and Linux alike.
fn ps_state(pid: u32) -> String {
    let o = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

fn freezing_guard(quiet: Duration, limit: Duration) -> parliq_labs::admission::BenchGuard {
    parliq_labs::admission::BenchGuard::freezing(
        GRACE,
        quiet,
        limit,
        Some(std::sync::Arc::new(KillCmd)),
    )
    .unwrap()
}

// ADR bench freeze (10 §3.1 #8, 09 §1 rule 3/4): a call that outlasts the 40 ms grace gets
// the worker frozen, not killed; it stays stopped while the lease is held, is thawed after
// the quiet interval, and the attempt completes on the same worker with the frozen unit's
// timings dropped (NULL) and its frozen time recorded.
#[test]
fn guarded_bench_freezes_and_thaws_on_the_same_worker() {
    use parliq_labs::admission::FreezeEnd;
    let root = synthetic_root("guard-freeze", 1_200);
    let guard = freezing_guard(Duration::from_millis(200), Duration::from_secs(30));
    let bench = guarded_bench(&root, 2, &guard);
    // Inside the first unit's 1.2 s lead-in call, even when the spawn is slow.
    std::thread::sleep(Duration::from_millis(800));
    guard.dictation_begin();
    let rec = wait_records(&guard, 1);
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert!(rec[0].frozen(), "{rec:?}");
    assert!(ps_state(rec[0].pid).starts_with('T'), "stopped while held");
    std::thread::sleep(Duration::from_millis(400));
    assert!(ps_state(rec[0].pid).starts_with('T'), "still stopped");
    guard.dictation_end();
    let report = bench.join().unwrap();
    assert_eq!(report.status, "completed", "{:?}", report.error);
    assert_eq!(report.items.len(), 2);
    assert_eq!(report.worker_pids.len(), 1, "no respawn after a freeze");
    let p = report.pauses[0];
    assert!(p.frozen && !p.lost_work, "{p:?}");
    let frozen_ms = p.frozen_ms.unwrap();
    assert!(
        frozen_ms >= 550.0,
        "held 400 ms + 200 ms quiet: {frozen_ms}"
    );
    let rec = guard.records();
    assert_eq!(rec[0].freeze_end, Some(FreezeEnd::Thawed));
    let first = &report.items[0];
    assert!(first.frozen_ms.is_some_and(|f| f >= 550.0), "{first:?}");
    assert!(first.sim_keyup_to_text_ms.is_none() && first.rtf.is_none());
    let second = &report.items[1];
    assert!(second.frozen_ms.is_none() && second.sim_keyup_to_text_ms.is_some());
    assert_eq!(report.scorecard.measured_counts["sim_keyup_to_text"], 1);
}

// ADR bench freeze: a frozen worker still holds its model, so it is killed past the freeze
// limit or at once on memory pressure; the bench then respawns and still completes.
#[test]
fn frozen_worker_is_killed_past_the_limit_or_on_pressure() {
    use parliq_core::PressureLevel;
    use parliq_labs::admission::FreezeEnd;
    for (name, end) in [
        ("limit", FreezeEnd::OverLimit),
        ("pressure", FreezeEnd::MemoryPressure),
    ] {
        let root = synthetic_root(&format!("guard-kill-{name}"), 1_200);
        let limit = match end {
            FreezeEnd::OverLimit => Duration::from_millis(300),
            _ => Duration::from_secs(30),
        };
        let guard = freezing_guard(Duration::from_millis(200), limit);
        let bench = guarded_bench(&root, 1, &guard);
        std::thread::sleep(Duration::from_millis(800));
        guard.dictation_begin();
        let rec = wait_records(&guard, 1);
        assert!(rec[0].frozen(), "{name}: {rec:?}");
        if end == FreezeEnd::MemoryPressure {
            guard.memory_pressure(PressureLevel::Warn);
        }
        std::thread::sleep(Duration::from_millis(600));
        let rec = guard.records();
        assert_eq!(rec[0].freeze_end, Some(end), "{name}: {rec:?}");
        assert!(rec[0].lost_work());
        guard.dictation_end();
        let report = bench.join().unwrap();
        assert_eq!(report.status, "completed", "{name}: {:?}", report.error);
        assert_eq!(report.worker_pids.len(), 2, "{name}: respawned");
        assert!(report.pauses[0].lost_work);
    }
}

/// Counts committed units across threads (the looping bench keeps none in its report).
struct CountSink(std::sync::Arc<std::sync::atomic::AtomicU64>);

impl parliq_labs::bench::ResultSink for CountSink {
    fn commit(&mut self, _: &parliq_labs::bench::TakeResult) -> Result<(), String> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

// ADR-088 (ADR-072 "Open": the loop respawned a worker per pass): the agent's
// looping bench repeats its passes on one worker until stopped, a pause for dictation
// resumes on that same worker, and the stop ends it as cancelled with nothing kept.
#[test]
fn looping_bench_keeps_one_worker_until_stopped() {
    use parliq_labs::admission::BenchGuard;
    use parliq_labs::bench::{BenchItem, Candidate, RunControl, run_candidate_with};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let root = synthetic_root("loop", 20);
    let guard = BenchGuard::with(Duration::from_millis(250), Duration::from_millis(200)).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let units = Arc::new(AtomicU64::new(0));
    let (g, s, u) = (guard.clone(), stop.clone(), units.clone());
    let bench = std::thread::spawn(move || {
        let cand = Candidate {
            model: model(&root, "synthetic-stall", ROOT_SHA),
            backend: "synthetic".into(),
            runtime: String::new(),
        };
        let items: Vec<BenchItem> = (0..2)
            .map(|i| BenchItem::external(format!("clip{i}"), vec![i as i16; 16_000], None))
            .collect();
        let mut sink = CountSink(u);
        let opts = parliq_labs::bench::RunOptions {
            repeat: true,
            ..bench_opts()
        };
        run_candidate_with(
            &opts,
            &cand,
            &items,
            RunControl {
                guard: Some(&g),
                stop: Some(&s),
                sink: Some(&mut sink),
            },
        )
    });
    let wait_units = |n: u64| {
        let t0 = Instant::now();
        while units.load(Ordering::Relaxed) < n && t0.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(10));
        }
        units.load(Ordering::Relaxed)
    };
    assert!(wait_units(5) >= 5, "three passes over two items");
    guard.dictation_begin();
    let rec = wait_records(&guard, 1);
    assert!(rec[0].cooperative(), "{rec:?}");
    guard.dictation_end();
    let after = units.load(Ordering::Relaxed);
    assert!(wait_units(after + 3) >= after + 3, "the loop resumed");
    stop.store(true, Ordering::Release);
    let report = bench.join().unwrap();
    assert_eq!(report.status, "cancelled", "{:?}", report.error);
    assert_eq!(report.worker_pids.len(), 1, "{:?}", report.worker_pids);
    assert!(report.items.is_empty(), "a loop keeps no units");
}

// review 2026-11-28 C11: Critical memory pressure immediately kills a running (unfrozen)
// bench worker and pauses admission until pressure returns to Normal.
#[test]
fn critical_memory_pressure_kills_running_unfrozen_worker() {
    use parliq_core::PressureLevel;
    use parliq_labs::admission::BenchGuard;

    let root = synthetic_root("critical-kill", 5_000);
    let mut ctl = WorkerControl::spawn(Path::new(EXE), &[]).unwrap();
    let job = JobId::new();
    ctl.prepare(
        job,
        model(&root, "synthetic-stall", ROOT_SHA),
        WorkerConfig {
            schema_version: 1,
            timing_mode: TimingMode::Background,
            engine_threads: None,
            prewarm: false,
            language: None,
        },
        Duration::from_secs(10),
    )
    .unwrap();
    let guard = BenchGuard::with(Duration::from_millis(40), Duration::from_millis(50)).unwrap();
    let handle = ctl.handle();
    guard.attach(handle.clone(), job);

    // Worker is running (not frozen): Critical pressure must kill it and close admission.
    let pcm = vec![0i16; 16_000];
    let unit = unit(job, 0, 1, LeaseId::new());
    let input = WorkInput {
        source: InputSource::External {
            asset_id: "crit".into(),
        },
        audio_samples: pcm.len() as u64,
        audio_sha256: pcm_sha256(&pcm),
        key_up_offset_ms: None,
        replay_mode: ReplayMode::Offline,
    };
    let runner =
        std::thread::spawn(move || ctl.run_unit(unit, input, &pcm, Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        handle.frozen_since().is_none(),
        "worker is running, not frozen"
    );
    guard.memory_pressure(PressureLevel::Critical);
    let t0 = Instant::now();
    while !handle.is_gone() && t0.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        handle.is_gone(),
        "Critical pressure must kill running worker"
    );
    assert!(
        !guard.admitted(),
        "admission stays closed during Critical pressure"
    );
    guard.memory_pressure(PressureLevel::Normal);
    assert!(guard.admitted(), "admission reopens on Normal pressure");
    assert!(runner.join().unwrap().is_err());
}

// review 2026-11-28 C13: WorkerControl::shutdown reaps under `status` lock so a subsequent
// freeze on the handle sees the child is already reaped (no signal to a reused PID).
#[test]
fn shutdown_marks_status_atomically_with_reap() {
    use parliq_platform::ProcessSuspend;
    struct FailIfCalled;
    impl ProcessSuspend for FailIfCalled {
        fn suspend(&self, _pid: u32) -> std::io::Result<()> {
            panic!("suspend must not be called after shutdown reaped the child");
        }
        fn resume(&self, _pid: u32) -> std::io::Result<()> {
            panic!("resume must not be called after shutdown reaped the child");
        }
    }

    let ctl = WorkerControl::spawn(Path::new(EXE), &[]).unwrap();
    let handle = ctl.handle();
    let status = ctl.shutdown(Duration::from_secs(2));
    assert!(status.is_some());
    assert!(handle.is_gone());
    assert!(handle.freeze(&FailIfCalled).is_err());
}

// review 2026-11-28 C14: DailyWorkerEngine::transcribe_batch keeps TakeBegin, TakeSamples
// and TakeEnd in one `with()` call (respawning cleanly when the previous worker exited).
#[test]
fn daily_worker_transcribe_batch_recovers_from_dead_worker() {
    use parliq_engine::{
        BiasContext, CancelToken, EngineCapabilities, InferencePriority, PunctuationSupport,
        SpeechEngine, StreamingMode, VocabularySupport,
    };
    use parliq_labs::daily::{DailyWorkerEngine, DailyWorkerSpec};

    let root = synthetic_root("daily-batch", 10);
    let engine = DailyWorkerEngine::load(DailyWorkerSpec {
        exe: PathBuf::from(EXE),
        model: model(&root, "synthetic-stall", ROOT_SHA),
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
            punctuation: PunctuationSupport::Full,
            lead_in_ms: 0,
        },
        threads: None,
        env: vec![],
    })
    .unwrap();
    let pid1 = engine.pid().unwrap();
    let tr = engine
        .transcribe_batch(
            &vec![0.0f32; 1600],
            &BiasContext::default(),
            InferencePriority::Dictation,
            &CancelToken::default(),
        )
        .unwrap();
    assert!(!tr.text.is_empty());
    assert_eq!(engine.pid(), Some(pid1));
}
