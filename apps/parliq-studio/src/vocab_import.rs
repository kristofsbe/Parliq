//! Vocabulary `[import csv]` (13 §3.3.3): CSV text pasted into the import field becomes a
//! preview, then one confirmed `ImportVocabulary` (one rule revision).
//!
//! Format: one term per row, `term, typed, sounds like, keep case`; every column but the
//! first may be empty or missing. Sounds-like spellings are separated by `;`, `|` or `·`
//! (or commas inside a quoted field). A first row whose first cell is `term`, `name` or
//! `canonical` is a header and may order the columns by name. RFC 4180 quoting.
//!
//! Every row gets the checks a term typed into the form gets: a name, the gate verdicts
//! for each spelling, and the candidate library compiled (errors drop the row). Duplicates
//! fold: a row naming an existing term (any case) adds only its new spellings (or is
//! already there); a later row naming an earlier one merges into it.

use parliq_clean::{CommonWords, Rules, teach};
use parliq_core::text::{NewTerm, TermSpec, UserRuleSpec, VocabularyEdit};

/// The most rows one import takes (02b `MAX_IMPORT_EDITS` bounds the edits).
pub const MAX_ROWS: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    New,
    /// An existing term gains these spellings.
    Adds(Vec<String>),
    /// Nothing new for an existing term.
    Same,
    /// Folded into the row on this line.
    Merged(usize),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// 1-based line in the pasted text.
    pub line: usize,
    pub canonical: String,
    pub typed: Option<String>,
    pub sounds: Vec<String>,
    /// The keep-case column; applies to new terms only.
    pub keep_case: bool,
    pub kind: RowKind,
    /// Gate verdicts for the row's spellings (`⚠ "ruin" is a common word…`).
    pub notes: Vec<String>,
}

/// The preview: rows, the edits to send, and anything that blocks the whole import.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub rows: Vec<Row>,
    pub edits: Vec<VocabularyEdit>,
    pub errors: Vec<String>,
}

impl Plan {
    pub fn count(&self, f: impl Fn(&RowKind) -> bool) -> usize {
        self.rows.iter().filter(|r| f(&r.kind)).count()
    }

    pub fn summary(&self) -> String {
        let rows = self.rows.len();
        let adds = self.count(|k| matches!(k, RowKind::Adds(_)));
        let errors = self.count(|k| matches!(k, RowKind::Error(_)));
        format!(
            "{rows} {} · {} new · {adds} {} spellings · {} already there · {errors} {}",
            if rows == 1 { "row" } else { "rows" },
            self.count(|k| *k == RowKind::New),
            if adds == 1 { "adds" } else { "add" },
            self.count(|k| matches!(k, RowKind::Same | RowKind::Merged(_))),
            if errors == 1 { "error" } else { "errors" },
        )
    }
}

/// RFC 4180 records with their 1-based starting line; blank lines are skipped.
pub fn records(text: &str) -> Result<Vec<(usize, Vec<String>)>, String> {
    let mut out = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    let mut field = String::new();
    let (mut quoted, mut at_start, mut line, mut start_line) = (false, true, 1usize, 1usize);
    let mut chars = text.chars().peekable();
    let mut push_record = |fields: &mut Vec<String>, field: &mut String, start: usize| {
        fields.push(std::mem::take(field));
        if fields.iter().any(|f| !f.trim().is_empty()) {
            out.push((start, std::mem::take(fields)));
        } else {
            fields.clear();
        }
    };
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    line += 1;
                    field.push(' ');
                }
                '\n' => {
                    line += 1;
                    field.push(' ');
                }
                c => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.trim().is_empty() => {
                field.clear();
                quoted = true;
            }
            ',' => fields.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                push_record(&mut fields, &mut field, start_line);
                line += 1;
                start_line = line;
            }
            c => field.push(c),
        }
        at_start = false;
    }
    if quoted {
        return Err(format!("line {start_line}: a quote is never closed"));
    }
    if !at_start {
        push_record(&mut fields, &mut field, start_line);
    }
    Ok(out)
}

