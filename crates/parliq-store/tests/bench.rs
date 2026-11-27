//! Labs bench rows (02b §Bench schema, 09 §2) through the real writer.

use parliq_core::{
    AudioArtifactId, CaptureStart, DumpId, InferenceStats, ModelId, OnsetReport, ReleaseFence,
    SampleIndex, Sha256, StartCoverage, TakeId, Transcript, TranscriptVersionId,
};
use parliq_store::bench::{
    AttemptEnd, BenchAck, BenchWrite, NewAttempt, NewRun, ResultRow, SnapshotItem,
};
use parliq_store::*;
use std::error::Error;
use std::path::PathBuf;

type R<T = ()> = Result<T, Box<dyn Error>>;

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn model() -> R<ModelRef> {
    Ok(ModelRef {
        id: ModelId::new("nemotron-en-test")?,
        sha256: Sha256([7; 32]),
    })
}

fn post(h: &StoreHandle, cmd: StoreCmd) -> R {
    h.try_post(cmd).map_err(|e| e.to_string().into())
}

/// A finished take with sealed audio and one transcript version.
fn take(h: &StoreHandle, at_ms: i64, text: &str) -> R<TakeId> {
    let take = TakeId::new();
    post(
        h,
        StoreCmd::TakeAccepted(Box::new(NewTake {
            take,
            dump: DumpId::new(),
            audio_artifact: AudioArtifactId::new(),
            accepted_at_ms: at_ms,
            key_down_host_ns: 1,
            settings_revision: None,
            rules_revision: None,
            resolved_settings: serde_json::json!({}),
            model: Some(model()?),
            target: TargetApp::default(),
        })),
    )?;
    post(
        h,
        StoreCmd::OnsetReported {
            take,
            onset: OnsetReport {
                start: CaptureStart::Warm,
                coverage: StartCoverage::Full,
                start_uncovered_us: 0,
                sample_ready_us: -1,
                ready_cue_us: None,
                clip_suspected: None,
            },
        },
    )?;
    post(
        h,
        StoreCmd::TakeClosed {
            take,
            end: TakeEnd::Fenced,
            fence: Some(ReleaseFence {
                key_up_sample: SampleIndex(14_000),
                fence_sample: SampleIndex(16_000),
                key_up_host_ns: 2,
                extended_for_speech: false,
            }),
            at_ms: at_ms + 1,
        },
    )?;
    post(
        h,
        StoreCmd::TranscriptStored(Box::new(NewTranscript {
            id: TranscriptVersionId::new(),
            take,
            purpose: TranscriptPurpose::Original,
            parent: None,
            created_at_ms: at_ms + 2,
            model: model()?,
            transcript: Transcript {
                text: text.into(),
                words: vec![],
                language: Some("en".into()),
                audio_end: SampleIndex(16_000),
                fallback_reason: None,
                stats: InferenceStats::default(),
            },
            clean: None,
            timing: serde_json::json!({}),
        })),
    )?;
    post(
        h,
        StoreCmd::AudioClosed {
            take,
            audio: AudioEnd::Sealed {
                samples: 16_000,
                sha256: Sha256([9; 32]),
            },
            at_ms: at_ms + 4,
        },
    )?;
    Ok(take)
}

fn result_row(attempt: &str, take: TakeId, raw: &str) -> ResultRow {
    ResultRow {
        attempt_id: attempt.into(),
        snapshot_ordinal: 0,
        take: Some(take),
        external_asset_id: None,
        pass_index: 0,
        raw_text: raw.into(),
        cleaned_text: raw.into(),
        patches_json: "{}".into(),
        ref_word_count: 2,
        class_a_ref_count: 0,
        wer: Some(0.0),
        cwer: None,
        ner_score: Some(100.0),
        raw_penalty: 0.0,
        clean_penalty: 0.0,
        negation_errors: 0,
        number_errors: 0,
        term_hits: 0,
        term_expected: 0,
        false_term_inserts: 0,
        held_back_patches: 0,
        total_proposed_patches: 0,
        sim_keyup_to_text_ms: Some(50.0),
        encode_ms: None,
        decode_ms: None,
        rescore_ms: None,
        cleanup_ms: None,
        rtf: Some(0.05),
        fallback_reason: None,
        completed_at_ms: 1,
    }
}

