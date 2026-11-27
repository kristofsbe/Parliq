//! The vocabulary library and its rule revisions (02b `terms`, `user_rules`,
//! `rule_revisions`, §Settings and precedence).
//!
//! `terms` and `user_rules` are the editable library. Every saved change also writes one
//! immutable `rule_revisions` row holding the complete library (`dictionary_json`), so a
//! take's `rule_revision_id` names exactly the vocabulary its cleanup and biasing used,
//! after later edits too. The store doesn't link `parliq-clean`: the caller passes the
//! compiler, which runs inside the writer transaction and refuses a library that doesn't
//! compile (nothing is written then).

use crate::StoreError;
use crate::settings::{RequestReceipt, prior_receipt, record_receipt};
use parliq_core::text::{
    TermId, TermSpec, UserRuleId, UserRuleSpec, VocabularyEdit, VocabularyEntry,
};
use rusqlite::{Connection, Transaction, params};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::SyncSender;

/// `rule_revisions.dictionary_json` format. Bootstrap writes `{"v":1,"terms":[],"rules":[]}`.
pub const DICTIONARY_FORMAT: u32 = 1;

/// The complete library one rule revision froze, ordered by id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dictionary {
    pub v: u32,
    pub terms: Vec<TermSpec>,
    pub rules: Vec<UserRuleSpec>,
}

impl Default for Dictionary {
    fn default() -> Self {
        Self {
            v: DICTIONARY_FORMAT,
            terms: Vec::new(),
            rules: Vec::new(),
        }
    }
}

/// One `rule_revisions` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleRevision {
    pub id: u64,
    /// SHA-256 of `dictionary_json`, a newline and `compiler_version` (02b `rules_sha256`).
    pub sha256: [u8; 32],
    pub compiler_version: String,
    pub dictionary: Dictionary,
}

/// What a successful vocabulary save returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VocabularySaved {
    /// The new current `rule_revisions` id.
    pub rules_revision: u64,
    pub commit_revision: u64,
    /// The same request ID and digest was already applied; nothing new was written.
    pub replayed: bool,
}

/// Compiles the edited library. `Ok` carries the compiler and common-word policy version
/// that goes into `rules_sha256`; `Err` refuses the save with a message for the user.
pub type Compile = Box<dyn FnOnce(&Dictionary) -> Result<String, String> + Send>;

pub(crate) struct SaveVocabulary {
    pub expected: u64,
    pub edits: Vec<VocabularyEdit>,
    pub compile: Compile,
    pub receipt: Option<RequestReceipt>,
    pub reply: SyncSender<Result<VocabularySaved, StoreError>>,
}

pub(crate) enum Saved {
    New(u64),
    Replayed(u64),
}

/// Compare-and-set on `current_rules_id`, then applies the edits, compiles the result and
/// inserts the next rule revision in `tx`. The caller bumps `commit_revision` and commits.
pub(crate) fn save(
    tx: &Transaction<'_>,
    expected: u64,
    edits: &[VocabularyEdit],
    compile: Compile,
    receipt: Option<&RequestReceipt>,
    now_ms: i64,
) -> Result<Saved, StoreError> {
    if let Some(rev) = prior_receipt(tx, receipt, now_ms)? {
        return Ok(Saved::Replayed(rev as u64));
    }
    let current: i64 = tx.query_row(
        "SELECT current_rules_id FROM store_state WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    if current as u64 != expected {
        return Err(StoreError::Conflict {
            current: current as u64,
        });
    }
    for edit in edits {
        apply(tx, edit)?;
    }
    let dictionary = library(tx)?;
    let compiler_version = compile(&dictionary).map_err(StoreError::Invalid)?;
    let json = serde_json::to_string(&dictionary)?;
    let digest = rules_sha256(&json, &compiler_version);
    let next: i64 = tx.query_row(
        "SELECT COALESCE(MAX(id), 0) + 1 FROM rule_revisions",
        [],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO rule_revisions(id, created_at_ms, rules_sha256, dictionary_json,
                                    compiler_version)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![next, now_ms, &digest[..], json, compiler_version],
    )?;
    tx.execute(
        "UPDATE store_state SET current_rules_id = ?1 WHERE singleton = 1",
        [next],
    )?;
    record_receipt(tx, receipt, next, now_ms)?;
    Ok(Saved::New(next as u64))
}

pub(crate) fn rules_sha256(dictionary_json: &str, compiler_version: &str) -> [u8; 32] {
    crate::sha256(format!("{dictionary_json}\n{compiler_version}").as_bytes())
}

