//! History mutations from Studio (02b §Studio IPC, §Recovery and retention): pin, delete,
//! a re-run's new version and a held-edit override. Each is one writer transaction that
//! checks the request receipt, compare-and-sets the take's revision, validates the source
//! again at commit, applies, records the receipt and bumps `commit_revision`.
//!
//! The caller (the agent's IPC thread) waits for the reply; the coordinator never posts
//! these, so nothing here is on the release path.

use crate::cmd::{NewDraftRevision, NewTranscript};
use crate::settings::{RECEIPT_WINDOW_MS, RequestReceipt};
use crate::{StoreError, StoreReader};
use parliq_core::{PatchId, Sha256, TakeId, TranscriptVersionId};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::sync::mpsc::SyncSender;

/// One History mutation. Post with [`crate::StoreHandle::edit_blocking`].
#[derive(Clone, Debug)]
pub enum HistoryEdit {
    /// 02b `SetPin`: pin or unpin a Take for the bench (09 `bench_pinned`).
    SetPin {
        take: TakeId,
        expected: u64,
        pinned: bool,
    },
    /// 02b `DeleteHistory`: explicit delete (rule 4), only if `impact` still matches what
    /// [`StoreReader::delete_impact`] computes at commit.
    Delete {
        take: TakeId,
        expected: u64,
        impact: Sha256,
    },
    /// 02b `Rerun`'s result: a new immutable version (never delivered). The take's
    /// revision was checked when the re-run was admitted; at commit the take must still
    /// exist. `resolved` replaces the copied take settings with the ones the re-run used.
    Rerun {
        version: Box<NewTranscript>,
        resolved: serde_json::Value,
    },
    /// 02b `ResolveHeld`: an explicit override of one held edit (07 §6.6, 13 §2.6),
    /// logged in `held_overrides`. With `result`, the rendered text is a new
    /// `held_override` version; with `draft`, it also opens a new draft.
    Held(Box<HeldEdit>),
}

/// What `held_overrides.action` records (02b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldEditAction {
    Copy,
    NewDraft,
    Dismiss,
}

impl HeldEditAction {
    fn as_sql(self) -> &'static str {
        match self {
            HeldEditAction::Copy => "copy",
            HeldEditAction::NewDraft => "new_draft",
            HeldEditAction::Dismiss => "dismiss",
        }
    }
}

#[derive(Clone, Debug)]
pub struct HeldEdit {
    pub take: TakeId,
    pub expected: u64,
    /// The version whose `CleanRecord` holds the patch.
    pub source: TranscriptVersionId,
    pub patch: PatchId,
    pub rule_id: String,
    pub held_by: serde_json::Value,
    pub action: HeldEditAction,
    pub result: Option<NewTranscript>,
    pub draft: Option<NewDraftRevision>,
    pub at_ms: i64,
}

impl HistoryEdit {
    pub fn take(&self) -> TakeId {
        match self {
            HistoryEdit::SetPin { take, .. } | HistoryEdit::Delete { take, .. } => *take,
            HistoryEdit::Rerun { version, .. } => version.take,
            HistoryEdit::Held(h) => h.take,
        }
    }

    pub(crate) fn kind(&self) -> &'static str {
        match self {
            HistoryEdit::SetPin { .. } => "pin_set",
            HistoryEdit::Delete { .. } => "take_deleted",
            HistoryEdit::Rerun { .. } => "rerun_stored",
            HistoryEdit::Held(_) => "held_resolved",
        }
    }
}

/// A committed (or replayed) mutation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edited {
    /// The take's revision after the change; `None` once deleted.
    pub take_revision: Option<u64>,
    pub commit_revision: u64,
    /// The new transcript version, when one was written.
    pub version: Option<TranscriptVersionId>,
    /// The same request ID and digest was applied before; nothing new was written.
    pub replayed: bool,
}

pub(crate) struct EditMsg {
    pub edit: HistoryEdit,
    pub receipt: Option<RequestReceipt>,
    pub reply: SyncSender<Result<Edited, StoreError>>,
}

