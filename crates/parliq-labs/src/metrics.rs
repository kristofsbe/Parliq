//! The per-take scorer (09 §3): Class-A classification on cased text, semantic-unit
//! grouping, one exact alignment, and from it CWER, the meaning-weighted NER penalties,
//! negation and number errors, term hits, false term insertions, CER and first-word
//! recall. WER-raw stays the plain token measure in [`crate::score`].
//!
//! Classification uses `parliq_clean::classify`, the closed sets cleanup's guards use, so a
//! bench counts a negation or a number exactly where cleanup would protect one. What this
//! scorer adds on top (and 09 leaves open) is written down where it's decided:
//! - casing is compared only when the reference is mixed-case (LibriSpeech references are
//!   all caps), and punctuation only when the reference has any;
//! - proper nouns are capitalised words that don't start a sentence, acronyms are
//!   all-caps words of two or more letters, code identifiers mix letters with digits or
//!   carry `-`, `_`, `.` or a leading `--` inside the word;
//! - modals are a small closed list (below); 07 has none to share.

use parliq_clean::classify;
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

/// 09 §3.4 severity weights.
pub const W_SERIOUS: f64 = 1.0;
pub const W_STANDARD: f64 = 0.5;
pub const W_MINOR: f64 = 0.25;

const MODALS: &[&str] = &[
    "can", "cannot", "could", "may", "might", "must", "need", "shall", "should", "will", "would",
];
const ARTICLES: &[&str] = &["a", "an", "the"];

/// What makes a unit critical (Class A, 09 §3.1 step A).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Critical {
    Negation,
    Number,
    Term,
    ProperName,
    Code,
    Modal,
}

/// One alignment unit: a word, or a grouped multi-word Class-A span.
#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    /// Lowercase, punctuation-stripped comparison key (a number's value for numbers).
    pub key: String,
    /// The cased surface form with any attached punctuation, for minor errors.
    pub surface: String,
    pub class: Option<Critical>,
    /// Article or closed-set filler: errors on it are minor.
    pub light: bool,
}

fn fold_quotes(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            c => c,
        })
        .collect()
}

fn strip(w: &str) -> &str {
    w.trim_matches(|c: char| !c.is_alphanumeric())
}

fn is_code(w: &str) -> bool {
    let core = strip(w);
    if w.starts_with("--") && core.len() > 1 {
        return true;
    }
    let has_alpha = core.chars().any(char::is_alphabetic);
    let has_digit = core.chars().any(|c| c.is_ascii_digit());
    (has_alpha && has_digit) || (has_alpha && core.contains(['-', '_', '.', '/']))
}

