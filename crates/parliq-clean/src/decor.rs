//! S8 style and S9 join: decorators recomputed every hold-back round (07 §S8, §S9).
//!
//! They read the *current view* (source plus surviving content patches) and emit patches
//! only over source bytes no content patch covers, at most one per token.

use parliq_core::text::{
    Authority, JoinOp, Patch, PatchClass, Reason, RuleId, Stage, StyleOp, rules,
};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Range;

use crate::pipeline::Ctx;
use crate::render::{self, Orig};
use crate::stages::{Content, mk, overlaps};
use crate::tokenize::{TokFlags, TokKind, Token, fold_word, tokenize, with_fold};
use crate::wordlists::{APOSTROPHE_STRIP, has};
use crate::{Style, Target};

#[derive(Clone, Debug)]
pub(crate) struct Deco {
    pub patch: Patch,
    pub bypass_local: bool,
}

/// A decorator veto key: `(rule, span)`.
pub(crate) type VetoKey = (RuleId, Range<u32>);

struct View {
    text: String,
    orig: Vec<Orig>,
    toks: Vec<Token>,
}

impl View {
    /// Source span when every byte of view token `vt` is a contiguous source copy.
    fn src_span(&self, vt: &Token) -> Option<Range<u32>> {
        let bytes = &self.orig[vt.span.start as usize..vt.span.end as usize];
        let Orig::Src(first) = *bytes.first()? else {
            return None;
        };
        for (k, b) in bytes.iter().enumerate() {
            if *b != Orig::Src(first + k as u32) {
                return None;
            }
        }
        Some(first..first + bytes.len() as u32)
    }

    /// Source position after view byte `i` (for insertions).
    fn src_after(&self, i: usize, content: &[&Patch]) -> u32 {
        match self.orig[i] {
            Orig::Src(s) => s + 1,
            Orig::Pat(p) => content[p as usize].span.end,
        }
    }
}

fn upper_first(s: &str) -> String {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) => c.to_uppercase().chain(cs).collect(),
        None => String::new(),
    }
}

fn lower_first(s: &str) -> String {
    let mut cs = s.chars();
    match cs.next() {
        Some(c) => c.to_lowercase().chain(cs).collect(),
        None => String::new(),
    }
}

struct TokEdit {
    text: String,
    ops: StyleOp,
    join: bool,
}

