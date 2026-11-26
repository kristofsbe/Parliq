//! S3 · fillers (Hex semantics) and function-word stutters (07 §S3).

use parliq_core::text::{Authority, PatchClass, Reason, RuleId, Stage};
use std::borrow::Cow;
use std::ops::Range;

use super::{Content, mk};
use crate::doc::Doc;
use crate::pipeline::Ctx;
use crate::tokenize::{TokFlags, TokKind};
use crate::wordlists::{DUP_SET, has};

fn is_closer(c: char) -> bool {
    matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '”' | '…')
}

/// End of the filler's own trailing `,` / `…` / `...` (token index after it).
fn trailing_end(doc: &Doc, f: usize) -> usize {
    let src = doc.src;
    let n = doc.toks.len();
    let k = f + 1;
    if k < n && doc.toks[k].kind == TokKind::Punct {
        match doc.toks[k].text(src) {
            "," | "…" => return k + 1,
            "." if k + 2 < n
                && doc.toks[k + 1].text(src) == "."
                && doc.toks[k + 2].text(src) == "." =>
            {
                return k + 3;
            }
            _ => {}
        }
    }
    k
}

/// The S3 deletion span for the filler token `f`, given spans already deleted before it.
pub(crate) fn filler_span(
    doc: &Doc,
    f: usize,
    covered_before: &dyn Fn(&Range<u32>) -> bool,
) -> Range<u32> {
    let src = doc.src;
    let n = doc.toks.len();
    let te = trailing_end(doc, f);
    let filler_end = doc.toks[te - 1].span.end;
    // Line start: nothing but whitespace (or earlier deletions) before the filler.
    let prev_space = f > 0 && doc.toks[f - 1].kind == TokKind::Space;
    let line_start = match doc.prev_content(f) {
        None => true,
        Some(p) => {
            doc.toks[p].kind == TokKind::Newline
                || (prev_space && covered_before(&doc.toks[f - 1].span))
                || (!prev_space && covered_before(&(doc.toks[p].span.start..doc.toks[p].span.end)))
        }
    };
    if line_start {
        let mut end = filler_end;
        // The following whitespace, unless an earlier patch (an S2 command) owns it.
        if te < n && doc.toks[te].kind == TokKind::Space && !covered_before(&doc.toks[te].span) {
            end = doc.toks[te].span.end;
        }
        return doc.toks[f].span.start..end;
    }
    let mut start = doc.toks[f].span.start;
    if prev_space {
        start = doc.toks[f - 1].span.start;
    }
    let rest = &src[filler_end as usize..];
    let next = rest.trim_start_matches([' ', '\t']).chars().next();
    let reaches_end = filler_end as usize == src.len();
    if reaches_end || next.is_some_and(is_closer) {
        let comma_idx = if prev_space {
            f.checked_sub(2)
        } else {
            f.checked_sub(1)
        };
        if let Some(ci) = comma_idx
            && doc.toks[ci].kind == TokKind::Punct
            && doc.toks[ci].text(src) == ","
            && !covered_before(&doc.toks[ci].span)
        {
            start = doc.toks[ci].span.start;
        }
    }
    start..filler_end
}

/// Validated evidence for `filler.<w>` (07 §6.5): the span holds exactly one filler word
/// plus what the S3 span rule allows, and equals the re-derived span.
pub(crate) fn filler_span_ok(
    doc: &Doc,
    span: &Range<u32>,
    covered_before: &dyn Fn(&Range<u32>) -> bool,
) -> bool {
    let fillers: Vec<usize> = (0..doc.toks.len())
        .filter(|&i| {
            let t = &doc.toks[i];
            t.span.start >= span.start && t.span.end <= span.end && t.kind == TokKind::Word
        })
        .collect();
    let [f] = fillers[..] else {
        return false;
    };
    if !doc.toks[f].has(TokFlags::FILLER_FORM) || doc.toks[f].has(TokFlags::IN_QUOTE) {
        return false;
    }
    // No other content inside.
    if doc.toks.iter().any(|t| {
        t.span.start >= span.start
            && t.span.end <= span.end
            && (t.kind == TokKind::Number || t.kind == TokKind::Code)
    }) {
        return false;
    }
    filler_span(doc, f, covered_before) == *span
}

pub(super) fn run(cx: &Ctx, c: &mut Content) {
    let doc = cx.doc;
    // (b) Function-word stutters first: the later copy plus the separator before it. The
    // stage reads the current view, so closed-set fillers between the copies are part of
    // the separator ("the um the" is a stutter) and fall inside the deletion.
    for (a, b) in dup_pairs(doc) {
        let span = doc.toks[a].span.end..doc.toks[b].span.end;
        let rule = RuleId(Cow::Owned(format!("dup.{}", doc.low(b))));
        c.push(mk(
            span,
            "",
            Stage::S3Filler,
            rule,
            PatchClass::Deletion,
            Authority::Rule,
            Reason::Stutter,
            None,
        ));
    }
    // (a) Fillers (Hex semantics).
    for f in 0..doc.toks.len() {
        let t = &doc.toks[f];
        if t.kind != TokKind::Word || !t.has(TokFlags::FILLER_FORM) || t.has(TokFlags::IN_QUOTE) {
            continue;
        }
        let span = {
            let patches = &c.patches;
            let covered = |s: &Range<u32>| {
                patches
                    .iter()
                    .any(|p| p.span.start <= s.start && s.end <= p.span.end && !p.span.is_empty())
            };
            filler_span(doc, f, &covered)
        };
        let rule = RuleId(Cow::Owned(format!("filler.{}", doc.low(f))));
        c.push(mk(
            span,
            "",
            Stage::S3Filler,
            rule,
            PatchClass::Deletion,
            Authority::Rule,
            Reason::Filler,
            None,
        ));
    }
}

/// Re-derived stutter pairs (previous copy, later copy) per 07 §S3(b) and §6.5: the same
/// dup-set word, same sentence, separated only by whitespace, one `,` directly after the
/// first copy, and closed-set filler words (with their own `,` / `…`).
pub(crate) fn dup_pairs(doc: &Doc) -> Vec<(usize, usize)> {
    let src = doc.src;
    let n = doc.toks.len();
    let mut out = Vec::new();
    let protected = |i: usize| doc.protected_in(&doc.toks[i].span).next().is_some();
    for a in 0..n {
        if doc.toks[a].kind != TokKind::Word {
            continue;
        }
        let la = doc.low(a);
        if !has(DUP_SET, &la) {
            continue;
        }
        let mut k = a + 1;
        if k < n && doc.toks[k].kind == TokKind::Punct && doc.toks[k].text(src) == "," {
            k += 1;
        }
        let mut saw_space = false;
        while k < n {
            let t = &doc.toks[k];
            let filler = t.kind == TokKind::Word
                && t.has(TokFlags::FILLER_FORM)
                && !t.has(TokFlags::IN_QUOTE);
            let filler_punct = t.kind == TokKind::Punct
                && matches!(t.text(src), "," | "…")
                && doc.toks[k - 1].has(TokFlags::FILLER_FORM);
            if t.kind == TokKind::Space {
                saw_space = true;
            } else if !(filler || filler_punct) {
                break;
            }
            k += 1;
        }
        let b = k;
        if !saw_space
            || b >= n
            || doc.toks[b].kind != TokKind::Word
            || doc.toks[b - 1].kind != TokKind::Space
        {
            continue;
        }
        if doc.low(b) != la || doc.toks[a].sent != doc.toks[b].sent {
            continue;
        }
        if protected(a) || protected(b) {
            continue;
        }
        out.push((a, b));
    }
    out
}