/// Splits `text` into alignment units, grouping expected terms, spoken number runs and
/// `no one` into single units (09 §3.1 steps A–B).
pub fn units(text: &str, terms: &[String]) -> Vec<Unit> {
    let text = fold_quotes(text);
    let raw: Vec<&str> = text.split_whitespace().collect();
    let mixed_case = text.chars().any(char::is_lowercase) && text.chars().any(char::is_uppercase);
    let term_words: Vec<Vec<String>> = terms
        .iter()
        .map(|t| {
            t.split_whitespace()
                .map(|w| strip(w).to_lowercase())
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .collect();
    let mut out = Vec::new();
    let mut i = 0;
    // A word starts a sentence at the start or after `.`, `?`, `!`.
    let mut sentence_start = true;
    while i < raw.len() {
        let w = raw[i];
        let low = strip(w).to_lowercase();
        if low.is_empty() {
            i += 1;
            continue;
        }
        // Expected terms, longest first.
        let mut matched = None;
        for tw in &term_words {
            let n = tw.len();
            if i + n <= raw.len()
                && raw[i..i + n]
                    .iter()
                    .zip(tw)
                    .all(|(a, b)| strip(a).to_lowercase() == *b)
                && matched.is_none_or(|m: usize| n > m)
            {
                matched = Some(n);
            }
        }
        let ends_sentence = |w: &str| w.ends_with(['.', '?', '!']);
        if let Some(n) = matched {
            let surface = raw[i..i + n].join(" ");
            out.push(Unit {
                key: raw[i..i + n]
                    .iter()
                    .map(|w| strip(w).to_lowercase())
                    .collect::<Vec<_>>()
                    .join(" "),
                class: Some(Critical::Term),
                light: false,
                surface,
            });
            sentence_start = ends_sentence(raw[i + n - 1]);
            i += n;
            continue;
        }
        // Written numbers.
        if let Some(v) = classify::written_value(w) {
            out.push(Unit {
                key: v,
                surface: w.to_owned(),
                class: Some(Critical::Number),
                light: false,
            });
            sentence_start = ends_sentence(w);
            i += 1;
            continue;
        }
        // Spoken number runs: number words with joiners between them; the longest prefix
        // that parses as exactly one value wins.
        if classify::is_number_word(&low) {
            let mut j = i + 1;
            while j < raw.len() {
                let lw = strip(raw[j]).to_lowercase();
                let joins = classify::is_number_word(&lw)
                    || lw == "percent"
                    || (classify::is_number_joiner(&lw)
                        && raw
                            .get(j + 1)
                            .is_some_and(|n| classify::is_number_word(&strip(n).to_lowercase())));
                if !joins || ends_sentence(raw[j - 1]) {
                    break;
                }
                j += 1;
            }
            let mut end = j;
            let value = loop {
                let run: Vec<String> = raw[i..end]
                    .iter()
                    .map(|w| strip(w).to_lowercase())
                    .collect();
                let refs: Vec<&str> = run.iter().map(String::as_str).collect();
                if let Some(v) = classify::spoken_value(&refs) {
                    break Some(v);
                }
                if end == i + 1 {
                    break None;
                }
                end -= 1;
            };
            if let Some(v) = value {
                out.push(Unit {
                    key: v,
                    surface: raw[i..end].join(" "),
                    class: Some(Critical::Number),
                    light: false,
                });
                sentence_start = ends_sentence(raw[end - 1]);
                i = end;
                continue;
            }
        }
        // `no one` is one negation unit.
        if low == "no"
            && raw
                .get(i + 1)
                .is_some_and(|n| strip(n).eq_ignore_ascii_case("one"))
        {
            out.push(Unit {
                key: "no one".into(),
                surface: raw[i..i + 2].join(" "),
                class: Some(Critical::Negation),
                light: false,
            });
            sentence_start = ends_sentence(raw[i + 1]);
            i += 2;
            continue;
        }
        let core = strip(w);
        let class = if classify::is_negation(core) {
            Some(Critical::Negation)
        } else if is_code(w) {
            Some(Critical::Code)
        } else if classify::is_quantifier(core) || MODALS.contains(&low.as_str()) {
            Some(Critical::Modal)
        } else if mixed_case
            && core.chars().filter(|c| c.is_alphabetic()).count() >= 2
            && core.chars().all(|c| !c.is_alphabetic() || c.is_uppercase())
        {
            // Acronym.
            Some(Critical::ProperName)
        } else if mixed_case
            && !sentence_start
            && core.chars().next().is_some_and(char::is_uppercase)
            && low != "i"
        {
            Some(Critical::ProperName)
        } else {
            None
        };
        out.push(Unit {
            light: class.is_none()
                && (ARTICLES.contains(&low.as_str()) || classify::is_filler(&low)),
            // Apostrophe style is minor (09 §3.3 allowlist): `dont` and `don't` align.
            key: low.replace('\'', ""),
            surface: w.to_owned(),
            class,
        });
        sentence_start = ends_sentence(w);
        i += 1;
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Match,
    Sub,
    Del,
    Ins,
}

/// Exact Wagner–Fischer alignment of unit keys with the `Match < Sub < Del < Ins`
/// tie-break; `(op, ref index, hyp index)` in order.
pub fn align(r: &[Unit], h: &[Unit]) -> Vec<(Op, Option<usize>, Option<usize>)> {
    let (n, m) = (r.len(), h.len());
    let mut d = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in 0..=n {
        d[at(i, 0)] = i as u32;
    }
    for j in 0..=m {
        d[at(0, j)] = j as u32;
    }
    for i in 1..=n {
        for j in 1..=m {
            let sub = d[at(i - 1, j - 1)] + u32::from(r[i - 1].key != h[j - 1].key);
            d[at(i, j)] = sub.min(d[at(i - 1, j)] + 1).min(d[at(i, j - 1)] + 1);
        }
    }
    let mut ops = Vec::with_capacity(n.max(m));
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        let cur = d[at(i, j)];
        if i > 0 && j > 0 {
            let same = r[i - 1].key == h[j - 1].key;
            if d[at(i - 1, j - 1)] + u32::from(!same) == cur {
                ops.push((
                    if same { Op::Match } else { Op::Sub },
                    Some(i - 1),
                    Some(j - 1),
                ));
                i -= 1;
                j -= 1;
                continue;
            }
        }
        if i > 0 && d[at(i - 1, j)] + 1 == cur {
            ops.push((Op::Del, Some(i - 1), None));
            i -= 1;
        } else {
            ops.push((Op::Ins, None, Some(j - 1)));
            j -= 1;
        }
    }
    ops.reverse();
    ops
}

/// Critical-word counts for CWER (09 §3.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CwerCounts {
    pub critical_ref: u32,
    pub substitutions: u32,
    pub deletions: u32,
    pub insertions: u32,
}

impl CwerCounts {
    pub fn errors(&self) -> u32 {
        self.substitutions + self.deletions + self.insertions
    }

    /// `None` when the reference holds no Class-A unit (the insertions still count in the
    /// corpus numerator).
    pub fn cwer(&self) -> Option<f64> {
        (self.critical_ref > 0).then(|| f64::from(self.errors()) / f64::from(self.critical_ref))
    }

    pub fn add(&mut self, o: &CwerCounts) {
        self.critical_ref += o.critical_ref;
        self.substitutions += o.substitutions;
        self.deletions += o.deletions;
        self.insertions += o.insertions;
    }
}

/// One hypothesis scored against the reference.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HypScore {
    pub cwer: CwerCounts,
    /// Weighted errors (09 §3.4).
    pub penalty: f64,
    pub negation_errors: u32,
    pub number_errors: u32,
    pub term_hits: u32,
    pub false_term_inserts: u32,
    /// The reference's first word is among the hypothesis' first two (09 §3.6).
    pub first_word_recalled: Option<bool>,
}