/// Computes the decorators for one chunk given the applied content patches.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decorators(
    cx: &Ctx,
    content: &Content,
    applied: &[&Patch],
    chunk: Range<u32>,
    first: bool,
    last: bool,
    vetoed: &[VetoKey],
) -> Vec<Deco> {
    let doc = cx.doc;
    let src = doc.src;
    let mut sorted: Vec<&Patch> = applied
        .iter()
        .copied()
        .filter(|p| p.span.start >= chunk.start && p.span.end <= chunk.end)
        .collect();
    render::sort_patches(&mut sorted);
    let mut view = View {
        text: String::new(),
        orig: Vec::new(),
        toks: Vec::new(),
    };
    if render::render(src, chunk.clone(), &sorted, &mut view.text, &mut view.orig).is_err() {
        return Vec::new();
    }
    tokenize(&view.text, &mut view.toks);
    let mut out: Vec<Deco> = Vec::new();
    let is_vetoed =
        |rule: &RuleId, span: &Range<u32>| vetoed.iter().any(|(r, s)| r == rule && s == span);
    let free = |span: &Range<u32>, out: &[Deco]| {
        !sorted.iter().any(|p| overlaps(&p.span, span))
            && !out.iter().any(|d| overlaps(&d.patch.span, span))
    };

    injected(cx, &sorted, &chunk, &is_vetoed, &mut out);

    let style_on = cx.cfg.stages.style && cx.style != Style::Verbatim;
    let caret_target = !matches!(cx.input.target, Target::Standalone { .. });
    let first_content_vt = view.toks.iter().position(Token::is_content);
    let src_tok = |span: &Range<u32>| {
        doc.tok_starting_at(span.start)
            .filter(|&i| doc.toks[i].span == *span)
    };
    let keep_case_term = |span: &Range<u32>| {
        doc.terms.iter().any(|t| {
            t.span.start <= span.start
                && span.end <= t.span.end
                && cx.rules.terms[t.term as usize].keep_case
        })
    };

    let mut edits: BTreeMap<u32, (Range<u32>, TokEdit)> = BTreeMap::new();
    if style_on {
        spacing(cx, &view, &chunk, first, last, &is_vetoed, &free, &mut out);
        for (vi, vt) in view.toks.iter().enumerate() {
            if vt.kind != TokKind::Word {
                continue;
            }
            let Some(span) = view.src_span(vt) else {
                continue;
            };
            let Some(si) = src_tok(&span) else {
                continue;
            };
            let st = &doc.toks[si];
            if st.kind != TokKind::Word || st.has(TokFlags::IN_QUOTE) || keep_case_term(&span) {
                continue;
            }
            let orig_text = st.text(src);
            // Borrowed until an op actually rewrites the word (most words stay as said).
            let mut text: Cow<str> = Cow::Borrowed(orig_text);
            let mut ops = StyleOp::empty();
            match cx.style {
                Style::Light => {
                    let first_word = first && Some(vi) == first_content_vt;
                    if vt.has(TokFlags::SENTENCE_START) && !(first_word && caret_target) {
                        let u = upper_first(&text);
                        if u != text {
                            text = Cow::Owned(u);
                            ops |= StyleOp::SENTENCE_CASE;
                        }
                    }
                    if with_fold(&text, |low| {
                        matches!(low, "i" | "i'm" | "i've" | "i'll" | "i'd")
                    }) {
                        let u = upper_first(&text);
                        if u != text {
                            text = Cow::Owned(u);
                            ops |= StyleOp::PRONOUN_I;
                        }
                    }
                }
                Style::AsIType => {
                    if !st.has(TokFlags::ACRONYM) && text.chars().any(char::is_uppercase) {
                        text = Cow::Owned(text.to_lowercase());
                        ops |= StyleOp::LOWERCASE;
                    }
                    if with_fold(&text, |low| has(APOSTROPHE_STRIP, low)) {
                        text =
                            Cow::Owned(text.chars().filter(|c| *c != '\'' && *c != '’').collect());
                        ops |= StyleOp::APOSTROPHE_STRIP;
                    }
                }
                Style::Verbatim => {}
            }
            if !ops.is_empty() && text != orig_text {
                edits.insert(
                    span.start,
                    (
                        span,
                        TokEdit {
                            text: text.into_owned(),
                            ops,
                            join: false,
                        },
                    ),
                );
            }
        }
    }

    // S9 first-letter case (Light and AIT, Caret / Continuation, first chunk only).
    let ctx_before: Option<&str> = match cx.input.target {
        Target::Caret(c) => Some(c.before),
        Target::Continuation { previous, .. } => Some(previous),
        Target::Standalone { .. } => None,
    };
    let join_on = cx.cfg.stages.join;
    if join_on
        && first
        && cx.style != Style::Verbatim
        && let (Some(before), Some(fv)) = (ctx_before, first_content_vt)
    {
        let vt = &view.toks[fv];
        if vt.kind == TokKind::Word
            && let Some(span) = view.src_span(vt)
            && let Some(si) = src_tok(&span)
            && !edits.contains_key(&span.start)
        {
            let st = &doc.toks[si];
            let prev = before
                .trim_end_matches(|c: char| {
                    c == ' ' || c == '\t' || matches!(c, '(' | '[' | '“' | '"' | '‘')
                })
                .chars()
                .next_back();
            let sentence = prev.is_none_or(|c| matches!(c, '.' | '!' | '?' | '\n'));
            let text = st.text(src);
            let low = fold_word(text);
            let protected_word = doc
                .terms
                .iter()
                .any(|t| t.span.start <= span.start && span.end <= t.span.end)
                || st.kind == TokKind::Code
                || st.has(TokFlags::ACRONYM)
                || low == "i"
                || low.starts_with("i'")
                || doc.prot.iter().any(|p| {
                    p.span == span && p.kind == parliq_core::text::ProtectedKind::AsrProperNoun
                })
                || st.has(TokFlags::IN_QUOTE)
                || keep_case_term(&span);
            let new = if sentence {
                if cx.style == Style::Light {
                    upper_first(text)
                } else {
                    lower_first(text)
                }
            } else if protected_word {
                text.to_string()
            } else {
                lower_first(text)
            };
            if new != text {
                edits.insert(
                    span.start,
                    (
                        span,
                        TokEdit {
                            text: new,
                            ops: StyleOp::empty(),
                            join: true,
                        },
                    ),
                );
            }
        }
    }

    for (_, (span, e)) in edits {
        let (stage, rule, reason) = if e.join {
            (
                Stage::S9Join,
                rules::JOIN_CASE,
                Reason::Join(JoinOp::FirstLetterCase),
            )
        } else {
            let rule = if e.ops.contains(StyleOp::APOSTROPHE_STRIP) {
                rules::STYLE_APOSTROPHE_STRIP
            } else if e.ops.contains(StyleOp::LOWERCASE) {
                rules::STYLE_LOWERCASE
            } else if e.ops.contains(StyleOp::SENTENCE_CASE) {
                rules::STYLE_SENTENCE_CASE
            } else {
                rules::STYLE_PRONOUN_I
            };
            (Stage::S8Style, rule, Reason::Style(e.ops))
        };
        if is_vetoed(&rule, &span) || !free(&span, &out) {
            continue;
        }
        out.push(Deco {
            patch: mk(
                span,
                e.text,
                stage,
                rule,
                PatchClass::Orthographic,
                Authority::Rule,
                reason,
                None,
            ),
            bypass_local: false,
        });
    }

    if style_on && last {
        final_period(
            cx, content, &view, &sorted, &chunk, &is_vetoed, &free, &mut out,
        );
    }
    if style_on && cx.style == Style::Light && !cx.single_line {
        paragraphs(cx, content, &view, &is_vetoed, &free, &mut out);
    }

    // S9 spaces (every style, Verbatim included).
    if join_on {
        if first && let Some(before) = ctx_before {
            let c = before.chars().next_back();
            let space = c.is_some_and(|c| {
                c.is_alphanumeric()
                    || matches!(
                        c,
                        '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '”' | '\''
                    )
            });
            let at = chunk.start..chunk.start;
            if space && !is_vetoed(&rules::JOIN_SPACE, &at) {
                out.push(Deco {
                    patch: mk(
                        at,
                        " ",
                        Stage::S9Join,
                        rules::JOIN_SPACE,
                        PatchClass::Whitespace,
                        Authority::Rule,
                        Reason::Join(JoinOp::LeadingSpace),
                        None,
                    ),
                    bypass_local: false,
                });
            }
        }
        if last && let Target::Caret(c) = cx.input.target {
            let at = chunk.end..chunk.end;
            if c.after.chars().next().is_some_and(char::is_alphanumeric)
                && !is_vetoed(&rules::JOIN_SPACE, &at)
            {
                out.push(Deco {
                    patch: mk(
                        at,
                        " ",
                        Stage::S9Join,
                        rules::JOIN_SPACE,
                        PatchClass::Whitespace,
                        Authority::Rule,
                        Reason::Join(JoinOp::TrailingSpace),
                        None,
                    ),
                    bypass_local: false,
                });
            }
        }
    }
    out
}

