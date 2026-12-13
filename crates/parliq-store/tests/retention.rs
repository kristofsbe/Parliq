//! Retention (02b §Recovery and retention rules 1–5, 01 AC-13.2, M4 exit "the retention
//! job respects edit, delete and pin races") through the real store and real spool files:
//! every take here has a sealed `takes/<TakeId>/` directory written by the spool writer,
//! and the job unlinks with `spool::remove_take`, as the agent does.
#![allow(clippy::expect_used, clippy::unwrap_used)] // test harness

use parliq_audio::spool::{
    self, SpoolConfig, SpoolFeed, SpoolHandle, SpoolNotice, SpoolOutput, SpoolWriter, StartRecord,
};
use parliq_core::{
    AudioArtifactId, CaptureStart, DeliveryAttemptId, DraftId, DumpId, GestureId, InferenceStats,
    ModelId, OnsetReport, ReleaseFence, SampleIndex, Sha256, StartCoverage, TakeId, Transcript,
    TranscriptVersionId,
};
use parliq_store::delivery::{DeliveryEvidence, DeliveryOutcome, PasteRoute};
use parliq_store::retention::{DAY_MS, PurgeKey, PurgeKind};
use parliq_store::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HOUR_MS: i64 = 3_600_000;
const SAMPLES: u64 = 16_000;

// ---------------------------------------------------------------------------------------
// The world: a store, a spool root with a live spool writer, and a fixed "now".

#[derive(Clone, Default)]
struct Notices(Arc<Mutex<Vec<SpoolNotice>>>);

impl SpoolOutput for Notices {
    fn notice(&mut self, n: SpoolNotice) {
        self.0.lock().unwrap().push(n);
    }
}