/// 02b `DeleteImpact`: what deleting one take removes, and a digest of the resolved
/// dependency IDs the confirmation was shown for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeleteImpact {
    pub take: TakeId,
    pub take_revision: u64,
    pub drafts: u32,
    pub takes: u32,
    pub bench_runs: u32,
    pub digest: Sha256,
}

/// Computes [`DeleteImpact`] on any connection (the reader for `PreviewDelete`, the
/// writer's transaction at commit). `None` when the take doesn't exist.
fn impact(conn: &Connection, take: TakeId) -> Result<Option<DeleteImpact>, StoreError> {
    let id = take.to_string();
    let rev: Option<i64> = conn
        .query_row("SELECT revision FROM takes WHERE id = ?1", [&id], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(rev) = rev else { return Ok(None) };
    let list = |sql: &str| -> Result<Vec<String>, StoreError> {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([&id], |r| r.get::<_, String>(0))?;
        let mut v: Vec<String> = rows.collect::<Result<_, _>>()?;
        v.sort();
        Ok(v)
    };
    let drafts = list("SELECT draft_id FROM draft_sources WHERE take_id = ?1")?;
    let runs = list(
        "SELECT r.run_id FROM bench_runs r
         JOIN bench_corpus_snapshot_items i ON i.snapshot_id = r.snapshot_id
         WHERE i.take_id = ?1
         UNION
         SELECT a.run_id FROM bench_attempts a
         JOIN bench_take_results x ON x.attempt_id = a.attempt_id
         WHERE x.take_id = ?1",
    )?;
    let mut ids = format!("take:{id}@{rev}\n");
    for d in &drafts {
        ids.push_str(&format!("draft:{d}\n"));
    }
    for r in &runs {
        ids.push_str(&format!("bench_run:{r}\n"));
    }
    Ok(Some(DeleteImpact {
        take,
        take_revision: rev as u64,
        drafts: drafts.len() as u32,
        takes: 1,
        bench_runs: runs.len() as u32,
        digest: Sha256(crate::sha256(ids.as_bytes())),
    }))
}

impl StoreReader {
    /// 02b `PreviewDelete` for one take. `None` when it doesn't exist.
    pub fn delete_impact(&self, take: TakeId) -> Result<Option<DeleteImpact>, StoreError> {
        impact(self.conn(), take)
    }
}

/// The writer side: one immediate transaction. The lease table is locked only for a
/// delete (rule 2: revoke under the same lock retention decides with).
pub(crate) fn apply(
    conn: &mut Connection,
    leases: &crate::AudioLeases,
    msg: &EditMsg,
    now_ms: i64,
) -> Result<Edited, StoreError> {
    let table = matches!(msg.edit, HistoryEdit::Delete { .. }).then(|| leases.lock());
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if let Some(prior) = replayed(&tx, msg.receipt.as_ref(), now_ms)? {
        return Ok(prior);
    }
    let take = msg.edit.take();
    let id = take.to_string();
    let current: Option<i64> = tx
        .query_row("SELECT revision FROM takes WHERE id = ?1", [&id], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(current) = current else {
        // Delete or expiry won (02b): a missing row is gone, tombstoned or not.
        return Err(StoreError::Gone("take"));
    };
    let check = |expected: u64| {
        if current as u64 == expected {
            Ok(())
        } else {
            Err(StoreError::Conflict {
                current: current as u64,
            })
        }
    };
    let mut version = None;
    match &msg.edit {
        HistoryEdit::SetPin {
            expected, pinned, ..
        } => {
            check(*expected)?;
            tx.execute(
                "UPDATE takes SET pinned_at_ms = CASE WHEN ?2 THEN COALESCE(pinned_at_ms, ?3)
                                                      ELSE NULL END,
                                  revision = revision + 1, updated_at_ms = ?3
                 WHERE id = ?1",
                params![id, pinned, now_ms],
            )?;
        }
        HistoryEdit::Delete {
            expected,
            impact: i,
            ..
        } => {
            check(*expected)?;
            let now = impact(&tx, take)?.ok_or(StoreError::Gone("take"))?;
            if now.digest != *i {
                // The confirmation was shown for other dependents: preview again.
                return Err(StoreError::Conflict {
                    current: current as u64,
                });
            }
            let mut table = table.ok_or_else(|| StoreError::Inconsistent("lease lock".into()))?;
            crate::retention::delete_take(&tx, &mut table, take, now_ms)?;
            record(&tx, msg.receipt.as_ref(), None, None, now_ms)?;
            let commit_revision = crate::writer::bump_commit(&tx)?;
            tx.commit()?;
            drop(table);
            return Ok(Edited {
                take_revision: None,
                commit_revision,
                version: None,
                replayed: false,
            });
        }
        HistoryEdit::Rerun {
            version: v,
            resolved,
        } => {
            crate::writer::transcript_stored(&tx, v)?;
            tx.execute(
                "UPDATE transcript_versions SET resolved_settings_json = ?2 WHERE id = ?1",
                params![v.id.to_string(), serde_json::to_string(resolved)?],
            )?;
            version = Some(v.id);
        }
        HistoryEdit::Held(h) => {
            check(h.expected)?;
            let source_ok: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM transcript_versions WHERE id = ?1 AND take_id = ?2)",
                params![h.source.to_string(), id],
                |r| r.get(0),
            )?;
            if !source_ok {
                return Err(StoreError::Gone("transcript version"));
            }
            if let Some(v) = &h.result {
                crate::writer::transcript_stored(&tx, v)?;
                version = Some(v.id);
            }
            let draft = match &h.draft {
                Some(d) => {
                    let rev = crate::writer::draft_saved(&tx, d)?;
                    Some((d.draft, rev))
                }
                None => None,
            };
            tx.execute(
                "INSERT INTO held_overrides(take_id, transcript_version_id, result_version_id,
                     draft_id, draft_revision, patch_id, rule_id, held_by_json, action,
                     created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    id,
                    h.source.to_string(),
                    version.map(|v| v.to_string()),
                    draft.map(|(d, _)| d.to_string()),
                    draft.map(|(_, rev)| rev),
                    i64::from(h.patch.0),
                    h.rule_id,
                    serde_json::to_string(&h.held_by)?,
                    h.action.as_sql(),
                    h.at_ms,
                ],
            )?;
            if version.is_none() {
                // A dismissal changes no version but is still a take mutation.
                tx.execute(
                    "UPDATE takes SET revision = revision + 1, updated_at_ms = ?2 WHERE id = ?1",
                    params![id, now_ms],
                )?;
            }
        }
    }
    let rev: i64 = tx.query_row("SELECT revision FROM takes WHERE id = ?1", [&id], |r| {
        r.get(0)
    })?;
    let take_revision = Some(rev as u64);
    record(&tx, msg.receipt.as_ref(), version, take_revision, now_ms)?;
    let commit_revision = crate::writer::bump_commit(&tx)?;
    tx.commit()?;
    Ok(Edited {
        take_revision,
        commit_revision,
        version,
        replayed: false,
    })
}

