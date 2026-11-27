//! A stored run end to end through real crate boundaries: the fixture corpus
//! (`fixtures:reference-clips`) frozen into a fresh History, one ORT candidate in a fresh
//! release `parliq-worker`, every unit committed through the store writer, then the export
//! rendered from the store. Protects the M5 exit "one click → scorecard → Markdown/CSV
//! export" (14) on its store side: the CSV's rows and numbers are the stored ones.
//!
//! Needs `target/release/parliq-worker` (`cargo build --release -p parliq-worker`) and the
//! dev registry's `nemotron-en-ort-1120ms-int8` (`cargo xtask model fetch … --dev`); without
//! them it says so and passes, like the other model-backed checks on hosts without models.

use parliq_core::{ModelId, Profile};
use parliq_ipc::bench::ExportFormat;
use parliq_ipc::worker::TimingMode;
use parliq_labs::bench::{CleanupSpec, CleanupStyle, RunOptions};
use parliq_labs::export::StoredRun;
use parliq_labs::run;
use parliq_store::models::Registry;
use parliq_store::{Store, StoreOptions};
use std::path::PathBuf;
use std::time::Duration;

const MODEL: &str = "nemotron-en-ort-1120ms-int8";

fn worker() -> Option<PathBuf> {
    let p = std::env::var_os("PARLIQ_TEST_WORKER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/release/parliq-worker")
        });
    p.exists().then_some(p)
}

fn app_support() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        home.join(".local/share")
    })
}

#[test]
#[allow(clippy::unwrap_used)]
fn fixture_run_is_stored_and_exported_from_the_store() {
    let (Some(worker), Some(support)) = (worker(), app_support()) else {
        eprintln!("skipped: no release parliq-worker");
        return;
    };
    let reg = Registry::new(&parliq_store::data_dir(Profile::Dev, &support));
    let Ok(model) = reg.open(&ModelId::new(MODEL).unwrap()) else {
        eprintln!("skipped: {MODEL} isn't in the dev registry");
        return;
    };
    let dir = std::env::temp_dir().join(format!("parliq-labs-run-{}", ulid::Ulid::generate()));
    let (store, _) = Store::open(&dir, StoreOptions::default()).unwrap();
    let mut frozen = run::reference_clips(std::slice::from_ref(&model)).unwrap();
    assert!(frozen.items.len() >= 2, "the ORT model ships two clips");
    let stored = run::admit(
        &store.handle(),
        &frozen,
        TimingMode::Background,
        1,
        "{}".into(),
    )
    .unwrap();
    let items = std::mem::take(&mut frozen.items);
    let cleanup = CleanupSpec {
        style: CleanupStyle::Light,
        ..CleanupSpec::default()
    };
    let opts = RunOptions {
        worker_exe: worker,
        worker_env: vec![("PARLIQ_WORKER_LOG".into(), "warn".into())],
        passes: 1,
        timing_mode: TimingMode::Background,
        engine_threads: None,
        prepare_timeout: Duration::from_secs(120),
        unit_timeout: Duration::from_secs(600),
        warmup: false,
        cleanup: cleanup.clone(),
        vocab: Vec::new(),
        repeat: false,
    };
    let seen = std::sync::Mutex::new(Vec::new());
    let progress = |p: &parliq_ipc::bench::BenchProgressView| {
        seen.lock().unwrap().push((p.done, p.stage));
    };
    let reports = run::run_attempts(
        &store.handle(),
        &stored,
        &opts,
        &[run::RunCandidate {
            candidate: run::candidate(&model),
            cleanup,
        }],
        &items,
        run::AttemptControl {
            progress: Some(&progress),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(reports[0].status, "completed", "{:?}", reports[0].error);
    let seen = seen.into_inner().unwrap();
    assert_eq!(seen.first().map(|s| s.0), Some(0));
    assert_eq!(
        seen.last().copied(),
        Some((items.len() as u32, parliq_ipc::bench::BenchStage::Completed))
    );

    let reader = store.reader().unwrap();
    let run = StoredRun::load(&reader, &stored.run_id).unwrap().unwrap();
    assert_eq!(run.run.status, "completed");
    let (attempt, scorecard, rows) = &run.attempts[0];
    assert_eq!(attempt.status, "completed");
    assert_eq!(rows.len(), items.len());
    let sc = scorecard.as_ref().unwrap();
    assert_eq!(sc.take_count as usize, items.len());

    // The CSV holds exactly the stored rows, numbers included.
    let csv = run.render(ExportFormat::Csv);
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines[0], StoredRun::TAKES_HEADER);
    assert_eq!(lines.len(), rows.len() + 1);
    let wer_col = StoredRun::TAKES_HEADER
        .split(',')
        .position(|c| c == "wer")
        .unwrap();
    for (line, row) in lines[1..].iter().zip(rows) {
        let cell = line.split(',').nth(wer_col).unwrap();
        assert_eq!(cell.parse::<f64>().ok(), row.wer, "{line}");
    }
    let md = run.render(ExportFormat::Markdown);
    assert!(md.contains(&stored.run_id) && md.contains(MODEL));
    let sc_csv = run.render(ExportFormat::ScorecardCsv);
    assert!(sc_csv.lines().any(|l| l.starts_with("WER-raw,")));
    drop(reader);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
