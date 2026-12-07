//! S4 · typed-class self-repair "X, sorry, Y" (07 §S4 R2). R1 removed, R3 is a Lab (off).

use parliq_core::text::{Authority, HeldBy, PatchClass, Reason, RepairClass, Stage, rules};
use std::ops::Range;

use super::{Content, mk};
use crate::canon;
use crate::doc::Doc;
use crate::itn;
use crate::pipeline::{Ctx, first_content_origin};
use crate::rules::{EntryKind, Rules};
use crate::tokenize::{TokFlags, TokKind, fold_word};
use crate::wordlists::{DAYPARTS, MONTHS, QUANTITY_WORDS, WEEKDAYS, has};

const CUES: &[&[&str]] = &[
    &["sorry"],
    &["i", "mean"],
    &["i", "meant"],
    &["no", "wait"],
    &["correction"],
    &["or", "rather"],
];
const SEP_PAUSE: u64 = 3_200;

/// A matched repair shape (token indexes).
#[derive(Clone, Debug)]
pub(crate) struct Shape {
    /// Content tokens before SEP_L, nearest last (up to 3).
    pub x_end: usize,
    pub cue: Range<usize>,
    pub y_start: usize,
}

fn content_run_back(doc: &Doc, end: usize, n: usize) -> Option<Vec<usize>> {
    let mut v = vec![end];
    let mut i = end;
    while v.len() < n {
        // Previous token must be a single space, then a content token.
        if i < 2 || doc.toks[i - 1].kind != TokKind::Space || !doc.toks[i - 2].is_content() {
            return None;
        }
        i -= 2;
        v.push(i);
    }
    v.reverse();
    Some(v)
}

fn content_run_fwd(doc: &Doc, start: usize, n: usize) -> Option<Vec<usize>> {
    let mut v = vec![start];
    let mut i = start;
    while v.len() < n {
        if i + 2 >= doc.toks.len()
            || doc.toks[i + 1].kind != TokKind::Space
            || !doc.toks[i + 2].is_content()
        {
            return None;
        }
        i += 2;
        v.push(i);
    }
    Some(v)
}

