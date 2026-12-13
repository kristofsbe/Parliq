//! S5 · dictionary and user replacement rules: one pass, leftmost-longest, no chaining
//! (07 §S5).

use parliq_core::text::{
    Authority, Evidence, PatchClass, Reason, Stage, Suggestion, SuggestionWhy, TermVia, rules,
};
use std::ops::Range;

use super::{Content, mk, overlaps};
use crate::pipeline::Ctx;
use crate::rules::{EntryKind, fold_key};
use crate::tokenize::{TokFlags, TokKind};
use crate::{Style, Target};

fn upper_first(s: &str) -> String {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) => c.to_uppercase().chain(cs).collect(),
        None => String::new(),
    }
}

pub(super) fn run(cx: &Ctx, c: &mut Content) {
    let doc = cx.doc;
    let src = doc.src;
    let ait = cx.style == Style::AsIType;
    // Filter candidates first, then select leftmost-longest without overlaps.
    let code_partial = |span: &Range<u32>| {
        doc.toks.iter().any(|t| {
            t.kind == TokKind::Code
                && overlaps(&t.span, span)
                && !(span.start <= t.span.start && t.span.end <= span.end)
        })
    };
    let in_quote = |span: &Range<u32>| doc.quotes.iter().any(|q| overlaps(q, span));
    let mut last_end = 0u32;
    let mut taken: Vec<(usize, Range<u32>)> = Vec::new();
    for (e, span) in &doc.matches {
        if c.overlaps_any(span) || in_quote(span) || code_partial(span) {
            continue;
        }
        if span.start < last_end {
            continue;
        }
        // A spelling starting on the second word of "uh oh" or "uh huh" would
        // leave a lone "uh" that disappears on the next cleanup (C153).
        if cx.en
            && cx.cfg.stages.fillers
            && matches!(cx.rules.entries[*e].kind, EntryKind::Spelling { .. })
            && let Some(i) = doc.tok_starting_at(span.start)
            && i >= 2
            && super::s3_filler::interjection_at(doc, i - 2)
        {
            continue;
        }
        taken.push((*e, span.clone()));
        last_end = span.end;
    }
    let toks_in = |span: &Range<u32>| -> Vec<usize> {
        (0..doc.toks.len())
            .filter(|&i| {
                doc.toks[i].is_content()
                    && span.start <= doc.toks[i].span.start
                    && doc.toks[i].span.end <= span.end
            })
            .collect()
    };
    for (e, span) in taken {
        let entry = &cx.rules.entries[e];
        let text = &src[span.start as usize..span.end as usize];
        let toks = toks_in(&span);
        match entry.kind {
            EntryKind::Spelling { term } => {
                let t = &cx.rules.terms[term as usize];
                if entry.risky {
                    if !cx.has_conf {
                        c.suggestions.push(Suggestion {
                            span: span.clone(),
                            term: t.id,
                            why: SuggestionWhy::RiskyNoConfidence,
                        });
                        continue;
                    }
                    if toks.is_empty() || !toks.iter().all(|&i| doc.toks[i].has(TokFlags::LOW_CONF))
                    {
                        continue;
                    }
                }
                let out = t.output(ait);
                if out == text {
                    continue;
                }
                let conf = toks
                    .iter()
                    .filter_map(|&i| {
                        doc.toks[i]
                            .word
                            .and_then(|w| doc.timings[w as usize].confidence)
                    })
                    .fold(None, |a: Option<f32>, x| Some(a.map_or(x, |a| a.min(x))));
                c.push(mk(
                    span,
                    out,
                    Stage::S5Dictionary,
                    rules::DICT_SOUNDS_LIKE,
                    PatchClass::Lexical,
                    Authority::UserRule,
                    Reason::Term {
                        term: t.id,
                        via: TermVia::Spelling,
                    },
                    if entry.risky {
                        conf.map(Evidence::Confidence)
                    } else {
                        None
                    },
                ));
            }
            EntryKind::Protect { term } => {
                let t = &cx.rules.terms[term as usize];
                if ait {
                    let out = t.output(true);
                    if out == text {
                        continue;
                    }
                    let class = if fold_key(&out) == fold_key(text) {
                        PatchClass::Orthographic
                    } else {
                        PatchClass::Lexical
                    };
                    c.push(mk(
                        span,
                        out,
                        Stage::S5Dictionary,
                        rules::DICT_TYPED,
                        class,
                        Authority::Rule,
                        Reason::Term {
                            term: t.id,
                            via: TermVia::Typed,
                        },
                        None,
                    ));
                } else {
                    let out = &t.canonical;
                    if out == text || fold_key(out) != fold_key(text) {
                        continue;
                    }
                    let asr_cap = toks
                        .first()
                        .is_some_and(|&i| doc.toks[i].has(TokFlags::ASR_CAPITAL));
                    if !(t.multiword || !t.common || asr_cap) {
                        continue;
                    }
                    c.push(mk(
                        span,
                        out.as_str(),
                        Stage::S5Dictionary,
                        rules::DICT_RECASE,
                        PatchClass::Orthographic,
                        Authority::Rule,
                        Reason::Term {
                            term: t.id,
                            via: TermVia::Canonical,
                        },
                        None,
                    ));
                }
            }
            EntryKind::UserRule { rule } => {
                let r = &cx.rules.user_rules[rule as usize];
                let mut out = r.to.clone();
                // Light: a rule output that starts a sentence gets sentence case here,
                // because S8 never touches bytes a content patch covers.
                let starts_sentence = toks
                    .first()
                    .is_some_and(|&i| doc.toks[i].has(TokFlags::SENTENCE_START));
                let first_of_take = toks
                    .first()
                    .is_some_and(|&i| doc.toks[..i].iter().all(|t| !t.is_content()));
                let standalone = matches!(cx.input.target, Target::Standalone { .. });
                if cx.style == Style::Light && starts_sentence && (standalone || !first_of_take) {
                    out = upper_first(&out);
                }
                if out == text {
                    continue;
                }
                let class = if out.is_empty() {
                    PatchClass::Deletion
                } else {
                    PatchClass::Lexical
                };
                c.push(mk(
                    span,
                    out,
                    Stage::S5Dictionary,
                    rules::DICT_USER_RULE,
                    class,
                    Authority::UserRule,
                    Reason::UserRule { rule: r.id },
                    None,
                ));
            }
        }
    }
}
