//! Read-only queries on their own connection (02b: `query_only`, short reads).

use crate::codes::{AudioRowState, Code, OutputRowState, TakeRowState};
use crate::recover::parse_id;
use crate::retention::{PurgeKey, PurgeKind};
use crate::{StoreError, schema};
pub use parliq_core::history::TakeSummary;
use parliq_core::{
    AudioArtifactId, CaptureStart, CoverageCause, DraftId, DumpId, OnsetEvidence, Sha256,
    StartCoverage, TakeId, TranscriptVersionId,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

/// One read-only connection. `Send`, not `Sync`: one per reading thread.
pub struct StoreReader {
    conn: Connection,
}

/// What Paste Last (⌃⌥V) would deliver (06 §Continue, revise and re-deliver).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteLast {
    /// The exact persisted bytes; deliver them unchanged.
    pub text: String,
    pub sha256: Sha256,
    pub source: PasteLastSource,
    /// The take's own output was `Unconfirmed` (for a draft: a source take's, e.g. a
    /// recovered crash-uncertain take): posting again may duplicate text.
    pub may_duplicate: bool,
    pub at_ms: i64,
}

/// Where the payload came from; the new `paste_last` attempt links to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasteLastSource {
    Take {
        take: TakeId,
        version: TranscriptVersionId,
    },
    Draft {
        draft: DraftId,
        revision: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftSummary {
    pub draft: DraftId,
    pub dump: Option<DumpId>,
    pub head_revision: u64,
    pub updated_at_ms: i64,
    pub reason: String,
    pub text: String,
    pub sent: bool,
}

/// Paste Last eligibility (06):
/// - a live (not discarded) draft's head revision: kept/editor-saved text, which
///   includes the draft a Failed attempt recovered to;
/// - else a take's latest version (kept text if any, else clean text) when the
///   take finished capturing normally (`pending`/`complete`), its output settled
///   to a delivered or retained state, and no draft represents it;
/// - never silent, cancelled, partial/unfinished, recovered-but-unsaved
///   (a `recovery` attempt exists), text-purged, or empty text. A recovered take
///   becomes eligible once startup recovery saves its text as a draft; that draft is
///   `may_duplicate` while a source take is `unconfirmed`.
///
/// The newest candidate wins; ties break on the ULID.
const PASTE_LAST_SQL: &str = "
WITH take_candidates AS (
    SELECT 0 AS is_draft, t.id AS key, v.id AS version_id, NULL AS revision,
           COALESCE(v.kept_text, v.clean_text) AS text, v.created_at_ms AS at,
           t.output_state = 'unconfirmed' AS may_duplicate
    FROM takes t
    JOIN transcript_versions v ON v.take_id = t.id AND v.ordinal =
         (SELECT MAX(ordinal) FROM transcript_versions WHERE take_id = t.id)
    WHERE t.state IN ('pending', 'complete')
      AND t.output_state IN ('inserted', 'unconfirmed', 'failed', 'draft')
      AND t.text_purged_at_ms IS NULL
      AND NOT EXISTS (SELECT 1 FROM delivery_attempts a
                      WHERE a.take_id = t.id AND a.source = 'recovery')
      AND NOT EXISTS (SELECT 1 FROM draft_sources s WHERE s.take_id = t.id)
),
draft_candidates AS (
    SELECT 1, d.id, NULL, d.head_revision, r.text, d.updated_at_ms,
           EXISTS (SELECT 1 FROM draft_sources s JOIN takes t ON t.id = s.take_id
                   WHERE s.draft_id = d.id AND t.output_state = 'unconfirmed')
    FROM drafts d
    JOIN draft_revisions r ON r.draft_id = d.id AND r.revision = d.head_revision
    WHERE d.discarded_at_ms IS NULL
)
SELECT is_draft, key, version_id, revision, text, at, may_duplicate
FROM (SELECT * FROM take_candidates UNION ALL SELECT * FROM draft_candidates)
WHERE text <> ''
ORDER BY at DESC, key DESC
LIMIT 1";

impl StoreReader {
    /// A read-only connection on an already migrated store (one per reading thread).
    pub fn open(db: &Path) -> Result<Self, StoreError> {
        Ok(Self {
            conn: schema::open_reader(db)?,
        })
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn commit_revision(&self) -> Result<u64, StoreError> {
        let r: i64 = self.conn.query_row(
            "SELECT commit_revision FROM store_state WHERE singleton = 1",
            [],
            |r| r.get(0),
        )?;
        Ok(r as u64)
    }

    /// The latest eligible final payload, or `None` (⌃⌥V then passes through).
    /// The current settings revision, its record and the commit revision (02b
    /// `GetSettings`).
    pub fn current_settings(&self) -> Result<crate::CurrentSettings, StoreError> {
        crate::settings::current(&self.conn)
    }

    /// The current rule revision: the vocabulary new takes compile and bias with.
    pub fn current_rules(&self) -> Result<crate::RuleRevision, StoreError> {
        crate::vocab::current(&self.conn)
    }

    /// A past or current rule revision by id (a take's `rule_revision_id`).
    pub fn rule_revision(&self, id: u64) -> Result<crate::RuleRevision, StoreError> {
        crate::vocab::revision(&self.conn, id)
    }

    /// The editable library (02b `ListVocabulary`), terms then rules, by id, with the
    /// current rule revision and commit revision read in the same transaction.
    pub fn vocabulary(
        &self,
    ) -> Result<(Vec<parliq_core::text::VocabularyEntry>, u64, u64), StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        let entries = crate::vocab::entries(&tx)?;
        let (rules, commit): (i64, i64) = tx.query_row(
            "SELECT current_rules_id, commit_revision FROM store_state WHERE singleton = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        tx.finish()?;
        Ok((entries, rules as u64, commit as u64))
    }

    pub fn paste_last(&self) -> Result<Option<PasteLast>, StoreError> {
        type Row = (bool, String, Option<String>, Option<i64>, String, i64, bool);
        let row: Option<Row> = self
            .conn
            .query_row(PASTE_LAST_SQL, [], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })
            .optional()?;
        let Some((is_draft, key, version, revision, text, at_ms, may_duplicate)) = row else {
            return Ok(None);
        };
        let source = match (is_draft, version, revision) {
            (true, _, Some(rev)) => PasteLastSource::Draft {
                draft: parse_id(&key, DraftId)?,
                revision: rev as u64,
            },
            (false, Some(v), _) => PasteLastSource::Take {
                take: parse_id(&key, TakeId)?,
                version: parse_id(&v, TranscriptVersionId)?,
            },
            _ => return Err(StoreError::Inconsistent("paste-last candidate".into())),
        };
        Ok(Some(PasteLast {
            sha256: Sha256(crate::sha256(text.as_bytes())),
            text,
            source,
            may_duplicate,
            at_ms,
        }))
    }

    /// Live drafts, newest first, with their head text.
    pub fn recent_drafts(&self, limit: u32) -> Result<Vec<DraftSummary>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT d.id, d.dump_id, d.head_revision, d.updated_at_ms, d.reason, r.text,
                    d.sent_at_ms IS NOT NULL
             FROM drafts d
             JOIN draft_revisions r ON r.draft_id = d.id AND r.revision = d.head_revision
             WHERE d.discarded_at_ms IS NULL
             ORDER BY d.updated_at_ms DESC, d.id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, bool>(6)?,
            ))
        })?;
        rows.map(|row| {
            let (id, dump, head, updated, reason, text, sent) = row?;
            Ok(DraftSummary {
                draft: parse_id(&id, DraftId)?,
                dump: dump.as_deref().map(|d| parse_id(d, DumpId)).transpose()?,
                head_revision: head as u64,
                updated_at_ms: updated,
                reason,
                text,
                sent,
            })
        })
        .collect()
    }

    pub fn take(&self, take: TakeId) -> Result<Option<TakeSummary>, StoreError> {
        type Row = (
            String,
            i64,
            i64,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<i64>,
            Option<i64>,
            Option<String>,
        );
        let row: Option<Row> = self
            .conn
            .query_row(
                "SELECT dump_id, ordinal, revision, state, output_state, audio_state,
                        capture_start, start_coverage, start_uncovered_us, start_coverage_cause,
                        sample_ready_us, ready_cue_us, onset_evidence
                 FROM takes WHERE id = ?1",
                [take.to_string()],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                        r.get(11)?,
                        r.get(12)?,
                    ))
                },
            )
            .optional()?;
        let Some((dump, ord, rev, state, output, audio, start, cov, unc, cause, ready, cue, ev)) =
            row
        else {
            return Ok(None);
        };
        let coverage = match (cov.as_deref(), cause.as_deref()) {
            (None, _) => None,
            (Some("full"), _) => Some(StartCoverage::Full),
            (Some("partial"), Some(c)) => Some(StartCoverage::Partial {
                cause: CoverageCause::from_sql(c)?,
            }),
            (Some(other), _) => {
                return Err(StoreError::BadCode {
                    column: "takes.start_coverage",
                    value: other.to_owned(),
                });
            }
        };
        Ok(Some(TakeSummary {
            take,
            dump: parse_id(&dump, DumpId)?,
            ordinal: ord as u64,
            revision: rev as u64,
            state: TakeRowState::from_sql(&state)?,
            output: OutputRowState::from_sql(&output)?,
            audio: AudioRowState::from_sql(&audio)?,
            capture_start: start.as_deref().map(CaptureStart::from_sql).transpose()?,
            coverage,
            start_uncovered_us: unc,
            sample_ready_us: ready,
            ready_cue_us: cue,
            clip_suspected: ev.as_deref().map(OnsetEvidence::from_sql).transpose()?,
        }))
    }

    /// The take's frozen `ResolvedTakeSettings` (02b `takes.resolved_settings_json`), for
    /// recovery's replay; `None` = no row.
    pub fn take_resolved_settings(
        &self,
        take: TakeId,
    ) -> Result<Option<serde_json::Value>, StoreError> {
        let text: Option<String> = self
            .conn
            .query_row(
                "SELECT resolved_settings_json FROM takes WHERE id = ?1",
                [take.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
    }

    /// The take's audio metadata for a lease check (02b rule 2); `None` = no row.
    pub fn audio(&self, take: TakeId) -> Result<Option<AudioMeta>, StoreError> {
        type Row = (String, String, Option<i64>, Option<Vec<u8>>);
        let row: Option<Row> = self
            .conn
            .query_row(
                "SELECT audio_artifact_id, audio_state, canonical_sample_count, audio_sha256
                 FROM takes WHERE id = ?1",
                [take.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((artifact, state, samples, digest)) = row else {
            return Ok(None);
        };
        let digest = match digest {
            Some(d) => Some(Sha256(d.try_into().map_err(|_| StoreError::BadCode {
                column: "takes.audio_sha256",
                value: "length".into(),
            })?)),
            None => None,
        };
        Ok(Some(AudioMeta {
            artifact: parse_id(&artifact, AudioArtifactId)?,
            state: AudioRowState::from_sql(&state)?,
            samples: samples.map(|n| n as u64),
            digest,
        }))
    }

    /// A queued or completed purge key exists for `take` (02b rule 1: spool
    /// reconciliation honours queued purge keys and never recreates a tombstoned row).
    pub fn tombstoned(&self, take: TakeId) -> Result<bool, StoreError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM purge_queue WHERE kind = 'take' AND entity_id = ?1)",
            [take.to_string()],
            |r| r.get(0),
        )?)
    }

    /// Purge keys whose files are not unlinked yet, oldest first (at most `limit`).
    pub fn pending_purges(&self, limit: u32) -> Result<Vec<PurgeKey>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, entity_id FROM purge_queue
             WHERE unlinked_at_ms IS NULL AND kind IN ('take', 'audio')
             ORDER BY created_at_ms, kind, entity_id LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (kind, id) = row?;
            Ok(PurgeKey {
                kind: PurgeKind::from_sql(&kind)?,
                take: parse_id(&id, TakeId)?,
            })
        })
        .collect()
    }
}

/// What a lease check needs to know about a take's audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioMeta {
    pub artifact: AudioArtifactId,
    pub state: AudioRowState,
    pub samples: Option<u64>,
    pub digest: Option<Sha256>,
}
