//! The writer thread: sole owner of the read-write connection.

use crate::cmd::*;
use crate::codes::{AttemptSource, Code};
use crate::delivery::DeliveryOutcome;
use crate::{AudioLeases, CommitIds, EventSink, Msg, StoreError, StoreEvent, sha256, vocab};
use parliq_core::{DeliveryAttemptId, StartCoverage, TakeId};
use parliq_platform::signpost::{DISK_ID, Name, SignpostSpan};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

/// Queue quiet this long → run a passive WAL checkpoint (02b idle policy).
const IDLE_CHECKPOINT: Duration = Duration::from_secs(1);

pub(crate) fn run(
    mut conn: Connection,
    rx: Receiver<Msg>,
    mut events: Option<EventSink>,
    quiet: &AtomicBool,
    leases: &AudioLeases,
) {
    let mut dirty = false;
    loop {
        let msg = match rx.recv_timeout(IDLE_CHECKPOINT) {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => {
                if dirty && !quiet.load(Ordering::Acquire) {
                    checkpoint(&conn);
                    dirty = false;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match msg {
            Msg::Cmd(cmd) => {
                let kind = cmd.kind();
                let ids = ids_of(&cmd);
                let span = SignpostSpan::begin(Name::StoreCommit, DISK_ID);
                let applied = apply(&mut conn, leases, cmd);
                drop(span);
                let event = match applied {
                    Ok(rev) => {
                        dirty = true;
                        StoreEvent::Committed {
                            commit_revision: rev,
                            kind,
                            ids: with_take_head(&conn, ids),
                        }
                    }
                    Err(error) => {
                        tracing::warn!(kind, %error, "store write failed");
                        StoreEvent::Failed { kind, ids, error }
                    }
                };
                if let Some(sink) = events.as_mut() {
                    sink(event);
                }
            }
            Msg::Flush(done) => {
                let _ = done.send(());
            }
            Msg::Retention {
                now_ms,
                limit,
                reply,
            } => {
                let span = SignpostSpan::begin(Name::StoreCommit, DISK_ID);
                let marked = retention_mark(&mut conn, leases, now_ms, limit);
                drop(span);
                match &marked {
                    Ok(r)
                        if r.audio_expired.is_empty()
                            && r.text_expired.is_empty()
                            && r.cancelled_deleted.is_empty() => {}
                    Ok(_) => dirty = true,
                    Err(error) => tracing::warn!(%error, "retention mark failed"),
                }
                let _ = reply.send(marked);
            }
            Msg::SaveSettings(save) => {
                let span = SignpostSpan::begin(Name::StoreCommit, DISK_ID);
                let result = save_settings(&mut conn, &save);
                drop(span);
                let event = match &result {
                    Ok(saved) if !saved.replayed => {
                        dirty = true;
                        Some(StoreEvent::Committed {
                            commit_revision: saved.commit_revision,
                            kind: "settings_saved",
                            ids: CommitIds {
                                settings: Some(saved.revision),
                                ..CommitIds::default()
                            },
                        })
                    }
                    _ => None,
                };
                let _ = save.reply.send(result);
                if let (Some(sink), Some(event)) = (events.as_mut(), event) {
                    sink(event);
                }
            }
            Msg::Bench(m) => {
                let span = SignpostSpan::begin(Name::StoreCommit, DISK_ID);
                let result = bench_write(&mut conn, &m.write);
                drop(span);
                let event = match &result {
                    Ok(crate::bench::BenchAck::Done { commit_revision }) => {
                        dirty = true;
                        Some(StoreEvent::Committed {
                            commit_revision: *commit_revision,
                            kind: "bench",
                            ids: CommitIds::default(),
                        })
                    }
                    Ok(crate::bench::BenchAck::Duplicate) => None,
                    Err(error) => {
                        tracing::warn!(%error, "bench write failed");
                        None
                    }
                };
                let _ = m.reply.send(result);
                if let (Some(sink), Some(event)) = (events.as_mut(), event) {
                    sink(event);
                }
            }
            Msg::Edit(edit) => {
                let span = SignpostSpan::begin(Name::StoreCommit, DISK_ID);
                let result = crate::mutate::apply(&mut conn, leases, &edit, crate::now_ms());
                drop(span);
                let kind = edit.edit.kind();
                let event = match &result {
                    Ok(e) if !e.replayed => {
                        dirty = true;
                        Some(StoreEvent::Committed {
                            commit_revision: e.commit_revision,
                            kind,
                            ids: CommitIds {
                                take: Some(edit.edit.take()),
                                take_revision: e.take_revision,
                                dump: e
                                    .take_revision
                                    .and_then(|_| dump_of(&conn, edit.edit.take())),
                                ..CommitIds::default()
                            },
                        })
                    }
                    Ok(_) => None,
                    Err(error) => {
                        tracing::warn!(kind, %error, "history edit refused");
                        None
                    }
                };
                let _ = edit.reply.send(result);
                if let (Some(sink), Some(event)) = (events.as_mut(), event) {
                    sink(event);
                }
            }
            Msg::SaveVocabulary(save) => {
                let span = SignpostSpan::begin(Name::StoreCommit, DISK_ID);
                let vocab::SaveVocabulary {
                    expected,
                    edits,
                    compile,
                    receipt,
                    reply,
                } = save;
                let result = save_vocabulary(&mut conn, expected, &edits, compile, receipt);
                drop(span);
                let event = match &result {
                    Ok(saved) if !saved.replayed => {
                        dirty = true;
                        Some(StoreEvent::Committed {
                            commit_revision: saved.commit_revision,
                            kind: "vocabulary_saved",
                            ids: CommitIds {
                                rules: Some(saved.rules_revision),
                                ..CommitIds::default()
                            },
                        })
                    }
                    _ => None,
                };
                let _ = reply.send(result);
                if let (Some(sink), Some(event)) = (events.as_mut(), event) {
                    sink(event);
                }
            }
            Msg::Shutdown => break,
        }
    }
    if dirty {
        checkpoint(&conn);
    }
}

/// The committed take's revision and Dump, for `TakeCommitted` (02b). One indexed read on
/// the writer's own connection after commit; `None` when the take is gone.
fn with_take_head(conn: &Connection, mut ids: CommitIds) -> CommitIds {
    if let Some(take) = ids.take {
        let head: Option<(i64, String)> = conn
            .query_row(
                "SELECT revision, dump_id FROM takes WHERE id = ?1",
                [take.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        if let Some((rev, dump)) = head {
            ids.take_revision = Some(rev as u64);
            if ids.dump.is_none() {
                ids.dump = crate::recover::parse_id(&dump, parliq_core::DumpId).ok();
            }
        }
    }
    ids
}

fn dump_of(conn: &Connection, take: TakeId) -> Option<parliq_core::DumpId> {
    with_take_head(
        conn,
        CommitIds {
            take: Some(take),
            ..CommitIds::default()
        },
    )
    .dump
}

fn checkpoint(conn: &Connection) {
    let _span = SignpostSpan::begin(Name::StoreCommit, DISK_ID);
    if let Err(e) = conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(())) {
        tracing::warn!(%e, "wal checkpoint failed");
    }
}

fn ids_of(cmd: &StoreCmd) -> CommitIds {
    let mut ids = CommitIds::default();
    match cmd {
        StoreCmd::RegisterModel { .. } => {}
        StoreCmd::TakeAccepted(t) => {
            ids.take = Some(t.take);
            ids.dump = Some(t.dump);
        }
        StoreCmd::OnsetReported { take, .. }
        | StoreCmd::TakeClosed { take, .. }
        | StoreCmd::AudioClosed { take, .. }
        | StoreCmd::OutputEmpty { take, .. }
        | StoreCmd::TakeRecovered { take, .. }
        | StoreCmd::SetPin { take, .. }
        | StoreCmd::DeleteTake { take, .. } => ids.take = Some(*take),
        StoreCmd::PurgeUnlinked { key, .. } => ids.take = Some(key.take),
        StoreCmd::TranscriptStored(t) => ids.take = Some(t.take),
        StoreCmd::DeliveryRecorded(a) => {
            ids.take = a.take;
            ids.draft = a.draft.map(|d| d.0);
            ids.attempt = Some(a.id);
        }
        StoreCmd::DeliverySettled { attempt, .. } => ids.attempt = Some(*attempt),
        StoreCmd::DraftSaved(d) => {
            ids.draft = Some(d.draft);
            ids.dump = d.dump;
        }
        StoreCmd::DraftClosed { draft, .. } => ids.draft = Some(*draft),
    }
    ids
}

/// The retention decide step: one immediate transaction under the lease table's lock,
/// committed before the lock is released (see `lease`).
fn retention_mark(
    conn: &mut Connection,
    leases: &AudioLeases,
    now_ms: i64,
    limit: u32,
) -> Result<crate::MarkReport, StoreError> {
    let mut table = leases.lock();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let report = crate::retention::mark(&tx, &mut table, now_ms, limit).map_err(guard_error)?;
    if !report.audio_expired.is_empty()
        || !report.text_expired.is_empty()
        || !report.cancelled_deleted.is_empty()
    {
        bump_commit(&tx)?;
    }
    tx.commit()?;
    drop(table);
    Ok(report)
}

/// Maps the 0002 tombstone triggers' aborts to typed errors.
fn guard_error(e: StoreError) -> StoreError {
    match &e {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(_, Some(msg))) => {
            if msg.contains("parliq: tombstoned take") {
                StoreError::Gone("take")
            } else if msg.contains("parliq: expired audio") {
                StoreError::AudioExpired
            } else {
                e
            }
        }
        _ => e,
    }
}

/// Apply one command in one immediate transaction; returns the new commit revision.
pub(crate) fn apply(
    conn: &mut Connection,
    leases: &AudioLeases,
    cmd: StoreCmd,
) -> Result<u64, StoreError> {
    apply_inner(conn, leases, cmd).map_err(guard_error)
}

fn apply_inner(
    conn: &mut Connection,
    leases: &AudioLeases,
    cmd: StoreCmd,
) -> Result<u64, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    match cmd {
        StoreCmd::RegisterModel {
            model,
            manifest,
            at_ms,
        } => register_model(&tx, &model, &manifest, at_ms)?,
        StoreCmd::TakeAccepted(t) => take_accepted(&tx, &t)?,
        StoreCmd::OnsetReported { take, onset } => onset_reported(&tx, take, &onset)?,
        StoreCmd::TakeClosed {
            take,
            end,
            fence,
            at_ms,
        } => take_closed(&tx, take, &end, fence.as_ref(), at_ms)?,
        StoreCmd::AudioClosed { take, audio, at_ms } => audio_closed(&tx, take, audio, at_ms)?,
        StoreCmd::TranscriptStored(t) => transcript_stored(&tx, &t)?,
        StoreCmd::OutputEmpty { take, at_ms } => {
            let n = tx.execute(
                "UPDATE takes SET output_state = 'empty', revision = revision + 1, updated_at_ms = ?2
                 WHERE id = ?1 AND output_state = 'pending'",
                params![take.to_string(), at_ms],
            )?;
            expect_one(&tx, n, take)?;
        }
        StoreCmd::DeliveryRecorded(a) => delivery_recorded(&tx, &a)?,
        StoreCmd::DeliverySettled { attempt, result } => {
            let n = tx.execute(
                "UPDATE delivery_attempts SET outcome = ?2, evidence = ?3, clipboard = ?4
                 WHERE id = ?1 AND outcome IS NULL",
                params![
                    attempt.to_string(),
                    result.outcome.as_sql(),
                    result.evidence.as_sql(),
                    result.clipboard.map(|c| c.as_sql()),
                ],
            )?;
            if n == 0 {
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM delivery_attempts WHERE id = ?1)",
                    [attempt.to_string()],
                    |r| r.get(0),
                )?;
                return Err(if exists {
                    StoreError::Stale("delivery attempt")
                } else {
                    StoreError::NotFound("delivery attempt")
                });
            }
            outcome_effects(&tx, attempt, crate::now_ms())?;
        }
        StoreCmd::DraftSaved(d) => {
            let _ = draft_saved(&tx, &d)?;
        }
        StoreCmd::DraftClosed { draft, end, at_ms } => {
            let column = match end {
                crate::DraftEnd::Sent => "sent_at_ms",
                crate::DraftEnd::Discarded => "discarded_at_ms",
            };
            tx.execute(
                &format!(
                    "UPDATE drafts SET {column} = COALESCE({column}, ?2), updated_at_ms = ?2
                     WHERE id = ?1"
                ),
                params![draft.to_string(), at_ms],
            )?;
        }
        StoreCmd::TakeRecovered { take, at_ms } => {
            if !crate::recover::mark_recovered(&tx, take, None, at_ms)? {
                return Err(StoreError::Stale("take"));
            }
        }
        StoreCmd::SetPin {
            take,
            pinned,
            at_ms,
        } => {
            let n = tx.execute(
                "UPDATE takes SET pinned_at_ms = CASE WHEN ?2 THEN COALESCE(pinned_at_ms, ?3)
                                                      ELSE NULL END,
                                  revision = revision + 1, updated_at_ms = ?3
                 WHERE id = ?1",
                params![take.to_string(), pinned, at_ms],
            )?;
            expect_one(&tx, n, take)?;
        }
        StoreCmd::DeleteTake { take, at_ms } => {
            // Lease table lock held through commit, as in the retention step.
            let mut table = leases.lock();
            if !crate::retention::delete_take(&tx, &mut table, take, at_ms)? {
                return Err(StoreError::NotFound("take"));
            }
            let rev = bump_commit(&tx)?;
            tx.commit()?;
            drop(table);
            return Ok(rev);
        }
        StoreCmd::PurgeUnlinked { key, at_ms } => {
            tx.execute(
                "UPDATE purge_queue SET unlinked_at_ms = ?3
                 WHERE kind = ?1 AND entity_id = ?2 AND unlinked_at_ms IS NULL",
                params![key.kind.as_sql(), key.take.to_string(), at_ms],
            )?;
        }
    }
    let rev = bump_commit(&tx)?;
    tx.commit()?;
    Ok(rev)
}

