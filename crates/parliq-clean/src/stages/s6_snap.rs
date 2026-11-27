//! S6 · phonetic snapping to vocabulary terms (07 §S6).

use parliq_core::text::{
    Authority, Evidence, PatchClass, ProtectedKind, Reason, Stage, Suggestion, SuggestionWhy,
    TermVia, rules,
};
use std::ops::Range;

use super::{Content, mk};
use crate::phonetic;
use crate::pipeline::Ctx;
use crate::tokenize::{TokFlags, TokKind};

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
    // Per-word gate inputs, computed once (07 §S6 step 1).
    let blocked: Vec<bool> = words
        .iter()
        .map(|&i| {
            let t = &doc.toks[i];
            t.has(TokFlags::NEGATION)
                || t.has(TokFlags::QUANTIFIER)
                || t.has(TokFlags::PRONOUN)
                || t.has(TokFlags::IN_QUOTE)
                || doc.tok_protected_except(i, Some(ProtectedKind::AsrProperNoun))
                || c.overlaps_any(&t.span)
        })
        .collect();
    // Per-word folded letters and phonetic keys, plain and with a possessive `'s` stripped.
    struct Wk {
        letters: String,
        key: String,
        letters_np: String,
        key_np: String,
        possessive: bool,
    }
    let wk: Vec<Wk> = words
        .iter()
        .map(|&i| {
            let low = doc.low(i);
            let possessive = low.ends_with("'s");
            let np = if possessive {
                &low[..low.len() - 2]
            } else {
                low
            };
            let letters: String = low.chars().filter(|c| c.is_alphabetic()).collect();
            let key = phonetic::metaphone(low);
            let (key_np, letters_np) = if possessive {
                (
                    phonetic::metaphone(np),
                    np.chars().filter(|c| c.is_alphabetic()).collect(),
                )
            } else {
                (key.clone(), letters.clone())
            };
            Wk {
                key,
                key_np,
                letters,
                letters_np,
                possessive,
            }
        })
        .collect();
    // Terms bucketed by the first char of their phonetic key (07 §S6 step 2).
    let mut buckets: Vec<(char, Vec<usize>)> = Vec::new();
    for (ti, t) in terms.iter().enumerate() {
        let Some(c) = t.phon_key.chars().next() else {
            continue;
        };
        match buckets.iter_mut().find(|(k, _)| *k == c) {
            Some((_, v)) => v.push(ti),
            None => buckets.push((c, vec![ti])),
        }
    }
    let thr = cx.cfg.snap.threshold;
    // Terms that can't reach `threshold - margin` are skipped without changing the
    // best/second-best decision (07 §S6 step 4).
    let floor = thr - cx.cfg.snap.margin;
    let mut cands: Vec<Cand> = Vec::new();
    let mut kspan = String::new();
    let mut letters = String::new();
    let mut text = String::new();
    let mut scored: Vec<(usize, f32, f32, f32)> = Vec::new();
    for (wi, _) in words.iter().enumerate() {
        for len in 1..=3usize {
            if wi + len > n_words {
                break;
            }
            let run = &words[wi..wi + len];
            if len > 1 {
                let (a, b) = (run[len - 2], run[len - 1]);
                if b != a + 2 || doc.toks[a + 1].kind != TokKind::Space {
                    break;
                }
            }
            if blocked[wi + len - 1] {
                break;
            }
            let last = run[len - 1];
            let possessive = wk[wi + len - 1].possessive;
            kspan.clear();
            letters.clear();
            for (k, w) in wk.iter().enumerate().skip(wi).take(len) {
                let lastw = k + 1 == wi + len;
                kspan.push_str(if lastw { &w.key_np } else { &w.key });
                letters.push_str(if lastw { &w.letters_np } else { &w.letters });
            }
            let Some(first_class) = kspan.chars().next() else {
                continue;
            };
            if letters.is_empty() {
                continue;
            }
            // An acronym the ASR spelled in capitals (`GPU`) is as settled as a common word
            // (S2c finding: `GPU` snapped to `GPUI`).
            let gate_any = run.iter().any(|&i| doc.toks[i].has(TokFlags::LOW_CONF))
                || !run.iter().any(|&i| {
                    doc.toks[i].has(TokFlags::COMMON) || doc.toks[i].has(TokFlags::ACRONYM)
                });
            let on_screen_any = !cx.input.screen_terms.is_empty();
            let la = letters.chars().count();
            let ka = kspan.chars().count();
            scored.clear();
            let bucket = buckets
                .iter()
                .find(|(c, _)| *c == first_class)
                .map_or(&[][..], |(_, v)| v.as_slice());
            for &ti in bucket {
                let t = &terms[ti];
                let lb = t.letters.chars().count();
                if (la as f32 - lb as f32).abs() > 0.4 * (la.max(1) as f32) {
                    continue;
                }
                // Upper bounds from length differences alone (lev ≥ |Δlen|).
                let kb = t.phon_key.chars().count();
                let pb = 1.0 - ka.abs_diff(kb) as f32 / ka.max(kb).max(1) as f32;
                let ob = 1.0 - la.abs_diff(lb) as f32 / la.max(lb).max(1) as f32;
                if 0.6 * pb + 0.4 * ob < floor {
                    continue;
                }
                let phon = phonetic::similarity(&kspan, &t.phon_key);
                if 0.6 * phon + 0.4 * ob < floor {
                    continue;
                }
                let orth = phonetic::similarity(&letters, &t.letters);
                scored.push((ti, 0.6 * phon + 0.4 * orth, phon, orth));
            }
            if scored.is_empty() {
                continue;
            }
            scored.sort_by(|a, b| b.1.total_cmp(&a.1));
            let (ti, score, phon, orth) = scored[0];
            if score < thr {
                continue;
            }
            // An exact form is S5's business.
            text.clear();
            for (n, &k) in run.iter().enumerate() {
                if n > 0 {
                    text.push(' ');
                }
                text.push_str(doc.low(k));
            }
            if possessive {
                text.truncate(text.len() - 2);
            }
            if terms[ti].folded_forms.contains(&text) {
                continue;
            }
            let second = scored.get(1).map_or(0.0, |s| s.1);
            if score - second < cx.cfg.snap.margin {
                continue;
            }
            let on_screen = on_screen_any && cx.input.screen_terms.contains(&terms[ti].id);
            let mut end = doc.toks[last].span.end;
            if possessive {
                end -= 2;
            }
            cands.push(Cand {
                span: doc.toks[run[0]].span.start..end,
                term: ti,
                score,
                phon,
                orth,
                gated: gate_any || on_screen,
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
