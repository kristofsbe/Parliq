//! Store behaviour through the public API: writer, reader and recovery on a real
//! SQLite file in a temp dir.

use parliq_core::{
    AudioArtifactId, CaptureStart, CoverageCause, DeliveryAttemptId, DraftId, DumpId,
    InferenceStats, ModelId, OnsetReport, ReleaseFence, SampleIndex, Sha256, StartCoverage, TakeId,
    Transcript, TranscriptVersionId,
};
use parliq_store::delivery::{ClipboardDisposition, DeliveryEvidence, DeliveryOutcome, PasteRoute};
use parliq_store::*;
use std::error::Error;
use std::path::PathBuf;
use std::sync::mpsc;

type R<T = ()> = Result<T, Box<dyn Error>>;

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("parliq-store-test-{}", ulid::Ulid::generate())))
    }
}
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

/// Post without blocking; on a full queue yield and retry (tests only).
fn post(h: &StoreHandle, mut cmd: StoreCmd) -> R {
    loop {
        match h.try_post(cmd) {
            Ok(()) => return Ok(()),
            Err(PostError::Full(c)) => {
                cmd = *c;
                std::thread::yield_now();
            }
            Err(e) => return Err(e.into()),
        }
    }
}

fn accept(take: TakeId, dump: DumpId, at_ms: i64) -> R<StoreCmd> {
    Ok(StoreCmd::TakeAccepted(Box::new(NewTake {
        take,
        dump,
        audio_artifact: AudioArtifactId::new(),
        accepted_at_ms: at_ms,
        key_down_host_ns: 1_000_000,
        settings_revision: None,
        rules_revision: None,
        resolved_settings: serde_json::json!({}),
        model: Some(model()?),
        target: TargetApp {
            bundle_id: Some("com.apple.TextEdit".into()),
            display_name: Some("TextEdit".into()),
        },
    })))
}

fn onset_warm() -> OnsetReport {
    OnsetReport {
        start: CaptureStart::Warm,
        coverage: StartCoverage::Full,
        start_uncovered_us: 0,
        sample_ready_us: -120_000,
        ready_cue_us: Some(16_000),
        clip_suspected: None,
    }
}

fn fence() -> ReleaseFence {
    ReleaseFence {
        key_up_sample: SampleIndex(32_000),
        fence_sample: SampleIndex(33_600),
        key_up_host_ns: 2_000_000_000,
        extended_for_speech: false,
    }
}

fn transcript(take: TakeId, id: TranscriptVersionId, text: &str, at_ms: i64) -> R<StoreCmd> {
    Ok(StoreCmd::TranscriptStored(Box::new(NewTranscript {
        id,
        take,
        purpose: TranscriptPurpose::Original,
        parent: None,
        created_at_ms: at_ms,
        model: model()?,
        transcript: Transcript {
            text: text.into(),
            words: vec![],
            language: Some("en".into()),
            audio_end: SampleIndex(33_600),
            fallback_reason: None,
            stats: InferenceStats::default(),
        },
        clean: None,
        timing: serde_json::json!({}),
    })))
}

fn attempt(
    take: TakeId,
    version: Option<TranscriptVersionId>,
    payload: &str,
    result: Option<(DeliveryOutcome, DeliveryEvidence)>,
    at_ms: i64,
) -> StoreCmd {
    StoreCmd::DeliveryRecorded(Box::new(NewAttempt {
        id: DeliveryAttemptId::new(),
        source: AttemptSource::Automatic,
        take: Some(take),
        transcript_version: version,
        draft: None,
        created_at_ms: at_ms,
        result: result.map(|(outcome, evidence)| AttemptResult {
            outcome,
            evidence,
            clipboard: Some(ClipboardDisposition::Restored),
        }),
        route: Some(PasteRoute::Hid),
        target: TargetApp::default(),
        input_source_id: None,
        payload: payload.into(),
        reason: None,
        trace: serde_json::json!({}),
    }))
}