/// Classifies a run of content tokens as one class item (07 §S4 class table).
pub(crate) fn classify_run(doc: &Doc, rules: &Rules, run: &[usize]) -> Vec<RepairClass> {
    let mut out = Vec::new();
    let src = doc.src;
    let span = doc.toks[run[0]].span.start..doc.toks[run[run.len() - 1]].span.end;
    if run.len() == 1 {
        let t = &doc.toks[run[0]];
        let low = fold_word(t.text(src));
        match t.kind {
            TokKind::Number => {
                if t.text(src).contains('.') {
                    out.push(RepairClass::Version);
                }
                out.push(RepairClass::Number);
            }
            TokKind::Code => {
                let s = t.text(src);
                if s.chars().any(char::is_alphabetic)
                    && s.chars().any(|c| c.is_ascii_digit())
                    && s.chars().all(|c| c.is_alphanumeric() || c == '-')
                {
                    out.push(RepairClass::Version);
                }
            }
            TokKind::Word => {
                if has(QUANTITY_WORDS, &low) {
                    out.push(RepairClass::Number);
                }
                if has(WEEKDAYS, &low) {
                    out.push(RepairClass::Weekday);
                }
                if has(MONTHS, &low) {
                    out.push(RepairClass::Month);
                }
                if has(DAYPARTS, &low) {
                    out.push(RepairClass::DayPart);
                }
            }
            _ => {}
        }
    }
    if run.iter().all(|&i| doc.toks[i].kind == TokKind::Word) {
        let words: Vec<String> = run
            .iter()
            .flat_map(|&i| {
                fold_word(doc.text(i))
                    .split('-')
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect();
        let refs: Vec<&str> = words.iter().map(String::as_str).collect();
        if refs.iter().all(|w| itn::in_lexicon(w)) && itn::parse(&refs, false).is_some() {
            if refs.contains(&"point") {
                out.push(RepairClass::Version);
            }
            out.push(RepairClass::Number);
        }
    }
    let is_term = doc.terms.iter().any(|t| t.span == span)
        || doc.matches.iter().any(|(e, s)| {
            *s == span && matches!(rules.entries[*e].kind, EntryKind::Spelling { .. })
        });
    if is_term {
        out.push(RepairClass::Term);
    }
    out
}

/// Finds every repair shape in the source.
pub(crate) fn shapes(doc: &Doc) -> Vec<Shape> {
    let src = doc.src;
    let n = doc.toks.len();
    let mut out = Vec::new();
    for i in 0..n {
        if doc.toks[i].kind != TokKind::Word {
            continue;
        }
        let first = doc.low(i);
        if !matches!(first, "sorry" | "i" | "no" | "correction" | "or") {
            continue;
        }
        for cue in CUES {
            if cue[0] != first {
                continue;
            }
            let Some(run) = content_run_fwd(doc, i, cue.len()) else {
                continue;
            };
            if !run.iter().zip(cue.iter()).all(|(&k, w)| doc.low(k) == *w) {
                continue;
            }
            let cue_end = run[run.len() - 1];
            // SEP_L.
            let Some(p) = doc.prev_content(i) else {
                continue;
            };
            let pt = &doc.toks[p];
            let x_end =
                if pt.kind == TokKind::Punct && matches!(pt.text(src), "," | "—" | "–" | "-") {
                    match doc.prev_content(p) {
                        Some(x) if doc.toks[x].is_content() => x,
                        _ => continue,
                    }
                } else if pt.is_content() && doc.pause_before(i).is_some_and(|g| g >= SEP_PAUSE) {
                    p
                } else {
                    continue;
                };
            // SEP_R (optional).
            let Some(q) = doc.next_content(cue_end) else {
                continue;
            };
            let qt = &doc.toks[q];
            let y_start = if qt.kind == TokKind::Punct && matches!(qt.text(src), "," | "—") {
                match doc.next_content(q) {
                    Some(y) if doc.toks[y].is_content() => y,
                    _ => continue,
                }
            } else if qt.is_content() {
                q
            } else {
                continue;
            };
            out.push(Shape {
                x_end,
                cue: i..cue_end + 1,
                y_start,
            });
        }
    }
    out
}

pub(crate) enum Outcome {
    None,
    NegationDiff {
        x: Vec<usize>,
        y_start: usize,
    },
    Repair {
        x: Vec<usize>,
        y: Vec<usize>,
        class: RepairClass,
    },
}

fn has_pronoun(doc: &Doc, run: &[usize]) -> bool {
    run.iter().any(|&i| doc.toks[i].has(TokFlags::PRONOUN))
}

/// Applies the 07 §S4 outcome order (first match wins), except the first-word check,
/// which the caller does.
pub(crate) fn outcome(doc: &Doc, rules: &Rules, s: &Shape) -> Outcome {
    // 1. Refuse silently inside a quote or across sentences.
    if doc.toks[s.cue.start].has(TokFlags::IN_QUOTE)
        || doc.toks[s.x_end].sent != doc.toks[s.y_start].sent
    {
        return Outcome::None;
    }
    // 2. Negation difference.
    for n in 1..=3 {
        let (Some(x), Some(y)) = (
            content_run_back(doc, s.x_end, n),
            content_run_fwd(doc, s.y_start, n),
        ) else {
            continue;
        };
        let cx: Vec<String> = x
            .iter()
            .flat_map(|&i| canon::words(doc.text(i), None))
            .collect();
        let cy: Vec<String> = y
            .iter()
            .flat_map(|&i| canon::words(doc.text(i), None))
            .collect();
        let neg = |v: &[String]| v.iter().filter(|w| canon::is_negation(w)).count();
        let strip = |v: &[String]| -> Vec<String> {
            v.iter()
                .filter(|w| !canon::is_negation(w))
                .cloned()
                .collect()
        };
        if neg(&cx) != neg(&cy) && strip(&cx) == strip(&cy) && !strip(&cx).is_empty() {
            return Outcome::NegationDiff {
                x,
                y_start: s.y_start,
            };
        }
    }
    // 4. Same class, X without a pronoun (X and Y are maximal class items of 1–3 tokens).
    let x = (1..=3).rev().find_map(|n| {
        let r = content_run_back(doc, s.x_end, n)?;
        let c = classify_run(doc, rules, &r);
        (!c.is_empty()).then_some((r, c))
    });
    let y = (1..=3).rev().find_map(|n| {
        let r = content_run_fwd(doc, s.y_start, n)?;
        let c = classify_run(doc, rules, &r);
        (!c.is_empty()).then_some((r, c))
    });
    let (Some((xr, xc)), Some((yr, yc))) = (x, y) else {
        return Outcome::None;
    };
    let Some(class) = xc.iter().find(|c| yc.contains(c)).copied() else {
        return Outcome::None;
    };
    if has_pronoun(doc, &xr) {
        return Outcome::None;
    }
    // A negation right before X would land on Y: "Not Tuesday, sorry, Wednesday" must not
    // become "Not Wednesday". G2 can't see it (the `not` stays), so it's refused here, held.
    if doc.prev_content(xr[0]).is_some_and(|p| {
        doc.toks[p].kind == TokKind::Word
            && canon::words(doc.text(p), None)
                .iter()
                .any(|w| canon::is_negation(w))
    }) {
        return Outcome::NegationDiff {
            x: xr,
            y_start: s.y_start,
        };
    }
    Outcome::Repair {
        x: xr,
        y: yr,
        class,
    }
}

fn cue_text(doc: &Doc, s: &Shape) -> String {
    s.cue
        .clone()
        .filter(|&i| doc.toks[i].is_content())
        .map(|i| doc.low(i))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn run(cx: &Ctx, c: &mut Content) {
    let doc = cx.doc;
    let first = first_content_origin(doc, &c.patches, &|_| true);
    for s in shapes(doc) {
        match outcome(doc, cx.rules, &s) {
            Outcome::None => {}
            Outcome::NegationDiff { x, y_start } => {
                let span = doc.toks[x[0]].span.start..doc.toks[y_start].span.start;
                let abandoned = doc.toks[x[0]].span.start..doc.toks[x[x.len() - 1]].span.end;
                let p = mk(
                    span,
                    "",
                    Stage::S4Repair,
                    rules::REPAIR_TYPED,
                    PatchClass::Deletion,
                    Authority::Verified,
                    Reason::Repair {
                        abandoned,
                        cue: cue_text(doc, &s).into(),
                        class: RepairClass::NegationDiff,
                    },
                    None,
                );
                c.push_held(
                    p,
                    HeldBy::Refusal(rules::REPAIR_NEGATION_DIFF),
                    "repair would change a negation",
                );
            }
            Outcome::Repair { x, y, class } => {
                let span = doc.toks[x[0]].span.start..doc.toks[y[0]].span.start;
                let abandoned = doc.toks[x[0]].span.start..doc.toks[x[x.len() - 1]].span.end;
                let p = mk(
                    span,
                    "",
                    Stage::S4Repair,
                    rules::REPAIR_TYPED,
                    PatchClass::Deletion,
                    Authority::Verified,
                    Reason::Repair {
                        abandoned,
                        cue: cue_text(doc, &s).into(),
                        class,
                    },
                    None,
                );
                // 3. First content word (R2b): a repair at take start is emitted held.
                if first == Some(x[0]) {
                    c.push_held(
                        p,
                        HeldBy::Refusal(rules::REPAIR_FIRST_WORD),
                        "repair would drop your first word",
                    );
                } else {
                    c.push(p);
                }
            }
        }
    }
}

/// Validated evidence for `repair.typed` (07 §6.5): X and Y re-classify to the same
/// class, lie in one sentence, X has no pronoun, CUE is a cue, and the span matches.
pub(crate) fn revalidate(doc: &Doc, rules: &Rules, span: &Range<u32>) -> bool {
    shapes(doc).iter().any(|s| match outcome(doc, rules, s) {
        Outcome::Repair { x, y, .. } => {
            doc.toks[x[0]].span.start == span.start && doc.toks[y[0]].span.start == span.end
        }
        _ => false,
    })
}