fn minor_only(r: &Unit, h: &Unit) -> bool {
    let bare = |s: &str| s.replace('\'', "");
    bare(&r.key) == bare(&h.key)
}

/// Scores `hyp` against `reference`. `terms` are the take's expected terms; `vocab` the
/// active vocabulary for false insertions (a term the reference lacks but the hypothesis
/// has).
pub fn score_hyp(reference: &str, hyp: &str, terms: &[String], vocab: &[String]) -> HypScore {
    let mut all_terms: Vec<String> = terms.to_vec();
    all_terms.extend(vocab.iter().cloned());
    let r = units(reference, &all_terms);
    let h = units(hyp, &all_terms);
    let ref_folded = fold_quotes(reference);
    let compare_case =
        ref_folded.chars().any(char::is_lowercase) && ref_folded.chars().any(char::is_uppercase);
    let compare_punct = ref_folded
        .chars()
        .any(|c| c.is_ascii_punctuation() && c != '\'' && c != '-');
    let mut s = HypScore {
        cwer: CwerCounts {
            critical_ref: r.iter().filter(|u| u.class.is_some()).count() as u32,
            ..CwerCounts::default()
        },
        ..HypScore::default()
    };
    let touches = |u: Option<&Unit>, c: Critical| u.is_some_and(|u| u.class == Some(c));
    for (op, ri, hi) in align(&r, &h) {
        let ru = ri.map(|i| &r[i]);
        let hu = hi.map(|i| &h[i]);
        let critical =
            ru.is_some_and(|u| u.class.is_some()) || hu.is_some_and(|u| u.class.is_some());
        let weight = match op {
            Op::Match => {
                let (Some(a), Some(b)) = (ru, hu) else {
                    continue;
                };
                // Same word: only casing or attached punctuation can differ (minor).
                let case_diff = compare_case
                    && a.class != Some(Critical::Number)
                    && strip(&a.surface) != strip(&b.surface);
                let apostrophe = a.class != Some(Critical::Number)
                    && strip(&a.surface).to_lowercase() != strip(&b.surface).to_lowercase();
                let punct = |s: &str| -> String {
                    s.chars()
                        .filter(|c| c.is_ascii_punctuation() && *c != '\'')
                        .collect()
                };
                let punct_diff = compare_punct && punct(&a.surface) != punct(&b.surface);
                if case_diff || punct_diff || apostrophe {
                    W_MINOR
                } else {
                    0.0
                }
            }
            _ if critical => W_SERIOUS,
            Op::Sub if ru.zip(hu).is_some_and(|(a, b)| minor_only(a, b)) => W_MINOR,
            _ if ru.is_some_and(|u| u.light) || hu.is_some_and(|u| u.light) => W_MINOR,
            _ => W_STANDARD,
        };
        s.penalty += weight;
        if op == Op::Match {
            continue;
        }
        match op {
            Op::Sub if critical => s.cwer.substitutions += 1,
            Op::Del if ru.is_some_and(|u| u.class.is_some()) => s.cwer.deletions += 1,
            Op::Ins if hu.is_some_and(|u| u.class.is_some()) => s.cwer.insertions += 1,
            _ => {}
        }
        if touches(ru, Critical::Negation) || touches(hu, Critical::Negation) {
            s.negation_errors += 1;
        }
        if touches(ru, Critical::Number) || touches(hu, Critical::Number) {
            s.number_errors += 1;
        }
    }
    let count = |us: &[Unit], key: &str| {
        us.iter()
            .filter(|u| u.class == Some(Critical::Term) && u.key == key)
            .count() as u32
    };
    for t in terms {
        let key = t
            .split_whitespace()
            .map(|w| strip(w).to_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        s.term_hits += count(&r, &key).min(count(&h, &key));
    }
    for v in vocab {
        let key = v
            .split_whitespace()
            .map(|w| strip(w).to_lowercase())
            .collect::<Vec<_>>()
            .join(" ");
        s.false_term_inserts += count(&h, &key).saturating_sub(count(&r, &key));
    }
    s.first_word_recalled = r
        .first()
        .map(|first| h.iter().take(2).any(|u| u.key == first.key));
    s
}

/// Occurrences of the expected terms in the reference (09 `term_expected`).
pub fn term_expected(reference: &str, terms: &[String]) -> u32 {
    let r = units(reference, terms);
    r.iter().filter(|u| u.class == Some(Critical::Term)).count() as u32
}

/// Grapheme edit counts for CER (09 §3.2): lowercase, whitespace collapsed to one space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CerCounts {
    pub ref_graphemes: u32,
    pub errors: u32,
}