fn save_settings(
    conn: &mut Connection,
    save: &crate::settings::SaveSettings,
) -> Result<crate::SettingsSaved, StoreError> {
    use crate::settings::Saved;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved = crate::settings::save(
        &tx,
        save.expected,
        &save.settings,
        save.receipt.as_ref(),
        crate::now_ms(),
    )?;
    let out = match saved {
        Saved::New(revision) => crate::SettingsSaved {
            revision,
            commit_revision: bump_commit(&tx)?,
            replayed: false,
        },
        Saved::Replayed(revision) => {
            let commit: i64 =
                tx.query_row("SELECT commit_revision FROM store_state", [], |r| r.get(0))?;
            crate::SettingsSaved {
                revision,
                commit_revision: commit as u64,
                replayed: true,
            }
        }
    };
    tx.commit()?;
    Ok(out)
}

fn bench_write(
    conn: &mut Connection,
    w: &crate::bench::BenchWrite,
) -> Result<crate::bench::BenchAck, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !crate::bench::apply(&tx, w, crate::now_ms())? {
        return Ok(crate::bench::BenchAck::Duplicate);
    }
    let commit_revision = bump_commit(&tx)?;
    tx.commit()?;
    Ok(crate::bench::BenchAck::Done { commit_revision })
}

fn save_vocabulary(
    conn: &mut Connection,
    expected: u64,
    edits: &[parliq_core::text::VocabularyEdit],
    compile: vocab::Compile,
    receipt: Option<crate::RequestReceipt>,
) -> Result<crate::VocabularySaved, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved = vocab::save(
        &tx,
        expected,
        edits,
        compile,
        receipt.as_ref(),
        crate::now_ms(),
    )?;
    let out = match saved {
        vocab::Saved::New(rules_revision) => crate::VocabularySaved {
            rules_revision,
            commit_revision: bump_commit(&tx)?,
            replayed: false,
        },
        vocab::Saved::Replayed(rules_revision) => {
            let commit: i64 =
                tx.query_row("SELECT commit_revision FROM store_state", [], |r| r.get(0))?;
            crate::VocabularySaved {
                rules_revision,
                commit_revision: commit as u64,
                replayed: true,
            }
        }
    };
    tx.commit()?;
    Ok(out)
}

