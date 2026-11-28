//! History reads for Studio (13 §3.3.2, 02b): the take list with search and badges, and
//! one take's detail (transcript versions, cleanup record, delivery attempts, audio).
//!
//! Studio opens its own read-only connection ([`StoreReader::open_read_only`]); it never
//! writes. Mutations (re-run, pin, delete, apply held) are agent IPC requests (02b).

use crate::codes::{AttemptSource, Code, OutputRowState, TakeRowState};
use crate::delivery::{ClipboardDisposition, DeliveryEvidence, DeliveryOutcome, PasteRoute};
use crate::read::StoreReader;
use crate::recover::parse_id;
use crate::{DB_FILE, StoreError, TranscriptPurpose, schema};
pub use parliq_core::history::{
    AttemptDetail, AudioInfo, CleanData, HistoryBadge, HistoryCursor, HistoryFilter, HistoryRow,
    TakeDetail, VersionDetail,
};
use parliq_core::{
    AudioArtifactId, CleanRecord, DeliveryAttemptId, DumpId, Sha256, TakeId, TranscriptVersionId,
};
use rusqlite::{OptionalExtension, ToSql, params_from_iter};
use std::path::Path;

/// Canonical sample rate (02 · Core types): 16 kHz mono.
const SAMPLES_PER_MS: u64 = 16;

/// The latest version's held-back count, `0` without a record.
const HELD_SQL: &str = "COALESCE(json_array_length(v.clean_record_json, '$.record.held_back'), 0)";

const ROW_SELECT: &str = "
SELECT t.id, t.dump_id, t.revision, t.accepted_at_ms, d.target_display_name, d.target_bundle_id,
       COALESCE(v.kept_text, v.clean_text, ''), t.canonical_sample_count, t.state, t.output_state,
       {held}, (t.start_coverage IS 'partial' OR t.onset_clip_suspected = 1),
       t.pinned_at_ms IS NOT NULL,
       EXISTS (SELECT 1 FROM transcript_versions k WHERE k.take_id = t.id
               AND (k.purpose = 'kept' OR k.kept_text IS NOT NULL)),
       t.text_purged_at_ms IS NOT NULL,
       (SELECT count(*) FROM takes s WHERE s.dump_id = t.dump_id)
FROM takes t
JOIN dumps d ON d.id = t.dump_id
LEFT JOIN transcript_versions v ON v.take_id = t.id AND v.ordinal =
     (SELECT MAX(ordinal) FROM transcript_versions WHERE take_id = t.id)";

/// An FTS5 query: every word as a quoted prefix term, ANDed. Quotes inside a word are
/// doubled, so user text never reaches FTS5 syntax.
fn fts_query(words: &[String]) -> Option<String> {
    let terms: Vec<String> = words
        .iter()
        .filter(|w| !w.trim().is_empty())
        .map(|w| format!("\"{}\"*", w.trim().replace('"', "\"\"")))
        .collect();
    // Raw and final text only: `terms_text` holds term ids for USED, not words.
    (!terms.is_empty()).then(|| format!("{{raw_text final_text}} : ({})", terms.join(" AND ")))
}

fn badge_sql(b: HistoryBadge) -> String {
    match b {
        HistoryBadge::Held => format!("{HELD_SQL} > 0"),
        HistoryBadge::Draft => "t.output_state = 'draft'".into(),
        HistoryBadge::Pinned => "t.pinned_at_ms IS NOT NULL".into(),
        HistoryBadge::Edited => {
            "EXISTS (SELECT 1 FROM transcript_versions k WHERE k.take_id = t.id \
             AND (k.purpose = 'kept' OR k.kept_text IS NOT NULL))"
                .into()
        }
        HistoryBadge::Cancelled => "(t.state = 'cancelled' OR t.output_state = 'cancelled')".into(),
        HistoryBadge::Unconfirmed => "t.output_state = 'unconfirmed'".into(),
        HistoryBadge::Partial => {
            "(t.start_coverage IS 'partial' OR t.onset_clip_suspected = 1)".into()
        }
    }
}