impl CerCounts {
    pub fn cer(&self) -> Option<f64> {
        (self.ref_graphemes > 0).then(|| f64::from(self.errors) / f64::from(self.ref_graphemes))
    }
}

pub fn cer(reference: &str, hyp: &str) -> CerCounts {
    let norm = |s: &str| crate::score::tokens(s).join(" ");
    let (a, b) = (norm(reference), norm(hyp));
    let r: Vec<&str> = a.graphemes(true).collect();
    let h: Vec<&str> = b.graphemes(true).collect();
    let mut prev: Vec<u32> = (0..=h.len() as u32).collect();
    for (i, rg) in r.iter().enumerate() {
        let mut row = vec![i as u32 + 1; h.len() + 1];
        for (j, hg) in h.iter().enumerate() {
            row[j + 1] = (prev[j] + u32::from(rg != hg))
                .min(prev[j + 1] + 1)
                .min(row[j] + 1);
        }
        prev = row;
    }
    CerCounts {
        ref_graphemes: r.len() as u32,
        errors: prev[h.len()],
    }
}

/// Spoken structural instructions that may open a take and that cleanup turns into
/// structure (07 S5L triggers); they are not the first content word.
const STRUCTURAL_OPENERS: &[&[&str]] = &[
    &["numbered", "list"],
    &["bulleted", "list"],
    &["bullet", "list"],
    &["bullet", "points"],
    &["bullet", "point"],
    &["new", "paragraph"],
    &["new", "line"],
    // S5L list labels: "number one", "point one" (the number unit's key is its value).
    &["number", "1"],
    &["point", "1"],
    &["item", "1"],
    &["step", "1"],
    &["option", "1"],
];