pub(crate) fn bump_commit(tx: &Transaction<'_>) -> Result<u64, StoreError> {
    let rev: i64 = tx.query_row(
        "UPDATE store_state SET commit_revision = commit_revision + 1 WHERE singleton = 1
         RETURNING commit_revision",
        [],
        |r| r.get(0),
    )?;
    Ok(rev as u64)
}

/// `n` rows changed; 0 means the take is missing or past this command's state.
fn expect_one(tx: &Transaction<'_>, n: usize, take: TakeId) -> Result<(), StoreError> {
    if n == 1 {
        return Ok(());
    }
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM takes WHERE id = ?1)",
        [take.to_string()],
        |r| r.get(0),
    )?;
    Err(if exists {
        StoreError::Stale("take")
    } else {
        StoreError::NotFound("take")
    })
}

fn register_model(
    tx: &Transaction<'_>,
    model: &ModelRef,
    manifest: &serde_json::Value,
    at_ms: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO model_registry(model_id, model_sha256, location, state, revision,
                                    manifest_json, last_changed_at_ms)
         VALUES (?1, ?2, 'catalog', 'ready', 1, ?3, ?4)
         ON CONFLICT(model_id, model_sha256) DO UPDATE SET
             state = 'ready', manifest_json = excluded.manifest_json,
             revision = revision + 1, last_changed_at_ms = excluded.last_changed_at_ms",
        params![
            model.id.as_str(),
            &model.sha256.0[..],
            serde_json::to_string(manifest)?,
            at_ms
        ],
    )?;
    Ok(())
}