// 09 §2.1 / 02b: the `pinned` corpus is the pinned takes in replay order with an
// unreviewed reference; a snapshot, run and attempt freeze it; a unit result commits once
// (an identical repeat is acknowledged, a different one fails closed) and resume sees it;
// deleting a member take drops the run (09: no aggregate keeps derived evidence).
#[test]
fn pinned_corpus_snapshot_and_idempotent_results() -> R {
    let dir = TempDir(std::env::temp_dir().join(format!("parliq-bench-{}", TakeId::new())));
    let (store, _) = Store::open(&dir.0, StoreOptions::default())?;
    let h = store.handle();
    post(
        &h,
        StoreCmd::RegisterModel {
            model: model()?,
            manifest: serde_json::json!({}),
            at_ms: 1,
        },
    )?;
    let a = take(&h, 1_000, "hello world")?;
    let b = take(&h, 2_000, "not pinned")?;
    post(
        &h,
        StoreCmd::SetPin {
            take: a,
            pinned: true,
            at_ms: 3_000,
        },
    )?;
    h.flush_blocking()?;
    let reader = store.reader()?;
    let members = reader.bench_corpus("pinned")?;
    assert_eq!(members.len(), 1);
    let m = &members[0];
    assert_eq!((m.take, m.reference_text.as_str()), (a, "hello world"));
    assert!(m.sealed && m.reference_reviewed_at_ms.is_none());
    assert_eq!(m.capture_start.as_deref(), Some("warm"));
    assert!(reader.bench_corpus("golden")?.is_empty());
    let _ = b;

    let items = vec![SnapshotItem {
        take: Some(a),
        external_asset_id: None,
        audio_sha256: Sha256([9; 32]).to_string(),
        audio_samples: 16_000,
        key_up_offset_ms: Some(875.0),
        key_up_offset_kind: "recorded",
        reference_version_id: m.reference_version_id.clone(),
        reference_text: m.reference_text.clone(),
        reference_reviewed_at_ms: None,
        expected_terms: vec![],
        tags: vec![],
    }];
    let ok = |r: Result<BenchAck, StoreError>| -> R {
        match r? {
            BenchAck::Done { .. } => Ok(()),
            BenchAck::Duplicate => Err("unexpected duplicate".into()),
        }
    };
    ok(h.bench_blocking(BenchWrite::FreezeSnapshot {
        snapshot_id: "snap1".into(),
        corpus_id: "pinned".into(),
        corpus_kind: "pinned",
        items,
    }))?;
    ok(h.bench_blocking(BenchWrite::CreateRun(NewRun {
        run_id: "run1".into(),
        snapshot_id: "snap1".into(),
        replay_mode: "offline",
        timing_mode: "background",
        passes_k: 1,
        env_stamp_json: "{}".into(),
    })))?;
    ok(h.bench_blocking(BenchWrite::StartAttempt(NewAttempt {
        attempt_id: "att1".into(),
        run_id: "run1".into(),
        candidate_ordinal: 0,
        model_id: "m".into(),
        model_sha256: "00".into(),
        adapter_id: "a".into(),
        backend: "ort".into(),
        cleanup_style: "off".into(),
        cleanup_config_json: "{}".into(),
        vocab_enabled: false,
        vocab_revision: 0,
        vocab_sha256: String::new(),
    })))?;
    let row = result_row("att1", a, "hello world");
    ok(h.bench_blocking(BenchWrite::CommitResult(Box::new(row.clone()))))?;
    assert_eq!(
        h.bench_blocking(BenchWrite::CommitResult(Box::new(row)))?,
        BenchAck::Duplicate
    );
    let conflict = h.bench_blocking(BenchWrite::CommitResult(Box::new(result_row(
        "att1",
        a,
        "jello world",
    ))));
    assert!(
        matches!(conflict, Err(StoreError::Invalid(_))),
        "{conflict:?}"
    );
    assert_eq!(reader.bench_committed("att1")?, vec![(0, 0)]);
    ok(h.bench_blocking(BenchWrite::FinishAttempt(AttemptEnd {
        attempt_id: "att1".into(),
        status: "completed",
        worker_pid: Some(42),
        completed_passes: 1,
        scorecard_json: Some("{}".into()),
        error_tail: None,
    })))?;
    ok(h.bench_blocking(BenchWrite::FinishRun {
        run_id: "run1".into(),
        status: "completed",
    }))?;
    assert_eq!(
        reader.bench_attempt_status("att1")?.map(|s| s.0),
        Some("completed".into())
    );

    post(
        &h,
        StoreCmd::DeleteTake {
            take: a,
            at_ms: 4_000,
        },
    )?;
    h.flush_blocking()?;
    assert_eq!(
        reader.bench_attempt_status("att1")?,
        None,
        "run dropped with the take"
    );
    assert!(reader.bench_committed("att1")?.is_empty());
    Ok(())
}