/// Content units of a text: no closed-set fillers, no S0 markers, no leading structural
/// instruction or list label, and no list markers (`1.`, `-`, `•`).
fn content(text: &str) -> Vec<String> {
    let mut keys: Vec<String> = units(text, &[])
        .into_iter()
        .filter(|u| !classify::is_filler(&u.key))
        .filter(|u| {
            let s = u.surface.trim();
            // S0 markers such as `[BLANK_AUDIO]` are not words.
            !(s.starts_with('[')
                || s == "-"
                || s == "•"
                || s == "*"
                || (s.ends_with('.') && s[..s.len() - 1].parse::<u32>().is_ok()))
        })
        .map(|u| u.key)
        .collect();
    for opener in STRUCTURAL_OPENERS {
        if keys.len() >= opener.len() && keys.iter().zip(opener.iter()).all(|(k, o)| k == o) {
            keys.drain(..opener.len());
            break;
        }
    }
    keys
}

/// Cleanup deleted the raw text's first content word (09 §3.6 cleanup gate). An
/// approximation of 07's first content origin: after closed-set fillers and a leading
/// structural instruction, the raw text's first word must be among the first two content
/// words of the cleaned text (list markers skipped).
pub fn cleanup_deleted_first_word(raw: &str, cleaned: &str) -> bool {
    let Some(first) = content(raw).into_iter().next() else {
        return false;
    };
    !content(cleaned).iter().take(2).any(|k| *k == first)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    // 09 §3.1–§3.4 on named cases: value-equal numbers align as one unit (0 errors), a
    // value mismatch is one number error, a dropped negation is serious, articles and
    // fillers are minor, casing is ignored for an all-caps reference, an expected term
    // is hit, and a vocabulary term the reference lacks is a false insertion.
    #[test]
    fn scorer_cases() {
        let n = score_hyp("I need twenty five boxes", "I need 25 boxes", &[], &[]);
        assert_eq!((n.cwer.errors(), n.number_errors, n.penalty), (0, 0, 0.0));
        let m = score_hyp("I need fifteen boxes", "I need 50 boxes", &[], &[]);
        assert_eq!(
            (m.cwer.substitutions, m.number_errors, m.penalty),
            (1, 1, 1.0)
        );
        let neg = score_hyp("do not ship it", "do ship it", &[], &[]);
        assert_eq!(
            (neg.negation_errors, neg.cwer.deletions, neg.penalty),
            (1, 1, 1.0)
        );
        let art = score_hyp("ship the build", "ship build", &[], &[]);
        assert_eq!((art.cwer.errors(), art.penalty), (0, 0.25));
        let caps = score_hyp("AFTER EARLY NIGHTFALL", "After early nightfall", &[], &[]);
        assert_eq!(caps.penalty, 0.0);
        assert_eq!(caps.first_word_recalled, Some(true));
        let drop = score_hyp("AFTER EARLY NIGHTFALL", "early nightfall,", &[], &[]);
        assert_eq!((drop.penalty, drop.first_word_recalled), (0.5, Some(false)));
        let t = score_hyp(
            "ping the T3 Code thread",
            "ping the t3 code thread",
            &s(&["T3 Code"]),
            &[],
        );
        assert_eq!((t.term_hits, t.cwer.critical_ref), (1, 1));
        assert_eq!(term_expected("T3 Code and T3 Code", &s(&["T3 Code"])), 2);
        let f = score_hyp(
            "open the door",
            "open the Omarchy door",
            &[],
            &s(&["Omarchy"]),
        );
        assert_eq!((f.false_term_inserts, f.cwer.insertions), (1, 1));
        assert_eq!(
            cer("abc", "abd"),
            CerCounts {
                ref_graphemes: 3,
                errors: 1
            }
        );
        assert!(cleanup_deleted_first_word("um so we ship", "We ship"));
        assert!(!cleanup_deleted_first_word("um so we ship", "So we ship."));
        assert!(!cleanup_deleted_first_word(
            "numbered list: fix the fence, ship it",
            "1. Fix the fence\n2. Ship it"
        ));
        let apos = score_hyp("i dont want metal", "I don't want metal.", &[], &[]);
        assert_eq!((apos.negation_errors, apos.cwer.errors()), (0, 0));
    }
}
