//! Vocabulary USED (13 §3.3.3): which terms changed a take's text, kept per take in the
//! derived `history_search_rows.terms_text` (space-separated term ids) when its transcript
//! version is written, so Studio's column is one small query, never a replay.
//!
//! A term counts for a take when the take's latest version applied a cleanup patch for it
//! (S5 dictionary or S6 snap, `Reason::Term`), or when the decoder's vocabulary shadows
//! wrote it (S2c, 04 §8.1): a run of words flagged `VOCAB_BIASED` that spells the term's
//! name or typed form.

use crate::StoreError;
use parliq_core::text::{CleanRecord, Reason, TermId};
use parliq_core::transcript::{WordFlags, WordToken};
use rusqlite::Connection;
use std::collections::{BTreeSet, HashMap};

/// A term's spellings for the bias match: its name and typed form.
#[derive(Clone, Debug)]
pub struct TermForms {
    pub id: TermId,
    pub canonical: String,
    pub typed: Option<String>,
}

/// Lowercase alphanumeric tokens (`"T3 Code."` → `["t3", "code"]`).
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The terms a take's latest version used (module docs).
pub fn terms_used(
    record: Option<&CleanRecord>,
    words: &[WordToken],
    terms: &[TermForms],
) -> BTreeSet<TermId> {
    let mut used: BTreeSet<TermId> = record
        .into_iter()
        .flat_map(|r| r.applied.iter())
        .filter_map(|p| match &p.reason {
            Reason::Term { term, .. } => Some(*term),
            _ => None,
        })
        .collect();
    // Runs of consecutive biased words, as tokens.
    let mut runs: Vec<Vec<String>> = Vec::new();
    let mut run: Vec<String> = Vec::new();
    for w in words {
        if w.flags.contains(WordFlags::VOCAB_BIASED) {
            run.extend(tokens(&w.text));
        } else if !run.is_empty() {
            runs.push(std::mem::take(&mut run));
        }
    }
    if !run.is_empty() {
        runs.push(run);
    }
    if runs.is_empty() {
        return used;
    }
    for t in terms {
        let forms = std::iter::once(tokens(&t.canonical))
            .chain(t.typed.as_deref().map(tokens))
            .filter(|f| !f.is_empty());
        for f in forms {
            if runs
                .iter()
                .any(|r| r.windows(f.len()).any(|w| w == f.as_slice()))
            {
                used.insert(t.id);
                break;
            }
        }
    }
    used
}

