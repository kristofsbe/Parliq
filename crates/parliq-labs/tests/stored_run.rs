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

// review 2026-11-28 #12: History stores raw_transcript_json wrapped in a versioned
// envelope `{"v":1,"transcript":{...}}`; Labs `history_corpus` must decode it so Cleanup
// A/B receives real History transcripts instead of None.
#[test]
#[allow(clippy::unwrap_used, clippy::expect_used)]
fn history_corpus_decodes_versioned_raw_transcript() {
    use parliq_core::{
        AudioArtifactId, CaptureStart, DumpId, InferenceStats, OnsetReport, SampleIndex, Sha256,
        StartCoverage, TakeId, Transcript, TranscriptVersionId,
    };
    use parliq_ipc::bench::CorpusFilter;
    use parliq_store::{
        AudioEnd, AudioLeases, ModelRef, NewTake, NewTranscript, StoreCmd, TakeEnd, TargetApp,
        TranscriptPurpose,
    };

    let dir = std::env::temp_dir().join(format!("parliq-labs-raw-{}", ulid::Ulid::generate()));
    let (store, _) = Store::open(&dir, StoreOptions::default()).unwrap();
    let h = store.handle();
    let model = ModelRef {
        id: ModelId::new("nemotron-en-test").unwrap(),
        sha256: Sha256([5; 32]),
    };
    h.try_post(StoreCmd::RegisterModel {
        model: model.clone(),
        manifest: serde_json::json!({}),
        at_ms: 1,
    })
    .unwrap();
    let take = TakeId::new();
    h.try_post(StoreCmd::TakeAccepted(Box::new(NewTake {
        take,
        dump: DumpId::new(),
        audio_artifact: AudioArtifactId::new(),
        accepted_at_ms: 1_000,
        key_down_host_ns: 1,
        settings_revision: None,
        rules_revision: None,
        resolved_settings: serde_json::json!({}),
        model: Some(model.clone()),
        target: TargetApp::default(),
    })))
    .unwrap();
    h.try_post(StoreCmd::OnsetReported {
        take,
        onset: OnsetReport {
            start: CaptureStart::Warm,
            coverage: StartCoverage::Full,
            start_uncovered_us: 0,
            sample_ready_us: -1,
            ready_cue_us: None,
            clip_suspected: None,
        },
    })
    .unwrap();
    h.try_post(StoreCmd::TakeClosed {
        take,
        end: TakeEnd::Fenced,
        fence: None,
        at_ms: 1_001,
    })
    .unwrap();
    h.try_post(StoreCmd::TranscriptStored(Box::new(NewTranscript {
        id: TranscriptVersionId::new(),
        take,
        purpose: TranscriptPurpose::Original,
        parent: None,
        created_at_ms: 1_002,
        model,
        transcript: Transcript {
            text: "um hello world".into(),
            words: vec![],
            language: Some("en".into()),
            audio_end: SampleIndex(16_000),
            fallback_reason: None,
            stats: InferenceStats::default(),
        },
        clean: None,
        timing: serde_json::json!({}),
    })))
    .unwrap();
    h.try_post(StoreCmd::AudioClosed {
        take,
        audio: AudioEnd::Sealed {
            samples: 16_000,
            sha256: Sha256([9; 32]),
        },
        at_ms: 1_003,
    })
    .unwrap();
    h.try_post(StoreCmd::SetPin {
        take,
        pinned: true,
        at_ms: 1_004,
    })
    .unwrap();
    h.flush_blocking().unwrap();

    let reader = store.reader().unwrap();
    let leases = AudioLeases::default();
    let frozen = run::history_corpus(
        &reader,
        &leases,
        &dir.join("takes"),
        "pinned",
        &CorpusFilter::default(),
        false,
    )
    .unwrap();
    assert_eq!(frozen.raws.len(), 1);
    let raw = frozen.raws[0]
        .as_ref()
        .expect("versioned raw_transcript_json must decode for Cleanup A/B");
    assert_eq!(raw.text, "um hello world");

    drop(reader);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
