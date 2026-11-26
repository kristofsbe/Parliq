//! Studio's History reads (13 §3.3.2) through the public API: takes written by the real
//! writer, read back over the read-only connection Studio opens.

use parliq_core::{
    AudioArtifactId, Authority, CaptureStart, CleanPath, CleanRecord, CoverageCause, DumpId,
    GuardId, GuardReport, HeldBack, HeldBy, InferenceStats, ModelId, OnsetReport, Patch,
    PatchClass, PatchId, Reason, ReleaseFence, RuleId, SampleIndex, Sha256, Stage, StartCoverage,
    TakeId, Transcript, TranscriptVersionId,
};
use parliq_store::delivery::{ClipboardDisposition, DeliveryEvidence, DeliveryOutcome, PasteRoute};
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

/// A cleanup record that held back one negation repair (07 §6.6).
fn held_record(source: &str) -> CleanRecord {
    let patch = Patch {
        id: PatchId(3),
        span: 0..3,
        replacement: "".into(),
        stage: Stage::S4Repair,
        rule: RuleId::borrowed("repair.sorry"),
        class: PatchClass::Deletion,
        authority: Authority::Rule,
        reason: Reason::Filler,
        evidence: None,
    };
    CleanRecord {
        source: source.into(),
        text: source.into(),
        path: CleanPath::Patched,
        applied: vec![],
        held_back: vec![HeldBack {
            patch,
            by: HeldBy::Guard(GuardId::G2Negations),
            detail: "would change a negation".into(),
        }],
        suggestions: vec![],
        heard_nothing: false,
        report: GuardReport::default(),
        rules_revision: 1,
        language: Some("en".into()),
    }
}

struct Take<'a> {
    at_ms: i64,
    app: &'a str,
    text: &'a str,
    clean: Option<CleanRecord>,
    coverage: StartCoverage,
    outcome: Option<DeliveryOutcome>,
    cancelled: bool,
}

fn write(h: &StoreHandle, t: Take<'_>) -> R<TakeId> {
    let (take, dump) = (TakeId::new(), DumpId::new());
    post(
        h,
        StoreCmd::TakeAccepted(Box::new(NewTake {
            take,
            dump,
            audio_artifact: AudioArtifactId::new(),
            accepted_at_ms: t.at_ms,
            key_down_host_ns: 1,
            settings_revision: None,
            rules_revision: None,
            resolved_settings: serde_json::json!({}),
            model: Some(model()?),
            target: TargetApp {
                bundle_id: Some(format!("com.example.{}", t.app.to_lowercase())),
                display_name: Some(t.app.into()),
            },
        })),
    )?;
    let uncovered = match t.coverage {
        StartCoverage::Full => 0,
        StartCoverage::Partial { .. } => 40_000,
    };
    post(
        h,
        StoreCmd::OnsetReported {
            take,
            onset: OnsetReport {
                start: CaptureStart::Cold,
                coverage: t.coverage,
                start_uncovered_us: uncovered,
                sample_ready_us: 0,
                ready_cue_us: None,
                clip_suspected: None,
            },
        },
    )?;
    if t.cancelled {
        post(
            h,
            StoreCmd::TakeClosed {
                take,
                end: TakeEnd::Cancelled {
                    reason: "esc".into(),
                },
                fence: None,
                at_ms: t.at_ms + 1,
            },
        )?;
        return Ok(take);
    }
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
            at_ms: t.at_ms + 1,
        },
    )?;
    let version = TranscriptVersionId::new();
    post(
        h,
        StoreCmd::TranscriptStored(Box::new(NewTranscript {
            id: version,
            take,
            purpose: TranscriptPurpose::Original,
            parent: None,
            created_at_ms: t.at_ms + 2,
            model: model()?,
            transcript: Transcript {
                text: t.text.into(),
                words: vec![],
                language: Some("en".into()),
                audio_end: SampleIndex(16_000),
                fallback_reason: None,
                stats: InferenceStats::default(),
            },
            clean: t.clean,
            timing: serde_json::json!({ "key_up_to_text_ms": 61 }),
        })),
    )?;
    if let Some(outcome) = t.outcome {
        let evidence = match outcome {
            DeliveryOutcome::Inserted => DeliveryEvidence::ExactText,
            _ => DeliveryEvidence::DispatchOnly,
        };
        post(
            h,
            StoreCmd::DeliveryRecorded(Box::new(NewAttempt {
                id: parliq_core::DeliveryAttemptId::new(),
                source: AttemptSource::Automatic,
                take: Some(take),
                transcript_version: Some(version),
                draft: None,
                created_at_ms: t.at_ms + 3,
                result: Some(AttemptResult {
                    outcome,
                    evidence,
                    clipboard: Some(ClipboardDisposition::Restored),
                }),
                route: Some(PasteRoute::Hid),
                target: TargetApp::default(),
                input_source_id: None,
                payload: t.text.into(),
                reason: None,
                trace: serde_json::json!({}),
            })),
        )?;
    }
    post(
        h,
        StoreCmd::AudioClosed {
            take,
            audio: AudioEnd::Sealed {
                samples: 16_000,
                sha256: Sha256([9; 32]),
            },
            at_ms: t.at_ms + 4,
        },
    )?;
    Ok(take)
}