/// Every `StoreEvent::Failed`, by command kind and take.
type Failures = Arc<Mutex<Vec<(&'static str, Option<TakeId>, String)>>>;

struct World {
    dir: PathBuf,
    root: PathBuf,
    store: Option<Store>,
    failures: Failures,
    spool: Option<(SpoolWriter, SpoolHandle, SpoolFeed, Notices)>,
    now: i64,
    gesture: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Released, sealed, transcribed, inserted.
    Delivered,
    /// Esc on an accepted take: output `cancelled`, audio a partial prefix.
    Cancelled,
    /// Cancelled, then recovered into a draft: no longer "unrecovered".
    CancelledRecovered,
    /// Accepted, still capturing (audio open, output pending).
    Capturing,
}

#[derive(Clone, Copy)]
struct Seeded {
    take: TakeId,
}

impl World {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("parliq-retention-{}", ulid::Ulid::generate()));
        let root = dir.join("takes");
        std::fs::create_dir_all(&root).unwrap();
        let mut w = World {
            dir,
            root,
            store: None,
            failures: Failures::default(),
            spool: None,
            now: now_ms(),
            gesture: 0,
        };
        w.open();
        let n = Notices::default();
        let (writer, handle, feed) =
            SpoolWriter::spawn(SpoolConfig::new(&w.root), Box::new(n.clone())).unwrap();
        w.spool = Some((writer, handle, feed, n));
        w.post(StoreCmd::RegisterModel {
            model: model(),
            manifest: serde_json::json!({}),
            at_ms: w.now,
        });
        w
    }

    /// (Re)opens the store, running startup recovery as the agent does.
    fn open(&mut self) {
        let failures = self.failures.clone();
        let (store, _report) = Store::open(
            &self.dir,
            StoreOptions {
                events: Some(Box::new(move |e| {
                    if let StoreEvent::Failed { kind, ids, error } = e {
                        failures
                            .lock()
                            .unwrap()
                            .push((kind, ids.take, error.to_string()));
                    }
                })),
                ..StoreOptions::default()
            },
        )
        .unwrap();
        self.store = Some(store);
    }

    /// Simulated crash: the store goes away with whatever is committed.
    fn restart(&mut self) {
        self.store = None;
        self.open();
    }

    fn store(&self) -> &Store {
        self.store.as_ref().unwrap()
    }

    fn h(&self) -> StoreHandle {
        self.store().handle()
    }

    fn post(&self, cmd: StoreCmd) {
        self.h().post_blocking(cmd).unwrap();
    }

    fn flush(&self) {
        self.h().flush_blocking().unwrap();
    }

    fn failed(&self, kind: &str, take: TakeId) -> Option<String> {
        self.failures
            .lock()
            .unwrap()
            .iter()
            .find(|(k, t, _)| *k == kind && *t == Some(take))
            .map(|(_, _, e)| e.clone())
    }

    fn dir_of(&self, take: TakeId) -> PathBuf {
        self.root.join(take.to_string())
    }

    /// Writes a real spool take through the spool writer; returns its sealed audio.
    fn spool_take(&mut self, take: TakeId, cancel: bool) -> spool::SealedAudio {
        self.gesture += 1;
        let gesture = GestureId(self.gesture);
        let (_, handle, feed, notices) = self.spool.as_mut().unwrap();
        feed.open(take, gesture, 1, "fixture");
        feed.start(
            take,
            StartRecord {
                capture_start: CaptureStart::Warm,
                coverage: StartCoverage::Full,
                start_uncovered_us: 0,
                sample_ready_us: -100_000,
                origin_host_ns: 1,
            },
        );
        let pcm: Vec<i16> = (0..SAMPLES).map(|i| (i % 512) as i16 - 256).collect();
        feed.accept(take);
        feed.pcm(take, 0, &pcm);
        if cancel {
            feed.cancel(take);
        } else {
            feed.hold(take, 2);
            feed.fence(take, fence());
            handle.seal(take);
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let found = notices.0.lock().unwrap().iter().find_map(|n| match n {
                SpoolNotice::Sealed { take: t, audio, .. } if *t == take => Some(*audio),
                _ => None,
            });
            if let Some(a) = found {
                return a;
            }
            assert!(Instant::now() < deadline, "spool seal timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// One take accepted `age_ms` before `now`, with real spool audio.
    fn seed(&mut self, age_ms: i64, kind: Kind) -> Seeded {
        let take = TakeId::new();
        let at = self.now - age_ms;
        self.post(StoreCmd::TakeAccepted(Box::new(NewTake {
            take,
            dump: DumpId::new(),
            audio_artifact: AudioArtifactId::new(),
            accepted_at_ms: at,
            key_down_host_ns: 1,
            settings_revision: None,
            rules_revision: None,
            resolved_settings: serde_json::json!({}),
            model: Some(model()),
            target: TargetApp::default(),
        })));
        self.post(StoreCmd::OnsetReported {
            take,
            onset: OnsetReport {
                start: CaptureStart::Warm,
                coverage: StartCoverage::Full,
                start_uncovered_us: 0,
                sample_ready_us: -100_000,
                ready_cue_us: Some(16_000),
                clip_suspected: None,
            },
        });
        if kind == Kind::Capturing {
            self.flush();
            return Seeded { take };
        }
        let cancel = matches!(kind, Kind::Cancelled | Kind::CancelledRecovered);
        let audio = self.spool_take(take, cancel);
        if cancel {
            self.post(StoreCmd::TakeClosed {
                take,
                end: TakeEnd::Cancelled {
                    reason: "esc".into(),
                },
                fence: None,
                at_ms: at + 1_000,
            });
            self.post(StoreCmd::AudioClosed {
                take,
                audio: AudioEnd::Partial {
                    samples: audio.through.0,
                },
                at_ms: at + 1_100,
            });
            if kind == Kind::CancelledRecovered {
                self.post(StoreCmd::DraftSaved(Box::new(NewDraftRevision {
                    draft: DraftId::new(),
                    at_ms: at + 2_000,
                    reason: "recovered".into(),
                    dump: None,
                    target: TargetApp::default(),
                    text: "recovered words".into(),
                    selection_utf16: None,
                    sources: vec![take],
                })));
            }
            self.flush();
            return Seeded { take };
        }
        let version = TranscriptVersionId::new();
        self.post(StoreCmd::TakeClosed {
            take,
            end: TakeEnd::Fenced,
            fence: Some(fence()),
            at_ms: at + 1_000,
        });
        self.post(transcript(
            take,
            version,
            TranscriptPurpose::Original,
            "hello world",
            at + 1_050,
        ));
        self.post(StoreCmd::DeliveryRecorded(Box::new(NewAttempt {
            id: DeliveryAttemptId::new(),
            source: AttemptSource::Automatic,
            take: Some(take),
            transcript_version: Some(version),
            draft: None,
            created_at_ms: at + 1_060,
            result: Some(AttemptResult {
                outcome: DeliveryOutcome::Inserted,
                evidence: DeliveryEvidence::ExactText,
                clipboard: None,
            }),
            route: Some(PasteRoute::Hid),
            target: TargetApp::default(),
            input_source_id: None,
            payload: "hello world".into(),
            reason: None,
            trace: serde_json::json!({}),
        })));
        self.post(StoreCmd::AudioClosed {
            take,
            audio: AudioEnd::Sealed {
                samples: audio.through.0,
                sha256: audio.digest,
            },
            at_ms: at + 1_100,
        });
        self.flush();
        let failures = self.failures.lock().unwrap().clone();
        assert!(failures.is_empty(), "seeding failed: {failures:?}");
        Seeded { take }
    }

    /// A job whose unlinker first runs `hook` (the "during the purge" interleaving), then
    /// removes the real spool directory.
    fn job(&self, hook: Hook) -> RetentionJob {
        let root = self.root.clone();
        let unlink: retention::Unlinker = Box::new(move |key: PurgeKey| {
            if let Some(f) = hook.lock().unwrap().take() {
                f(key)?;
            }
            spool::remove_take(&root, key.take)
        });
        RetentionJob::new(
            self.h(),
            self.store().reader().unwrap(),
            unlink,
            Box::new(|| false),
        )
    }

    fn pass(&self) -> PassReport {
        self.job(Hook::default()).pass(self.now).unwrap()
    }

    fn pass_with(&self, hook: Hook) -> PassReport {
        self.job(hook).pass(self.now).unwrap()
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.store().db_path()).unwrap()
    }

    fn audio_state(&self, take: TakeId) -> Option<AudioRowState> {
        self.store()
            .reader()
            .unwrap()
            .take(take)
            .unwrap()
            .map(|t| t.audio)
    }

    fn texts(&self, take: TakeId) -> Vec<String> {
        let db = self.db();
        let mut stmt = db
            .prepare(
                "SELECT clean_text FROM transcript_versions WHERE take_id = ?1 ORDER BY ordinal",
            )
            .unwrap();
        stmt.query_map([take.to_string()], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn count(&self, sql: &str, take: TakeId) -> i64 {
        self.db()
            .query_row(sql, [take.to_string()], |r| r.get(0))
            .unwrap()
    }

    /// Purge keys for `take`: (kind, unlinked).
    fn keys(&self, take: TakeId) -> Vec<(String, bool)> {
        let db = self.db();
        let mut stmt = db
            .prepare(
                "SELECT kind, unlinked_at_ms IS NOT NULL FROM purge_queue
                 WHERE entity_id = ?1 ORDER BY kind",
            )
            .unwrap();
        stmt.query_map([take.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn pinned(&self, take: TakeId) -> bool {
        self.count(
            "SELECT count(*) FROM takes WHERE id = ?1 AND pinned_at_ms IS NOT NULL",
            take,
        ) == 1
    }

    /// Writes settings revision 2 with `retention` replaced and makes it current.
    fn set_retention(&self, retention: serde_json::Value) {
        let mut settings = default_settings_v1();
        settings["retention"] = retention;
        let db = self.db();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        db.execute(
            "INSERT INTO settings_revisions(id, created_at_ms, format_version, settings_json)
             VALUES ((SELECT max(id) + 1 FROM settings_revisions), ?1, 1, ?2)",
            rusqlite::params![self.now, settings.to_string()],
        )
        .unwrap();
        db.execute(
            "UPDATE store_state SET current_settings_id = (SELECT max(id) FROM settings_revisions)",
            [],
        )
        .unwrap();
    }

    fn sql(&self, sql: &str, take: TakeId) {
        let db = self.db();
        db.busy_timeout(Duration::from_secs(5)).unwrap();
        db.execute(sql, [take.to_string()]).unwrap();
    }
}

impl Drop for World {
    fn drop(&mut self) {
        if let Some((w, ..)) = self.spool.take() {
            w.shutdown();
        }
        self.store = None;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

type Hook = Arc<Mutex<Option<Box<dyn FnOnce(PurgeKey) -> std::io::Result<()> + Send>>>>;

fn hook(f: impl FnOnce(PurgeKey) -> std::io::Result<()> + Send + 'static) -> Hook {
    Arc::new(Mutex::new(Some(Box::new(f))))
}

fn model() -> ModelRef {
    ModelRef {
        id: ModelId::new("nemotron-en-test").unwrap(),
        sha256: Sha256([7; 32]),
    }
}

fn fence() -> ReleaseFence {
    ReleaseFence {
        key_up_sample: SampleIndex(SAMPLES - 1_920),
        fence_sample: SampleIndex(SAMPLES),
        key_up_host_ns: 2,
        extended_for_speech: false,
    }
}

fn transcript(
    take: TakeId,
    id: TranscriptVersionId,
    purpose: TranscriptPurpose,
    text: &str,
    at_ms: i64,
) -> StoreCmd {
    StoreCmd::TranscriptStored(Box::new(NewTranscript {
        id,
        take,
        purpose,
        parent: None,
        created_at_ms: at_ms,
        model: model(),
        transcript: Transcript {
            text: text.into(),
            words: vec![],
            language: Some("en".into()),
            audio_end: SampleIndex(SAMPLES),
            fallback_reason: None,
            stats: InferenceStats::default(),
        },
        clean: None,
        timing: serde_json::json!({}),
    }))
}

fn exists(p: &Path) -> bool {
    p.exists()
}

// ---------------------------------------------------------------------------------------
// The policy: text forever, audio 30 days, pins, cancelled 24 h, current settings.

// Protects AC-13.2 and 02b rule 3: audio past 30 days is unlinked and marked gone while its
// text, search row and delivery history stay; fresh, pinned and unresolved takes keep their
// audio; the purge key stays behind as the tombstone.
#[test]
fn audio_expires_at_30_days_text_is_kept_forever() {
    let mut w = World::new();
    let fresh = w.seed(29 * DAY_MS, Kind::Delivered);
    let aged = w.seed(31 * DAY_MS, Kind::Delivered);
    let pinned = w.seed(400 * DAY_MS, Kind::Delivered);
    w.post(StoreCmd::SetPin {
        take: pinned.take,
        pinned: true,
        at_ms: w.now,
    });
    let capturing = w.seed(40 * DAY_MS, Kind::Capturing);

    let r = w.pass();
    assert_eq!(r.mark.audio_expired, vec![aged.take]);
    assert_eq!(
        r.unlinked,
        vec![PurgeKey {
            kind: PurgeKind::Audio,
            take: aged.take
        }]
    );
    assert!(!exists(&w.dir_of(aged.take)), "aged audio unlinked");
    assert_eq!(w.audio_state(aged.take), Some(AudioRowState::Gone));
    assert_eq!(w.texts(aged.take), ["hello world"], "text kept forever");
    assert_eq!(
        w.count(
            "SELECT count(*) FROM history_search_rows WHERE take_id = ?1",
            aged.take
        ),
        1
    );
    assert_eq!(
        w.count(
            "SELECT count(*) FROM delivery_attempts WHERE take_id = ?1",
            aged.take
        ),
        1
    );
    assert_eq!(w.keys(aged.take), [("audio".to_owned(), true)]);
    for kept in [fresh.take, pinned.take] {
        assert!(exists(&w.dir_of(kept)));
        assert_eq!(w.audio_state(kept), Some(AudioRowState::Sealed));
    }
    assert_eq!(w.audio_state(capturing.take), Some(AudioRowState::Open));

    // A second pass finds nothing new and does no file work.
    let again = w.pass();
    assert!(again.is_empty(), "{again:?}");
    // Paste Last still offers the newest text, whose audio is kept.
    let last = w.store().reader().unwrap().paste_last().unwrap().unwrap();
    assert_eq!(last.text, "hello world");
}

// Protects 02b rule 3 ("deadlines from accepted_at_ms and current retention settings";
// "once the selected pinned interval has elapsed, apply the ordinary thresholds").
#[test]
fn deadlines_follow_the_current_settings_revision() {
    let mut w = World::new();
    let sixty = w.seed(60 * DAY_MS, Kind::Delivered);
    let pinned_100 = w.seed(100 * DAY_MS, Kind::Delivered);
    let pinned_80 = w.seed(80 * DAY_MS, Kind::Delivered);
    for t in [pinned_100.take, pinned_80.take] {
        w.post(StoreCmd::SetPin {
            take: t,
            pinned: true,
            at_ms: w.now,
        });
    }
    w.flush();
    w.set_retention(serde_json::json!({
        "audio": { "type": "days", "data": 90 },
        "text": { "type": "forever" },
        "pinned_audio": { "type": "days", "data": 90 }
    }));
    let r = w.pass();
    assert_eq!(r.mark.audio_expired, vec![pinned_100.take]);
    assert!(exists(&w.dir_of(sixty.take)), "inside the 90-day window");
    assert!(
        exists(&w.dir_of(pinned_80.take)),
        "inside the pinned interval"
    );

    // Audio forever: nothing expires, however old.
    w.set_retention(serde_json::json!({
        "audio": { "type": "forever" },
        "text": { "type": "forever" },
        "pinned_audio": { "type": "forever" }
    }));
    let old = w.seed(3_000 * DAY_MS, Kind::Delivered);
    assert!(w.pass().mark.audio_expired.is_empty());
    assert!(exists(&w.dir_of(old.take)));
}

// Protects 02b "unrecovered cancelled Takes expire after 24 h" and rule 4 (cancelled expiry
// removes the row and queues the final unlink); a recovered cancelled take is kept.
#[test]
fn unrecovered_cancelled_takes_are_deleted_after_24_hours() {
    let mut w = World::new();
    let old = w.seed(25 * HOUR_MS, Kind::Cancelled);
    let young = w.seed(23 * HOUR_MS, Kind::Cancelled);
    let recovered = w.seed(25 * HOUR_MS, Kind::CancelledRecovered);
    let r = w.pass();
    assert_eq!(r.mark.cancelled_deleted, vec![old.take]);
    assert_eq!(w.audio_state(old.take), None, "row deleted");
    assert!(!exists(&w.dir_of(old.take)));
    assert_eq!(w.keys(old.take), [("take".to_owned(), true)]);
    assert!(exists(&w.dir_of(young.take)));
    assert!(exists(&w.dir_of(recovered.take)));
    assert_eq!(
        w.count(
            "SELECT count(*) FROM drafts d JOIN draft_sources s ON s.draft_id = d.id
                 WHERE s.take_id = ?1",
            recovered.take
        ),
        1
    );
}

// Protects "bounded work per pass so it never competes with dictation" (ADR retention job):
// a pass decides at most `limit` takes, reports `more`, and yields while dictation is busy.
#[test]
fn passes_are_bounded_and_yield_to_dictation() {
    let mut w = World::new();
    let takes: Vec<_> = (0..5)
        .map(|i| w.seed((31 + i) * DAY_MS, Kind::Delivered))
        .collect();

    let busy = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let b = busy.clone();
    let root = w.root.clone();
    let mut job = RetentionJob::new(
        w.h(),
        w.store().reader().unwrap(),
        Box::new(move |k: PurgeKey| spool::remove_take(&root, k.take)),
        Box::new(move || b.load(std::sync::atomic::Ordering::Acquire)),
    );
    job.limit = 2;
    let r = job.pass(w.now).unwrap();
    assert!(r.yielded && r.more && r.is_empty(), "busy: nothing decided");

    busy.store(false, std::sync::atomic::Ordering::Release);
    let mut expired = Vec::new();
    let mut passes = 0;
    loop {
        let r = job.pass(w.now).unwrap();
        passes += 1;
        assert!(r.mark.audio_expired.len() <= 2);
        expired.extend(r.mark.audio_expired);
        if !r.more {
            break;
        }
    }
    assert_eq!(expired.len(), 5);
    assert_eq!(passes, 3);
    assert!(takes.iter().all(|t| !exists(&w.dir_of(t.take))));
}

// ---------------------------------------------------------------------------------------
// Races (02b rules 1–5; contract check 3). Each row names the rule it protects. "During"
// means between the decide commit and the unlink: the row's hook runs inside the unlinker.

struct Race {
    name: &'static str,
    rule: &'static str,
    run: fn(&mut World),
}

const RACES: &[Race] = &[
    Race {
        name: "edit before the decision",
        rule: "rule 3: a text edit and the maintenance decision serialize in the writer; \
               text is independent of audio expiry",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let kept = TranscriptVersionId::new();
            w.post(transcript(
                t.take,
                kept,
                TranscriptPurpose::Kept,
                "hello, world",
                w.now,
            ));
            w.flush();
            let r = w.pass();
            assert_eq!(r.mark.audio_expired, vec![t.take]);
            assert_eq!(w.texts(t.take), ["hello world", "hello, world"]);
            assert!(!exists(&w.dir_of(t.take)));
        },
    },
    Race {
        name: "edit during the purge",
        rule: "rule 3/4: audio-only expiry never touches text; the edit commits and survives",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let h = w.h();
            let take = t.take;
            let now = w.now;
            let r = w.pass_with(hook(move |_| {
                h.post_blocking(transcript(
                    take,
                    TranscriptVersionId::new(),
                    TranscriptPurpose::Kept,
                    "hello, world",
                    now,
                ))
                .unwrap();
                h.flush_blocking().unwrap();
                Ok(())
            }));
            assert_eq!(r.unlinked.len(), 1);
            assert!(w.failed("transcript_stored", take).is_none());
            assert_eq!(w.texts(take), ["hello world", "hello, world"]);
            assert_eq!(w.audio_state(take), Some(AudioRowState::Gone));
            assert!(!exists(&w.dir_of(take)));
        },
    },
    Race {
        name: "user delete before the decision",
        rule: "rule 4/5: delete removes the row and queues the unlink under the same ID; \
               the tombstone refuses a late TakeAccepted (spool reconciliation)",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            w.post(StoreCmd::DeleteTake {
                take: t.take,
                at_ms: w.now,
            });
            w.flush();
            let r = w.pass();
            assert!(r.mark.audio_expired.is_empty(), "nothing left to expire");
            assert_eq!(
                r.unlinked,
                vec![PurgeKey {
                    kind: PurgeKind::Take,
                    take: t.take
                }]
            );
            assert!(!exists(&w.dir_of(t.take)));
            assert_no_resurrection(w, t.take);
        },
    },
    Race {
        name: "user delete during the purge",
        rule: "rule 4/5: delete wins mid-purge; both purge keys unlink, the row stays gone",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let h = w.h();
            let take = t.take;
            let now = w.now;
            let r = w.pass_with(hook(move |_| {
                h.post_blocking(StoreCmd::DeleteTake { take, at_ms: now })
                    .unwrap();
                h.flush_blocking().unwrap();
                Ok(())
            }));
            assert_eq!(r.mark.audio_expired, vec![take]);
            // The take key was queued after this pass read its batch; the next pass gets it.
            let r2 = w.pass();
            let mut all: Vec<_> = r.unlinked.into_iter().chain(r2.unlinked).collect();
            all.sort_by_key(|k| k.kind.as_sql());
            assert_eq!(
                all,
                vec![
                    PurgeKey {
                        kind: PurgeKind::Audio,
                        take
                    },
                    PurgeKey {
                        kind: PurgeKind::Take,
                        take
                    },
                ]
            );
            assert!(!exists(&w.dir_of(take)));
            assert_eq!(
                w.keys(take),
                [("audio".to_owned(), true), ("take".to_owned(), true)]
            );
            assert_no_resurrection(w, take);
        },
    },
    Race {
        name: "pin before the decision",
        rule: "rule 3 / 09: a bench-pinned take keeps its audio (pinned_audio = forever)",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            w.post(StoreCmd::SetPin {
                take: t.take,
                pinned: true,
                at_ms: w.now,
            });
            w.flush();
            assert!(w.pass().mark.audio_expired.is_empty());
            assert!(exists(&w.dir_of(t.take)));
            // Unpinned, the ordinary threshold applies again.
            w.post(StoreCmd::SetPin {
                take: t.take,
                pinned: false,
                at_ms: w.now,
            });
            w.flush();
            assert_eq!(w.pass().mark.audio_expired, vec![t.take]);
            assert!(!exists(&w.dir_of(t.take)));
        },
    },
    Race {
        name: "pin during the purge",
        rule: "rule 3: expiry already won; the pin lands on the text, audio is not recreated",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let h = w.h();
            let take = t.take;
            let now = w.now;
            w.pass_with(hook(move |_| {
                h.post_blocking(StoreCmd::SetPin {
                    take,
                    pinned: true,
                    at_ms: now,
                })
                .unwrap();
                h.flush_blocking().unwrap();
                Ok(())
            }));
            assert!(w.pinned(take));
            assert_eq!(w.audio_state(take), Some(AudioRowState::Gone));
            assert!(!exists(&w.dir_of(take)));
            assert_eq!(w.texts(take), ["hello world"]);
        },
    },
    Race {
        name: "delete wins over a pin",
        rule: "rule 3: explicit delete wins over any pin",
        run: |w| {
            let t = w.seed(DAY_MS, Kind::Delivered);
            w.post(StoreCmd::SetPin {
                take: t.take,
                pinned: true,
                at_ms: w.now,
            });
            w.post(StoreCmd::DeleteTake {
                take: t.take,
                at_ms: w.now,
            });
            w.flush();
            w.pass();
            assert!(!exists(&w.dir_of(t.take)));
            assert_no_resurrection(w, t.take);
        },
    },
    Race {
        name: "lease held by a re-run",
        rule: "rule 3: expiry drains an active lease: renewal is withheld, reads continue \
               until release, then the next pass expires it",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let leases = w.store().leases();
            let reader = w.store().reader().unwrap();
            let lease = leases
                .lease_audio(&reader, t.take, LeaseHolder::Rerun, Duration::from_secs(30))
                .unwrap();
            assert_eq!(lease.end, SampleIndex(SAMPLES));
            let r = w.pass();
            assert_eq!(r.mark.held_by_lease, vec![t.take]);
            assert!(r.mark.audio_expired.is_empty());
            assert!(exists(&w.dir_of(t.take)));
            assert!(leases.check(lease.id).is_ok(), "the holder drains");
            assert!(matches!(
                leases.renew(lease.id, Duration::from_secs(30)),
                Err(StoreError::AudioExpired)
            ));
            assert!(leases.release(lease.id));
            assert_eq!(w.pass().mark.audio_expired, vec![t.take]);
            assert!(!exists(&w.dir_of(t.take)));
            assert!(matches!(
                leases.lease_audio(
                    &reader,
                    t.take,
                    LeaseHolder::Playback,
                    Duration::from_secs(5)
                ),
                Err(StoreError::AudioExpired)
            ));
        },
    },
    Race {
        name: "lease held by a running bench",
        rule: "09 / rule 3: a running or paused BenchRun keeps every snapshot take's audio",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let other = w.seed(31 * DAY_MS, Kind::Delivered);
            let db = w.db();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            db.execute_batch(&format!(
                "INSERT INTO bench_corpora(corpus_id, name, kind, created_at_ms, updated_at_ms)
                     VALUES ('pinned', 'Pinned', 'pinned', 0, 0);
                 INSERT INTO bench_corpus_snapshots(snapshot_id, corpus_id, snapshot_sha256,
                     item_count, total_audio_sec, created_at_ms)
                     VALUES ('s1', 'pinned', 'x', 1, 1.0, 0);
                 INSERT INTO bench_corpus_snapshot_items(snapshot_id, ordinal, take_id,
                     audio_sha256, audio_samples, reference_text)
                     VALUES ('s1', 0, '{}', 'x', {SAMPLES}, 'hello world');
                 INSERT INTO bench_runs(run_id, created_at_ms, snapshot_id, replay_mode,
                     timing_mode, passes_k, env_stamp_json, status)
                     VALUES ('r1', 0, 's1', 'offline', 'background', 1, '{{}}', 'running');",
                t.take
            ))
            .unwrap();
            let r = w.pass();
            assert_eq!(r.mark.audio_expired, vec![other.take]);
            assert!(exists(&w.dir_of(t.take)));
            db.execute("UPDATE bench_runs SET status = 'completed'", [])
                .unwrap();
            assert_eq!(w.pass().mark.audio_expired, vec![t.take]);
            assert!(!exists(&w.dir_of(t.take)));
        },
    },
    Race {
        name: "re-run job running vs queued",
        rule: "rule 3: a running job holds the audio; expiry retires pending (queued) replay",
        run: |w| {
            let running = w.seed(31 * DAY_MS, Kind::Delivered);
            let queued = w.seed(31 * DAY_MS, Kind::Delivered);
            for (t, state) in [(running.take, "running"), (queued.take, "queued")] {
                w.sql(
                    &format!(
                        "INSERT INTO jobs(id, take_id, revision, kind, state, input_json,
                                          created_at_ms, updated_at_ms)
                         VALUES (?1 || '-job', ?1, 1, 'rerun', '{state}', '{{}}', 0, 0)"
                    ),
                    t,
                );
            }
            let r = w.pass();
            assert_eq!(r.mark.audio_expired, vec![queued.take]);
            assert!(exists(&w.dir_of(running.take)));
            assert_eq!(
                w.count(
                    "SELECT count(*) FROM jobs WHERE take_id = ?1 AND state = 'cancelled'
                       AND error_code = 'audio_expired'",
                    queued.take
                ),
                1
            );
        },
    },
    Race {
        name: "stalled lease holder",
        rule: "rule 2: leases are bounded; a holder that stops renewing no longer blocks expiry",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let leases = w.store().leases();
            let reader = w.store().reader().unwrap();
            let lease = leases
                .lease_audio(
                    &reader,
                    t.take,
                    LeaseHolder::Playback,
                    Duration::from_millis(20),
                )
                .unwrap();
            std::thread::sleep(Duration::from_millis(60));
            assert_eq!(w.pass().mark.audio_expired, vec![t.take]);
            assert!(leases.check(lease.id).is_err());
        },
    },
    Race {
        name: "wall-clock jump with an active lease",
        rule: "rule 3: wall-clock jumps must not expire an active lease (monotonic time)",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let leases = w.store().leases();
            let reader = w.store().reader().unwrap();
            let lease = leases
                .lease_audio(&reader, t.take, LeaseHolder::Bench, Duration::from_secs(30))
                .unwrap();
            let r = w.job(Hook::default()).pass(w.now + 3_650 * DAY_MS).unwrap();
            assert_eq!(r.mark.held_by_lease, vec![t.take]);
            assert!(exists(&w.dir_of(t.take)));
            assert!(leases.check(lease.id).is_ok());
        },
    },
    Race {
        name: "delete revokes an active lease",
        rule: "rule 2/5: delete revokes leases before unlinking and never waits on the holder",
        run: |w| {
            let t = w.seed(DAY_MS, Kind::Delivered);
            let leases = w.store().leases();
            let reader = w.store().reader().unwrap();
            let lease = leases
                .lease_audio(
                    &reader,
                    t.take,
                    LeaseHolder::Playback,
                    Duration::from_secs(30),
                )
                .unwrap();
            w.post(StoreCmd::DeleteTake {
                take: t.take,
                at_ms: w.now,
            });
            w.flush();
            assert!(matches!(
                leases.check(lease.id),
                Err(StoreError::LeaseRevoked)
            ));
            assert!(matches!(
                leases.renew(lease.id, Duration::from_secs(30)),
                Err(StoreError::LeaseRevoked)
            ));
            assert_eq!(w.pass().unlinked.len(), 1);
            assert!(!exists(&w.dir_of(t.take)));
            assert!(matches!(
                leases.lease_audio(
                    &reader,
                    t.take,
                    LeaseHolder::Playback,
                    Duration::from_secs(5)
                ),
                Err(StoreError::Gone(_))
            ));
        },
    },
    Race {
        name: "crash after the decision, before any unlink",
        rule: "rule 4/5: the queued unlink survives a crash; restart finishes it; a late \
               spool seal notice can't reopen expired audio",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let marked = w.h().retention_mark(w.now, 32).unwrap();
            assert_eq!(marked.audio_expired, vec![t.take]);
            w.restart();
            assert!(exists(&w.dir_of(t.take)), "crash left the files");
            let r = w.pass();
            assert_eq!(r.unlinked.len(), 1);
            assert!(!exists(&w.dir_of(t.take)));
            assert_eq!(w.texts(t.take), ["hello world"]);
            w.post(StoreCmd::AudioClosed {
                take: t.take,
                audio: AudioEnd::Sealed {
                    samples: SAMPLES,
                    sha256: Sha256([1; 32]),
                },
                at_ms: w.now,
            });
            w.flush();
            assert!(w.failed("audio_closed", t.take).is_some());
            assert_eq!(w.audio_state(t.take), Some(AudioRowState::Gone));
        },
    },
    Race {
        name: "crash mid-unlink",
        rule: "rule 4: a SQLite audio tombstone/queued unlink survives partial file deletion",
        run: |w| {
            let t = w.seed(31 * DAY_MS, Kind::Delivered);
            let dir = w.dir_of(t.take);
            // The unlink dies after removing the audio but before the directory (and before
            // the key is marked unlinked).
            let r = w.pass_with(hook(move |_| {
                std::fs::remove_file(dir.join(spool::PCM_FILE))?;
                Err(std::io::Error::other("killed mid-unlink"))
            }));
            assert_eq!(r.unlink_failed.len(), 1);
            assert!(exists(&w.dir_of(t.take)), "half-removed directory left");
            w.restart();
            assert_eq!(w.keys(t.take), [("audio".to_owned(), false)]);
            let r = w.pass();
            assert_eq!(r.unlinked.len(), 1);
            assert!(!exists(&w.dir_of(t.take)));
            assert_eq!(w.keys(t.take), [("audio".to_owned(), true)]);
            assert_eq!(w.texts(t.take), ["hello world"]);
        },
    },
    Race {
        name: "crash after a delete, before the unlink",
        rule: "rule 1: incomplete spool reconciliation honours queued purge keys and never \
               recreates a tombstoned row",
        run: |w| {
            let t = w.seed(2 * DAY_MS, Kind::Delivered);
            w.post(StoreCmd::DeleteTake {
                take: t.take,
                at_ms: w.now,
            });
            w.flush();
            w.restart();
            // Startup discovery still sees the accepted spool take.
            let found = spool::scan(&w.root)
                .unwrap()
                .into_iter()
                .any(|e| matches!(e, spool::ScanEntry::Recovered(r) if r.take == t.take));
            assert!(found);
            assert!(w.store().reader().unwrap().tombstoned(t.take).unwrap());
            assert_no_resurrection(w, t.take);
            w.pass();
            assert!(!exists(&w.dir_of(t.take)));
        },
    },
];

