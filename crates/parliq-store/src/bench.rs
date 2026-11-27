//! Labs bench rows (02b §Bench schema, 09 §2): corpus membership read from History,
//! immutable snapshots frozen at run start, runs, per-candidate attempts and idempotent
//! per-unit results.
//!
//! Reads go through a [`StoreReader`]; writes are writer messages
//! ([`StoreHandle::bench_blocking`]), each one transaction that bumps `commit_revision`.
//! Bench threads wait for them; the coordinator never does.
//!
//! A History corpus is read from `bench_corpus_takes` when it has members. The built-in
//! `pinned` corpus falls back to the last 50 pinned takes (`takes.pinned_at_ms`), with the
//! newest transcript version's kept (else cleaned) text as an **unreviewed** reference,
//! until Studio writes explicit membership. Only takes with sealed audio enter an audio
//! snapshot; the others are reported as skipped.

use crate::{StoreError, StoreHandle, StoreReader, sha256};
use parliq_core::{Sha256, TakeId};
use rusqlite::{OptionalExtension, Transaction, params};
use std::sync::mpsc::{self, SyncSender};

/// The `pinned` fallback's size (09 §2.1: last 50 pinned takes).
pub const PINNED_LIMIT: u32 = 50;

/// One History take in a corpus, with what a snapshot item needs.
#[derive(Clone, Debug, PartialEq)]
pub struct CorpusMember {
    pub take: TakeId,
    pub reference_text: String,
    pub reference_version_id: Option<String>,
    /// Non-NULL only when the reference was confirmed against the audio (09).
    pub reference_reviewed_at_ms: Option<i64>,
    pub expected_terms: Vec<String>,
    pub tags: Vec<String>,
    pub audio_sha256: Option<Sha256>,
    pub audio_samples: Option<u64>,
    pub sealed: bool,
    pub key_up_sample: Option<u64>,
    pub capture_start: Option<String>,
    pub start_coverage: Option<String>,
    /// The newest version's raw transcript (Cleanup A/B input).
    pub raw_transcript_json: Option<String>,
}

fn json_list(s: &str) -> Vec<String> {
    serde_json::from_str(s).unwrap_or_default()
}

fn digest(v: Option<Vec<u8>>) -> Option<Sha256> {
    v.and_then(|d| d.try_into().ok()).map(Sha256)
}

