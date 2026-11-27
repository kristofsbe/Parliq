//! A stored Labs run stopped by a quitting agent and resumed by the next one, through the
//! real worker binary (synthetic backend) and the real store writer. Protects 09 resume
//! (ADR-0XX bench resume): committed units stay as stored and aren't run again, the run
//! continues from the first unfinished unit, and the resumed attempt's scorecard covers
//! every unit.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use parliq_core::{ModelId, Sha256};
use parliq_ipc::bench::BenchStage;
use parliq_ipc::worker::{TimingMode, VerifiedModelInput, pcm_sha256};
use parliq_labs::bench::{BenchItem, Candidate, CleanupSpec, RunOptions};
use parliq_labs::run::{self, AttemptControl, Frozen, RunCandidate};
use parliq_store::bench::SnapshotItem;
use parliq_store::{Store, StoreOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const EXE: &str = env!("CARGO_BIN_EXE_parliq-worker");
const ROOT_SHA: &str = "00000000000000000000000000000000000000000000000000000000000000aa";
const ITEMS: usize = 4;

fn synthetic_root() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pq-worker-resume-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::json!({
            "id": "synthetic",
            "adapter_id": "synthetic-stall",
            "root_sha256": ROOT_SHA,
            "stall_ms": 20,
            "text": "synthetic words",
        })
        .to_string(),
    )
    .unwrap();
    dir
}

fn candidate(root: &Path) -> Candidate {
    Candidate {
        model: VerifiedModelInput {
            model: ModelId::new("candidate").unwrap(),
            root_sha256: ROOT_SHA.parse::<Sha256>().unwrap(),
            adapter_id: "synthetic-stall".into(),
            root: root.to_path_buf(),
        },
        backend: "synthetic".into(),
        runtime: String::new(),
    }
}

fn pcm(i: usize) -> Vec<i16> {
    vec![i as i16 + 1; 16_000]
}

fn frozen() -> Frozen {
    let mut f = Frozen {
        corpus_id: "fixtures:resume".into(),
        corpus_kind: "external",
        ..Frozen::default()
    };
    for i in 0..ITEMS {
        let id = format!("clip{i}");
        f.snapshot.push(SnapshotItem {
            take: None,
            external_asset_id: Some(id.clone()),
            audio_sha256: pcm_sha256(&pcm(i)).to_string(),
            audio_samples: 16_000,
            key_up_offset_ms: None,
            key_up_offset_kind: "synthetic_end",
            reference_version_id: None,
            reference_text: "synthetic words".into(),
            reference_reviewed_at_ms: None,
            expected_terms: Vec::new(),
            tags: Vec::new(),
        });
        f.items.push(BenchItem::external(
            id,
            pcm(i),
            Some("synthetic words".into()),
        ));
    }
    f
}

fn opts() -> RunOptions {
    RunOptions {
        worker_exe: PathBuf::from(EXE),
        worker_env: Vec::new(),
        passes: 1,
        timing_mode: TimingMode::Background,
        engine_threads: None,
        prepare_timeout: Duration::from_secs(10),
        unit_timeout: Duration::from_secs(10),
        warmup: false,
        cleanup: CleanupSpec::default(),
        vocab: Vec::new(),
        repeat: false,
    }
}

// 09 resume (ADR-0XX bench resume): quit after two committed units parks the run as
// `paused`; the next agent rebuilds it from the store (audio digest checked), skips the
// committed units, finishes the other two on a fresh worker and completes the run with a
// scorecard over all four. The rows from before the quit are untouched.
#[test]
fn quit_parks_the_run_and_the_next_agent_resumes_it() {
    let root = synthetic_root();
    let dir = std::env::temp_dir().join(format!("pq-resume-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (store, _) = Store::open(&dir, StoreOptions::default()).unwrap();
    let h = store.handle();
    let mut f = frozen();
    let stored = run::admit(&h, &f, TimingMode::Background, 1, "{}".into()).unwrap();
    let items = std::mem::take(&mut f.items);
    let cands = [RunCandidate {
        candidate: candidate(&root),
        cleanup: CleanupSpec::default(),
    }];

    // First agent: quits once two units are in.
    let (stop, park) = (AtomicBool::new(false), AtomicBool::new(false));
    let quit_at_two = |p: &parliq_ipc::bench::BenchProgressView| {
        if p.done >= 2 {
            park.store(true, Ordering::Release);
            stop.store(true, Ordering::Release);
        }
    };
    run::run_attempts(
        &h,
        &stored,
        &opts(),
        &cands,
        &items,
        AttemptControl {
            stop: Some(&stop),
            park: Some(&park),
            progress: Some(&quit_at_two),
            ..Default::default()
        },
    )
    .unwrap();
    let reader = store.reader().unwrap();
    let row = reader.bench_run(&stored.run_id).unwrap().unwrap();
    assert_eq!(row.status, "paused");
    let attempts = reader.bench_attempts(&stored.run_id).unwrap();
    assert_eq!(attempts[0].status, "paused");
    let before = reader
        .bench_results(&attempts[0].attempt_id, None, u32::MAX)
        .unwrap();
    assert_eq!(before.len(), 2, "the unit in flight at the quit isn't kept");
    assert_eq!(
        reader.bench_unfinished_runs().unwrap(),
        [stored.run_id.as_str()]
    );

    // Next agent: rebuilds and finishes it.
    let r = run::resume_plan_with(
        &reader,
        &stored.run_id,
        |f| {
            let i: usize = f.external_asset_id.as_deref().unwrap()[4..]
                .parse()
                .unwrap();
            Ok(pcm(i))
        },
        |_, _| Ok(candidate(&root)),
    )
    .unwrap();
    assert_eq!(r.done(), 2);
    let seen = std::sync::Mutex::new(Vec::new());
    let progress = |p: &parliq_ipc::bench::BenchProgressView| {
        seen.lock().unwrap().push((p.done, p.stage));
    };
    let reports = run::execute(
        &h,
        &r.run,
        &opts(),
        &r.plan,
        &r.items,
        AttemptControl {
            progress: Some(&progress),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(reports[0].status, "completed", "{:?}", reports[0].error);
    assert_eq!(reports[0].scorecard.take_count as usize, ITEMS);
    assert_eq!(reports[0].worker_pids.len(), 1);
    let seen = seen.into_inner().unwrap();
    assert_eq!(
        seen.first().map(|s| s.0),
        Some(2),
        "progress starts at the kept units"
    );
    assert_eq!(
        seen.last().copied(),
        Some((ITEMS as u32, BenchStage::Completed))
    );
    let row = reader.bench_run(&stored.run_id).unwrap().unwrap();
    assert_eq!(row.status, "completed");
    let after = reader
        .bench_results(&attempts[0].attempt_id, None, u32::MAX)
        .unwrap();
    assert_eq!(after.len(), ITEMS);
    assert_eq!(after[..2], before[..], "committed units stay as stored");
    let a = &reader.bench_attempts(&stored.run_id).unwrap()[0];
    assert_eq!(a.status, "completed");
    assert_eq!(a.started_at_ms, attempts[0].started_at_ms);

    // A changed clip fails the resume instead of benching other audio.
    let err = run::resume_plan_with(
        &reader,
        &stored.run_id,
        |_| Ok(pcm(9)),
        |_, _| Ok(candidate(&root)),
    )
    .unwrap_err();
    assert!(err.contains("audio changed"), "{err}");
    drop(reader);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
