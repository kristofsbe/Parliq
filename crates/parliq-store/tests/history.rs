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
    // A dictionary term put back (S5), for the Squawk Report's most-mangled name.
    let term = Patch {
        id: PatchId(1),
        span: 0..1,
        replacement: "omarchy".into(),
        stage: Stage::S5Dictionary,
        rule: RuleId::borrowed("term.omarchy"),
        class: PatchClass::Lexical,
        authority: Authority::Rule,
        reason: Reason::Filler,
        evidence: None,
    };
    CleanRecord {
        source: source.into(),
        text: source.into(),
        path: CleanPath::Patched,
        applied: vec![term],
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
            timing: serde_json::json!({
                "key_up_to_text_ms": 61,
                "key_up_to_transcript_ns": 60_000_000 + t.at_ms * 1_000,
            }),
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

    // 13 §7 Polly: the Squawk Report from the same read-only connection, one query. The
    // cancelled take has no text or timing; the held negation repair counts twice (a
    // "not" protected and an edit kept as said).
    assert_eq!(
        r.squawk()?,
        SquawkReport {
            takes: 3,
            words: 8,
            most_mangled: Some(("omarchy".into(), 1)),
            nots_protected: 1,
            kept_as_said: 1,
            fastest_ms: Some(61),
            median_ms: Some(61),
        }
    );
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

// Protects 02b §Studio IPC mutations and §Recovery rule 4: pin compare-and-sets the take
// revision; a replayed request ID returns the first result and a reused one with another
// digest is `DuplicateId`; a held override writes a `held_override` version (its
// `held_overrides` row is removed with the take by the delete's cascade); a delete with a stale impact digest is refused, then deletes and
// tombstones the take, after which every edit is `Gone`.
#[test]
fn history_edits_compare_and_set() -> R {
    let dir = TempDir(
        std::env::temp_dir().join(format!("parliq-history-edit-{}", ulid::Ulid::generate())),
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
    let src = "I can, sorry, can't make it";
    let take = write(
        &h,
        Take {
            at_ms: 1_000,
            app: "TextEdit",
            text: src,
            clean: Some(held_record(src)),
            coverage: StartCoverage::Full,
            outcome: Some(DeliveryOutcome::Inserted),
            cancelled: false,
        },
    )?;
    h.flush_blocking()?;
    let r = StoreReader::open_read_only(&dir.0)?;
    let rev = r.take_detail(take)?.ok_or("take")?.summary.revision;
    let receipt = |id: &str, body: &str| Some(RequestReceipt::new(id, body.as_bytes()));

    let pin = HistoryEdit::SetPin {
        take,
        expected: rev,
        pinned: true,
    };
    let e = h.edit_blocking(pin.clone(), receipt("r1", "pin"))?;
    assert_eq!(e.take_revision, Some(rev + 1));
    assert!(r.take_detail(take)?.ok_or("take")?.pinned);
    let again = h.edit_blocking(pin.clone(), receipt("r1", "pin"))?;
    assert!(again.replayed && again.take_revision == Some(rev + 1));
    assert!(matches!(
        h.edit_blocking(pin.clone(), receipt("r1", "other")),
        Err(StoreError::DuplicateId)
    ));
    assert!(matches!(
        h.edit_blocking(pin, receipt("r2", "pin")),
        Err(StoreError::Conflict { current }) if current == rev + 1
    ));

    let inputs = r.version_inputs(Some(take), None)?.ok_or("inputs")?;
    assert_eq!(inputs.transcript.text, src);
    let held = HeldEdit {
        take,
        expected: rev + 1,
        source: inputs.version,
        patch: PatchId(3),
        rule_id: "repair.sorry".into(),
        held_by: serde_json::json!({ "guard": "G2Negations" }),
        action: HeldEditAction::Copy,
        result: Some(NewTranscript {
            id: TranscriptVersionId::new(),
            take,
            purpose: TranscriptPurpose::HeldOverride,
            parent: Some(inputs.version),
            created_at_ms: 5_000,
            model: model()?,
            transcript: inputs.transcript.clone(),
            clean: None,
            timing: serde_json::json!({}),
        }),
        draft: None,
        at_ms: 5_000,
    };
    let e = h.edit_blocking(HistoryEdit::Held(Box::new(held)), receipt("r3", "held"))?;
    assert!(e.version.is_some());
    let d = r.take_detail(take)?.ok_or("take")?;
    assert_eq!(d.versions.len(), 2);
    assert_eq!(
        d.latest().ok_or("v")?.purpose,
        TranscriptPurpose::HeldOverride
    );

    let impact = r.delete_impact(take)?.ok_or("impact")?;
    assert_eq!((impact.takes, impact.drafts), (1, 0));
    let stale = HistoryEdit::Delete {
        take,
        expected: d.summary.revision,
        impact: Sha256([0; 32]),
    };
    assert!(matches!(
        h.edit_blocking(stale, None),
        Err(StoreError::Conflict { .. })
    ));
    let del = HistoryEdit::Delete {
        take,
        expected: d.summary.revision,
        impact: impact.digest,
    };
    let e = h.edit_blocking(del, receipt("r4", "del"))?;
    assert_eq!(e.take_revision, None);
    assert!(r.take_detail(take)?.is_none());
    assert!(r.tombstoned(take)?);
    assert!(matches!(
        h.edit_blocking(
            HistoryEdit::SetPin {
                take,
                expected: d.summary.revision,
                pinned: false
            },
            None
        ),
        Err(StoreError::Gone(_))
    ));
    Ok(())
}

// Protects 13 §3.3.3 USED: the writer records which terms a take's cleanup applied in
// its search row, Studio's read-only connection counts takes per term, and the term ids
// don't leak into History search (only raw and final text match).
#[test]
fn term_usage_counts_takes_per_term() -> R {
    let dir =
        TempDir(std::env::temp_dir().join(format!("parliq-usage-test-{}", ulid::Ulid::generate())));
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
    let with_term = |t: u32| {
        let mut r = held_record("open ghosty");
        r.applied[0].reason = Reason::Term {
            term: parliq_core::text::TermId(t),
            via: parliq_core::text::TermVia::Spelling,
        };
        r
    };
    for (at, clean) in [
        (1_000, Some(with_term(7))),
        (2_000, Some(with_term(7))),
        (3_000, Some(with_term(9))),
        (4_000, None),
    ] {
        write(
            &h,
            Take {
                at_ms: at,
                app: "TextEdit",
                text: "open ghosty",
                clean,
                coverage: StartCoverage::Full,
                outcome: Some(DeliveryOutcome::Inserted),
                cancelled: false,
            },
        )?;
    }
    h.flush_blocking()?;
    let r = StoreReader::open_read_only(&dir.0)?;
    let used = r.term_usage()?;
    let id = parliq_core::text::TermId;
    assert_eq!(
        (used.get(&id(7)), used.get(&id(9)), used.len()),
        (Some(&2), Some(&1), 2)
    );
    let filter = HistoryFilter {
        text: vec!["7".into()],
        ..HistoryFilter::default()
    };
    assert!(
        r.history(&filter, None, 50)?.is_empty(),
        "ids aren't searchable words"
    );
    Ok(())
}

// review 2026-11-28 C4: History page must succeed when a newly accepted take has NULL
// start_coverage (right after TakeAccepted, before OnsetReported).
#[test]
fn history_page_handles_null_start_coverage() -> R {
    let dir = TempDir(
        std::env::temp_dir().join(format!("parliq-history-nullcov-{}", ulid::Ulid::generate())),
    );
    let (store, _) = Store::open(&dir.0, StoreOptions::default())?;
    let h = store.handle();
    let take = TakeId::new();
    post(
        &h,
        StoreCmd::TakeAccepted(Box::new(NewTake {
            take,
            dump: DumpId::new(),
            audio_artifact: AudioArtifactId::new(),
            accepted_at_ms: 1_000,
            key_down_host_ns: 1,
            settings_revision: None,
            rules_revision: None,
            resolved_settings: serde_json::json!({}),
            model: None,
            target: TargetApp::default(),
        })),
    )?;
    h.flush_blocking()?;
    let r = StoreReader::open_read_only(&dir.0)?;
    let rows = r.history(&HistoryFilter::default(), None, 50)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].take, take);
    assert!(!rows[0].start_marked);
    Ok(())
}