fn opt_sha(b: Option<Vec<u8>>) -> Option<Sha256> {
    b.and_then(|v| <[u8; 32]>::try_from(v.as_slice()).ok())
        .map(Sha256)
}

fn clean_data(json: &str) -> CleanData {
    #[derive(serde::Deserialize)]
    struct Stored {
        record: Option<serde_json::Value>,
    }
    match serde_json::from_str::<Stored>(json) {
        Ok(Stored { record: None }) => CleanData::Absent,
        Ok(Stored { record: Some(v) }) => match serde_json::from_value::<CleanRecord>(v) {
            Ok(r) => CleanData::Record(Box::new(r)),
            Err(e) => CleanData::Unreadable(e.to_string()),
        },
        Err(e) => CleanData::Unreadable(e.to_string()),
    }
}

impl StoreReader {
    /// Studio's connection: read-only and `query_only` on `dir/parliq.db`, which the agent
    /// created and migrated. Refuses a missing, foreign or differently versioned database
    /// instead of guessing at its shape.
    pub fn open_read_only(dir: &Path) -> Result<Self, StoreError> {
        let db = dir.join(DB_FILE);
        if !db.is_file() {
            return Err(StoreError::NotFound("History database"));
        }
        let reader = StoreReader::open(&db)?;
        let (app_id, version): (i32, i64) = reader.conn().query_row(
            "SELECT (SELECT application_id FROM pragma_application_id),
                    (SELECT user_version FROM pragma_user_version)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if app_id != schema::APPLICATION_ID {
            return Err(StoreError::Foreign(app_id));
        }
        if version <= 0 {
            return Err(StoreError::Inconsistent(format!(
                "invalid user_version {version}"
            )));
        }
        if version > schema::SCHEMA_VERSION {
            return Err(StoreError::Newer(version, schema::SCHEMA_VERSION));
        }
        if version < schema::SCHEMA_VERSION {
            return Err(StoreError::Older(version, schema::SCHEMA_VERSION));
        }
        Ok(reader)
    }

    /// History rows, newest first, at most `limit`, older than `after` when given.
    pub fn history(
        &self,
        filter: &HistoryFilter,
        after: Option<HistoryCursor>,
        limit: u32,
    ) -> Result<Vec<HistoryRow>, StoreError> {
        let mut sql = ROW_SELECT.replace("{held}", HELD_SQL);
        let mut args: Vec<Box<dyn ToSql>> = Vec::new();
        let mut wheres: Vec<String> = Vec::new();
        if let Some(q) = fts_query(&filter.text) {
            wheres.push(
                "t.id IN (SELECT r.take_id FROM history_search_rows r
                          JOIN history_search ON history_search.rowid = r.id
                          WHERE history_search MATCH ?)"
                    .into(),
            );
            args.push(Box::new(q));
        }
        if let Some(app) = filter.app.as_deref().filter(|a| !a.is_empty()) {
            wheres.push(
                "(instr(lower(COALESCE(d.target_display_name, '')), lower(?)) > 0
                  OR instr(lower(COALESCE(d.target_bundle_id, '')), lower(?)) > 0)"
                    .into(),
            );
            args.push(Box::new(app.to_owned()));
            args.push(Box::new(app.to_owned()));
        }
        for b in &filter.badges {
            wheres.push(badge_sql(*b));
        }
        if let Some(c) = after {
            wheres.push("(t.accepted_at_ms < ? OR (t.accepted_at_ms = ? AND t.id < ?))".into());
            args.push(Box::new(c.accepted_at_ms));
            args.push(Box::new(c.accepted_at_ms));
            args.push(Box::new(c.take.to_string()));
        }
        if !wheres.is_empty() {
            sql.push_str("\nWHERE ");
            sql.push_str(&wheres.join("\n  AND "));
        }
        sql.push_str("\nORDER BY t.accepted_at_ms DESC, t.id DESC LIMIT ?");
        args.push(Box::new(i64::from(limit)));