fn take_accepted(tx: &Transaction<'_>, t: &NewTake) -> Result<(), StoreError> {
    let dump = t.dump.to_string();
    let existing: Option<i64> = tx
        .query_row(
            "SELECT next_ordinal FROM dumps WHERE id = ?1",
            [&dump],
            |r| r.get(0),
        )
        .optional()?;
    let ordinal = match existing {
        Some(n) => {
            tx.execute(
                "UPDATE dumps SET next_ordinal = next_ordinal + 1, revision = revision + 1,
                                  updated_at_ms = max(updated_at_ms, ?2)
                 WHERE id = ?1",
                params![dump, t.accepted_at_ms],
            )?;
            n
        }
        None => {
            tx.execute(
                "INSERT INTO dumps(id, created_at_ms, updated_at_ms, revision, next_ordinal,
                                   target_bundle_id, target_display_name)
                 VALUES (?1, ?2, ?2, 1, 1, ?3, ?4)",
                params![
                    dump,
                    t.accepted_at_ms,
                    t.target.bundle_id,
                    t.target.display_name
                ],
            )?;
            0
        }
    };
    let (model_id, model_sha) = match &t.model {
        Some(m) => (Some(m.id.as_str()), Some(&m.sha256.0[..])),
        None => (None, None),
    };
    tx.execute(
        "INSERT INTO takes(id, dump_id, ordinal, revision, accepted_at_ms, updated_at_ms,
                           state, output_state, settings_revision_id, rule_revision_id,
                           resolved_settings_json, model_id, model_sha256,
                           audio_artifact_id, audio_state, key_down_host_ns)
         VALUES (?1, ?2, ?3, 1, ?4, ?4, 'capturing', 'pending',
                 COALESCE(?5, (SELECT current_settings_id FROM store_state)),
                 COALESCE(?6, (SELECT current_rules_id FROM store_state)),
                 ?7, ?8, ?9, ?10, 'open', ?11)",
        params![
            t.take.to_string(),
            dump,
            ordinal,
            t.accepted_at_ms,
            t.settings_revision.map(|r| r.get() as i64),
            t.rules_revision.map(|r| r as i64),
            serde_json::to_string(&t.resolved_settings)?,
            model_id,
            model_sha,
            t.audio_artifact.to_string(),
            t.key_down_host_ns as i64,
        ],
    )?;
    Ok(())
}