// review 2026-11-28 C20: read-only open distinguishes older DBs (`Older`) and invalid
// versions (`Inconsistent`) from newer ones (`Newer`).
#[test]
fn read_only_open_reports_older_and_negative_versions_accurately() -> R {
    let dir = TempDir(
        std::env::temp_dir().join(format!("parliq-history-ver-{}", ulid::Ulid::generate())),
    );
    let (store, _) = Store::open(&dir.0, StoreOptions::default())?;
    drop(store);
    let db = rusqlite::Connection::open(dir.0.join(DB_FILE))?;
    db.pragma_update(None, "user_version", SCHEMA_VERSION - 1)?;
    assert!(matches!(
        StoreReader::open_read_only(&dir.0),
        Err(StoreError::Older(v, cur)) if v == SCHEMA_VERSION - 1 && cur == SCHEMA_VERSION
    ));
    db.pragma_update(None, "user_version", -5)?;
    assert!(matches!(
        StoreReader::open_read_only(&dir.0),
        Err(StoreError::Inconsistent(_))
    ));
    db.pragma_update(None, "user_version", SCHEMA_VERSION + 2)?;
    assert!(matches!(
        StoreReader::open_read_only(&dir.0),
        Err(StoreError::Newer(v, cur)) if v == SCHEMA_VERSION + 2 && cur == SCHEMA_VERSION
    ));
    Ok(())
}