impl StoreReader {
    /// The live members of `corpus_id`, in deterministic replay order (accepted time,
    /// then id).
    pub fn bench_corpus(&self, corpus_id: &str) -> Result<Vec<CorpusMember>, StoreError> {
        let explicit = "SELECT t.id, c.reference_text, c.reference_version_id,
                    c.reference_reviewed_at_ms, c.expected_terms_json, c.tags_json,
                    t.audio_sha256, t.canonical_sample_count, t.audio_state, t.key_up_sample,
                    t.capture_start, t.start_coverage,
                    (SELECT v.raw_transcript_json FROM transcript_versions v
                      WHERE v.take_id = t.id ORDER BY v.ordinal DESC LIMIT 1)
             FROM bench_corpus_takes c JOIN takes t ON t.id = c.take_id
             WHERE c.corpus_id = ?1 AND t.text_purged_at_ms IS NULL
             ORDER BY t.accepted_at_ms, t.id";
        let pinned = "SELECT * FROM (
               SELECT t.id, COALESCE(v.kept_text, v.clean_text), v.id, v.reviewed_at_ms,
                      '[]', '[]', t.audio_sha256, t.canonical_sample_count, t.audio_state,
                      t.key_up_sample, t.capture_start, t.start_coverage,
                      v.raw_transcript_json, t.accepted_at_ms AS acc
               FROM takes t JOIN transcript_versions v ON v.take_id = t.id
               WHERE t.pinned_at_ms IS NOT NULL AND t.text_purged_at_ms IS NULL
                 AND v.ordinal = (SELECT MAX(ordinal) FROM transcript_versions w
                                  WHERE w.take_id = t.id)
               ORDER BY t.pinned_at_ms DESC, t.id LIMIT ?1)
             ORDER BY acc, 1";
        let map = |r: &rusqlite::Row<'_>| -> rusqlite::Result<_> {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<Vec<u8>>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, Option<i64>>(9)?,
                r.get::<_, Option<String>>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, Option<String>>(12)?,
            ))
        };
        let conn = self.conn();
        let has_members: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM bench_corpus_takes WHERE corpus_id = ?1)",
            [corpus_id],
            |r| r.get(0),
        )?;
        let rows: Vec<_> = if has_members {
            conn.prepare(explicit)?
                .query_map([corpus_id], map)?
                .collect::<Result<_, _>>()?
        } else if corpus_id == "pinned" {
            conn.prepare(pinned)?
                .query_map([PINNED_LIMIT], map)?
                .collect::<Result<_, _>>()?
        } else {
            Vec::new()
        };
        rows.into_iter()
            .map(
                |(id, rt, rv, rr, et, tg, sha, n, state, ku, cs, cov, raw)| {
                    Ok(CorpusMember {
                        take: id.parse().map(TakeId).map_err(|_| StoreError::BadCode {
                            column: "takes.id",
                            value: id.clone(),
                        })?,
                        reference_text: rt,
                        reference_version_id: rv,
                        reference_reviewed_at_ms: rr,
                        expected_terms: json_list(&et),
                        tags: json_list(&tg),
                        audio_sha256: digest(sha),
                        audio_samples: n.map(|n| n as u64),
                        sealed: state == "sealed",
                        key_up_sample: ku.map(|n| n as u64),
                        capture_start: cs,
                        start_coverage: cov,
                        raw_transcript_json: raw,
                    })
                },
            )
            .collect()
    }

    /// `(snapshot_ordinal, pass_index)` already committed for `attempt_id` (resume by
    /// querying missing units, 02b).
    pub fn bench_committed(&self, attempt_id: &str) -> Result<Vec<(u32, u16)>, StoreError> {
        let mut st = self.conn().prepare(
            "SELECT snapshot_ordinal, pass_index FROM bench_take_results WHERE attempt_id = ?1
             ORDER BY 1, 2",
        )?;
        let rows = st
            .query_map([attempt_id], |r| {
                Ok((r.get::<_, u32>(0)?, r.get::<_, u16>(1)?))
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Runs, newest first, for Studio's past-runs list: at most `limit`, created before
    /// `before_ms` when given (keyset on `(created_at_ms, run_id)`).
    pub fn bench_runs(
        &self,
        before: Option<(i64, &str)>,
        limit: u32,
    ) -> Result<Vec<RunRow>, StoreError> {
        let (ms, id) = before.unwrap_or((i64::MAX, ""));
        let mut st = self.conn().prepare(&format!(
            "{RUN_SELECT} WHERE (r.created_at_ms < ?1 OR (r.created_at_ms = ?1 AND r.run_id < ?2))
             ORDER BY r.created_at_ms DESC, r.run_id DESC LIMIT ?3"
        ))?;
        let rows = st
            .query_map(params![ms, id, limit], run_row)?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    pub fn bench_run(&self, run_id: &str) -> Result<Option<RunRow>, StoreError> {
        Ok(self
            .conn()
            .query_row(
                &format!("{RUN_SELECT} WHERE r.run_id = ?1"),
                [run_id],
                run_row,
            )
            .optional()?)
    }

    /// Corpora with explicit History membership (`bench_corpus_takes`), by id.
    pub fn bench_corpus_ids(&self) -> Result<Vec<String>, StoreError> {
        let mut st = self
            .conn()
            .prepare("SELECT DISTINCT corpus_id FROM bench_corpus_takes ORDER BY 1")?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// Runs left `queued`, `running` or `paused` (an agent that stopped mid-run).
    pub fn bench_unfinished_runs(&self) -> Result<Vec<String>, StoreError> {
        let mut st = self.conn().prepare(
            "SELECT run_id FROM bench_runs WHERE status IN ('queued', 'running', 'paused')",
        )?;
        let rows = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// A run's attempts in candidate order, with how many units each committed.
    pub fn bench_attempts(&self, run_id: &str) -> Result<Vec<AttemptRow>, StoreError> {
        let mut st = self.conn().prepare(
            "SELECT a.attempt_id, a.candidate_ordinal, a.model_id, a.model_sha256, a.adapter_id,
                    a.backend, a.cleanup_style, a.status, a.worker_pid, a.completed_passes,
                    a.scorecard_json, a.error_tail, a.started_at_ms, a.completed_at_ms,
                    (SELECT count(*) FROM bench_take_results t WHERE t.attempt_id = a.attempt_id),
                    a.cleanup_config_json
             FROM bench_attempts a WHERE a.run_id = ?1 ORDER BY a.candidate_ordinal",
        )?;
        let rows = st
            .query_map([run_id], |r| {
                Ok(AttemptRow {
                    attempt_id: r.get(0)?,
                    candidate_ordinal: r.get(1)?,
                    model_id: r.get(2)?,
                    model_sha256: r.get(3)?,
                    adapter_id: r.get(4)?,
                    backend: r.get(5)?,
                    cleanup_style: r.get(6)?,
                    status: r.get(7)?,
                    worker_pid: r.get(8)?,
                    completed_passes: r.get(9)?,
                    scorecard_json: r.get(10)?,
                    error_tail: r.get(11)?,
                    started_at_ms: r.get(12)?,
                    completed_at_ms: r.get(13)?,
                    committed_units: r.get(14)?,
                    cleanup_config_json: r.get(15)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// The run an attempt belongs to.
    pub fn bench_attempts_run(&self, attempt_id: &str) -> Result<Option<String>, StoreError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT run_id FROM bench_attempts WHERE attempt_id = ?1",
                [attempt_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// An attempt's committed units in `(ordinal, pass)` order, after `after` when given.
    pub fn bench_results(
        &self,
        attempt_id: &str,
        after: Option<(u32, u16)>,
        limit: u32,
    ) -> Result<Vec<ResultRow>, StoreError> {
        let (o, p) = after.map_or((-1, -1), |(o, p)| (i64::from(o), i64::from(p)));
        let mut st = self.conn().prepare(
            "SELECT attempt_id, snapshot_ordinal, take_id, external_asset_id, pass_index,
                    raw_text, cleaned_text, patches_json, ref_word_count, class_a_ref_count,
                    wer, cwer, ner_score, raw_penalty, clean_penalty, negation_errors,
                    number_errors, term_hits, term_expected, false_term_inserts,
                    held_back_patches, total_proposed_patches, sim_keyup_to_text_ms, encode_ms,
                    decode_ms, rescore_ms, cleanup_ms, rtf, fallback_reason, completed_at_ms
             FROM bench_take_results
             WHERE attempt_id = ?1
               AND (snapshot_ordinal > ?2 OR (snapshot_ordinal = ?2 AND pass_index > ?3))
             ORDER BY snapshot_ordinal, pass_index LIMIT ?4",
        )?;
        let rows = st
            .query_map(params![attempt_id, o, p, limit], |r| {
                let take: Option<String> = r.get(2)?;
                Ok(ResultRow {
                    attempt_id: r.get(0)?,
                    snapshot_ordinal: r.get(1)?,
                    take: take.and_then(|t| t.parse().ok()).map(TakeId),
                    external_asset_id: r.get(3)?,
                    pass_index: r.get(4)?,
                    raw_text: r.get(5)?,
                    cleaned_text: r.get(6)?,
                    patches_json: r.get(7)?,
                    ref_word_count: r.get(8)?,
                    class_a_ref_count: r.get(9)?,
                    wer: r.get(10)?,
                    cwer: r.get(11)?,
                    ner_score: r.get(12)?,
                    raw_penalty: r.get(13)?,
                    clean_penalty: r.get(14)?,
                    negation_errors: r.get(15)?,
                    number_errors: r.get(16)?,
                    term_hits: r.get(17)?,
                    term_expected: r.get(18)?,
                    false_term_inserts: r.get(19)?,
                    held_back_patches: r.get(20)?,
                    total_proposed_patches: r.get(21)?,
                    sim_keyup_to_text_ms: r.get(22)?,
                    encode_ms: r.get(23)?,
                    decode_ms: r.get(24)?,
                    rescore_ms: r.get(25)?,
                    cleanup_ms: r.get(26)?,
                    rtf: r.get(27)?,
                    fallback_reason: r.get(28)?,
                    completed_at_ms: r.get(29)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// A snapshot's references by ordinal (drill-down and exports).
    pub fn bench_snapshot_refs(&self, snapshot_id: &str) -> Result<Vec<SnapshotRef>, StoreError> {
        let mut st = self.conn().prepare(
            "SELECT ordinal, take_id, external_asset_id, reference_text,
                    reference_reviewed_at_ms IS NOT NULL, audio_samples
             FROM bench_corpus_snapshot_items WHERE snapshot_id = ?1 ORDER BY ordinal",
        )?;
        let rows = st
            .query_map([snapshot_id], |r| {
                let take: Option<String> = r.get(1)?;
                Ok(SnapshotRef {
                    ordinal: r.get(0)?,
                    take: take.and_then(|t| t.parse().ok()).map(TakeId),
                    external_asset_id: r.get(2)?,
                    reference_text: r.get(3)?,
                    reviewed: r.get(4)?,
                    audio_samples: r.get::<_, i64>(5)? as u64,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// A snapshot's frozen items in replay order, with what a resumed run needs to replay
    /// and score them (the take's `capture_start` comes from its row).
    pub fn bench_snapshot_items(&self, snapshot_id: &str) -> Result<Vec<FrozenItem>, StoreError> {
        let mut st = self.conn().prepare(
            "SELECT i.ordinal, i.take_id, i.external_asset_id, i.audio_sha256, i.audio_samples,
                    i.reference_text, i.reference_reviewed_at_ms, i.expected_terms_json,
                    i.tags_json, t.capture_start
             FROM bench_corpus_snapshot_items i LEFT JOIN takes t ON t.id = i.take_id
             WHERE i.snapshot_id = ?1 ORDER BY i.ordinal",
        )?;
        let rows = st
            .query_map([snapshot_id], |r| {
                let take: Option<String> = r.get(1)?;
                Ok(FrozenItem {
                    ordinal: r.get(0)?,
                    take: take.and_then(|t| t.parse().ok()).map(TakeId),
                    external_asset_id: r.get(2)?,
                    audio_sha256: r.get(3)?,
                    audio_samples: r.get::<_, i64>(4)? as u64,
                    reference_text: r.get(5)?,
                    reviewed: r.get::<_, Option<i64>>(6)?.is_some(),
                    expected_terms: json_list(&r.get::<_, String>(7)?),
                    tags: json_list(&r.get::<_, String>(8)?),
                    capture_start: r.get(9)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    /// `(status, scorecard_json)` of an attempt, for reports.
    pub fn bench_attempt_status(
        &self,
        attempt_id: &str,
    ) -> Result<Option<(String, Option<String>)>, StoreError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT status, scorecard_json FROM bench_attempts WHERE attempt_id = ?1",
                [attempt_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }
}

const RUN_SELECT: &str = "SELECT r.run_id, r.created_at_ms, r.completed_at_ms, r.snapshot_id,
        r.replay_mode, r.timing_mode, r.passes_k, r.env_stamp_json, r.status, s.corpus_id,
        s.snapshot_sha256, s.item_count, s.total_audio_sec,
        (SELECT count(*) FROM bench_attempts a WHERE a.run_id = r.run_id)
     FROM bench_runs r JOIN bench_corpus_snapshots s ON s.snapshot_id = r.snapshot_id";

fn run_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RunRow> {
    Ok(RunRow {
        run_id: r.get(0)?,
        created_at_ms: r.get(1)?,
        completed_at_ms: r.get(2)?,
        snapshot_id: r.get(3)?,
        replay_mode: r.get(4)?,
        timing_mode: r.get(5)?,
        passes_k: r.get(6)?,
        env_stamp_json: r.get(7)?,
        status: r.get(8)?,
        corpus_id: r.get(9)?,
        snapshot_sha256: r.get(10)?,
        item_count: r.get(11)?,
        total_audio_sec: r.get(12)?,
        attempt_count: r.get(13)?,
    })
}

/// A stored run with its snapshot's identity (09 `bench_runs` ⋈ `bench_corpus_snapshots`).
#[derive(Clone, Debug, PartialEq)]
pub struct RunRow {
    pub run_id: String,
    pub created_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    pub snapshot_id: String,
    pub replay_mode: String,
    pub timing_mode: String,
    pub passes_k: u16,
    pub env_stamp_json: String,
    pub status: String,
    pub corpus_id: String,
    pub snapshot_sha256: String,
    pub item_count: u32,
    pub total_audio_sec: f64,
    pub attempt_count: u32,
}

/// A stored attempt (09 `bench_attempts`) and how many units it committed.
#[derive(Clone, Debug, PartialEq)]
pub struct AttemptRow {
    pub attempt_id: String,
    pub candidate_ordinal: u32,
    pub model_id: String,
    pub model_sha256: String,
    pub adapter_id: String,
    pub backend: String,
    pub cleanup_style: String,
    pub status: String,
    pub worker_pid: Option<u32>,
    pub completed_passes: u16,
    pub scorecard_json: Option<String>,
    pub error_tail: Option<String>,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub committed_units: u32,
    /// The frozen `CleanConfig` snapshot (a resumed attempt runs with exactly this).
    pub cleanup_config_json: String,
}

/// One frozen item's reference (09 `bench_corpus_snapshot_items`).
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotRef {
    pub ordinal: u32,
    pub take: Option<TakeId>,
    pub external_asset_id: Option<String>,
    pub reference_text: String,
    pub reviewed: bool,
    pub audio_samples: u64,
}

/// One stored snapshot item, as a resumed run reads it back.
#[derive(Clone, Debug, PartialEq)]
pub struct FrozenItem {
    pub ordinal: u32,
    pub take: Option<TakeId>,
    pub external_asset_id: Option<String>,
    /// Canonical PCM SHA-256 (hex) the replayed audio must match.
    pub audio_sha256: String,
    pub audio_samples: u64,
    pub reference_text: String,
    pub reviewed: bool,
    pub expected_terms: Vec<String>,
    pub tags: Vec<String>,
    pub capture_start: Option<String>,
}

/// One item of a snapshot being frozen (09 `bench_corpus_snapshot_items`).
#[derive(Clone, Debug, PartialEq)]
pub struct SnapshotItem {
    pub take: Option<TakeId>,
    pub external_asset_id: Option<String>,
    /// Canonical PCM SHA-256 (hex), `""` for text-only.
    pub audio_sha256: String,
    pub audio_samples: u64,
    pub key_up_offset_ms: Option<f64>,
    /// `recorded` | `synthetic_end` | `none`.
    pub key_up_offset_kind: &'static str,
    pub reference_version_id: Option<String>,
    pub reference_text: String,
    pub reference_reviewed_at_ms: Option<i64>,
    pub expected_terms: Vec<String>,
    pub tags: Vec<String>,
}

/// 09: SHA-256 of the ordered `(ordinal, audio_sha256, reference_text)` rows.
pub fn snapshot_sha256(items: &[SnapshotItem]) -> Sha256 {
    let mut buf = String::new();
    for (i, it) in items.iter().enumerate() {
        buf.push_str(&format!(
            "{i}\t{}\t{}\n",
            it.audio_sha256, it.reference_text
        ));
    }
    Sha256(sha256(buf.as_bytes()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewRun {
    pub run_id: String,
    pub snapshot_id: String,
    /// `offline` | `paced_stream` | `cleanup_ab`.
    pub replay_mode: &'static str,
    /// `background` | `interactive`.
    pub timing_mode: &'static str,
    pub passes_k: u16,
    pub env_stamp_json: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewAttempt {
    pub attempt_id: String,
    pub run_id: String,
    pub candidate_ordinal: u32,
    pub model_id: String,
    pub model_sha256: String,
    pub adapter_id: String,
    pub backend: String,
    /// `off` | `verbatim` | `light` | `as_i_type`.
    pub cleanup_style: String,
    pub cleanup_config_json: String,
    pub vocab_enabled: bool,
    pub vocab_revision: i64,
    pub vocab_sha256: String,
}

/// One unit's row (09 `bench_take_results`); NULL-able metrics stay `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct ResultRow {
    pub attempt_id: String,
    pub snapshot_ordinal: u32,
    pub take: Option<TakeId>,
    pub external_asset_id: Option<String>,
    pub pass_index: u16,
    pub raw_text: String,
    pub cleaned_text: String,
    pub patches_json: String,
    pub ref_word_count: u32,
    pub class_a_ref_count: u32,
    pub wer: Option<f64>,
    pub cwer: Option<f64>,
    pub ner_score: Option<f64>,
    pub raw_penalty: f64,
    pub clean_penalty: f64,
    pub negation_errors: u32,
    pub number_errors: u32,
    pub term_hits: u32,
    pub term_expected: u32,
    pub false_term_inserts: u32,
    pub held_back_patches: u32,
    pub total_proposed_patches: u32,
    pub sim_keyup_to_text_ms: Option<f64>,
    pub encode_ms: Option<f64>,
    pub decode_ms: Option<f64>,
    pub rescore_ms: Option<f64>,
    pub cleanup_ms: Option<f64>,
    pub rtf: Option<f64>,
    pub fallback_reason: Option<String>,
    pub completed_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttemptEnd {
    pub attempt_id: String,
    /// `completed` | `failed` | `cancelled`.
    pub status: &'static str,
    pub worker_pid: Option<u32>,
    pub completed_passes: u16,
    pub scorecard_json: Option<String>,
    pub error_tail: Option<String>,
}

/// A bench write, applied in the writer.
#[derive(Clone, Debug, PartialEq)]
pub enum BenchWrite {
    /// Ensures the corpus row (`kind` per 09) and freezes the ordered items; returns the
    /// snapshot ID.
    FreezeSnapshot {
        snapshot_id: String,
        corpus_id: String,
        corpus_kind: &'static str,
        items: Vec<SnapshotItem>,
    },
    CreateRun(NewRun),
    /// Also moves the run to `running`.
    StartAttempt(NewAttempt),
    /// Stores an attempt `queued` (a run queues all its candidates at the start, so a
    /// resumed run knows the ones that never began).
    QueueAttempt(NewAttempt),
    /// Starts or continues a queued, running or paused attempt; moves the run to `running`.
    BeginAttempt {
        attempt_id: String,
    },
    /// The agent is quitting mid-run: the run and its running attempts become `paused`,
    /// to be resumed at the next launch.
    PauseRun {
        run_id: String,
    },
    /// Commits once: an identical repeat acknowledges the existing row, a different one
    /// for the same `(attempt, ordinal, pass)` fails closed with `Conflict`.
    CommitResult(Box<ResultRow>),
    FinishAttempt(AttemptEnd),
    /// `completed` | `partial` | `failed` | `cancelled`.
    FinishRun {
        run_id: String,
        status: &'static str,
    },
}

/// What a bench write did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BenchAck {
    Done {
        commit_revision: u64,
    },
    /// A repeated identical result: nothing written.
    Duplicate,
}

pub(crate) struct BenchMsg {
    pub write: BenchWrite,
    pub reply: SyncSender<Result<BenchAck, StoreError>>,
}

impl StoreHandle {
    /// Applies one bench write in the writer and waits for it. **Bench and IPC threads
    /// only, never the paste path.**
    pub fn bench_blocking(&self, write: BenchWrite) -> Result<BenchAck, StoreError> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.tx
            .send(crate::Msg::Bench(Box::new(BenchMsg { write, reply })))
            .map_err(|_| StoreError::Closed)?;
        rx.recv().map_err(|_| StoreError::Closed)?
    }
}

fn opt_take(t: Option<TakeId>) -> Option<String> {
    t.map(|t| t.to_string())
}

pub(crate) fn apply(tx: &Transaction<'_>, w: &BenchWrite, now: i64) -> Result<bool, StoreError> {
    match w {
        BenchWrite::FreezeSnapshot {
            snapshot_id,
            corpus_id,
            corpus_kind,
            items,
        } => {
            tx.execute(
                "INSERT INTO bench_corpora (corpus_id, name, kind, created_at_ms, updated_at_ms)
                 VALUES (?1, ?1, ?2, ?3, ?3)
                 ON CONFLICT (corpus_id) DO UPDATE SET updated_at_ms = excluded.updated_at_ms",
                params![corpus_id, corpus_kind, now],
            )?;
            let total: f64 = items
                .iter()
                .map(|i| i.audio_samples as f64 / 16_000.0)
                .sum();
            tx.execute(
                "INSERT INTO bench_corpus_snapshots
                 (snapshot_id, corpus_id, snapshot_sha256, item_count, total_audio_sec, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    snapshot_id,
                    corpus_id,
                    snapshot_sha256(items).to_string(),
                    items.len() as i64,
                    total,
                    now
                ],
            )?;
            let mut st = tx.prepare(
                "INSERT INTO bench_corpus_snapshot_items
                 (snapshot_id, ordinal, take_id, external_asset_id, audio_sha256, audio_samples,
                  key_up_offset_ms, key_up_offset_kind, reference_version_id, reference_text,
                  reference_reviewed_at_ms, expected_terms_json, tags_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )?;
            for (i, it) in items.iter().enumerate() {
                st.execute(params![
                    snapshot_id,
                    i as i64,
                    opt_take(it.take),
                    it.external_asset_id,
                    it.audio_sha256,
                    it.audio_samples as i64,
                    it.key_up_offset_ms,
                    it.key_up_offset_kind,
                    it.reference_version_id,
                    it.reference_text,
                    it.reference_reviewed_at_ms,
                    serde_json::to_string(&it.expected_terms)?,
                    serde_json::to_string(&it.tags)?,
                ])?;
            }
        }
        BenchWrite::CreateRun(r) => {
            tx.execute(
                "INSERT INTO bench_runs (run_id, created_at_ms, snapshot_id, replay_mode,
                  timing_mode, passes_k, env_stamp_json, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'queued')",
                params![
                    r.run_id,
                    now,
                    r.snapshot_id,
                    r.replay_mode,
                    r.timing_mode,
                    r.passes_k,
                    r.env_stamp_json
                ],
            )?;
        }
        BenchWrite::StartAttempt(a) => {
            tx.execute(
                "INSERT INTO bench_attempts (attempt_id, run_id, candidate_ordinal, model_id,
                  model_sha256, adapter_id, backend, cleanup_style, cleanup_config_json,
                  vocab_enabled, vocab_revision, vocab_sha256, status, started_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'running', ?13)",
                params![
                    a.attempt_id,
                    a.run_id,
                    a.candidate_ordinal,
                    a.model_id,
                    a.model_sha256,
                    a.adapter_id,
                    a.backend,
                    a.cleanup_style,
                    a.cleanup_config_json,
                    a.vocab_enabled,
                    a.vocab_revision,
                    a.vocab_sha256,
                    now
                ],
            )?;
            tx.execute(
                "UPDATE bench_runs SET status = 'running' WHERE run_id = ?1 AND status = 'queued'",
                [&a.run_id],
            )?;
        }
        BenchWrite::QueueAttempt(a) => {
            tx.execute(
                "INSERT INTO bench_attempts (attempt_id, run_id, candidate_ordinal, model_id,
                  model_sha256, adapter_id, backend, cleanup_style, cleanup_config_json,
                  vocab_enabled, vocab_revision, vocab_sha256, status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'queued')",
                params![
                    a.attempt_id,
                    a.run_id,
                    a.candidate_ordinal,
                    a.model_id,
                    a.model_sha256,
                    a.adapter_id,
                    a.backend,
                    a.cleanup_style,
                    a.cleanup_config_json,
                    a.vocab_enabled,
                    a.vocab_revision,
                    a.vocab_sha256,
                ],
            )?;
        }
        BenchWrite::BeginAttempt { attempt_id } => {
            let n = tx.execute(
                "UPDATE bench_attempts SET status = 'running',
                  started_at_ms = COALESCE(started_at_ms, ?2)
                 WHERE attempt_id = ?1 AND status IN ('queued', 'running', 'paused')",
                params![attempt_id, now],
            )?;
            if n == 0 {
                return Err(StoreError::NotFound("open bench attempt"));
            }
            tx.execute(
                "UPDATE bench_runs SET status = 'running'
                 WHERE run_id = (SELECT run_id FROM bench_attempts WHERE attempt_id = ?1)
                   AND status IN ('queued', 'paused')",
                [attempt_id],
            )?;
        }
        BenchWrite::PauseRun { run_id } => {
            tx.execute(
                "UPDATE bench_attempts SET status = 'paused'
                 WHERE run_id = ?1 AND status = 'running'",
                [run_id],
            )?;
            tx.execute(
                "UPDATE bench_runs SET status = 'paused'
                 WHERE run_id = ?1 AND status IN ('queued', 'running')",
                [run_id],
            )?;
        }
        BenchWrite::CommitResult(r) => {
            let existing: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT raw_text, cleaned_text, patches_json FROM bench_take_results
                     WHERE attempt_id = ?1 AND snapshot_ordinal = ?2 AND pass_index = ?3",
                    params![r.attempt_id, r.snapshot_ordinal, r.pass_index],
                    |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)),
                )
                .optional()?;
            if let Some((raw, cleaned, patches)) = existing {
                return if raw == r.raw_text
                    && cleaned == r.cleaned_text
                    && patches == r.patches_json
                {
                    Ok(false)
                } else {
                    Err(StoreError::Invalid(format!(
                        "a different result is already committed for unit ({}, {})",
                        r.snapshot_ordinal, r.pass_index
                    )))
                };
            }
            tx.execute(
                "INSERT INTO bench_take_results (attempt_id, snapshot_ordinal, take_id,
                  external_asset_id, pass_index, raw_text, cleaned_text, patches_json,
                  ref_word_count, class_a_ref_count, wer, cwer, ner_score, raw_penalty,
                  clean_penalty, cleanup_delta, negation_errors, number_errors, term_hits,
                  term_expected, false_term_inserts, held_back_patches, total_proposed_patches,
                  take_had_holdback, sim_keyup_to_text_ms, encode_ms, decode_ms, rescore_ms,
                  cleanup_ms, rtf, fallback_reason, completed_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                  ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32)",
                params![
                    r.attempt_id,
                    r.snapshot_ordinal,
                    opt_take(r.take),
                    r.external_asset_id,
                    r.pass_index,
                    r.raw_text,
                    r.cleaned_text,
                    r.patches_json,
                    r.ref_word_count,
                    r.class_a_ref_count,
                    r.wer,
                    r.cwer,
                    r.ner_score,
                    r.raw_penalty,
                    r.clean_penalty,
                    r.clean_penalty - r.raw_penalty,
                    r.negation_errors,
                    r.number_errors,
                    r.term_hits,
                    r.term_expected,
                    r.false_term_inserts,
                    r.held_back_patches,
                    r.total_proposed_patches,
                    r.held_back_patches > 0,
                    r.sim_keyup_to_text_ms,
                    r.encode_ms,
                    r.decode_ms,
                    r.rescore_ms,
                    r.cleanup_ms,
                    r.rtf,
                    r.fallback_reason,
                    r.completed_at_ms
                ],
            )?;
        }
        BenchWrite::FinishAttempt(e) => {
            let n = tx.execute(
                "UPDATE bench_attempts SET status = ?2, worker_pid = ?3, completed_passes = ?4,
                  scorecard_json = ?5, error_tail = ?6, completed_at_ms = ?7
                 WHERE attempt_id = ?1",
                params![
                    e.attempt_id,
                    e.status,
                    e.worker_pid,
                    e.completed_passes,
                    e.scorecard_json,
                    e.error_tail.as_deref().map(tail_4k),
                    now
                ],
            )?;
            if n == 0 {
                return Err(StoreError::NotFound("bench attempt"));
            }
        }
        BenchWrite::FinishRun { run_id, status } => {
            let n = tx.execute(
                "UPDATE bench_runs SET status = ?2, completed_at_ms = ?3 WHERE run_id = ?1",
                params![run_id, status, now],
            )?;
            if n == 0 {
                return Err(StoreError::NotFound("bench run"));
            }
        }
    }
    Ok(true)
}

/// The last 4 KiB of `s`, cut on a character boundary (09 `error_tail`).
fn tail_4k(s: &str) -> &str {
    let mut start = s.len().saturating_sub(4096);
    while !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}