fn onset_reported(
    tx: &Transaction<'_>,
    take: TakeId,
    o: &parliq_core::OnsetReport,
) -> Result<(), StoreError> {
    let (coverage, cause) = match o.coverage {
        StartCoverage::Full => ("full", None),
        StartCoverage::Partial { cause } => ("partial", Some(cause.as_sql())),
    };
    let n = tx.execute(
        "UPDATE takes SET capture_start = ?2, start_coverage = ?3, start_uncovered_us = ?4,
                          start_coverage_cause = ?5, sample_ready_us = ?6,
                          ready_cue_us = COALESCE(?7, ready_cue_us),
                          onset_clip_suspected = CASE WHEN onset_clip_suspected != 0 OR ?8 != 0
                                                      THEN 1 ELSE 0 END,
                          onset_evidence = COALESCE(?9, onset_evidence),
                          revision = revision + 1, updated_at_ms = ?10
         WHERE id = ?1",
        params![
            take.to_string(),
            o.start.as_sql(),
            coverage,
            o.start_uncovered_us,
            cause,
            o.sample_ready_us,
            o.ready_cue_us,
            i32::from(o.clip_suspected.is_some()),
            o.clip_suspected.map(|e| e.as_sql()),
            crate::now_ms(),
        ],
    )?;
    expect_one(tx, n, take)
}