// review 2026-11-28 C21b: held_overrides.draft_revision records the actual saved draft
// revision instead of hardcoding 1.
#[test]
fn held_override_records_actual_draft_revision() -> R {
    let dir = TempDir(
        std::env::temp_dir().join(format!("parliq-history-drev-{}", ulid::Ulid::generate())),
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
    let src = "I can, sorry, can't make it";
    let take = write(
        &h,
        Take {
            at_ms: 1_000,
            app: "TextEdit",
            text: src,
            clean: Some(held_record(src)),
            coverage: StartCoverage::Full,
            outcome: Some(DeliveryOutcome::Inserted),
            cancelled: false,
        },
    )?;
    let draft = parliq_core::DraftId::new();
    post(
        &h,
        StoreCmd::DraftSaved(Box::new(NewDraftRevision {
            draft,
            at_ms: 2_000,
            reason: "editor".into(),
            dump: None,
            target: TargetApp::default(),
            text: "rev 1".into(),
            selection_utf16: None,
            sources: vec![take],
        })),
    )?;
    h.flush_blocking()?;
    let r = StoreReader::open_read_only(&dir.0)?;
    let inputs = r.version_inputs(Some(take), None)?.ok_or("inputs")?;
    let held = HeldEdit {
        take,
        expected: inputs.take_revision,
        source: inputs.version,
        patch: PatchId(3),
        rule_id: "repair.sorry".into(),
        held_by: serde_json::json!({ "guard": "G2Negations" }),
        action: HeldEditAction::NewDraft,
        result: None,
        draft: Some(NewDraftRevision {
            draft,
            at_ms: 3_000,
            reason: "held_override".into(),
            dump: None,
            target: TargetApp::default(),
            text: "rev 2".into(),
            selection_utf16: None,
            sources: vec![take],
        }),
        at_ms: 3_000,
    };
    h.edit_blocking(HistoryEdit::Held(Box::new(held)), None)?;
    let db = rusqlite::Connection::open(dir.0.join(DB_FILE))?;
    let stored_rev: i64 = db.query_row(
        "SELECT draft_revision FROM held_overrides WHERE take_id = ?1",
        [take.to_string()],
        |row| row.get(0),
    )?;
    assert_eq!(stored_rev, 2);
    Ok(())
}
