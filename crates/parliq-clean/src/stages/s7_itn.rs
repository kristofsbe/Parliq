//! S7 · spoken numbers to digits, only with a four-step proof (07 §S7).

use parliq_core::text::{Authority, Evidence, NumKind, PatchClass, Reason, Stage, rules};

use super::{Content, mk};
use crate::itn;
use crate::pipeline::Ctx;
use crate::tokenize::{TokFlags, TokKind, fold_word};
use crate::wordlists::{MONTHS, YEAR_CUES, has};

fn gwords(s: &str) -> Vec<String> {
    fold_word(s).split('-').map(str::to_string).collect()
}

fn is_unit_ordinal(w: &str) -> bool {
    matches!(
        w,
        "first"
            | "second"
            | "third"
            | "fourth"
            | "fifth"
            | "sixth"
            | "seventh"
            | "eighth"
            | "ninth"
    )
}

pub(super) fn run(cx: &Ctx, c: &mut Content) {
    let doc = cx.doc;
    let n = doc.toks.len();
    // S7 reads the current view: a token deleted by an S3 filler patch is transparent
    // inside a run ("twenty um five" is one run). Tokens any other earlier patch owns
    // (S4, S5, S5L) cut runs instead of blocking them.
    let is_filler_patch = |p: &parliq_core::text::Patch| p.rule.as_str().starts_with("filler.");
    let (fillers, others): (
        Vec<&parliq_core::text::Patch>,
        Vec<&parliq_core::text::Patch>,
    ) = c.patches.iter().partition(|p| is_filler_patch(p));
    let transparent = doc.mark_within(fillers.iter().map(|p| &p.span));
    let owned: Vec<bool> = doc
        .toks
        .iter()
        .map(|t| others.iter().any(|p| super::overlaps(&p.span, &t.span)))
        .collect();
    let lex = |i: usize| doc.toks[i].kind == TokKind::Word && doc.lex[i] && !owned[i];
    let mut i = 0;
    while i < n {
        if !lex(i) {
            i += 1;
            continue;
        }
        // Maximal run of lexicon words separated by single spaces.
        let mut run = vec![i];
        let mut j = i;
        loop {
            let mut k = j + 1;
            let mut gap = false;
            while k < n && (doc.toks[k].kind == TokKind::Space || transparent[k]) {
                gap = true;
                k += 1;
            }
            if gap && k < n && lex(k) {
                j = k;
                run.push(j);
            } else {
                break;
            }
        }
        i = j + 1;
        // Trim joiners off the edges.
        let w = |k: usize| doc.low(k);
        while let Some(&f) = run.first() {
            let fw = w(f);
            let bad_lead = matches!(fw, "and" | "point" | "oh" | "per" | "cent" | "percent")
                || (fw == "a"
                    && run.get(1).is_none_or(|&s| {
                        !matches!(
                            w(s),
                            "hundred" | "thousand" | "million" | "billion" | "trillion"
                        )
                    }));
            if bad_lead {
                run.remove(0);
            } else {
                break;
            }
        }
        while let Some(&l) = run.last() {
            if matches!(w(l), "a" | "and" | "point" | "per" | "oh") {
                run.pop();
            } else {
                break;
            }
        }
        if run.is_empty() {
            continue;
        }
        let first = run[0];
        let last = run[run.len() - 1];
        let words: Vec<String> = run.iter().flat_map(|&k| gwords(doc.text(k))).collect();
        let refs: Vec<&str> = words.iter().map(String::as_str).collect();
        // 2. Ranges and approximations stay words.
        let next = doc.next_content(last);
        let after_next = next.and_then(|x| doc.next_content(x));
        let is_num_word = |k: Option<usize>| {
            k.is_some_and(|k| {
                doc.toks[k].kind == TokKind::Number
                    || gwords(doc.text(k)).iter().all(|g| itn::is_number_word(g))
            })
        };
        if let Some(x) = next
            && (matches!(w(x), "or" | "to" | "through") || doc.text(x) == "-")
            && is_num_word(after_next)
        {
            continue;
        }
        // 2b. Spoken ordinals stay words: a tens word before `first`…`ninth` ("the twenty
        // first of March", "our thirty fifth release"), and a trimmed `and` before one ("two
        // hundred and first"), would otherwise come out half digits ("20 first").
        let ordinal = |k: Option<usize>| k.is_some_and(|k| is_unit_ordinal(w(k)));
        let tens = refs.last().is_some_and(|l| {
            matches!(
                *l,
                "twenty" | "thirty" | "forty" | "fifty" | "sixty" | "seventy" | "eighty" | "ninety"
            )
        });
        if (tens && ordinal(next)) || (next.is_some_and(|x| w(x) == "and") && ordinal(after_next)) {
            continue;
        }
        let prev = doc.prev_content(first);
        let prev2 = prev.and_then(|x| doc.prev_content(x));
        if let Some(p) = prev
            && matches!(w(p), "or" | "to" | "through")
            && is_num_word(prev2)
        {
            continue;
        }
        // 5. Negative numbers, quotes, code, terms and S5-claimed spans are skipped.
        if prev.is_some_and(|p| w(p) == "minus") {
            continue;
        }
        let span = doc.toks[first].span.start..doc.toks[last].span.end;
        let inner_fillers: Vec<usize> = (0..c.patches.len())
            .filter(|&p| {
                is_filler_patch(&c.patches[p])
                    && span.start <= c.patches[p].span.start
                    && c.patches[p].span.end <= span.end
            })
            .collect();
        let blocked = c
            .patches
            .iter()
            .enumerate()
            .any(|(pi, p)| !inner_fillers.contains(&pi) && super::overlaps(&p.span, &span));
        if run.iter().any(|&k| doc.toks[k].has(TokFlags::IN_QUOTE))
            || doc
                .terms
                .iter()
                .any(|t| t.span.start < span.end && span.start < t.span.end)
            || blocked
        {
            continue;
        }
        // 4. Bare magnitudes stay words.
        if refs.len() == 2
            && matches!(refs[0], "a" | "one")
            && matches!(
                refs[1],
                "hundred" | "thousand" | "million" | "billion" | "trillion"
            )
        {
            continue;
        }
        let cue = prev.is_some_and(|p| {
            let pw = w(p);
            doc.toks[p].kind == TokKind::Word && (has(YEAR_CUES, pw) || has(MONTHS, pw))
        });
        let Some(proof) = itn::prove(&refs, cue) else {
            continue;
        };
        // 3. Small cardinals stay words (except decimals and percents).
        if proof.parsed.kind == NumKind::Cardinal
            && proof.parsed.value.parse::<u64>().is_ok_and(|v| v < 10)
        {
            continue;
        }
        let rule = match proof.parsed.kind {
            NumKind::Cardinal => rules::ITN_CARDINAL,
            NumKind::Decimal => rules::ITN_DECIMAL,
            NumKind::Percent => rules::ITN_PERCENT,
            NumKind::Year => rules::ITN_YEAR,
            NumKind::Magnitude => rules::ITN_MAGNITUDE,
        };
        let rendered = proof.parsed.rendered.clone();
        // The numeric patch subsumes the filler deletions inside its run.
        for &p in inner_fillers.iter().rev() {
            c.remove(p);
        }
        c.push(mk(
            span,
            rendered.clone(),
            Stage::S7Number,
            rule,
            PatchClass::Numeric,
            Authority::Rule,
            Reason::Number {
                value: rendered.clone().into(),
                kind: proof.parsed.kind,
            },
            Some(Evidence::NumberProof {
                parsed: proof.parsed.value.into(),
                rendered: rendered.into(),
                reparsed: proof.reparsed.into(),
                verbalised: proof.verbalised.into(),
            }),
        ));
    }
}