/// SET fragment: R2c coverage fallback. Never writes `full`; keeps a stored report.
/// (SQLite evaluates every SET expression against the pre-update row.)
pub(crate) const COVERAGE_FALLBACK: &str = "
    start_coverage = COALESCE(start_coverage, 'partial'),
    start_uncovered_us = COALESCE(start_uncovered_us, 0),
    start_coverage_cause = CASE WHEN start_coverage IS NULL THEN 'unknown'
                                ELSE start_coverage_cause END";

fn take_closed(
    tx: &Transaction<'_>,
    take: TakeId,
    end: &TakeEnd,
    fence: Option<&parliq_core::ReleaseFence>,
    at_ms: i64,
) -> Result<(), StoreError> {
    let (state, reason, output, coverage) = match end {
        TakeEnd::Fenced => ("pending", None, None, true),
        TakeEnd::Partial { reason } => ("partial", Some(reason.as_str()), None, true),
        TakeEnd::Cancelled { reason } => {
            ("cancelled", Some(reason.as_str()), Some("cancelled"), false)
        }
        TakeEnd::Silent => ("silent", None, Some("empty"), false),
    };
    let sql = format!(
        "UPDATE takes SET state = ?2, capture_reason = ?3,
                          output_state = CASE WHEN ?4 IS NOT NULL AND output_state = 'pending'
                                              THEN ?4 ELSE output_state END,
                          key_up_host_ns = COALESCE(?5, key_up_host_ns),
                          key_up_sample = COALESCE(?6, key_up_sample),
                          fence_sample = COALESCE(?7, fence_sample),
                          revision = revision + 1, updated_at_ms = ?8 {}
         WHERE id = ?1 AND state = 'capturing'",
        if coverage {
            format!(", {COVERAGE_FALLBACK}")
        } else {
            String::new()
        }
    );
    let n = tx.execute(
        &sql,
        params![
            take.to_string(),
            state,
            reason,
            output,
            fence.map(|f| f.key_up_host_ns as i64),
            fence.map(|f| f.key_up_sample.0 as i64),
            fence.map(|f| f.fence_sample.0 as i64),
            at_ms,
        ],
    )?;
    expect_one(tx, n, take)
}

fn audio_closed(
    tx: &Transaction<'_>,
    take: TakeId,
    audio: AudioEnd,
    at_ms: i64,
) -> Result<(), StoreError> {
    let (state, samples, digest) = match audio {
        AudioEnd::Sealed { samples, sha256 } => ("sealed", Some(samples as i64), Some(sha256.0)),
        AudioEnd::Partial { samples } => ("partial", Some(samples as i64), None),
        AudioEnd::Gone => ("gone", None, None),
    };
    let coverage = if state == "gone" {
        String::new()
    } else {
        format!(", {COVERAGE_FALLBACK}")
    };
    let sql = format!(
        "UPDATE takes SET audio_state = ?2,
                          canonical_sample_count = COALESCE(?3, canonical_sample_count),
                          audio_sha256 = COALESCE(?4, audio_sha256),
                          state = CASE WHEN ?2 = 'sealed' AND state = 'pending' THEN 'complete'
                                       ELSE state END,
                          revision = revision + 1, updated_at_ms = ?5 {coverage}
         WHERE id = ?1 AND audio_state IN ('open', 'partial')"
    );
    let n = tx.execute(
        &sql,
        params![
            take.to_string(),
            state,
            samples,
            digest.as_ref().map(|d| &d[..]),
            at_ms
        ],
    )?;
    expect_one(tx, n, take)
}

#[derive(serde::Serialize)]
struct Versioned<'a, T: serde::Serialize> {
    v: u32,
    #[serde(flatten)]
    body: &'a T,
}