// Protects AC-13.3 (History search and the 13 §3.3.2 badges): newest first, prefix search
// over the final text, badge and app filters, keyset paging, and the detail pane's
// versions, cleanup record and delivery attempt, all over Studio's read-only connection.
#[test]
fn history_lists_searches_and_details_takes() -> R {
    let dir = TempDir(
        std::env::temp_dir().join(format!("parliq-history-test-{}", ulid::Ulid::generate())),
    );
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
    let hello = write(
        &h,
        Take {
            at_ms: 1_000,
            app: "TextEdit",
            text: "Hello world.",
            clean: None,
            coverage: StartCoverage::Full,
            outcome: Some(DeliveryOutcome::Inserted),
            cancelled: false,
        },
    )?;
    let held = write(
        &h,
        Take {
            at_ms: 2_000,
            app: "Ghostty",
            text: "I can, sorry, can't make it",
            clean: Some(held_record("I can, sorry, can't make it")),
            coverage: StartCoverage::Partial {
                cause: CoverageCause::Cold,
            },
            outcome: Some(DeliveryOutcome::Unconfirmed),
            cancelled: false,
        },
    )?;
    let cancelled = write(
        &h,
        Take {
            at_ms: 3_000,
            app: "Mail",
            text: "",
            clean: None,
            coverage: StartCoverage::Full,
            outcome: None,
            cancelled: true,
        },
    )?;
    h.flush_blocking()?;

    // A second process's view: Studio opens the directory read-only.
    let r = StoreReader::open_read_only(&dir.0)?;
    let all = r.history(&HistoryFilter::default(), None, 50)?;
    let ids: Vec<TakeId> = all.iter().map(|row| row.take).collect();
    assert_eq!(ids, [cancelled, held, hello], "newest first");
    assert_eq!(all[2].final_text, "Hello world.");
    assert_eq!(all[2].duration_ms, Some(1_000));
    assert_eq!(all[2].app_name.as_deref(), Some("TextEdit"));
    assert_eq!((all[1].held, all[1].start_marked), (1, true));
    assert_eq!(all[1].output, OutputRowState::Unconfirmed);
    assert_eq!(all[0].state, TakeRowState::Cancelled);

    let find = |f: HistoryFilter| -> R<Vec<TakeId>> {
        Ok(r.history(&f, None, 50)?.iter().map(|x| x.take).collect())
    };
    let text = |w: &[&str]| HistoryFilter {
        text: w.iter().map(|s| s.to_string()).collect(),
        ..HistoryFilter::default()
    };
    assert_eq!(find(text(&["hel"]))?, [hello], "prefix match");
    assert_eq!(find(text(&["sorry", "make"]))?, [held], "every word");
    assert_eq!(find(text(&["\"bogus"]))?, Vec::<TakeId>::new());
    let badge = |b: HistoryBadge| HistoryFilter {
        badges: vec![b],
        ..HistoryFilter::default()
    };
    assert_eq!(find(badge(HistoryBadge::Held))?, [held]);
    assert_eq!(find(badge(HistoryBadge::Partial))?, [held]);
    assert_eq!(find(badge(HistoryBadge::Unconfirmed))?, [held]);
    assert_eq!(find(badge(HistoryBadge::Cancelled))?, [cancelled]);
    let app = HistoryFilter {
        app: Some("ghost".into()),
        ..HistoryFilter::default()
    };
    assert_eq!(find(app)?, [held]);

    let page1 = r.history(&HistoryFilter::default(), None, 2)?;
    let page2 = r.history(
        &HistoryFilter::default(),
        page1.last().map(|x| x.cursor()),
        2,
    )?;
    assert_eq!(page2.iter().map(|x| x.take).collect::<Vec<_>>(), [hello]);

    let d = r.take_detail(held)?.ok_or("held take missing")?;
    assert_eq!(d.versions.len(), 1);
    let v = d.latest().ok_or("no version")?;
    assert_eq!(v.final_text(), "I can, sorry, can't make it");
    let CleanData::Record(rec) = &v.clean else {
        return Err(format!("expected a cleanup record, got {:?}", v.clean).into());
    };
    assert_eq!(rec.held_back[0].detail.as_ref(), "would change a negation");
    let a = d.automatic().ok_or("no automatic attempt")?;
    assert_eq!(
        (a.outcome, a.evidence),
        (
            Some(DeliveryOutcome::Unconfirmed),
            Some(DeliveryEvidence::DispatchOnly)
        )
    );
    assert_eq!(d.audio.state, AudioRowState::Sealed);
    assert_eq!(d.audio.sha256, Some(Sha256([9; 32])));
    assert_eq!(d.summary.start_uncovered_us, Some(40_000));
    assert!(d.timing.is_object());
    assert_eq!(v.timing["key_up_to_text_ms"], 61);
    assert!(r.take_detail(TakeId::new())?.is_none());
    Ok(())
}

// Protects 02b (Studio never writes, never guesses a schema): a directory without the
// agent's database is refused rather than created.
#[test]
fn read_only_open_refuses_a_missing_database() {
    let dir = std::env::temp_dir().join(format!("parliq-history-none-{}", ulid::Ulid::generate()));
    assert!(matches!(
        StoreReader::open_read_only(&dir),
        Err(StoreError::NotFound(_))
    ));
    assert!(!dir.exists());
}
