//! S6 · phonetic snapping to vocabulary terms (07 §S6).

use parliq_core::text::{
    Authority, Evidence, PatchClass, ProtectedKind, Reason, Stage, Suggestion, SuggestionWhy,
    TermVia, rules,
};
use std::ops::Range;

use super::{Content, mk};
use crate::phonetic;
use crate::pipeline::Ctx;
use crate::tokenize::{TokFlags, TokKind, fold_word};

struct Cand {
    span: Range<u32>,
    term: usize,
    score: f32,
    phon: f32,
    orth: f32,
    gated: bool,
    possessive: bool,
}

pub(super) fn run(cx: &Ctx, c: &mut Content) {
    let doc = cx.doc;
    let src = doc.src;
    let terms = &cx.rules.terms;
    if terms.is_empty() {
        return;
    }
    let words: Vec<usize> = (0..doc.toks.len())
        .filter(|&i| doc.toks[i].kind == TokKind::Word)
        .collect();
    let n_words = words.len();
    let blocked = |i: usize| {
        let t = &doc.toks[i];
        t.has(TokFlags::NEGATION)
            || t.has(TokFlags::QUANTIFIER)
            || t.has(TokFlags::PRONOUN)
            || t.has(TokFlags::IN_QUOTE)
            || doc
                .protected_in(&t.span)
                .any(|p| p.kind != ProtectedKind::AsrProperNoun)
            || c.overlaps_any(&t.span)
    };
    let mut cands: Vec<Cand> = Vec::new();
    for (wi, &first) in words.iter().enumerate() {
        for len in 1..=3usize {
            if wi + len > n_words {
                break;
            }
            let run: Vec<usize> = words[wi..wi + len].to_vec();
            // Consecutive words separated by single spaces only.
            if run
                .windows(2)
                .any(|w| w[1] != w[0] + 2 || doc.toks[w[0] + 1].kind != TokKind::Space)
            {
                break;
            }
            if run.iter().any(|&i| blocked(i)) {
                break;
            }
            let last = run[len - 1];
            let mut text: String = run
                .iter()
                .map(|&i| fold_word(doc.text(i)))
                .collect::<Vec<_>>()
                .join(" ");
            let mut end = doc.toks[last].span.end;
            let possessive = text.ends_with("'s");
            if possessive {
                text.truncate(text.len() - 2);
                end -= 2;
            }
            let letters: String = text.chars().filter(|c| c.is_alphabetic()).collect();
            if letters.is_empty() {
                continue;
            }
            let kspan = phonetic::key(&text);
            let Some(first_class) = kspan.chars().next() else {
                continue;
            };
            let gate_any = run.iter().any(|&i| doc.toks[i].has(TokFlags::LOW_CONF))
                || !run.iter().any(|&i| doc.toks[i].has(TokFlags::COMMON));
            let mut scored: Vec<(usize, f32, f32, f32, bool)> = Vec::new();
            for (ti, t) in terms.iter().enumerate() {
                if !t.phon_key.starts_with(first_class) {
                    continue;
                }
                let (a, b) = (
                    letters.chars().count() as f32,
                    t.letters.chars().count() as f32,
                );
                if (a - b).abs() > 0.4 * a.max(1.0) {
                    continue;
                }
                if t.folded_forms.contains(&text) {
                    continue; // an exact form is S5's business
                }
                let phon = phonetic::similarity(&kspan, &t.phon_key);
                let orth = phonetic::similarity(&letters, &t.letters);
                let score = 0.6 * phon + 0.4 * orth;
                let on_screen = cx.input.screen_terms.contains(&t.id);
                scored.push((ti, score, phon, orth, gate_any || on_screen));
            }
            scored.sort_by(|a, b| b.1.total_cmp(&a.1));
            let Some(&(ti, score, phon, orth, gated)) = scored.first() else {
                continue;
            };
            if score < cx.cfg.snap.threshold {
                continue;
            }
            let second = scored.get(1).map_or(0.0, |s| s.1);
            if score - second < cx.cfg.snap.margin {
                continue;
            }
            let _ = first;
            cands.push(Cand {
                span: doc.toks[run[0]].span.start..end,
                term: ti,
                score,
                phon,
                orth,
                gated,
                possessive,
            });
        }
    }
    // Near misses become suggestions; gated candidates snap, best first, capped.
    let cap = (n_words as u32 * cx.cfg.snap.max_per_100).div_ceil(100) as usize;
    let mut gated: Vec<&Cand> = cands.iter().filter(|c| c.gated).collect();
    gated.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then(a.span.start.cmp(&b.span.start))
    });
    let mut applied = 0usize;
    for cd in gated {
        if applied >= cap {
            break;
        }
        let t = &terms[cd.term];
        let out = t.output(cx.ait());
        if src[cd.span.start as usize..cd.span.end as usize] == out {
            continue;
        }
        let pushed = c.push(mk(
            cd.span.clone(),
            out,
            Stage::S6Snap,
            rules::SNAP_PHONETIC,
            PatchClass::Lexical,
            Authority::Rule,
            Reason::Term {
                term: t.id,
                via: TermVia::Snap,
            },
            Some(Evidence::Phonetic {
                score: cd.score,
                phon: cd.phon,
                orth: cd.orth,
            }),
        ));
        if pushed.is_some() {
            applied += 1;
        }
        let _ = cd.possessive;
    }
    for cd in cands.iter().filter(|c| !c.gated) {
        if !c.suggestions.iter().any(|s| s.span == cd.span) {
            c.suggestions.push(Suggestion {
                span: cd.span.clone(),
                term: terms[cd.term].id,
                why: SuggestionWhy::SnapBelowGate { score: cd.score },
            });
        }
    }
}