/// A deleted take stays deleted: a late TakeAccepted (spool reconciliation of a lost row),
/// TakeRecovered, transcript, pin or audio notice recreates nothing.
fn assert_no_resurrection(w: &World, take: TakeId) {
    let at = w.now;
    w.post(StoreCmd::TakeAccepted(Box::new(NewTake {
        take,
        dump: DumpId::new(),
        audio_artifact: AudioArtifactId::new(),
        accepted_at_ms: at,
        key_down_host_ns: 1,
        settings_revision: None,
        rules_revision: None,
        resolved_settings: serde_json::json!({}),
        model: Some(model()),
        target: TargetApp::default(),
    })));
    w.post(StoreCmd::TakeRecovered { take, at_ms: at });
    w.post(transcript(
        take,
        TranscriptVersionId::new(),
        TranscriptPurpose::Rerun,
        "late",
        at,
    ));
    w.post(StoreCmd::SetPin {
        take,
        pinned: true,
        at_ms: at,
    });
    w.flush();
    assert_eq!(
        w.failed("take_accepted", take).as_deref(),
        Some("take was deleted"),
        "tombstone refuses the ID"
    );
    for kind in ["take_recovered", "transcript_stored", "set_pin"] {
        assert!(w.failed(kind, take).is_some(), "{kind} must fail");
    }
    assert_eq!(w.audio_state(take), None);
    assert_eq!(
        w.count(
            "SELECT count(*) FROM transcript_versions WHERE take_id = ?1",
            take
        ),
        0
    );
    assert_eq!(
        w.count(
            "SELECT count(*) FROM history_search_rows WHERE take_id = ?1",
            take
        ),
        0
    );
    assert_eq!(
        w.count(
            "SELECT count(*) FROM delivery_attempts WHERE take_id = ?1",
            take
        ),
        0
    );
    assert!(w.store().reader().unwrap().tombstoned(take).unwrap());
}

