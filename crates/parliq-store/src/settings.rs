//! Settings revisions (02b §Settings and precedence): read the current snapshot, and
//! the writer's compare-and-set that inserts the next immutable revision.

use crate::StoreError;
use parliq_core::SettingsRevision;
use parliq_core::settings::{SETTINGS_FORMAT_VERSION, SettingsV1};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::sync::mpsc::SyncSender;

/// 02b: request IDs are remembered (and old ones refused) for 7 days.
pub const RECEIPT_WINDOW_MS: i64 = 7 * 24 * 3600 * 1000;

/// The current settings pointer and its record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentSettings {
    pub revision: SettingsRevision,
    pub rules_revision: u64,
    pub commit_revision: u64,
    pub settings: SettingsV1,
}

/// An IPC request's idempotency key (02b: request ID + canonical request digest).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestReceipt {
    pub request_id: String,
    pub digest: [u8; 32],
}

impl RequestReceipt {
    /// `canonical` is the request's canonical encoding (the typed request re-serialized).
    pub fn new(request_id: impl Into<String>, canonical: &[u8]) -> Self {
        Self {
            request_id: request_id.into(),
            digest: crate::sha256(canonical),
        }
    }
}

/// What a successful save returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsSaved {
    pub revision: SettingsRevision,
    pub commit_revision: u64,
    /// The same request ID and digest was already applied; nothing new was written.
    pub replayed: bool,
}

pub(crate) struct SaveSettings {
    pub expected: SettingsRevision,
    pub settings: Box<SettingsV1>,
    pub receipt: Option<RequestReceipt>,
    pub reply: SyncSender<Result<SettingsSaved, StoreError>>,
}

pub(crate) fn current(conn: &Connection) -> Result<CurrentSettings, StoreError> {
    let (rev, rules, commit, format, json): (i64, i64, i64, i64, String) = conn.query_row(
        "SELECT s.current_settings_id, s.current_rules_id, s.commit_revision,
                r.format_version, r.settings_json
         FROM store_state s JOIN settings_revisions r ON r.id = s.current_settings_id",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    if format != i64::from(SETTINGS_FORMAT_VERSION) {
        return Err(StoreError::Inconsistent(format!(
            "settings revision {rev} has format {format}"
        )));
    }
    let settings: SettingsV1 = serde_json::from_str(&json)?;
    Ok(CurrentSettings {
        revision: revision(rev)?,
        rules_revision: rules as u64,
        commit_revision: commit as u64,
        settings,
    })
}

fn revision(v: i64) -> Result<SettingsRevision, StoreError> {
    SettingsRevision::new(v as u64)
        .map_err(|_| StoreError::Inconsistent(format!("settings revision {v}")))
}

/// Compare-and-set on the current revision; inserts the next revision and moves the
/// pointer in `tx`. The caller bumps `commit_revision` and commits.
pub(crate) fn save(
    tx: &Transaction<'_>,
    expected: SettingsRevision,
    settings: &SettingsV1,
    receipt: Option<&RequestReceipt>,
    now_ms: i64,
) -> Result<Saved, StoreError> {
    if let Some(rev) = prior_receipt(tx, receipt, now_ms)? {
        return Ok(Saved::Replayed(revision(rev)?));
    }
    settings
        .validate()
        .map_err(|e| StoreError::Invalid(e.to_string()))?;
    let current: i64 = tx.query_row(
        "SELECT current_settings_id FROM store_state WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    if current as u64 != expected.get() {
        return Err(StoreError::Conflict {
            current: current as u64,
        });
    }
    let next: i64 = tx.query_row(
        "SELECT COALESCE(MAX(id), 0) + 1 FROM settings_revisions",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO settings_revisions(id, created_at_ms, format_version, settings_json)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            next,
            now_ms,
            SETTINGS_FORMAT_VERSION,
            serde_json::to_string(settings)?
        ],
    )?;
    tx.execute(
        "UPDATE store_state SET current_settings_id = ?1 WHERE singleton = 1",
        [next],
    )?;
    record_receipt(tx, receipt, next, now_ms)?;
    Ok(Saved::New(revision(next)?))
}

/// Forgets receipts older than the window, then returns the result revision of an
/// earlier request with the same ID and digest. The same ID with another digest is
/// `DuplicateId` (02b).
pub(crate) fn prior_receipt(
    tx: &Transaction<'_>,
    receipt: Option<&RequestReceipt>,
    now_ms: i64,
) -> Result<Option<i64>, StoreError> {
    tx.execute(
        "DELETE FROM operation_receipts WHERE created_at_ms < ?1",
        [now_ms - RECEIPT_WINDOW_MS],
    )?;
    let Some(r) = receipt else {
        return Ok(None);
    };
    let prior: Option<(Vec<u8>, Option<i64>)> = tx
        .query_row(
            "SELECT payload_sha256, result_revision FROM operation_receipts
             WHERE request_id = ?1",
            [&r.request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((digest, rev)) = prior else {
        return Ok(None);
    };
    if digest != r.digest {
        return Err(StoreError::DuplicateId);
    }
    rev.map(Some)
        .ok_or_else(|| StoreError::Inconsistent("receipt without revision".into()))
}

pub(crate) fn record_receipt(
    tx: &Transaction<'_>,
    receipt: Option<&RequestReceipt>,
    result_revision: i64,
    now_ms: i64,
) -> Result<(), StoreError> {
    if let Some(r) = receipt {
        tx.execute(
            "INSERT INTO operation_receipts(request_id, payload_sha256, status_code, result_id,
                                            result_revision, created_at_ms)
             VALUES (?1, ?2, 'ok', NULL, ?3, ?4)",
            params![r.request_id, &r.digest[..], result_revision, now_ms],
        )?;
    }
    Ok(())
}

/// What [`save`] did.
pub(crate) enum Saved {
    New(SettingsRevision),
    /// The same request was applied before; nothing was written.
    Replayed(SettingsRevision),
}