#[cfg(any(test, feature = "fault-inject"))]
fn injected(
    cx: &Ctx,
    content: &[&Patch],
    chunk: &Range<u32>,
    is_vetoed: &dyn Fn(&RuleId, &Range<u32>) -> bool,
    out: &mut Vec<Deco>,
) {
    use crate::InjectOp;
    let doc = cx.doc;
    for inj in &cx.cfg.inject {
        if !inj.stage.is_decorator() {
            continue;
        }
        let (span, repl) = match &inj.op {
            InjectOp::Replace { find, replace } => {
                let hay = &doc.src[chunk.start as usize..chunk.end as usize];
                let Some(p) = hay.find(find.as_str()) else {
                    continue;
                };
                let a = chunk.start + p as u32;
                (a..a + find.len() as u32, replace.clone())
            }
            InjectOp::DeleteWordRespawn => {
                let found = doc.toks.iter().rev().find(|t| {
                    t.kind == TokKind::Word
                        && t.span.start >= chunk.start
                        && t.span.end <= chunk.end
                        && !is_vetoed(&inj.rule, &t.span)
                        && !content.iter().any(|p| overlaps(&p.span, &t.span))
                });
                match found {
                    Some(t) => (t.span.clone(), String::new()),
                    None => continue,
                }
            }
        };
        if is_vetoed(&inj.rule, &span) || content.iter().any(|p| overlaps(&p.span, &span)) {
            continue;
        }
        out.push(Deco {
            patch: mk(
                span,
                repl,
                inj.stage,
                inj.rule.clone(),
                inj.class,
                Authority::Rule,
                Reason::Injected,
                None,
            ),
            bypass_local: inj.bypass_local,
        });
    }
}

