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
    // Per-word folded letters and phonetic keys, plain and with a possessive `'s` / `’s`
    // stripped, as ranges into one arena (no per-word allocation).
    struct Wk {
        letters: Range<u32>,
        key: Range<u32>,
        letters_np: Range<u32>,
        key_np: Range<u32>,
        /// Byte length of the trailing possessive suffix in `src` (2 for `'s`, 4 for `’s`),
        /// or 0 when the word is not possessive.
        possessive_src_bytes: u32,
    }
    let possessive_src_len = |raw: &str| -> u32 {
        let mut chars = raw.chars();
        let Some(s) = chars.next_back() else { return 0 };
        if !matches!(s, 's' | 'S') {
            return 0;
        }
        let Some(apos) = chars.next_back() else {
            return 0;
        };
        if !matches!(apos, '\'' | '’') {
            return 0;
        }
        (apos.len_utf8() + s.len_utf8()) as u32
    };
    let mut arena = String::with_capacity(src.len() * 2);
    let push_letters = |arena: &mut String, w: &str| {
        let a = arena.len() as u32;
        arena.extend(w.chars().filter(|c| c.is_alphabetic()));
        a..arena.len() as u32
    };
    let push_key = |arena: &mut String, w: &str| {
        let a = arena.len() as u32;
        phonetic::metaphone_into(w, arena);
        a..arena.len() as u32
    };
    let wk: Vec<Wk> = words
        .iter()
        .map(|&i| {
            let low = doc.low(i);
            let raw = doc.toks[i].text(src);
            let possessive_src_bytes = if low.ends_with("'s") {
                possessive_src_len(raw)
            } else {
                0
            };
            let letters = push_letters(&mut arena, low);
            let key = push_key(&mut arena, low);
            let (key_np, letters_np) = if possessive_src_bytes > 0 {
                let np = &low[..low.len() - 2];
                (push_key(&mut arena, np), push_letters(&mut arena, np))
            } else {
                (key.clone(), letters.clone())
            };
            Wk {
                key,
                key_np,
                letters,
                letters_np,
                possessive_src_bytes,
            }
        })
        .collect();
    let at = |r: &Range<u32>| &arena[r.start as usize..r.end as usize];
    // Terms bucketed by the first char of their phonetic key (07 §S6 step 2), with their
    // letter and key lengths in chars.
    // (term index, letters length, key length) per term.
    type Bucket = Vec<(usize, usize, usize)>;
    let mut buckets: Vec<(char, Bucket)> = Vec::new();
    for (ti, t) in terms.iter().enumerate() {
        let Some(c) = t.phon_key.chars().next() else {
            continue;
        };
        let e = (ti, t.letters.chars().count(), t.phon_key.chars().count());
        match buckets.iter_mut().find(|(k, _)| *k == c) {
            Some((_, v)) => v.push(e),
            None => buckets.push((c, vec![e])),
        }
    }
    let thr = cx.cfg.snap.threshold;
    // Terms that can't reach `threshold - margin` are skipped without changing the
    // best/second-best decision (07 §S6 step 4).
    let floor = thr - cx.cfg.snap.margin;
    let mut cands: Vec<Cand> = Vec::new();
    let mut kbuf = String::new();
    let mut lbuf = String::new();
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
            let possessive_src_bytes = wk[wi + len - 1].possessive_src_bytes;
            let possessive = possessive_src_bytes > 0;
            // The run's key class decides its bucket; with no term in it nothing can score,
            // so skip building the run's key and letters.
            let Some(first_class) = wk[wi..wi + len].iter().enumerate().find_map(|(k, w)| {
                at(if k + 1 == len { &w.key_np } else { &w.key })
                    .chars()
                    .next()
            }) else {
                continue;
            };
            let bucket = buckets
                .iter()
                .find(|(c, _)| *c == first_class)
                .map_or(&[][..], |(_, v)| v.as_slice());
            if bucket.is_empty() {
                continue;
            }
            // One word reads its arena slices directly; longer runs concatenate.
            let (kspan, letters): (&str, &str) = if len == 1 {
                let w = &wk[wi];
                (at(&w.key_np), at(&w.letters_np))
            } else {
                kbuf.clear();
                lbuf.clear();
                for (k, w) in wk[wi..wi + len].iter().enumerate() {
                    let lastw = k + 1 == len;
                    kbuf.push_str(at(if lastw { &w.key_np } else { &w.key }));
                    lbuf.push_str(at(if lastw { &w.letters_np } else { &w.letters }));
                }
                (&kbuf, &lbuf)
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
            for &(ti, lb, kb) in bucket {
                let t = &terms[ti];
                if (la as f32 - lb as f32).abs() > 0.4 * (la.max(1) as f32) {
                    continue;
                }
                // Upper bounds from length differences alone (lev ≥ |Δlen|).
                let pb = 1.0 - ka.abs_diff(kb) as f32 / ka.max(kb).max(1) as f32;
                let ob = 1.0 - la.abs_diff(lb) as f32 / la.max(lb).max(1) as f32;
                if 0.6 * pb + 0.4 * ob < floor {
                    continue;
                }
                let phon = phonetic::similarity(kspan, &t.phon_key);
                if 0.6 * phon + 0.4 * ob < floor {
                    continue;
                }
                let orth = phonetic::similarity(letters, &t.letters);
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
            let end = doc.toks[last].span.end - possessive_src_bytes;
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