        let mut stmt = self.conn().prepare(&sql)?;
        type Raw = (
            (String, String, i64, i64, Option<String>, Option<String>),
            (String, Option<i64>, String, String, i64, bool),
            (bool, bool, bool, i64),
        );
        let rows = stmt.query_map(params_from_iter(args.iter().map(|a| a.as_ref())), |r| {
            Ok((
                (
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ),
                (
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                ),
                (r.get(12)?, r.get(13)?, r.get(14)?, r.get(15)?),
            ))
        })?;
        rows.map(|row| {
            let raw: Raw = row?;
            let ((id, dump, rev, at, name, bundle), (text, samples, state, output, held, start)) =
                (raw.0, raw.1);
            let (pinned, edited, purged, dump_takes) = raw.2;
            Ok(HistoryRow {
                take: parse_id(&id, TakeId)?,
                dump: parse_id(&dump, DumpId)?,
                revision: rev as u64,
                accepted_at_ms: at,
                app_name: name,
                app_bundle_id: bundle,
                final_text: if purged { String::new() } else { text },
                duration_ms: samples.map(|s| s as u64 / SAMPLES_PER_MS),
                state: TakeRowState::from_sql(&state)?,
                output: OutputRowState::from_sql(&output)?,
                held: held.max(0) as u32,
                start_marked: start,
                pinned,
                edited,
                text_purged: purged,
                dump_takes: dump_takes.max(0) as u32,
            })
        })
        .collect()
    }

    /// Everything the detail pane shows for one take, or `None` if it's gone.
    pub fn take_detail(&self, take: TakeId) -> Result<Option<TakeDetail>, StoreError> {
        let Some(summary) = self.take(take)? else {
            return Ok(None);
        };
        type Head = (
            (i64, Option<String>, Option<String>, String),
            (Option<i64>, Option<Vec<u8>>, Option<i64>, Option<i64>),
            (Option<String>, Option<Vec<u8>>, i64, i64, String),
            (bool, bool),
        );
        let head: Option<Head> = self
            .conn()
            .query_row(
                "SELECT t.accepted_at_ms, d.target_display_name, d.target_bundle_id,
                        t.audio_artifact_id, t.canonical_sample_count, t.audio_sha256,
                        t.key_up_sample, t.fence_sample, t.model_id, t.model_sha256,
                        t.settings_revision_id, t.rule_revision_id, t.timing_json,
                        t.pinned_at_ms IS NOT NULL, t.text_purged_at_ms IS NOT NULL
                 FROM takes t JOIN dumps d ON d.id = t.dump_id WHERE t.id = ?1",
                [take.to_string()],
                |r| {
                    Ok((
                        (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?),
                        (r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?),
                        (r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?, r.get(12)?),
                        (r.get(13)?, r.get(14)?),
                    ))
                },
            )
            .optional()?;
        let Some(((at, name, bundle, artifact), audio, (model, model_sha, srev, rrev, timing), f)) =
            head
        else {
            return Ok(None);
        };
        let (samples, audio_sha, key_up, fence) = audio;
        let (pinned, text_purged) = f;
        let model = match (model, opt_sha(model_sha)) {
            (Some(m), Some(s)) => Some((m, s)),
            _ => None,
        };
        Ok(Some(TakeDetail {
            audio: AudioInfo {
                artifact: parse_id(&artifact, AudioArtifactId)?,
                state: summary.audio,
                samples: samples.map(|s| s as u64),
                sha256: opt_sha(audio_sha),
            },
            summary,
            accepted_at_ms: at,
            app_name: name,
            app_bundle_id: bundle,
            key_up_sample: key_up.map(|s| s as u64),
            fence_sample: fence.map(|s| s as u64),
            model,
            settings_revision: srev as u64,
            rule_revision: rrev as u64,
            timing: serde_json::from_str(&timing)?,
            pinned,
            text_purged,
            versions: self.versions(take, text_purged)?,
            attempts: self.attempts(take)?,
        }))
    }

    fn versions(&self, take: TakeId, purged: bool) -> Result<Vec<VersionDetail>, StoreError> {
        let mut stmt = self.conn().prepare(
            "SELECT id, ordinal, purpose, parent_id, created_at_ms, model_id, model_sha256,
                    rule_revision_id, raw_text, clean_text, kept_text, clean_record_json,
                    timing_json
             FROM transcript_versions WHERE take_id = ?1 ORDER BY ordinal",
        )?;
        type Raw = (
            (String, i64, String, Option<String>, i64, String, Vec<u8>),
            (i64, String, String, Option<String>, String, String),
        );
        let rows = stmt.query_map([take.to_string()], |r| {
            Ok((
                (
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ),
                (
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                ),
            ))
        })?;
        rows.map(|row| {
            let raw: Raw = row?;
            let ((id, ord, purpose, parent, at, model, sha), (rrev, raw, clean, kept, json, tj)) =
                (raw.0, raw.1);
            // Text purge (02b retention) clears the text; never show stale copies.
            let text = |s: String| if purged { String::new() } else { s };
            Ok(VersionDetail {
                id: parse_id(&id, TranscriptVersionId)?,
                ordinal: ord as u64,
                purpose: TranscriptPurpose::from_sql(&purpose)?,
                parent: parent
                    .as_deref()
                    .map(|p| parse_id(p, TranscriptVersionId))
                    .transpose()?,
                created_at_ms: at,
                model_id: model,
                model_sha256: opt_sha(Some(sha)).unwrap_or(Sha256([0; 32])),
                rule_revision: rrev as u64,
                raw_text: text(raw),
                clean_text: text(clean),
                kept_text: kept.map(text),
                clean: if purged {
                    CleanData::Absent
                } else {
                    clean_data(&json)
                },
                timing: serde_json::from_str(&tj)?,
            })
        })
        .collect()
    }

    fn attempts(&self, take: TakeId) -> Result<Vec<AttemptDetail>, StoreError> {
        let mut stmt = self.conn().prepare(
            "SELECT id, created_at_ms, source, transcript_version_id, outcome, evidence,
                    clipboard, route, target_display_name, reason, length(CAST(payload AS BLOB))
             FROM delivery_attempts WHERE take_id = ?1 ORDER BY created_at_ms, id",
        )?;
        type Raw = (
            (
                String,
                i64,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
            ),
            (
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
                Option<i64>,
            ),
        );
        let rows = stmt.query_map([take.to_string()], |r| {
            Ok((
                (
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ),
                (r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?),
            ))
        })?;
        rows.map(|row| {
            let raw: Raw = row?;
            let ((id, at, source, version, outcome, evidence), (clip, route, target, reason, n)) =
                (raw.0, raw.1);
            Ok(AttemptDetail {
                id: parse_id(&id, DeliveryAttemptId)?,
                created_at_ms: at,
                source: AttemptSource::from_sql(&source)?,
                version: version
                    .as_deref()
                    .map(|v| parse_id(v, TranscriptVersionId))
                    .transpose()?,
                outcome: outcome
                    .as_deref()
                    .map(DeliveryOutcome::from_sql)
                    .transpose()?,
                evidence: evidence
                    .as_deref()
                    .map(DeliveryEvidence::from_sql)
                    .transpose()?,
                clipboard: clip
                    .as_deref()
                    .map(ClipboardDisposition::from_sql)
                    .transpose()?,
                route: route.as_deref().map(PasteRoute::from_sql).transpose()?,
                target_name: target,
                reason,
                payload_bytes: n.map(|n| n as u64),
            })
        })
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 13 §3.3.2 search: user text never reaches FTS5 syntax (quotes, operators,
    // column filters) and every word is a prefix term.
    #[test]
    fn fts_query_quotes_every_word() {
        let cases: &[(&[&str], Option<&str>)] = &[
            (&[], None),
            (&["  "], None),
            (&["omarchy"], Some("{raw_text final_text} : (\"omarchy\"*)")),
            (
                &["oh", "marky"],
                Some("{raw_text final_text} : (\"oh\"* AND \"marky\"*)"),
            ),
            (&["a\"b"], Some("{raw_text final_text} : (\"a\"\"b\"*)")),
            (
                &["NOT", "raw_text:x"],
                Some("{raw_text final_text} : (\"NOT\"* AND \"raw_text:x\"*)"),
            ),
        ];
        for (words, want) in cases {
            let words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
            assert_eq!(fts_query(&words).as_deref(), *want, "{words:?}");
        }
    }
}