pub(crate) fn transcript_stored(tx: &Transaction<'_>, t: &NewTranscript) -> Result<(), StoreError> {
    let take = t.take.to_string();
    let raw_text = &t.transcript.text;
    let clean_text = t
        .clean
        .as_ref()
        .map_or(raw_text.as_str(), |c| c.text.as_str());
    let raw_json = serde_json::to_string(&Versioned {
        v: 1,
        body: &serde_json::json!({ "transcript": &t.transcript }),
    })?;
    let clean_json = serde_json::to_string(&Versioned {
        v: 1,
        body: &serde_json::json!({ "record": &t.clean }),
    })?;
    let n = tx.execute(
        "INSERT INTO transcript_versions(
             id, take_id, ordinal, purpose, parent_id, created_at_ms,
             settings_revision_id, rule_revision_id, resolved_settings_json,
             model_id, model_sha256, raw_text, raw_transcript_json, clean_text,
             clean_record_json, timing_json)
         SELECT ?1, t.id,
                (SELECT COALESCE(MAX(ordinal) + 1, 0) FROM transcript_versions WHERE take_id = t.id),
                ?2, ?3, ?4, t.settings_revision_id, t.rule_revision_id, t.resolved_settings_json,
                ?5, ?6, ?7, ?8, ?9, ?10, ?11
         FROM takes t WHERE t.id = ?12",
        params![
            t.id.to_string(),
            t.purpose.as_sql(),
            t.parent.map(|p| p.to_string()),
            t.created_at_ms,
            t.model.id.as_str(),
            &t.model.sha256.0[..],
            raw_text,
            raw_json,
            clean_text,
            clean_json,
            serde_json::to_string(&t.timing)?,
            take,
        ],
    )?;
    if n != 1 {
        return Err(StoreError::NotFound("take"));
    }
    // Derived search row, refreshed in the same transaction as its source (02b).
    tx.execute(
        "DELETE FROM history_search_rows WHERE take_id = ?1",
        [&take],
    )?;
    let terms = crate::usage::terms_text(tx, t.clean.as_ref(), &t.transcript.words)?;
    tx.execute(
        "INSERT INTO history_search_rows(take_id, raw_text, final_text, terms_text)
         VALUES (?1, ?2, ?3, ?4)",
        params![take, raw_text, clean_text, terms],
    )?;
    tx.execute(
        "UPDATE takes SET revision = revision + 1, updated_at_ms = ?2 WHERE id = ?1",
        params![take, t.created_at_ms],
    )?;
    Ok(())
}

fn delivery_recorded(tx: &Transaction<'_>, a: &NewAttempt) -> Result<(), StoreError> {
    let digest = sha256(a.payload.as_bytes());
    tx.execute(
        "INSERT INTO delivery_attempts(
             id, take_id, transcript_version_id, draft_id, draft_revision, created_at_ms,
             source, outcome, evidence, clipboard, target_bundle_id, target_display_name,
             route, input_source_id, payload, payload_sha256, reason, trace_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            a.id.to_string(),
            a.take.map(|t| t.to_string()),
            a.transcript_version.map(|v| v.to_string()),
            a.draft.map(|d| d.0.to_string()),
            a.draft.map(|d| d.1 as i64),
            a.created_at_ms,
            a.source.as_sql(),
            a.result.map(|r| r.outcome.as_sql()),
            a.result.map(|r| r.evidence.as_sql()),
            a.result.and_then(|r| r.clipboard).map(|c| c.as_sql()),
            a.target.bundle_id,
            a.target.display_name,
            a.route.map(|r| r.as_sql()),
            a.input_source_id,
            a.payload,
            &digest[..],
            a.reason,
            serde_json::to_string(&a.trace)?,
        ],
    )?;
    if a.result.is_some() {
        outcome_effects(tx, a.id, a.created_at_ms)?;
    }
    Ok(())
}

