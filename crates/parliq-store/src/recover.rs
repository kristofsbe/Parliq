//! Startup recovery of the SQLite side (02b §Recovery and retention, rule 1;
//! 06 §Verification and outcome).
//!
//! Runs once in `Store::open`, before the writer starts and before the agent
//! advertises Ready. It never grants automatic output. Spool reconciliation
//! (03) is the coordinator's next step: it gets the report, matches spools by
//! artifact ID and posts `AudioClosed` for each.
//!
//! Writes are asynchronous, so a missing row proves nothing: a lost `TakeClosed`,
//! transcript or attempt row looks the same as one never written. The only
//! durable no-post evidence is a settled output (`failed`/`draft`/`empty`/
//! `cancelled`, or a settled attempt). Every accepted take still `pending` on
//! output is therefore possible-post: `Unconfirmed` / `CrashUncertain`, with no
//! payload claimed.

use crate::StoreError;
use crate::codes::{AudioRowState, Code, TakeRowState};
use crate::writer::{COVERAGE_FALLBACK, bump_commit};
use parliq_core::{AudioArtifactId, DeliveryAttemptId, DumpId, TakeId, TranscriptVersionId};
use rusqlite::{Connection, TransactionBehavior, params};
use std::str::FromStr;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    /// Accepted takes whose output was unresolved. Offer them in History; never paste.
    pub takes: Vec<RecoveredTake>,
    /// Attempts that were recorded without a result and are now
    /// `Unconfirmed`/`CrashUncertain`.
    pub settled_attempts: Vec<DeliveryAttemptId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveredTake {
    pub take: TakeId,
    pub dump: DumpId,
    pub audio_artifact: AudioArtifactId,
    /// The capture state found on disk (before recovery moved `capturing` → `partial`).
    pub state_found: TakeRowState,
    pub audio_state: AudioRowState,
    /// The latest stored transcript version, if one survived.
    pub transcript: Option<TranscriptVersionId>,
}

const RECOVERY_REASON: &str = "recovered after restart";

pub(crate) fn recover(conn: &mut Connection, now_ms: i64) -> Result<RecoveryReport, StoreError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut report = RecoveryReport::default();

    // 1. Accepted takes whose output never settled (collected before step 2 settles
    //    their dangling attempts, so every one reaches spool reconciliation).
    {
        let mut stmt = tx.prepare(
            "SELECT t.id, t.dump_id, t.audio_artifact_id, t.state, t.audio_state,
                    (SELECT v.id FROM transcript_versions v WHERE v.take_id = t.id
                     ORDER BY v.ordinal DESC LIMIT 1)
             FROM takes t WHERE t.output_state = 'pending' ORDER BY t.accepted_at_ms, t.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?;
        for row in rows {
            let (take, dump, artifact, state, audio, version) = row?;
            report.takes.push(RecoveredTake {
                take: parse_id(&take, TakeId)?,
                dump: parse_id(&dump, DumpId)?,
                audio_artifact: parse_id(&artifact, AudioArtifactId)?,
                state_found: TakeRowState::from_sql(&state)?,
                audio_state: AudioRowState::from_sql(&audio)?,
                transcript: version
                    .as_deref()
                    .map(|v| parse_id(v, TranscriptVersionId))
                    .transpose()?,
            });
        }
    }
    // 2. An attempt recorded as intent but never settled: the post may have happened.
    {
        let mut stmt = tx.prepare(
            "UPDATE delivery_attempts SET outcome = 'unconfirmed', evidence = 'crash_uncertain'
             WHERE outcome IS NULL RETURNING id",
        )?;
        let ids = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for id in ids {
            report
                .settled_attempts
                .push(parse_id(&id?, DeliveryAttemptId)?);
        }
    }
    for id in &report.settled_attempts {
        crate::writer::outcome_effects(&tx, *id, now_ms)?;
    }

    // 3. Mark each one recovered: possible-post, never auto-delivered.
    for t in &report.takes {
        mark_recovered(&tx, t.take, t.transcript, now_ms)?;
    }

    if !report.takes.is_empty() || !report.settled_attempts.is_empty() {
        bump_commit(&tx)?;
        tracing::warn!(
            takes = report.takes.len(),
            attempts = report.settled_attempts.len(),
            "store recovery: unresolved output marked unconfirmed (crash_uncertain)"
        );
    }
    tx.commit()?;
    Ok(report)
}

/// Marks one unresolved accepted take recovered: capture never closed → `partial` with
/// whatever prefix the spool holds; coverage never written → `partial` + `unknown` (R2c),
/// never `full`; output `pending` → `unconfirmed` with a `recovery` attempt
/// (`crash_uncertain`; step 2 may already have settled a dangling attempt to `unconfirmed`).
/// Returns false if the take's output had settled otherwise.
pub(crate) fn mark_recovered(
    tx: &rusqlite::Transaction<'_>,
    take: TakeId,
    transcript: Option<TranscriptVersionId>,
    now_ms: i64,
) -> Result<bool, StoreError> {
    let take = take.to_string();
    let sql = format!(
        "UPDATE takes SET
             state = CASE state WHEN 'capturing' THEN 'partial' ELSE state END,
             capture_reason = CASE state WHEN 'capturing' THEN ?2 ELSE capture_reason END,
             output_state = 'unconfirmed', revision = revision + 1, updated_at_ms = ?3,
             {COVERAGE_FALLBACK}
         WHERE id = ?1 AND output_state IN ('pending', 'unconfirmed')"
    );
    if tx.execute(&sql, params![take, RECOVERY_REASON, now_ms])? == 0 {
        return Ok(false);
    }
    tx.execute(
        "INSERT OR IGNORE INTO delivery_attempts(
             id, take_id, transcript_version_id, created_at_ms, source, outcome, evidence,
             reason)
         VALUES (?1, ?2, ?3, ?4, 'recovery', 'unconfirmed', 'crash_uncertain', ?5)",
        params![
            DeliveryAttemptId::new().to_string(),
            take,
            transcript.map(|v| v.to_string()),
            now_ms,
            RECOVERY_REASON
        ],
    )?;
    Ok(true)
}

/// Parse a stored ULID into its core newtype (`parse_id(s, TakeId)`).
pub(crate) fn parse_id<T>(s: &str, wrap: fn(ulid::Ulid) -> T) -> Result<T, StoreError> {
    ulid::Ulid::from_str(s)
        .map(wrap)
        .map_err(|_| StoreError::BadCode {
            column: "id",
            value: s.to_owned(),
        })
}