pub(crate) fn encode(ids: &BTreeSet<TermId>) -> String {
    ids.iter()
        .map(|t| t.0.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The library's spellings, read only when a take has biased words.
pub(crate) fn term_forms(conn: &Connection) -> Result<Vec<TermForms>, StoreError> {
    let mut st = conn.prepare_cached("SELECT id, canonical, typed FROM terms ORDER BY id")?;
    let rows = st.query_map([], |r| {
        Ok(TermForms {
            id: TermId(r.get::<_, i64>(0)? as u32),
            canonical: r.get(1)?,
            typed: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// `terms_text` for one version, from its typed parts (the writer).
pub(crate) fn terms_text(
    conn: &Connection,
    record: Option<&CleanRecord>,
    words: &[WordToken],
) -> Result<String, StoreError> {
    let biased = words
        .iter()
        .any(|w| w.flags.contains(WordFlags::VOCAB_BIASED));
    let forms = if biased {
        term_forms(conn)?
    } else {
        Vec::new()
    };
    Ok(encode(&terms_used(record, words, &forms)))
}

/// Migration 3: fills `terms_text` for takes stored before USED existed, from each take's
/// latest version (the one its search row mirrors). Runs once, inside the migration.
pub(crate) fn backfill(conn: &Connection) -> Result<u64, StoreError> {
    let forms = term_forms(conn)?;
    let mut st = conn.prepare(
        "SELECT r.id, v.raw_transcript_json, v.clean_record_json
         FROM history_search_rows r
         JOIN transcript_versions v ON v.take_id = r.take_id
         WHERE v.ordinal = (SELECT MAX(ordinal) FROM transcript_versions WHERE take_id = r.take_id)",
    )?;
    let rows: Vec<(i64, String, String)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    let mut filled = 0u64;
    for (row, raw, clean) in rows {
        let words: Vec<WordToken> = serde_json::from_str::<serde_json::Value>(&raw)
            .ok()
            .and_then(|v| serde_json::from_value(v["transcript"]["words"].clone()).ok())
            .unwrap_or_default();
        let record: Option<CleanRecord> = serde_json::from_str::<serde_json::Value>(&clean)
            .ok()
            .and_then(|v| serde_json::from_value(v["record"].clone()).ok());
        let text = encode(&terms_used(record.as_ref(), &words, &forms));
        if !text.is_empty() {
            conn.execute(
                "UPDATE history_search_rows SET terms_text = ?2 WHERE id = ?1",
                rusqlite::params![row, text],
            )?;
            filled += 1;
        }
    }
    Ok(filled)
}

impl crate::StoreReader {
    /// Vocabulary USED (13 §3.3.3): for each term, how many takes with stored text it
    /// changed (module docs). One pass over the non-empty `terms_text` rows.
    pub fn term_usage(&self) -> Result<HashMap<TermId, u64>, StoreError> {
        let mut st = self
            .conn()
            .prepare("SELECT terms_text FROM history_search_rows WHERE terms_text != ''")?;
        let mut out: HashMap<TermId, u64> = HashMap::new();
        let rows = st.query_map([], |r| r.get::<_, String>(0))?;
        for text in rows {
            let text = text?;
            let ids: BTreeSet<u32> = text.split(' ').filter_map(|t| t.parse().ok()).collect();
            for id in ids {
                *out.entry(TermId(id)).or_default() += 1;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_core::text::{
        Authority, CleanPath, GuardReport, Patch, PatchClass, PatchId, RuleId, Stage, TermVia,
    };

    fn word(text: &str, biased: bool) -> WordToken {
        WordToken {
            text: text.into(),
            byte_range: None,
            samples: None,
            confidence: None,
            alternates: Default::default(),
            flags: if biased {
                WordFlags::VOCAB_BIASED
            } else {
                WordFlags::empty()
            },
            speaker: None,
        }
    }

    fn record(term: Option<u32>) -> CleanRecord {
        let reason = match term {
            Some(t) => Reason::Term {
                term: TermId(t),
                via: TermVia::Spelling,
            },
            None => Reason::Filler,
        };
        CleanRecord {
            source: String::new(),
            text: String::new(),
            path: CleanPath::Patched,
            applied: vec![Patch {
                id: PatchId(0),
                span: 0..1,
                replacement: "x".into(),
                stage: Stage::S5Dictionary,
                rule: RuleId::borrowed("dict.sounds_like"),
                class: PatchClass::Lexical,
                authority: Authority::Rule,
                reason,
                evidence: None,
            }],
            held_back: vec![],
            suggestions: vec![],
            heard_nothing: false,
            report: GuardReport::default(),
            rules_revision: 1,
            language: None,
        }
    }

    // Protects 13 §3.3.3 USED: a cleanup patch names its term; a biased run that spells a
    // term's name (two words) or typed form counts; an unbiased spelling, a run that only
    // covers half a two-word name, and a filler patch don't.
    #[test]
    fn terms_a_take_used() {
        let terms = [
            TermForms {
                id: TermId(1),
                canonical: "Ghostty".into(),
                typed: None,
            },
            TermForms {
                id: TermId(2),
                canonical: "T3 Code".into(),
                typed: Some("t3code".into()),
            },
            TermForms {
                id: TermId(3),
                canonical: "Omarchy".into(),
                typed: None,
            },
        ];
        let w = |list: &[(&str, bool)]| list.iter().map(|(t, b)| word(t, *b)).collect::<Vec<_>>();
        // (case, patched term, words, expected term ids)
        type Case<'a> = (&'a str, Option<u32>, Vec<WordToken>, &'a [u32]);
        let cases: &[Case] = &[
            ("patch only", Some(3), vec![], &[3]),
            ("filler patch", None, vec![], &[]),
            (
                "biased name",
                None,
                w(&[("open", false), ("Ghostty.", true)]),
                &[1],
            ),
            ("unbiased name", None, w(&[("Ghostty", false)]), &[]),
            (
                "two-word name",
                None,
                w(&[("T3", true), ("Code", true)]),
                &[2],
            ),
            (
                "half a name",
                None,
                w(&[("T3", true), ("Code", false)]),
                &[],
            ),
            ("typed form", Some(3), w(&[("t3code", true)]), &[2, 3]),
        ];
        for (name, patch, words, want) in cases {
            let got = terms_used(Some(&record(*patch)), words, &terms);
            let want: BTreeSet<TermId> = want.iter().map(|t| TermId(*t)).collect();
            assert_eq!(got, want, "{name}");
        }
        assert_eq!(
            encode(&[TermId(2), TermId(10)].into_iter().collect()),
            "2 10"
        );
    }
}