#[cfg(not(any(test, feature = "fault-inject")))]
fn injected(
    _cx: &Ctx,
    _content: &[&Patch],
    _chunk: &Range<u32>,
    _is_vetoed: &dyn Fn(&RuleId, &Range<u32>) -> bool,
    _out: &mut Vec<Deco>,
) {
}

/// S8 spacing: no space before `, . ; : ! ? …`, no double spaces at seams, none at the
/// view's edges. Horizontal spaces only, never inside a quote.
#[allow(clippy::too_many_arguments)]
fn spacing(
    cx: &Ctx,
    view: &View,
    chunk: &Range<u32>,
    first: bool,
    last: bool,
    is_vetoed: &dyn Fn(&RuleId, &Range<u32>) -> bool,
    free: &dyn Fn(&Range<u32>, &[Deco]) -> bool,
    out: &mut Vec<Deco>,
) {
    let doc = cx.doc;
    let n = view.toks.len();
    let in_quote = |s: u32| doc.quotes.iter().any(|q| q.start < s && s < q.end);
    for (k, vt) in view.toks.iter().enumerate() {
        if vt.kind != TokKind::Space {
            continue;
        }
        let bytes: Vec<u32> = view.orig[vt.span.start as usize..vt.span.end as usize]
            .iter()
            .filter_map(|o| match o {
                Orig::Src(s) => Some(*s),
                Orig::Pat(_) => None,
            })
            .collect();
        if bytes.is_empty() || bytes.iter().any(|&s| in_quote(s)) {
            continue;
        }
        let next_punct = view.toks.get(k + 1).is_some_and(|t| {
            t.kind == TokKind::Punct
                && matches!(t.text(&view.text), "," | "." | ";" | ":" | "!" | "?" | "…")
        });
        let edge = (k == 0 && first) || (k + 1 == n && last);
        let doomed: Vec<u32> = if next_punct || edge {
            bytes.clone()
        } else if vt.span.len() > 1 {
            // Keep the first byte of a seam double space.
            let keep_first = matches!(view.orig[vt.span.start as usize], Orig::Src(_));
            if keep_first {
                bytes[1..].to_vec()
            } else {
                bytes.clone()
            }
        } else {
            Vec::new()
        };
        // Merge contiguous source bytes into spans.
        let mut spans: Vec<Range<u32>> = Vec::new();
        for s in doomed {
            match spans.last_mut() {
                Some(r) if r.end == s => r.end = s + 1,
                _ => spans.push(s..s + 1),
            }
        }
        for span in spans {
            if span.start < chunk.start || span.end > chunk.end {
                continue;
            }
            if is_vetoed(&rules::STYLE_SPACING, &span) || !free(&span, out) {
                continue;
            }
            out.push(Deco {
                patch: mk(
                    span,
                    "",
                    Stage::S8Style,
                    rules::STYLE_SPACING,
                    PatchClass::Whitespace,
                    Authority::Rule,
                    Reason::Style(StyleOp::SPACING),
                    None,
                ),
                bypass_local: false,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn final_period(
    cx: &Ctx,
    content: &Content,
    view: &View,
    sorted: &[&Patch],
    chunk: &Range<u32>,
    is_vetoed: &dyn Fn(&RuleId, &Range<u32>) -> bool,
    free: &dyn Fn(&Range<u32>, &[Deco]) -> bool,
    out: &mut Vec<Deco>,
) {
    let text = view.text.trim_end();
    if text.is_empty() {
        return;
    }
    let last_i = text.len() - text.chars().next_back().map_or(1, char::len_utf8);
    match cx.style {
        Style::Light => {
            let core = text.trim_end_matches(['"', '”', '\'', '’', ')', ']']);
            if core.ends_with(['.', '?', '!', ':', '…']) {
                return;
            }
            let words = view.toks.iter().filter(|t| t.kind == TokKind::Word).count();
            let last_content = view.toks.iter().rev().find(|t| t.is_content());
            if words < 3 || last_content.is_none_or(|t| t.kind == TokKind::Code) {
                return;
            }
            if content.ends_in_list_candidate {
                return;
            }
            let at = view.src_after(last_i, sorted);
            let span = at..at;
            if span.start > chunk.end
                || is_vetoed(&rules::STYLE_FINAL_PERIOD, &span)
                || !free(&span, out)
            {
                return;
            }
            out.push(Deco {
                patch: mk(
                    span,
                    ".",
                    Stage::S8Style,
                    rules::STYLE_FINAL_PERIOD,
                    PatchClass::Orthographic,
                    Authority::Rule,
                    Reason::Style(StyleOp::FINAL_PERIOD),
                    None,
                ),
                bypass_local: false,
            });
        }
        Style::AsIType => {
            if !text.ends_with('.') || text.ends_with("..") {
                return;
            }
            let Orig::Src(s) = view.orig[last_i] else {
                return;
            };
            let span = s..s + 1;
            if is_vetoed(&rules::STYLE_DROP_FINAL_PERIOD, &span) || !free(&span, out) {
                return;
            }
            out.push(Deco {
                patch: mk(
                    span,
                    "",
                    Stage::S8Style,
                    rules::STYLE_DROP_FINAL_PERIOD,
                    PatchClass::Orthographic,
                    Authority::Rule,
                    Reason::Style(StyleOp::DROP_FINAL_PERIOD),
                    None,
                ),
                bypass_local: false,
            });
        }
        Style::Verbatim => {}
    }
}

/// S8 Light paragraphs: takes ≥ 80 words, ≥ 1.5 s pause before a sentence, paragraph ≥ 45.
fn paragraphs(
    cx: &Ctx,
    content: &Content,
    view: &View,
    is_vetoed: &dyn Fn(&RuleId, &Range<u32>) -> bool,
    free: &dyn Fn(&Range<u32>, &[Deco]) -> bool,
    out: &mut Vec<Deco>,
) {
    let pc = cx.cfg.paragraph;
    let doc = cx.doc;
    let total = doc.toks.iter().filter(|t| t.kind == TokKind::Word).count() as u32;
    if total < pc.min_take_words {
        return;
    }
    let mut running = 0u32;
    let n = view.toks.len();
    for k in 0..n {
        let vt = &view.toks[k];
        if vt.kind == TokKind::Word {
            running += 1;
        }
        if vt.kind == TokKind::Newline {
            running = 0;
        }
        if !vt.has(TokFlags::SENT_END) || vt.kind != TokKind::Punct || k + 2 >= n {
            continue;
        }
        let sp = &view.toks[k + 1];
        let next = &view.toks[k + 2];
        if sp.kind != TokKind::Space || !next.is_content() {
            continue;
        }
        let (Some(space_src), Some(next_src)) = (view.src_span(sp), view.src_span(next)) else {
            continue;
        };
        let Some(ni) = doc.tok_starting_at(next_src.start) else {
            continue;
        };
        if content
            .lists
            .iter()
            .any(|l| l.region.start <= space_src.start && space_src.end <= l.region.end)
        {
            continue;
        }
        let pause = doc.pause_before(ni).unwrap_or(0);
        if pause >= pc.pause_samples && running >= pc.min_paragraph_words {
            if is_vetoed(&rules::STYLE_PARAGRAPH, &space_src) || !free(&space_src, out) {
                continue;
            }
            out.push(Deco {
                patch: mk(
                    space_src,
                    "\n\n",
                    Stage::S8Style,
                    rules::STYLE_PARAGRAPH,
                    PatchClass::Structural,
                    Authority::Rule,
                    Reason::Style(StyleOp::PARAGRAPH),
                    None,
                ),
                bypass_local: false,
            });
            running = 0;
        }
    }
}