/// Propagate a settled attempt: the automatic (or recovery) attempt settles its
/// take's output; an inserted draft attempt marks the draft sent.
pub(crate) fn outcome_effects(
    tx: &Transaction<'_>,
    attempt: DeliveryAttemptId,
    at_ms: i64,
) -> Result<(), StoreError> {
    let (source, take, draft, outcome): (String, Option<String>, Option<String>, String) = tx
        .query_row(
            "SELECT source, take_id, draft_id, outcome FROM delivery_attempts WHERE id = ?1",
            [attempt.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    let source = AttemptSource::from_sql(&source)?;
    let outcome = DeliveryOutcome::from_sql(&outcome)?;
    if let (Some(take), AttemptSource::Automatic | AttemptSource::Recovery) = (&take, source) {
        // Only from `pending`: a draft saved first keeps `draft`, and nothing
        // settled is ever rewritten (Unconfirmed never becomes a draft).
        tx.execute(
            "UPDATE takes SET output_state = ?2, revision = revision + 1, updated_at_ms = ?3
             WHERE id = ?1 AND output_state = 'pending'",
            params![take, crate::delivery::output_state(outcome), at_ms],
        )?;
    }
    if let (Some(draft), DeliveryOutcome::Inserted) = (&draft, outcome) {
        tx.execute(
            "UPDATE drafts SET sent_at_ms = ?2 WHERE id = ?1",
            params![draft, at_ms],
        )?;
    }
    Ok(())
}

/// 02b: keep the current and four previous autosaved draft snapshots.
const DRAFT_SNAPSHOTS: i64 = 5;

pub(crate) fn draft_saved(tx: &Transaction<'_>, d: &NewDraftRevision) -> Result<i64, StoreError> {
    // Text expiry keeps the take row, so a foreign key alone would let a late autosave
    // recreate the purged draft. Check every source before writing any mixed-source text.
    let mut live_source =
        tx.prepare_cached("SELECT 1 FROM takes WHERE id = ?1 AND text_purged_at_ms IS NULL")?;
    for take in &d.sources {
        if !live_source.exists([take.to_string()])? {
            return Err(StoreError::Gone("draft source"));
        }
    }
    let draft = d.draft.to_string();
    let head: Option<i64> = tx
        .query_row(
            "SELECT head_revision FROM drafts WHERE id = ?1",
            [&draft],
            |r| r.get(0),
        )
        .optional()?;
    let revision = match head {
        Some(h) => {
            tx.execute(
                "UPDATE drafts SET head_revision = ?2, updated_at_ms = ?3 WHERE id = ?1",
                params![draft, h + 1, d.at_ms],
            )?;
            h + 1
        }
        None => {
            let dump: Option<String> = match (d.dump, d.sources.first()) {
                (Some(dump), _) => Some(dump.to_string()),
                (None, Some(take)) => tx
                    .query_row(
                        "SELECT dump_id FROM takes WHERE id = ?1",
                        [take.to_string()],
                        |r| r.get(0),
                    )
                    .optional()?,
                (None, None) => None,
            };
            tx.execute(
                "INSERT INTO drafts(id, dump_id, head_revision, created_at_ms, updated_at_ms,
                                    reason, target_bundle_id, target_display_name)
                 VALUES (?1, ?2, 1, ?3, ?3, ?4, ?5, ?6)",
                params![
                    draft,
                    dump,
                    d.at_ms,
                    d.reason,
                    d.target.bundle_id,
                    d.target.display_name
                ],
            )?;
            1
        }
    };
    let len16 = d.text.encode_utf16().count() as u32;
    let sel = d.selection_utf16.clone().unwrap_or(len16..len16);
    tx.execute(
        "INSERT INTO draft_revisions(draft_id, revision, created_at_ms, text, text_sha256,
                                     selection_start_utf16, selection_end_utf16)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            draft,
            revision,
            d.at_ms,
            d.text,
            &sha256(d.text.as_bytes())[..],
            sel.start,
            sel.end
        ],
    )?;
    for take in &d.sources {
        let take = take.to_string();
        tx.execute(
            "INSERT OR IGNORE INTO draft_sources(draft_id, take_id) VALUES (?1, ?2)",
            params![draft, take],
        )?;
        tx.execute(
            "UPDATE takes SET output_state = 'draft', revision = revision + 1, updated_at_ms = ?2
             WHERE id = ?1 AND output_state IN ('pending', 'failed')",
            params![take, d.at_ms],
        )?;
    }
    tx.execute(
        "DELETE FROM draft_revisions WHERE draft_id = ?1 AND revision <= ?2",
        params![draft, revision - DRAFT_SNAPSHOTS],
    )?;
    Ok(revision)
}
