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

pub(super) fn run(cx: &Ctx, c: &mut Content) {
    let doc = cx.doc;
    let n = doc.toks.len();
    let lex = |i: usize| {
        doc.toks[i].kind == TokKind::Word && gwords(doc.text(i)).iter().all(|w| itn::in_lexicon(w))
    };
    let mut i = 0;
    while i < n {
        if !lex(i) {
            i += 1;
            continue;
        }
        // Maximal run of lexicon words separated by single spaces.
        let mut run = vec![i];
        let mut j = i;
        while j + 2 < n && doc.toks[j + 1].kind == TokKind::Space && lex(j + 2) {
            j += 2;
            run.push(j);
        }
        i = j + 1;
        // Trim joiners off the edges.
        let w = |k: usize| doc.low(k);
        while let Some(&f) = run.first() {
            let fw = w(f);
            let bad_lead = matches!(
                fw.as_str(),
                "and" | "point" | "oh" | "per" | "cent" | "percent"
            ) || (fw == "a"
                && run.get(1).is_none_or(|&s| {
                    !matches!(
                        w(s).as_str(),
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
            if matches!(w(l).as_str(), "a" | "and" | "point" | "per") {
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
            && (matches!(w(x).as_str(), "or" | "to" | "through") || doc.text(x) == "-")
            && is_num_word(after_next)
        {
            continue;
        }
        let prev = doc.prev_content(first);
        let prev2 = prev.and_then(|x| doc.prev_content(x));
        if let Some(p) = prev
            && matches!(w(p).as_str(), "or" | "to" | "through")
            && is_num_word(prev2)
        {
            continue;
        }
        // 5. Negative numbers, quotes, code, terms and S5-claimed spans are skipped.
        if prev.is_some_and(|p| w(p) == "minus") {
            continue;
        }
        let span = doc.toks[first].span.start..doc.toks[last].span.end;
        if run.iter().any(|&k| doc.toks[k].has(TokFlags::IN_QUOTE))
            || doc
                .terms
                .iter()
                .any(|t| t.span.start < span.end && span.start < t.span.end)
            || c.overlaps_any(&span)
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
            doc.toks[p].kind == TokKind::Word && (has(YEAR_CUES, &pw) || has(MONTHS, &pw))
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