/// A receipt for this request ID already exists: the same digest replays its result, a
/// different one is `DuplicateId` (02b).
fn replayed(
    tx: &Transaction<'_>,
    receipt: Option<&RequestReceipt>,
    now_ms: i64,
) -> Result<Option<Edited>, StoreError> {
    tx.execute(
        "DELETE FROM operation_receipts WHERE created_at_ms < ?1",
        [now_ms - RECEIPT_WINDOW_MS],
    )?;
    let Some(r) = receipt else { return Ok(None) };
    let prior: Option<(Vec<u8>, Option<String>, Option<i64>)> = tx
        .query_row(
            "SELECT payload_sha256, result_id, result_revision FROM operation_receipts
             WHERE request_id = ?1",
            [&r.request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((digest, result, rev)) = prior else {
        return Ok(None);
    };
    if digest != r.digest {
        return Err(StoreError::DuplicateId);
    }
    let commit: i64 = tx.query_row("SELECT commit_revision FROM store_state", [], |r| r.get(0))?;
    Ok(Some(Edited {
        take_revision: rev.map(|r| r as u64),
        commit_revision: commit as u64,
        version: result
            .as_deref()
            .map(|v| crate::recover::parse_id(v, TranscriptVersionId))
            .transpose()?,
        replayed: true,
    }))
}

fn record(
    tx: &Transaction<'_>,
    receipt: Option<&RequestReceipt>,
    version: Option<TranscriptVersionId>,
    take_revision: Option<u64>,
    now_ms: i64,
) -> Result<(), StoreError> {
    if let Some(r) = receipt {
        tx.execute(
            "INSERT INTO operation_receipts(request_id, payload_sha256, status_code, result_id,
                                            result_revision, created_at_ms)
             VALUES (?1, ?2, 'ok', ?3, ?4, ?5)",
            params![
                r.request_id,
                &r.digest[..],
                version.map(|v| v.to_string()),
                take_revision.map(|v| v as i64),
                now_ms
            ],
        )?;
    }
    Ok(())
}

/// What a re-run or a held-edit apply needs from one stored version: the exact raw
/// `Transcript`, its `CleanRecord`, and the settings it was resolved with.
#[derive(Clone, Debug)]
pub struct VersionInputs {
    pub take: TakeId,
    pub take_revision: u64,
    pub version: TranscriptVersionId,
    pub transcript: parliq_core::Transcript,
    pub record: Option<parliq_core::CleanRecord>,
    /// The version's `resolved_settings_json` (02b `ResolvedTakeSettings`).
    pub resolved: serde_json::Value,
    pub model: crate::ModelRef,
    pub target_bundle: Option<String>,
}

impl StoreReader {
    /// The inputs of `version` (the latest of `take` when `None`); at least one of the two
    /// is given. `None` when the take or version doesn't exist, or its text was purged.
    pub fn version_inputs(
        &self,
        take: Option<TakeId>,
        version: Option<TranscriptVersionId>,
    ) -> Result<Option<VersionInputs>, StoreError> {
        if take.is_none() && version.is_none() {
            return Ok(None);
        }
        type Row = (
            (String, String, String, String, String),
            (Vec<u8>, i64, Option<String>, String),
        );
        let row: Option<Row> = self
            .conn()
            .query_row(
                "SELECT v.id, v.raw_transcript_json, v.clean_record_json, v.resolved_settings_json,
                        v.model_id, v.model_sha256, t.revision, d.target_bundle_id, t.id
                 FROM transcript_versions v
                 JOIN takes t ON t.id = v.take_id
                 JOIN dumps d ON d.id = t.dump_id
                 WHERE (?1 IS NULL OR v.take_id = ?1) AND t.text_purged_at_ms IS NULL
                   AND (?2 IS NULL OR v.id = ?2)
                 ORDER BY v.ordinal DESC LIMIT 1",
                params![take.map(|t| t.to_string()), version.map(|v| v.to_string())],
                |r| {
                    Ok((
                        (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?),
                        (r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?),
                    ))
                },
            )
            .optional()?;
        let Some(((id, raw, clean, resolved, model), (sha, rev, bundle, take_id))) = row else {
            return Ok(None);
        };
        let take = crate::recover::parse_id(&take_id, TakeId)?;
        let raw: serde_json::Value = serde_json::from_str(&raw)?;
        let clean: serde_json::Value = serde_json::from_str(&clean)?;
        let record = match clean.get("record") {
            Some(serde_json::Value::Null) | None => None,
            Some(r) => Some(serde_json::from_value(r.clone())?),
        };
        let sha = <[u8; 32]>::try_from(sha.as_slice())
            .map_err(|_| StoreError::Inconsistent("model digest".into()))?;
        Ok(Some(VersionInputs {
            take,
            take_revision: rev as u64,
            version: crate::recover::parse_id(&id, TranscriptVersionId)?,
            transcript: serde_json::from_value(raw["transcript"].clone())?,
            record,
            resolved: serde_json::from_str(&resolved)?,
            model: crate::ModelRef {
                id: parliq_core::ModelId::new(&model)
                    .map_err(|_| StoreError::Inconsistent(format!("model id {model:?}")))?,
                sha256: Sha256(sha),
            },
            target_bundle: bundle,
        }))
    }
}