/// One step of a scripted take.
#[derive(Clone)]
enum Step {
    Onset,
    Close(TakeEnd),
    Seal,
    Text(&'static str),
    Delivered(DeliveryOutcome, DeliveryEvidence),
    /// Attempt recorded before dispatch, never settled (crash window).
    Intent,
    Draft(&'static str),
    Empty,
}

/// Runs a scripted take; every step gets the next tick of a fake wall clock.
fn run_take(h: &StoreHandle, clock: &mut i64, steps: &[Step]) -> R<TakeId> {
    let take = TakeId::new();
    let version = TranscriptVersionId::new();
    let mut text = "";
    let mut tick = || {
        *clock += 10;
        *clock
    };
    post(h, accept(take, DumpId::new(), tick())?)?;
    for step in steps {
        let at = tick();
        let cmd = match step.clone() {
            Step::Onset => StoreCmd::OnsetReported {
                take,
                onset: onset_warm(),
            },
            Step::Close(end) => StoreCmd::TakeClosed {
                take,
                fence: matches!(end, TakeEnd::Fenced).then(fence),
                end,
                at_ms: at,
            },
            Step::Seal => StoreCmd::AudioClosed {
                take,
                audio: AudioEnd::Sealed {
                    samples: 33_600,
                    sha256: Sha256([1; 32]),
                },
                at_ms: at,
            },
            Step::Text(t) => {
                text = t;
                transcript(take, version, t, at)?
            }
            Step::Delivered(o, e) => attempt(take, Some(version), text, Some((o, e)), at),
            Step::Intent => attempt(take, Some(version), text, None, at),
            Step::Draft(t) => StoreCmd::DraftSaved(Box::new(NewDraftRevision {
                draft: DraftId::new(),
                at_ms: at,
                reason: "not_dispatched".into(),
                dump: None,
                target: TargetApp::default(),
                text: t.into(),
                selection_utf16: None,
                sources: vec![take],
            })),
            Step::Empty => StoreCmd::OutputEmpty { take, at_ms: at },
        };
        post(h, cmd)?;
    }
    Ok(take)
}

/// A store whose failed writes are collected, so no case passes on a rejected write.
struct Opened {
    store: Store,
    report: RecoveryReport,
    failures: mpsc::Receiver<String>,
}

impl Opened {
    fn assert_no_failed_writes(&self) {
        let failed: Vec<String> = self.failures.try_iter().collect();
        assert!(failed.is_empty(), "failed writes: {failed:?}");
    }
}

fn open(dir: &TempDir) -> R<Opened> {
    let (fail_tx, failures) = mpsc::channel();
    let events: EventSink = Box::new(move |e| {
        if let StoreEvent::Failed { kind, error, .. } = e {
            let _ = fail_tx.send(format!("{kind}: {error}"));
        }
    });
    let (store, report) = Store::open(
        &dir.0,
        StoreOptions {
            events: Some(events),
            ..StoreOptions::default()
        },
    )?;
    post(
        &store.handle(),
        StoreCmd::RegisterModel {
            model: model()?,
            manifest: serde_json::json!({ "v": 1 }),
            at_ms: 1,
        },
    )?;
    Ok(Opened {
        store,
        report,
        failures,
    })
}

// Protects 06 §Continue, revise and re-deliver (Paste Last eligibility) and the M1
// exit criterion "a secure-field take is retrievable with ⌃⌥V; no text is lost".
#[test]
fn paste_last_eligibility() -> R {
    use DeliveryEvidence as E;
    use DeliveryOutcome as O;
    use Step::*;
    let fenced = || Close(TakeEnd::Fenced);
    let inserted = |t| {
        vec![
            Onset,
            fenced(),
            Text(t),
            Delivered(O::Inserted, E::ExactText),
            Seal,
        ]
    };

    /// (case, takes in order, expected payload text, expected from a draft, may duplicate)
    type Case = (
        &'static str,
        Vec<Vec<Step>>,
        Option<(&'static str, bool, bool)>,
    );
    let cases: Vec<Case> = vec![
        (
            "inserted take",
            vec![inserted("Hello world.")],
            Some(("Hello world.", false, false)),
        ),
        (
            "unconfirmed take warns about duplicates",
            vec![vec![
                Onset,
                fenced(),
                Text("sent"),
                Delivered(O::Unconfirmed, E::DispatchOnly),
            ]],
            Some(("sent", false, true)),
        ),
        (
            "failed attempt recovered to a draft",
            vec![vec![
                Onset,
                fenced(),
                Text("secret"),
                Delivered(O::Failed, E::NotDispatched),
                Draft("secret"),
            ]],
            Some(("secret", true, false)),
        ),
        (
            "secure field: draft outcome",
            vec![vec![
                Onset,
                fenced(),
                Text("pin is 4"),
                Draft("pin is 4"),
                Delivered(O::Draft, E::NotDispatched),
            ]],
            Some(("pin is 4", true, false)),
        ),
        (
            "interrupted capture kept as draft",
            vec![vec![
                Onset,
                Close(TakeEnd::Partial {
                    reason: "device_lost".into(),
                }),
                Text("cut"),
                Draft("cut"),
            ]],
            Some(("cut", true, false)),
        ),
        (
            "silent take",
            vec![vec![Close(TakeEnd::Silent), Text("uh")]],
            None,
        ),
        (
            "cancelled take",
            vec![vec![
                Onset,
                Close(TakeEnd::Cancelled {
                    reason: "esc".into(),
                }),
                Text("no"),
            ]],
            None,
        ),
        (
            "unfinished take",
            vec![vec![Onset, fenced(), Text("in flight")]],
            None,
        ),
        (
            "dispatch intent only",
            vec![vec![Onset, fenced(), Text("maybe"), Intent]],
            None,
        ),
        (
            "empty text",
            vec![vec![Onset, fenced(), Text(""), Empty]],
            None,
        ),
        (
            "older inserted beats newer silent",
            vec![inserted("first"), vec![Close(TakeEnd::Silent), Text("hmm")]],
            Some(("first", false, false)),
        ),
        (
            "newer inserted beats older draft",
            vec![
                vec![
                    Onset,
                    fenced(),
                    Text("old"),
                    Delivered(O::Failed, E::NotDispatched),
                    Draft("old"),
                ],
                inserted("new"),
            ],
            Some(("new", false, false)),
        ),
        (
            "newer draft beats older inserted",
            vec![
                inserted("old"),
                vec![
                    Onset,
                    fenced(),
                    Text("new"),
                    Delivered(O::Failed, E::NotDispatched),
                    Draft("new"),
                ],
            ],
            Some(("new", true, false)),
        ),
    ];

    for (name, takes, want) in cases {
        let dir = TempDir::new();
        let opened = open(&dir)?;
        let store = &opened.store;
        let h = store.handle();
        let mut clock = 1_000;
        for steps in &takes {
            run_take(&h, &mut clock, steps)?;
        }
        h.flush_blocking()?;
        let got = store.reader()?.paste_last()?;
        let got = got.map(|p| {
            let from_draft = matches!(p.source, PasteLastSource::Draft { .. });
            (p.text, from_draft, p.may_duplicate)
        });
        let want = want.map(|(t, d, m)| (t.to_owned(), d, m));
        assert_eq!(got, want, "{name}");
        opened.assert_no_failed_writes();
    }
    Ok(())
}

// Protects the hard rule "no SQLite wait between key-up and the paste": try_post never
// blocks, even with the writer stalled and the queue full; and the writer applies a
// burst in posting order (ordinals and commit revisions follow the queue).
#[test]
fn writer_never_blocks_and_keeps_order_under_burst() -> R {
    let dir = TempDir::new();
    let (gate_tx, gate_rx) = mpsc::channel::<()>();
    let (seen_tx, seen_rx) = mpsc::channel::<(u64, &'static str)>();
    let mut stalled = true;
    let events: EventSink = Box::new(move |e| {
        if stalled {
            let _ = gate_rx.recv(); // the writer stalls on its first commit
            stalled = false;
        }
        if let StoreEvent::Committed {
            commit_revision,
            kind,
            ..
        } = e
        {
            let _ = seen_tx.send((commit_revision, kind));
        }
    });
    let (store, _) = Store::open(
        &dir.0,
        StoreOptions {
            queue_capacity: 8,
            events: Some(events),
            ..StoreOptions::default()
        },
    )?;
    let h = store.handle();
    post(
        &h,
        StoreCmd::RegisterModel {
            model: model()?,
            manifest: serde_json::json!({}),
            at_ms: 1,
        },
    )?;

    // Fill the queue while the writer is stalled: the 9th post must come straight back.
    let dump = DumpId::new();
    let takes: Vec<TakeId> = (0..64).map(|_| TakeId::new()).collect();
    let mut pending = Vec::new();
    for (i, take) in takes.iter().enumerate() {
        pending.push(accept(*take, dump, 1_000 + i as i64)?);
    }
    let mut rest = pending.into_iter();
    let mut full_seen = false;
    for cmd in rest.by_ref() {
        let t0 = std::time::Instant::now();
        let r = h.try_post(cmd);
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(50),
            "try_post waited"
        );
        if let Err(PostError::Full(c)) = r {
            full_seen = true;
            let _ = gate_tx.send(()); // release the writer, then post the rest
            post(&h, *c)?;
            break;
        }
        r?;
    }
    assert!(full_seen, "a stalled writer must surface Full, not block");
    for cmd in rest {
        post(&h, cmd)?;
    }
    // Interleave a second command kind per take to check cross-kind ordering.
    for take in &takes {
        post(
            &h,
            StoreCmd::OnsetReported {
                take: *take,
                onset: onset_warm(),
            },
        )?;
    }
    h.flush_blocking()?;

    let seen: Vec<_> = seen_rx.try_iter().collect();
    assert_eq!(seen.len(), 1 + 2 * takes.len(), "every command committed");
    for (i, (rev, _)) in seen.iter().enumerate() {
        assert_eq!(*rev, i as u64 + 1, "commit revisions follow the queue");
    }
    assert!(
        seen[1..=takes.len()]
            .iter()
            .all(|(_, k)| *k == "take_accepted")
    );
    let reader = store.reader()?;
    for (i, take) in takes.iter().enumerate() {
        let row = reader.take(*take)?.ok_or("take missing")?;
        assert_eq!(row.ordinal, i as u64, "ordinal follows posting order");
        assert_eq!(row.dump, dump);
        assert_eq!(row.coverage, Some(StartCoverage::Full));
    }
    Ok(())
}

// Protects 02b §Recovery rule 1 / 06 "Restart finds an unfinished accepted attempt":
// after a crash, unresolved takes become Unconfirmed/CrashUncertain, are never offered
// for automatic output or Paste Last, and missing coverage is `partial`+`unknown` (R2c).
#[test]
fn recovery_after_crash_marks_unresolved_takes() -> R {
    use Step::*;
    let dir = TempDir::new();
    let mut clock = 1_000;
    let first = open(&dir)?;
    assert_eq!(first.report, RecoveryReport::default());
    let h = first.store.handle();
    // C: fully delivered, older than A and B (so Paste Last must skip the recovered ones).
    let c = run_take(
        &h,
        &mut clock,
        &[
            Onset,
            Close(TakeEnd::Fenced),
            Text("done"),
            Delivered(DeliveryOutcome::Inserted, DeliveryEvidence::ExactText),
        ],
    )?;
    // A: accepted, crashed while capturing (no onset, no release persisted).
    let a = run_take(&h, &mut clock, &[])?;
    // B: transcribed, dispatch intent recorded, crashed before the receipt.
    let b = run_take(
        &h,
        &mut clock,
        &[Onset, Close(TakeEnd::Fenced), Text("maybe sent"), Intent],
    )?;
    h.flush_blocking()?;
    first.assert_no_failed_writes();
    // Crash: no clean shutdown (the writer is never drained, joined or checkpointed).
    std::mem::forget(first.store);

    let second = open(&dir)?;
    let (store, report) = (&second.store, &second.report);
    let recovered: Vec<TakeId> = report.takes.iter().map(|t| t.take).collect();
    assert_eq!(
        recovered,
        vec![a, b],
        "every unresolved take reaches spool reconciliation"
    );
    assert_eq!(report.takes[0].state_found, TakeRowState::Capturing);
    assert_eq!(
        report.settled_attempts.len(),
        1,
        "B's dangling attempt is settled"
    );
    store.handle().flush_blocking()?;
    second.assert_no_failed_writes();
    let reader = store.reader()?;

    let ra = reader.take(a)?.ok_or("A missing")?;
    assert_eq!(ra.state, TakeRowState::Partial);
    assert_eq!(ra.output, OutputRowState::Unconfirmed);
    assert_eq!(
        (ra.coverage, ra.start_uncovered_us),
        (
            Some(StartCoverage::Partial {
                cause: CoverageCause::Unknown
            }),
            Some(0)
        ),
        "never `full` by default"
    );
    let rb = reader.take(b)?.ok_or("B missing")?;
    assert_eq!(rb.output, OutputRowState::Unconfirmed);
    assert_eq!(
        rb.coverage,
        Some(StartCoverage::Full),
        "a stored report is kept"
    );
    assert_eq!(
        reader.take(c)?.ok_or("C missing")?.output,
        OutputRowState::Inserted
    );

    // Recovered takes are offered in History only: Paste Last still picks C.
    let last = reader.paste_last()?.ok_or("no paste-last payload")?;
    assert_eq!(last.text, "done");

    // Evidence rows: one crash_uncertain recovery attempt per recovered take.
    let db = rusqlite::Connection::open(store.db_path())?;
    let rows: i64 = db.query_row(
        "SELECT count(*) FROM delivery_attempts
         WHERE outcome = 'unconfirmed' AND evidence = 'crash_uncertain'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(rows, 3, "B's settled intent + recovery rows for A and B");
    drop(db);

    // A second restart finds nothing left to recover.
    drop(reader);
    drop(second);
    assert_eq!(open(&dir)?.report, RecoveryReport::default());
    Ok(())
}

// Protects 02b contract check 1 (FTS insert/update/delete) and "refresh derived search
// rows in the same writer transaction as their sources".
#[test]
fn search_rows_follow_transcript_versions() -> R {
    let dir = TempDir::new();
    let opened = open(&dir)?;
    let store = &opened.store;
    let h = store.handle();
    let mut clock = 1_000;
    let take = run_take(&h, &mut clock, &[Step::Text("alpha bravo")])?;
    let mut rerun = transcript(take, TranscriptVersionId::new(), "charlie delta", 5_000)?;
    if let StoreCmd::TranscriptStored(t) = &mut rerun {
        t.purpose = TranscriptPurpose::Rerun; // one `original` per take (take_original index)
    }
    post(&h, rerun)?;
    h.flush_blocking()?;
    opened.assert_no_failed_writes();
    let db = rusqlite::Connection::open(store.db_path())?;
    let hits = |q: &str| -> rusqlite::Result<i64> {
        db.query_row(
            "SELECT count(*) FROM history_search WHERE history_search MATCH ?1",
            [q],
            |r| r.get(0),
        )
    };
    assert_eq!(hits("alpha")?, 0, "the older version's row was replaced");
    assert_eq!(hits("charlie")?, 1);
    Ok(())
}

// Protects the M1 exit "killing the agent mid-take recovers its valid checkpointed prefix"
// with 06's "recovered takes are offered, never auto-pasted" and the hard rule
// "Unconfirmed is never converted to a draft": the recovered text is a new draft that
// Paste Last offers with a duplicate warning, while the take's output stays Unconfirmed.
// Also an orphan spool take (its TakeAccepted lost) gets the same recovery marking.
#[test]
fn recovered_take_is_offered_as_a_draft_with_duplicate_warning() -> R {
    let dir = TempDir::new();
    let mut clock = 1_000;
    let first = open(&dir)?;
    let h = first.store.handle();
    let a = run_take(&h, &mut clock, &[])?;
    h.flush_blocking()?;
    std::mem::forget(first.store);

    let second = open(&dir)?;
    assert_eq!(second.report.takes.len(), 1);
    let h = second.store.handle();
    // What spool reconciliation posts: the sealed prefix, the re-run transcript, the draft.
    post(
        &h,
        StoreCmd::AudioClosed {
            take: a,
            audio: AudioEnd::Partial { samples: 16_000 },
            at_ms: 2_000,
        },
    )?;
    let mut rerun = match transcript(a, TranscriptVersionId::new(), "hello world", 2_001)? {
        StoreCmd::TranscriptStored(t) => t,
        _ => unreachable!(),
    };
    rerun.purpose = TranscriptPurpose::Rerun;
    post(&h, StoreCmd::TranscriptStored(rerun))?;
    post(
        &h,
        StoreCmd::DraftSaved(Box::new(NewDraftRevision {
            draft: DraftId::new(),
            at_ms: 2_002,
            reason: "recovered".into(),
            dump: None,
            target: TargetApp::default(),
            text: "hello world".into(),
            selection_utf16: None,
            sources: vec![a],
        })),
    )?;
    // An orphan: accepted in the spool, never in SQLite.
    let orphan = TakeId::new();
    post(&h, accept(orphan, DumpId::new(), 2_003)?)?;
    post(
        &h,
        StoreCmd::TakeRecovered {
            take: orphan,
            at_ms: 2_004,
        },
    )?;
    h.flush_blocking()?;
    second.assert_no_failed_writes();

    let reader = second.store.reader()?;
    let ra = reader.take(a)?.ok_or("A missing")?;
    assert_eq!(
        ra.output,
        OutputRowState::Unconfirmed,
        "never rewritten to draft"
    );
    assert_eq!(ra.audio, AudioRowState::Partial);
    let last = reader.paste_last()?.ok_or("recovered draft not offered")?;
    assert_eq!(last.text, "hello world");
    assert!(matches!(last.source, PasteLastSource::Draft { .. }));
    assert!(
        last.may_duplicate,
        "a crash-uncertain source may already be in the app"
    );
    let ro = reader.take(orphan)?.ok_or("orphan missing")?;
    assert_eq!(
        (ro.state, ro.output),
        (TakeRowState::Partial, OutputRowState::Unconfirmed)
    );
    Ok(())
}

// Protects 02b §Settings and precedence: a save is a compare-and-set on the current
// revision, publishes `settings_saved` after commit, survives reopen, and a request ID
// replays its result once (same digest) or fails `DuplicateId` (different digest).
#[test]
fn settings_compare_and_set_and_receipts() -> R {
    use parliq_core::SettingsRevision;
    use parliq_core::settings::{SettingsV1, WarmWindow};
    let dir = TempDir::new();
    let (commit_tx, commits) = mpsc::channel();
    let events: EventSink = Box::new(move |e| {
        if let StoreEvent::Committed { kind, ids, .. } = e {
            let _ = commit_tx.send((kind, ids.settings));
        }
    });
    let (store, _) = Store::open(
        &dir.0,
        StoreOptions {
            events: Some(events),
            ..StoreOptions::default()
        },
    )?;
    let reader = store.reader()?;
    let first = reader.current_settings()?;
    assert_eq!(first.revision.get(), 1);
    assert_eq!(first.settings, SettingsV1::default());

    let mut next = first.settings.clone();
    next.audio.warm_window = WarmWindow::Off;
    let receipt = RequestReceipt {
        request_id: "01JREQUEST00000000000000AA".into(),
        digest: [1; 32],
    };
    let h = store.handle();
    let saved = h.save_settings_blocking(first.revision, next.clone(), Some(receipt.clone()))?;
    assert_eq!((saved.revision.get(), saved.replayed), (2, false));
    assert_eq!(commits.recv()?, ("settings_saved", Some(saved.revision)));

    // Same request again: the same result, nothing new written, no event.
    let again = h.save_settings_blocking(first.revision, next.clone(), Some(receipt.clone()))?;
    assert_eq!((again.revision, again.replayed), (saved.revision, true));
    let other = RequestReceipt {
        digest: [2; 32],
        ..receipt
    };
    assert!(matches!(
        h.save_settings_blocking(saved.revision, next.clone(), Some(other)),
        Err(StoreError::DuplicateId)
    ));
    // A stale expected revision loses; an invalid record never reaches the table.
    assert!(matches!(
        h.save_settings_blocking(first.revision, next.clone(), None),
        Err(StoreError::Conflict { current: 2 })
    ));
    let mut invalid = next.clone();
    invalid.input.hold_ms = 0;
    assert!(matches!(
        h.save_settings_blocking(saved.revision, invalid, None),
        Err(StoreError::Invalid(_))
    ));
    assert!(commits.try_recv().is_err());
    drop(reader);
    drop(store);

    let (store, _) = Store::open(&dir.0, StoreOptions::default())?;
    let now = store.reader()?.current_settings()?;
    assert_eq!(now.revision, SettingsRevision::new(2)?);
    assert_eq!(now.settings.audio.warm_window, WarmWindow::Off);
    assert!(now.commit_revision >= 1);
    Ok(())
}

// Protects 02b §Settings and precedence for vocabulary: an edit is a compare-and-set on
// `current_rules_id` that writes the library rows and one complete `rule_revisions`
// snapshot in the same transaction; a library that doesn't compile writes nothing; a
// request ID replays; an old revision stays readable after the term is deleted, so a
// take's `rule_revision_id` still names the vocabulary it used.
#[test]
fn vocabulary_edits_write_rule_revisions() -> R {
    use parliq_core::text::{NewTerm, TermId, VocabularyEdit, VocabularyEntry};
    let dir = TempDir::new();
    let (commit_tx, commits) = mpsc::channel();
    let events: EventSink = Box::new(move |e| {
        if let StoreEvent::Committed { kind, ids, .. } = e {
            let _ = commit_tx.send((kind, ids.rules));
        }
    });
    let (store, _) = Store::open(
        &dir.0,
        StoreOptions {
            events: Some(events),
            ..StoreOptions::default()
        },
    )?;
    let reader = store.reader()?;
    let boot = reader.current_rules()?;
    assert_eq!(
        (boot.id, boot.dictionary.clone()),
        (1, Dictionary::default())
    );
    let ok = || -> Compile { Box::new(|_| Ok("test-compiler/1".to_owned())) };
    let parliq = NewTerm {
        canonical: "Parliq".into(),
        typed: None,
        sounds_like: vec!["par lick".into()],
        keep_case: true,
        force_risky: false,
    };
    let h = store.handle();
    let receipt = RequestReceipt::new("01JREQUEST00000000000000VB", b"add parliq");
    let saved = h.save_vocabulary_blocking(
        1,
        vec![
            VocabularyEdit::AddTerm(parliq.clone()),
            VocabularyEdit::AddRule {
                from: "friday".into(),
                to: "5".into(),
            },
        ],
        ok(),
        Some(receipt.clone()),
    )?;
    assert_eq!((saved.rules_revision, saved.replayed), (2, false));
    assert_eq!(commits.recv()?, ("vocabulary_saved", Some(2)));
    let rev2 = reader.current_rules()?;
    assert_eq!(
        rev2.dictionary.terms,
        vec![parliq.clone().with_id(TermId(1))]
    );
    assert_eq!(rev2.dictionary.rules.len(), 1);
    assert_eq!(rev2.compiler_version, "test-compiler/1");
    assert_ne!(rev2.sha256, boot.sha256);

    // The same request again replays; a stale expected revision loses.
    let again = h.save_vocabulary_blocking(1, vec![], ok(), Some(receipt))?;
    assert_eq!((again.rules_revision, again.replayed), (2, true));
    assert!(matches!(
        h.save_vocabulary_blocking(1, vec![VocabularyEdit::DeleteTerm(TermId(1))], ok(), None),
        Err(StoreError::Conflict { current: 2 })
    ));
    // The compiler refuses: neither the row nor a revision is written.
    let refuse: Compile = Box::new(|d| {
        assert_eq!(d.terms.len(), 2, "the compiler sees the edited library");
        Err("key \"par lick\" is claimed twice".to_owned())
    });
    assert!(matches!(
        h.save_vocabulary_blocking(
            2,
            vec![VocabularyEdit::AddTerm(parliq.clone())],
            refuse,
            None
        ),
        Err(StoreError::Invalid(_))
    ));
    assert!(matches!(
        h.save_vocabulary_blocking(2, vec![VocabularyEdit::DeleteTerm(TermId(9))], ok(), None),
        Err(StoreError::NotFound("term"))
    ));
    let (entries, current, _) = reader.vocabulary()?;
    assert_eq!((entries.len(), current), (2, 2));

    // Update bumps the row revision; delete leaves revision 3's snapshot readable.
    let mut renamed = parliq.clone().with_id(TermId(1));
    renamed.typed = Some("parliq".into());
    h.save_vocabulary_blocking(
        2,
        vec![VocabularyEdit::UpdateTerm(renamed.clone())],
        ok(),
        None,
    )?;
    let (entries, _, _) = reader.vocabulary()?;
    assert!(matches!(&entries[0], VocabularyEntry::Term { term, revision: 2 } if *term == renamed));
    let gone =
        h.save_vocabulary_blocking(3, vec![VocabularyEdit::DeleteTerm(TermId(1))], ok(), None)?;
    assert_eq!(gone.rules_revision, 4);
    assert!(reader.current_rules()?.dictionary.terms.is_empty());
    assert_eq!(reader.rule_revision(3)?.dictionary.terms, vec![renamed]);
    assert!(matches!(
        reader.rule_revision(9),
        Err(StoreError::NotFound("rule revision"))
    ));
    Ok(())
}

// review 2026-11-28 #5: onset clip evidence reported during a take must not be wiped when
// a later OnsetReported writes ready_cue_us with clip_suspected = None.
#[test]
fn onset_clip_suspected_survives_ready_cue_update() -> R {
    use parliq_core::OnsetEvidence;
    let dir = TempDir::new();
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
    let take = TakeId::new();
    post(&h, accept(take, DumpId::new(), 1_000)?)?;
    // First report: acoustic onset evidence detected during the take.
    post(
        &h,
        StoreCmd::OnsetReported {
            take,
            onset: OnsetReport {
                start: CaptureStart::Cold,
                coverage: StartCoverage::Partial {
                    cause: CoverageCause::Cold,
                },
                start_uncovered_us: 30_000,
                sample_ready_us: 30_000,
                ready_cue_us: None,
                clip_suspected: Some(OnsetEvidence::EarlyGate),
            },
        },
    )?;
    // Second report: ready_cue_us recorded at finish, with clip_suspected = None.
    post(
        &h,
        StoreCmd::OnsetReported {
            take,
            onset: OnsetReport {
                start: CaptureStart::Cold,
                coverage: StartCoverage::Partial {
                    cause: CoverageCause::Cold,
                },
                start_uncovered_us: 30_000,
                sample_ready_us: 30_000,
                ready_cue_us: Some(45_000),
                clip_suspected: None,
            },
        },
    )?;
    h.flush_blocking()?;
    let reader = store.reader()?;
    let row = reader.take(take)?.ok_or("take missing")?;
    assert_eq!(row.ready_cue_us, Some(45_000));
    assert_eq!(row.clip_suspected, Some(OnsetEvidence::EarlyGate));
    Ok(())
}