fn apply(tx: &Transaction<'_>, edit: &VocabularyEdit) -> Result<(), StoreError> {
    let changed = match edit {
        VocabularyEdit::AddTerm(t) => tx.execute(
            "INSERT INTO terms(revision, canonical, typed, sounds_like_json, keep_case,
                               force_risky)
             VALUES (1, ?1, ?2, ?3, ?4, ?5)",
            params![
                t.canonical,
                t.typed,
                serde_json::to_string(&t.sounds_like)?,
                t.keep_case,
                t.force_risky
            ],
        )?,
        VocabularyEdit::UpdateTerm(t) => tx.execute(
            "UPDATE terms SET revision = revision + 1, canonical = ?2, typed = ?3,
                              sounds_like_json = ?4, keep_case = ?5, force_risky = ?6
             WHERE id = ?1",
            params![
                t.id.0,
                t.canonical,
                t.typed,
                serde_json::to_string(&t.sounds_like)?,
                t.keep_case,
                t.force_risky
            ],
        )?,
        VocabularyEdit::DeleteTerm(id) => tx.execute("DELETE FROM terms WHERE id = ?1", [id.0])?,
        VocabularyEdit::AddRule { from, to } => tx.execute(
            "INSERT INTO user_rules(revision, from_text, to_text) VALUES (1, ?1, ?2)",
            params![from, to],
        )?,
        VocabularyEdit::UpdateRule(r) => tx.execute(
            "UPDATE user_rules SET revision = revision + 1, from_text = ?2, to_text = ?3
             WHERE id = ?1",
            params![r.id.0, r.from, r.to],
        )?,
        VocabularyEdit::DeleteRule(id) => {
            tx.execute("DELETE FROM user_rules WHERE id = ?1", [id.0])?
        }
    };
    if changed == 1 {
        return Ok(());
    }
    Err(StoreError::NotFound(match edit {
        VocabularyEdit::AddTerm(_)
        | VocabularyEdit::UpdateTerm(_)
        | VocabularyEdit::DeleteTerm(_) => "term",
        _ => "user rule",
    }))
}

/// The editable library with each row's revision, ordered by id.
pub(crate) fn entries(conn: &Connection) -> Result<Vec<VocabularyEntry>, StoreError> {
    let mut out = Vec::new();
    let mut stmt = conn.prepare(
        "SELECT id, revision, canonical, typed, sounds_like_json, keep_case, force_risky
         FROM terms ORDER BY id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let sounds: String = r.get(4)?;
        out.push(VocabularyEntry::Term {
            term: TermSpec {
                id: TermId(r.get(0)?),
                canonical: r.get(2)?,
                typed: r.get(3)?,
                sounds_like: serde_json::from_str(&sounds)?,
                keep_case: r.get(5)?,
                force_risky: r.get(6)?,
            },
            revision: r.get::<_, i64>(1)? as u64,
        });
    }
    let mut stmt =
        conn.prepare("SELECT id, revision, from_text, to_text FROM user_rules ORDER BY id")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        out.push(VocabularyEntry::Rule {
            rule: UserRuleSpec {
                id: UserRuleId(r.get(0)?),
                from: r.get(2)?,
                to: r.get(3)?,
            },
            revision: r.get::<_, i64>(1)? as u64,
        });
    }
    Ok(out)
}

fn library(conn: &Connection) -> Result<Dictionary, StoreError> {
    let mut d = Dictionary::default();
    for e in entries(conn)? {
        match e {
            VocabularyEntry::Term { term, .. } => d.terms.push(term),
            VocabularyEntry::Rule { rule, .. } => d.rules.push(rule),
        }
    }
    Ok(d)
}

/// A rule revision by id.
pub(crate) fn revision(conn: &Connection, id: u64) -> Result<RuleRevision, StoreError> {
    let (sha, json, compiler): (Vec<u8>, String, String) = conn
        .query_row(
            "SELECT rules_sha256, dictionary_json, compiler_version FROM rule_revisions
             WHERE id = ?1",
            [id as i64],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => StoreError::NotFound("rule revision"),
            e => e.into(),
        })?;
    let dictionary: Dictionary = serde_json::from_str(&json)?;
    if dictionary.v != DICTIONARY_FORMAT {
        return Err(StoreError::Inconsistent(format!(
            "rule revision {id} has dictionary format {}",
            dictionary.v
        )));
    }
    Ok(RuleRevision {
        id,
        sha256: sha
            .try_into()
            .map_err(|_| StoreError::Inconsistent("rules_sha256 length".into()))?,
        compiler_version: compiler,
        dictionary,
    })
}

/// The current rule revision (`store_state.current_rules_id`).
pub(crate) fn current(conn: &Connection) -> Result<RuleRevision, StoreError> {
    let id: i64 = conn.query_row(
        "SELECT current_rules_id FROM store_state WHERE singleton = 1",
        [],
        |r| r.get(0),
    )?;
    revision(conn, id as u64)
}

impl crate::StoreReader {
    /// The takes a teach preview replays (13 §2.12): newest first, at most `limit`, only
    /// those whose text is still stored. Their inputs come from `version_inputs`.
    pub fn teach_takes(&self, limit: u32) -> Result<Vec<parliq_core::TakeId>, StoreError> {
        let mut st = self.conn().prepare(
            "SELECT t.id FROM takes t
             WHERE t.text_purged_at_ms IS NULL
               AND EXISTS (SELECT 1 FROM transcript_versions v WHERE v.take_id = t.id)
             ORDER BY t.accepted_at_ms DESC, t.id DESC LIMIT ?1",
        )?;
        let ids: Vec<String> = st
            .query_map([limit], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        ids.iter()
            .map(|id| crate::recover::parse_id(id, parliq_core::TakeId))
            .collect()
    }
}