fn fold(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn split_spellings(s: &str) -> Vec<String> {
    s.split([';', '|', '·', ','])
        .map(|x| x.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|x| !x.is_empty())
        .collect()
}

/// Column indexes for term, typed, sounds like and keep case.
fn columns(first: &[String]) -> Option<[Option<usize>; 4]> {
    let name = |f: &str| f.trim().to_lowercase().replace(['_', '-'], " ");
    let head: Vec<String> = first.iter().map(|f| name(f)).collect();
    if !matches!(
        head.first().map(String::as_str),
        Some("term" | "name" | "canonical")
    ) {
        return None;
    }
    let find = |names: &[&str]| head.iter().position(|h| names.contains(&h.as_str()));
    Some([
        Some(0),
        find(&["typed", "as i type"]),
        find(&["sounds like", "sounds", "spellings", "heard"]),
        find(&["keep case", "exact case"]),
    ])
}

/// The preview for `text` against the current library (module docs).
pub fn plan(text: &str, terms: &[TermSpec], rules: &[UserRuleSpec], common: &CommonWords) -> Plan {
    let mut p = Plan::default();
    let recs = match records(text) {
        Ok(r) => r,
        Err(e) => {
            p.errors.push(e);
            return p;
        }
    };
    let (cols, body) = match recs.first().and_then(|(_, f)| columns(f)) {
        Some(c) => (c, &recs[1..]),
        None => ([Some(0), Some(1), Some(2), Some(3)], &recs[..]),
    };
    if body.len() > MAX_ROWS {
        p.errors.push(format!(
            "{} rows: an import takes at most {MAX_ROWS}",
            body.len()
        ));
        return p;
    }
    let cell = |f: &[String], i: Option<usize>| -> String {
        i.and_then(|i| f.get(i))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    };
    for (line, f) in body {
        let canonical = cell(f, cols[0])
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let typed = Some(cell(f, cols[1])).filter(|t| !t.is_empty());
        let mut seen_sounds = std::collections::HashSet::new();
        let sounds: Vec<String> = split_spellings(&cell(f, cols[2]))
            .into_iter()
            .filter(|s| seen_sounds.insert(fold(s)))
            .collect();
        let keep_case = matches!(
            cell(f, cols[3]).to_lowercase().as_str(),
            "yes" | "y" | "true" | "1" | "x" | "keep"
        );
        // An existing term's keep-case choice stays the user's (made in the form).
        let mut row = Row {
            line: *line,
            canonical: canonical.clone(),
            typed: typed.clone(),
            sounds: sounds.clone(),
            keep_case,
            kind: RowKind::New,
            notes: Vec::new(),
        };
        if canonical.is_empty() {
            row.kind = RowKind::Error("a term needs a name".into());
            p.rows.push(row);
            continue;
        }
        let gate = teach::check_term(&canonical, typed.as_deref(), &sounds, false, common);
        row.notes = gate.spellings.iter().map(|(s, g)| g.line(s)).collect();
        // A later row naming an earlier one merges into it (deduplicated against both the
        // earlier row and any existing library term).
        if let Some(first) = p.rows.iter_mut().find(|r| {
            fold(&r.canonical) == fold(&canonical) && !matches!(r.kind, RowKind::Error(_))
        }) {
            for s in sounds {
                if !first.sounds.iter().any(|x| fold(x) == fold(&s)) {
                    first.sounds.push(s);
                }
            }
            if first.typed.is_none() {
                first.typed = typed;
            }
            row.kind = RowKind::Merged(first.line);
            p.rows.push(row);
            continue;
        }
        p.rows.push(row);
    }
    // Classify each primary row against the existing library after all merges have landed,
    // so repeated spellings already in the library never produce false "adds", and a merged
    // row that supplies `typed` for an existing term isn't dropped as `Same`.
    for row in p.rows.iter_mut() {
        if matches!(row.kind, RowKind::Error(_) | RowKind::Merged(_)) {
            continue;
        }
        if let Some(t) = terms
            .iter()
            .find(|t| fold(&t.canonical) == fold(&row.canonical))
        {
            let new: Vec<String> = row
                .sounds
                .iter()
                .filter(|s| !t.sounds_like.iter().any(|x| fold(x) == fold(s)))
                .cloned()
                .collect();
            let adds_typed = t.typed.is_none() && row.typed.is_some();
            row.kind = if new.is_empty() && !adds_typed {
                RowKind::Same
            } else {
                RowKind::Adds(new)
            };
        }
    }
    // One edit per new or changed term, checked alone against the library (the form's
    // check): a row whose edit doesn't compile is dropped with the compiler's message.
    let mut lib = (terms.to_vec(), rules.to_vec());
    for row in p.rows.iter_mut() {
        let edit = match &row.kind {
            RowKind::New => VocabularyEdit::AddTerm(NewTerm {
                canonical: row.canonical.clone(),
                typed: row.typed.clone(),
                sounds_like: row.sounds.clone(),
                keep_case: row.keep_case,
                force_risky: false,
            }),
            RowKind::Adds(_) => {
                let Some(t) = terms
                    .iter()
                    .find(|t| fold(&t.canonical) == fold(&row.canonical))
                else {
                    continue;
                };
                let mut t = t.clone();
                for s in &row.sounds {
                    if !t.sounds_like.iter().any(|x| fold(x) == fold(s)) {
                        t.sounds_like.push(s.clone());
                    }
                }
                if t.typed.is_none() {
                    t.typed = row.typed.clone();
                }
                VocabularyEdit::UpdateTerm(t)
            }
            _ => continue,
        };
        let alone = teach::apply_edit(terms, rules, &edit)
            .map_err(|e| e.to_string())
            .and_then(|(t, r)| {
                Rules::compile(&t, &r).map(|_| ()).map_err(|errs| {
                    errs.iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
            });
        if let Err(e) = alone {
            row.kind = RowKind::Error(e);
            continue;
        }
        if let Ok(next) = teach::apply_edit(&lib.0, &lib.1, &edit) {
            lib = next;
            p.edits.push(edit);
        }
    }
    // The rows together must compile too (two rows can collide).
    if let Err(errs) = Rules::compile(&lib.0, &lib.1) {
        p.errors.extend(errs.iter().map(ToString::to_string));
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_core::text::TermId;

    fn term(id: u32, name: &str, sounds: &[&str]) -> TermSpec {
        TermSpec {
            id: TermId(id),
            canonical: name.into(),
            typed: None,
            sounds_like: sounds.iter().map(|s| s.to_string()).collect(),
            keep_case: false,
            force_risky: false,
        }
    }

    // Protects 13 §3.3.3 CSV import: quoting, a header that reorders columns, blank lines.
    #[test]
    fn csv_records() {
        let r = records("term,sounds like\n\"T3 Code\",\"t three code; tea three code\"\n\n\"say \"\"hi\"\"\",x\r\n").unwrap();
        assert_eq!(r.len(), 3);
        assert_eq!(
            r[1],
            (
                2,
                vec!["T3 Code".into(), "t three code; tea three code".into()]
            )
        );
        assert_eq!(r[2].0, 4);
        assert_eq!(r[2].1[0], "say \"hi\"");
        assert!(records("\"open").is_err());
        assert_eq!(
            columns(&["Term".into(), "Sounds_Like".into(), "typed".into()]),
            Some([Some(0), Some(2), Some(1), None])
        );
        assert_eq!(columns(&["Omarchy".into()]), None);
    }

    // Protects 13 §3.3.3 import dedupe and validation: a new term, an existing term gaining
    // a spelling, one already there (any case), a duplicate row merged into the first, an
    // empty name refused, and only the valid rows become edits.
    #[test]
    fn import_plan_dedupes_and_validates() {
        let lib = [term(1, "Ghostty", &["ghosty"]), term(2, "Rune", &[])];
        let csv = "Omarchy,omarchy,oh marky; o marchy\n\
                   ghostty,,Ghosty\n\
                   Rune,,ruin\n\
                   omarchy,,omarky\n\
                   ,typed only,\n";
        let p = plan(csv, &lib, &[], &CommonWords::shipped());
        let kinds: Vec<&RowKind> = p.rows.iter().map(|r| &r.kind).collect();
        assert!(matches!(kinds[0], RowKind::New), "{kinds:?}");
        assert_eq!(kinds[1], &RowKind::Same);
        assert_eq!(kinds[2], &RowKind::Adds(vec!["ruin".into()]));
        assert_eq!(kinds[3], &RowKind::Merged(1));
        assert!(matches!(kinds[4], RowKind::Error(_)));
        assert_eq!(p.rows[0].sounds, ["oh marky", "o marchy", "omarky"]);
        assert_eq!(p.edits.len(), 2, "{:?}", p.edits);
        assert!(
            matches!(&p.edits[0], VocabularyEdit::AddTerm(t) if t.canonical == "Omarchy" && t.typed.as_deref() == Some("omarchy") && t.sounds_like.len() == 3)
        );
        assert!(
            matches!(&p.edits[1], VocabularyEdit::UpdateTerm(t) if t.id == TermId(2) && t.sounds_like == ["ruin"])
        );
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        assert!(
            p.rows[2].notes.iter().any(|n| n.contains("ruin")),
            "{:?}",
            p.rows[2].notes
        );
        assert_eq!(
            p.summary(),
            "5 rows · 1 new · 1 adds spellings · 2 already there · 1 error"
        );
    }

    // review 2026-11-28 C18: non-adjacent duplicate spellings deduplicate, quoted CRLF
    // drops `\r`, and merging a duplicate row for an existing term produces no false "adds".
    #[test]
    fn import_dedup_non_adjacent_crlf_and_no_false_adds() {
        let recs =
            records("\"Omarchy\",\"omarchy\",\"oh marky;\r\no marchy; oh marky\"\r\n").unwrap();
        assert_eq!(recs.len(), 1);
        assert!(
            !recs[0].1[2].contains('\r'),
            "quoted CRLF must not leave raw \\r: {:?}",
            recs[0].1[2]
        );

        let lib = [term(1, "Ghostty", &["ghosty"])];
        let csv = "Omarchy,,oh marky; o marchy; OH MARKY\r\n\
                   Ghostty,,\r\n\
                   ghostty,,Ghosty\r\n\
                   Ghostty,ghostty,\r\n";
        let p = plan(csv, &lib, &[], &CommonWords::shipped());
        assert_eq!(
            p.rows[0].sounds,
            vec!["oh marky".to_owned(), "o marchy".to_owned()],
            "non-adjacent duplicate spelling must be removed"
        );
        // Ghostty already has "ghosty" (no new spelling), but row 4 supplies `typed`.
        assert_eq!(p.rows[1].kind, RowKind::Adds(vec![]));
        assert_eq!(p.rows[2].kind, RowKind::Merged(2));
        assert_eq!(p.rows[3].kind, RowKind::Merged(2));

        // Without `typed`, repeating an already-known spelling in a merged row stays `Same`.
        let csv_same = "Ghostty,,\nghostty,,Ghosty\n";
        let p_same = plan(csv_same, &lib, &[], &CommonWords::shipped());
        assert_eq!(p_same.rows[0].kind, RowKind::Same);
        assert_eq!(p_same.rows[1].kind, RowKind::Merged(1));
        assert!(p_same.edits.is_empty(), "no false UpdateTerm edit");
    }
}