// Protects the M4 exit criterion: the retention job respects edit, delete and pin races
// (02b rules 1–5; contract check 3), one fresh world per row.
#[test]
fn retention_respects_edit_delete_pin_lease_and_crash_races() {
    for race in RACES {
        let mut w = World::new();
        eprintln!("race: {} ({})", race.name, race.rule);
        (race.run)(&mut w);
    }
}

// Protects 02b rule 4: delete removes every derived copy in one transaction (versions,
// attempts, search rows, linked drafts, affected bench runs and snapshots) and drops the
// emptied Dump; other takes' rows are untouched.
#[test]
fn delete_removes_derived_copies() {
    let mut w = World::new();
    let t = w.seed(DAY_MS, Kind::Delivered);
    let other = w.seed(DAY_MS, Kind::Delivered);
    w.post(StoreCmd::DraftSaved(Box::new(NewDraftRevision {
        draft: DraftId::new(),
        at_ms: w.now,
        reason: "focus_changed".into(),
        dump: None,
        target: TargetApp::default(),
        text: "mixed".into(),
        selection_utf16: None,
        sources: vec![t.take, other.take],
    })));
    w.flush();
    let db = w.db();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute_batch(&format!(
        "INSERT INTO bench_corpora(corpus_id, name, kind, created_at_ms, updated_at_ms)
             VALUES ('pinned', 'Pinned', 'pinned', 0, 0);
         INSERT INTO bench_corpus_snapshots(snapshot_id, corpus_id, snapshot_sha256,
             item_count, total_audio_sec, created_at_ms) VALUES ('s1', 'pinned', 'x', 2, 2.0, 0);
         INSERT INTO bench_corpus_snapshot_items(snapshot_id, ordinal, take_id, audio_sha256,
             audio_samples, reference_text)
             VALUES ('s1', 0, '{t}', 'x', 1, 'a'), ('s1', 1, '{o}', 'x', 1, 'b');
         INSERT INTO bench_runs(run_id, created_at_ms, snapshot_id, replay_mode, timing_mode,
             passes_k, env_stamp_json, status)
             VALUES ('r1', 0, 's1', 'offline', 'background', 1, '{{}}', 'completed');
         INSERT INTO entity_revisions(kind, entity_id, revision) VALUES ('bench_run', 'r1', 3);",
        t = t.take,
        o = other.take
    ))
    .unwrap();
    let dump: String = db
        .query_row(
            "SELECT dump_id FROM takes WHERE id = ?1",
            [t.take.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    w.post(StoreCmd::DeleteTake {
        take: t.take,
        at_ms: w.now,
    });
    w.flush();
    let n = |sql: &str| -> i64 { db.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(n("SELECT count(*) FROM bench_runs"), 0, "whole run dropped");
    assert_eq!(
        n("SELECT count(*) FROM bench_corpus_snapshots"),
        0,
        "snapshot invalidated"
    );
    assert_eq!(n("SELECT count(*) FROM entity_revisions"), 0);
    assert_eq!(
        n("SELECT count(*) FROM drafts"),
        0,
        "mixed-source draft removed"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM dumps WHERE id = ?1", [dump], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0,
        "empty Dump dropped"
    );
    assert_eq!(w.texts(other.take), ["hello world"], "other take untouched");
    assert_eq!(w.audio_state(other.take), Some(AudioRowState::Sealed));
    assert_eq!(w.keys(t.take), [("take".to_owned(), false)]);
    // Deleting twice is NotFound, and recreates nothing.
    w.post(StoreCmd::DeleteTake {
        take: t.take,
        at_ms: w.now,
    });
    w.flush();
    assert!(w.failed("delete_take", t.take).is_some());
}

// review 2026-11-28 C2: an undecodable unrelated settings field must NOT cause retention
// to fall back to 30 days and expire "forever" audio; and an unreadable retention field
// fails safe to Forever.
#[test]
fn retention_ignores_unrelated_corrupt_settings_and_fails_safe() {
    let mut w = World::new();
    let old = w.seed(400 * DAY_MS, Kind::Delivered);
    let mut settings = default_settings_v1();
    settings["retention"] = serde_json::json!({
        "audio": { "type": "forever" },
        "text": { "type": "forever" },
        "pinned_audio": { "type": "forever" }
    });
    // Corrupt an unrelated settings group.
    settings["input"] = serde_json::json!({ "unknown_future_field": 999 });
    let db = w.db();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute(
        "INSERT INTO settings_revisions(id, created_at_ms, format_version, settings_json)
         VALUES ((SELECT max(id) + 1 FROM settings_revisions), ?1, 1, ?2)",
        rusqlite::params![w.now, settings.to_string()],
    )
    .unwrap();
    db.execute(
        "UPDATE store_state SET current_settings_id = (SELECT max(id) FROM settings_revisions)",
        [],
    )
    .unwrap();

    let r = w.pass();
    assert!(
        r.mark.audio_expired.is_empty(),
        "forever audio must survive an unrelated undecodable settings field"
    );
    assert!(exists(&w.dir_of(old.take)));

    // Corrupt retention.audio itself: must fail safe to Forever, never 30 days.
    w.set_retention(serde_json::json!({
        "audio": { "type": "future_unit", "data": 5 },
        "text": { "type": "forever" },
        "pinned_audio": { "type": "forever" }
    }));
    let r2 = w.pass();
    assert!(
        r2.mark.audio_expired.is_empty(),
        "unreadable retention.audio must fail safe to Forever"
    );
    assert!(exists(&w.dir_of(old.take)));
}

// review 2026-11-28 C5: retention.text = 30 d actually purges aged unpinned take text,
// versions, delivery receipts, search rows, linked drafts and affected bench runs, while
// keeping pinned and fresh takes intact.
#[test]
fn text_retention_purges_aged_unpinned_takes() {
    let mut w = World::new();
    let aged = w.seed(31 * DAY_MS, Kind::Delivered);
    let pinned = w.seed(400 * DAY_MS, Kind::Delivered);
    let fresh = w.seed(10 * DAY_MS, Kind::Delivered);
    w.post(StoreCmd::SetPin {
        take: pinned.take,
        pinned: true,
        at_ms: w.now,
    });
    let draft = NewDraftRevision {
        draft: DraftId::new(),
        at_ms: w.now,
        reason: "editor".into(),
        dump: None,
        target: TargetApp::default(),
        text: "linked to aged".into(),
        selection_utf16: None,
        sources: vec![fresh.take, aged.take],
    };
    w.post(StoreCmd::DraftSaved(Box::new(draft.clone())));
    w.flush();
    let db = w.db();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    db.execute_batch(&format!(
        "INSERT INTO bench_corpora(corpus_id, name, kind, created_at_ms, updated_at_ms)
             VALUES ('pinned', 'Pinned', 'pinned', 0, 0);
         INSERT INTO bench_corpus_snapshots(snapshot_id, corpus_id, snapshot_sha256,
             item_count, total_audio_sec, created_at_ms) VALUES ('s1', 'pinned', 'x', 1, 1.0, 0);
         INSERT INTO bench_corpus_snapshot_items(snapshot_id, ordinal, take_id, audio_sha256,
             audio_samples, reference_text) VALUES ('s1', 0, '{t}', 'x', 1, 'a');
         INSERT INTO bench_runs(run_id, created_at_ms, snapshot_id, replay_mode, timing_mode,
             passes_k, env_stamp_json, status)
             VALUES ('r1', 0, 's1', 'offline', 'background', 1, '{{}}', 'completed');",
        t = aged.take
    ))
    .unwrap();
    w.set_retention(serde_json::json!({
        "audio": { "type": "forever" },
        "text": { "type": "days", "data": 30 },
        "pinned_audio": { "type": "forever" }
    }));

    let r = w.pass();
    assert_eq!(r.mark.text_expired, vec![aged.take]);
    assert!(w.texts(aged.take).is_empty(), "transcript versions removed");
    assert_eq!(
        w.count(
            "SELECT count(*) FROM history_search_rows WHERE take_id = ?1",
            aged.take
        ),
        0
    );
    assert_eq!(
        w.count(
            "SELECT count(*) FROM delivery_attempts WHERE take_id = ?1",
            aged.take
        ),
        0
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM drafts", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0,
        "linked draft removed"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM bench_runs", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0,
        "affected bench run dropped"
    );
    let rows = w
        .store()
        .reader()
        .unwrap()
        .history(&HistoryFilter::default(), None, 50)
        .unwrap();
    let aged_row = rows.iter().find(|r| r.take == aged.take).unwrap();
    assert!(aged_row.text_purged && aged_row.final_text.is_empty());
    assert_eq!(w.texts(pinned.take), ["hello world"], "pinned text kept");
    assert_eq!(w.texts(fresh.take), ["hello world"], "fresh text kept");
    // 02b rule 4: a late editor autosave must not put expired text back in Paste Last,
    // even when the first source of the draft is still live.
    let reader = w.store().reader().unwrap();
    let before = reader.paste_last().unwrap().unwrap();
    w.post(StoreCmd::DraftSaved(Box::new(NewDraftRevision {
        at_ms: w.now + 1,
        ..draft
    })));
    w.flush();
    assert_eq!(reader.paste_last().unwrap(), Some(before));
    assert!(reader.recent_drafts(1).unwrap().is_empty());
    // A second pass is a no-op.
    assert!(w.pass().is_empty());
}

// review 2026-11-28 C21a: when `limit` expired rows are all held by live leases, the pass
// makes no progress and must NOT set `more = true` (which would spin every 1 s).
#[test]
fn leased_batch_does_not_report_more_and_spin() {
    let mut w = World::new();
    let t1 = w.seed(31 * DAY_MS, Kind::Delivered);
    let t2 = w.seed(32 * DAY_MS, Kind::Delivered);
    let reader = w.store().reader().unwrap();
    let leases = w.store().leases();
    let _l1 = leases
        .lease_audio(
            &reader,
            t1.take,
            LeaseHolder::Playback,
            Duration::from_secs(60),
        )
        .unwrap();
    let _l2 = leases
        .lease_audio(
            &reader,
            t2.take,
            LeaseHolder::Playback,
            Duration::from_secs(60),
        )
        .unwrap();
    let mut job = w.job(Hook::default());
    job.limit = 2;
    let r = job.pass(w.now).unwrap();
    assert_eq!(r.mark.held_by_lease.len(), 2);
    assert!(r.mark.audio_expired.is_empty());
    assert!(!r.more, "all-leased batch must not trigger 1 s spin");
}
