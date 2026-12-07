//! Guards G0–G8 on one rendered candidate (07 §6.4 step 3–4, §6.5).
//!
//! Adapted from Hex and Inlay (MIT); see THIRD-PARTY.md.
//!
//! `verify` renders the candidate once, re-tokenizes those bytes with the S0 tokenizer and
//! judges exactly them. Each failure carries source and/or output evidence; the hold-back
//! loop maps evidence to culprit patches.

use crate::fasthash::FxHashMap;
use parliq_core::text::{
    Authority, Evidence, GuardId, ListRole, Patch, PatchClass, ProtectedKind, Reason, Stage,
};
use std::borrow::Cow;
use std::ops::Range;

use crate::align;
use crate::canon;
use crate::doc::{Item, items_with, lexicon_token, number_segments, written_value};
use crate::pipeline::{Ctx, first_content_origin};
use crate::render::{self, Orig};
use crate::rules::{EntryKind, fold_with_map};
use crate::tokenize::{TokFlags, TokKind, Token, fold_word, tokenize, with_fold};
use crate::wordlists::{FILLERS, OPENERS, PRONOUNS, QUANT, has};
use crate::{Style, doc::on_word_boundaries};

/// One patch of a candidate, with what the guard layer knows about it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CandPatch<'p> {
    pub patch: &'p Patch,
    /// Index into `Content::patches`, for content patches.
    pub content: Option<usize>,
    pub validated: bool,
    pub injected: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Failure {
    pub guard: GuardId,
    pub src: Vec<Range<u32>>,
    pub out: Vec<Range<usize>>,
    /// Candidate patch indexes blamed directly.
    pub direct: Vec<usize>,
    pub detail: String,
}

pub(crate) struct Verdict {
    pub text: String,
    pub orig: Vec<Orig>,
    pub failures: Vec<Failure>,
    pub render_bug: Option<String>,
    pub g7: bool,
    pub over_cap: bool,
    pub ran: [bool; 9],
}

impl Verdict {
    pub fn pass(&self) -> bool {
        self.failures.is_empty() && self.render_bug.is_none() && !self.over_cap
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum O {
    Ws,
    Copied(usize),
    /// Rewritten in place by an S8/S9 orthographic patch (candidate index).
    Ortho(usize, usize),
    Emitted(usize),
    Mixed(usize, usize),
    /// Patch bytes glued onto a source token the patch doesn't touch (a merge).
    Glued(usize),
    Bug,
}

impl O {
    fn src_tok(self) -> Option<usize> {
        match self {
            O::Copied(t) | O::Ortho(t, _) | O::Mixed(_, t) => Some(t),
            _ => None,
        }
    }
    fn patch(self) -> Option<usize> {
        match self {
            O::Ortho(_, p) | O::Emitted(p) | O::Mixed(p, _) => Some(p),
            _ => None,
        }
    }
}

pub(crate) struct Chunk {
    pub range: Range<u32>,
    pub first: bool,
}

/// An equivalence patch (07 §6.5): its source run and output run count as the same words.
fn equivalent(cx: &Ctx, cp: &CandPatch) -> bool {
    let p = cp.patch;
    if cp.injected || cp.content.is_none() {
        return false;
    }
    match p.stage {
        Stage::S5Dictionary => {
            (p.authority == Authority::UserRule && p.class != PatchClass::Deletion)
                || p.rule.as_str() == "dict.recase"
                || p.rule.as_str() == "dict.typed"
        }
        Stage::S6Snap => {
            matches!(p.evidence, Some(Evidence::Phonetic { score, .. }) if score >= cx.cfg.snap.threshold)
        }
        Stage::S7Number => matches!(p.evidence, Some(Evidence::NumberProof { .. })),
        _ => false,
    }
}

fn term_patch(p: &Patch) -> Option<parliq_core::TermId> {
    match (&p.reason, p.stage) {
        (Reason::Term { term, .. }, Stage::S5Dictionary | Stage::S6Snap) => Some(*term),
        _ => None,
    }
}

fn nl(s: &str) -> i64 {
    s.bytes().filter(|b| *b == b'\n').count() as i64
}

/// Validated authorised deletion or S2 command span (leaves `src′`).
fn leaves_src(cp: &CandPatch) -> bool {
    if !cp.validated {
        return false;
    }
    let p = cp.patch;
    p.rule.as_str().starts_with("cmd.") || p.class == PatchClass::Deletion
}

pub(crate) struct Ctxt<'a, 'c> {
    pub cx: &'a Ctx<'c>,
    pub chunk: &'a Chunk,
    pub cand: &'a [CandPatch<'a>],
    /// First content origin (chunk 0), from the emitted content patches.
    pub first_origin: Option<usize>,
    pub whitespace_only: bool,
}

pub(crate) fn verify(g: &Ctxt) -> Verdict {
    let src = g.cx.doc.src;
    let mut v = Verdict {
        text: String::new(),
        orig: Vec::new(),
        failures: Vec::new(),
        render_bug: None,
        g7: false,
        over_cap: false,
        ran: [false; 9],
    };
    let refs: Vec<&Patch> = g.cand.iter().map(|c| c.patch).collect();
    if let Err(e) = render::render(src, g.chunk.range.clone(), &refs, &mut v.text, &mut v.orig) {
        v.render_bug = Some(e);
        return v;
    }
    // The guards borrow the rendered bytes while recording failures into `v`.
    let out = std::mem::take(&mut v.text);
    let orig = std::mem::take(&mut v.orig);
    judge(g, &out, &orig, &mut v);
    v.text = out;
    v.orig = orig;
    v
}

/// Runs G0–G8 on one rendered candidate (`out` with byte origins `orig`).
fn judge(g: &Ctxt, out: &str, orig: &[Orig], v: &mut Verdict) {
    let doc = g.cx.doc;
    let mut otoks = Vec::new();
    tokenize(out, &mut otoks);
    let origins: Vec<O> = otoks.iter().map(|t| origin_of(g, t, orig)).collect();

    // src′: the chunk's non-whitespace source tokens minus validated removals.
    let removed: Vec<&Range<u32>> = g
        .cand
        .iter()
        .filter(|c| leaves_src(c))
        .map(|c| &c.patch.span)
        .collect();
    let in_chunk =
        |t: &Token| t.span.start >= g.chunk.range.start && t.span.end <= g.chunk.range.end;
    let removed_tok = doc.mark_within(removed.iter().copied());
    let srcp: Vec<usize> = (0..doc.toks.len())
        .filter(|&i| {
            let t = &doc.toks[i];
            !t.is_ws() && in_chunk(t) && !removed_tok[i]
        })
        .collect();
    let in_srcp = {
        let mut m = vec![false; doc.toks.len()];
        for &i in &srcp {
            m[i] = true;
        }
        m
    };

    // G0 · provenance.
    v.ran[0] = true;
    g0(g, out, orig, &otoks, &origins, v);
    if v.render_bug.is_some() {
        return;
    }
    // G5 · structure (also on the whitespace fast path).
    v.ran[5] = true;
    g5_ab(g, out, &otoks, &origins, &srcp, v);
    if v.render_bug.is_some() || g.whitespace_only {
        return;
    }
    let canon_src = canon_seq(g, &srcp, None, &otoks, &origins, out, false);
    let canon_out = canon_seq(g, &srcp, Some(()), &otoks, &origins, out, false);
    v.ran[1] = true;
    g1(g, &srcp, &in_srcp, out, &otoks, &origins, v);
    v.ran[2] = true;
    // Without an equivalence patch G5(c)/G8 align the same sequences as G2(b), so one
    // interning serves both (the LCS reads only id equality).
    let any_eq = g.cand.iter().any(|c| equivalent(g.cx, c));
    let shared = (!any_eq).then(|| intern(&canon_src, &canon_out));
    g2(g, &canon_src, &canon_out, shared.as_ref(), &otoks, v);
    v.ran[3] = true;
    g3(g, &in_srcp, out, &otoks, &origins, orig, &mut v.failures);
    v.ran[4] = true;
    g4(g, &canon_src, &canon_out, &otoks, &origins, v);
    v.ran[6] = true;
    g6(g, &in_srcp, orig, &mut v.failures);
    v.ran[7] = true;
    g7(g, &srcp, out, &otoks, &origins, v);
    // G5(c), G5(d) and G8 share one alignment.
    v.ran[8] = true;
    // Without an equivalence patch the collapsed sequences equal the plain ones.
    let collapsed;
    let (eq_src, eq_ids) = match shared {
        Some(ids) => (&canon_src, ids),
        None => {
            collapsed = canon_seq(g, &srcp, None, &otoks, &origins, out, true);
            let eq_out = canon_seq(g, &srcp, Some(()), &otoks, &origins, out, true);
            let ids = intern(&collapsed, &eq_out);
            (&collapsed, ids)
        }
    };
    g58(g, eq_src, (&eq_ids.0, &eq_ids.1), v);
    g5d(g, out, &otoks, &origins, v);
}

/// Origin of one output token (07 §6.4 step 3).
fn origin_of(g: &Ctxt, t: &Token, orig: &[Orig]) -> O {
    if t.is_ws() {
        return O::Ws;
    }
    let doc = g.cx.doc;
    let bytes = &orig[t.span.start as usize..t.span.end as usize];
    // One pass: distinct patches (at most two tracked), first/last source byte, contiguity.
    let mut pat: Option<u16> = None;
    let mut many_pats = false;
    let mut first_src: Option<u32> = None;
    let mut last_src: Option<u32> = None;
    let mut contiguous = true;
    for b in bytes {
        match *b {
            Orig::Src(s) => {
                if let Some(l) = last_src
                    && s != l + 1
                {
                    contiguous = false;
                }
                first_src.get_or_insert(s);
                last_src = Some(s);
            }
            Orig::Pat(p) => match pat {
                None => pat = Some(p),
                Some(q) if q != p => many_pats = true,
                _ => {}
            },
        }
    }
    let pats: &[u16] = match (pat, many_pats) {
        (_, true) => &[0, 0],
        (Some(_), false) => &[0],
        (None, _) => &[],
    };
    let tok_of = |a: u32, b: u32| {
        doc.tok_starting_at(a)
            .filter(|&i| doc.toks[i].span == (a..b))
    };
    let containing = |s: u32| {
        let k = doc.toks.partition_point(|t| t.span.end <= s);
        (k < doc.toks.len() && doc.toks[k].span.start <= s && !doc.toks[k].is_ws()).then_some(k)
    };
    match pats.len() {
        0 => {
            if !contiguous {
                return O::Bug;
            }
            match (first_src, last_src) {
                (Some(a), Some(b)) => tok_of(a, b + 1).map_or(O::Bug, O::Copied),
                _ => O::Bug,
            }
        }
        1 => {
            let pi = pat.map_or(0, usize::from);
            let p = g.cand[pi].patch;
            if first_src.is_none() {
                if p.stage.is_decorator()
                    && p.class == PatchClass::Orthographic
                    && let Some(st) = tok_of(p.span.start, p.span.end)
                {
                    return O::Ortho(st, pi);
                }
                return O::Emitted(pi);
            }
            if !contiguous {
                return O::Bug;
            }
            let (Some(a), Some(b)) = (first_src, last_src) else {
                return O::Bug;
            };
            match containing(a) {
                Some(st) if doc.toks[st].span.end > b => {
                    let ts = &doc.toks[st].span;
                    let touches = if p.span.is_empty() {
                        ts.start < p.span.start && p.span.start < ts.end
                    } else {
                        p.span.start < ts.end && ts.start < p.span.end
                    };
                    if touches {
                        O::Mixed(pi, st)
                    } else {
                        O::Glued(pi)
                    }
                }
                _ => O::Bug,
            }
        }
        _ => O::Bug,
    }
}

fn fail(
    v: &mut Verdict,
    guard: GuardId,
    src: Vec<Range<u32>>,
    out: Vec<Range<usize>>,
    direct: Vec<usize>,
    detail: impl Into<String>,
) {
    v.failures.push(Failure {
        guard,
        src,
        out,
        direct,
        detail: detail.into(),
    });
}

fn same_word(a: &str, b: &str) -> bool {
    let f = |s: &str| -> String { fold_word(s).chars().filter(|c| *c != '\'').collect() };
    f(a) == f(b)
}

fn g0(g: &Ctxt, out: &str, orig: &[Orig], otoks: &[Token], origins: &[O], v: &mut Verdict) {
    let cx = g.cx;
    let doc = cx.doc;
    for (k, o) in origins.iter().enumerate() {
        let t = &otoks[k];
        let text = t.text(out);
        match *o {
            O::Ws => {
                // Whitespace bytes from S3/S4 deletions are impossible; others are allowed.
                if let Some(Orig::Pat(p)) = orig.get(t.span.start as usize).copied() {
                    let s = g.cand[p as usize].patch.stage;
                    if matches!(s, Stage::S3Filler | Stage::S4Repair) {
                        fail(
                            v,
                            GuardId::G0Provenance,
                            vec![],
                            vec![],
                            vec![p as usize],
                            "would add text",
                        );
                    }
                }
            }
            O::Bug => {
                v.render_bug = Some(format!("output token {text:?} has no single origin"));
                return;
            }
            O::Copied(_) => {}
            O::Glued(p) => {
                fail(
                    v,
                    GuardId::G0Provenance,
                    vec![],
                    vec![],
                    vec![p],
                    "would merge words",
                );
            }
            O::Ortho(st, p) => {
                if !same_word(text, doc.text(st)) {
                    fail(
                        v,
                        GuardId::G0Provenance,
                        vec![],
                        vec![],
                        vec![p],
                        "would add text",
                    );
                }
            }
            O::Emitted(p) | O::Mixed(p, _) => {
                if !may_emit(g, p, text, *o) {
                    fail(
                        v,
                        GuardId::G0Provenance,
                        vec![],
                        vec![],
                        vec![p],
                        "would add text",
                    );
                }
            }
        }
    }
    // A whitespace patch touches whitespace only, on both sides (else the whitespace fast
    // path would skip the guards for a word edit).
    for (pi, cp) in g.cand.iter().enumerate() {
        let span_text = &doc.src[cp.patch.span.start as usize..cp.patch.span.end as usize];
        if cp.patch.class == PatchClass::Whitespace
            && !(cp.patch.replacement.chars().all(char::is_whitespace)
                && span_text.chars().all(char::is_whitespace))
        {
            fail(
                v,
                GuardId::G0Provenance,
                vec![],
                vec![],
                vec![pi],
                "would drop your words",
            );
        }
    }
    // First content word survives (chunk 0).
    if g.chunk.first
        && let Some(fco) = g.first_origin
    {
        let kept = origins.iter().any(|o| o.src_tok() == Some(fco))
            || origins.iter().any(|o| match o {
                O::Emitted(p) => {
                    let pp = g.cand[*p].patch;
                    matches!(
                        pp.stage,
                        Stage::S5Dictionary | Stage::S6Snap | Stage::S7Number
                    ) && pp.span.start <= doc.toks[fco].span.start
                        && doc.toks[fco].span.end <= pp.span.end
                }
                _ => false,
            });
        if !kept {
            fail(
                v,
                GuardId::G0Provenance,
                vec![doc.toks[fco].span.clone()],
                vec![],
                vec![],
                "would drop your first word",
            );
        }
    }
}

fn same_but_first_case(a: &str, b: &str) -> bool {
    let mut x = a.chars();
    let mut y = b.chars();
    match (x.next(), y.next()) {
        (Some(p), Some(q)) => p.to_lowercase().eq(q.to_lowercase()) && x.as_str() == y.as_str(),
        _ => false,
    }
}

fn may_emit(g: &Ctxt, pi: usize, text: &str, o: O) -> bool {
    let cx = g.cx;
    let cp = &g.cand[pi];
    let p = cp.patch;
    match p.stage {
        Stage::S3Filler | Stage::S4Repair => false,
        Stage::S2Command => text.trim().is_empty(),
        Stage::S5Dictionary | Stage::S6Snap | Stage::S7Number if cp.injected => true,
        // Content stages are judged on the whole replacement: its entry's configured
        // output (first letter may carry sentence case), the term form, the rendered number.
        Stage::S5Dictionary => {
            let r = &*p.replacement;
            match &p.reason {
                Reason::Term { term, .. } => cx.rules.term_by_id(*term).is_some_and(|t| {
                    let outp = t.output(cx.ait());
                    r == outp || (p.rule.as_str() == "dict.recase" && r == t.canonical)
                }),
                Reason::UserRule { rule } => cx
                    .rules
                    .user_rules
                    .iter()
                    .find(|u| u.id == *rule)
                    .is_some_and(|u| r == u.to || same_but_first_case(r, &u.to)),
                _ => false,
            }
        }
        Stage::S6Snap => match &p.reason {
            Reason::Term { term, .. } => cx
                .rules
                .term_by_id(*term)
                .is_some_and(|t| *p.replacement == t.output(cx.ait())),
            _ => false,
        },
        Stage::S7Number => match &p.evidence {
            Some(Evidence::NumberProof { rendered, .. }) => p.replacement == *rendered,
            _ => false,
        },
        Stage::S5List => {
            cp.validated
                && (text == ":"
                    || text == "-"
                    || text == "."
                    || text.chars().all(|c| c.is_ascii_digit()))
        }
        Stage::S8Style => {
            // Same word with different case or no apostrophe, a terminal '.', spaces.
            if text == "." {
                return true;
            }
            let covered: Vec<&Token> = cx
                .doc
                .toks
                .iter()
                .filter(|t| {
                    t.span.start >= p.span.start && t.span.end <= p.span.end && t.is_content()
                })
                .collect();
            let _ = o;
            covered.iter().any(|t| same_word(text, t.text(cx.doc.src)))
        }
        Stage::S9Join => {
            let covered = cx.doc.toks.iter().find(|t| {
                t.span.start >= p.span.start && t.span.end <= p.span.end && t.is_content()
            });
            covered.is_some_and(|t| same_word(text, t.text(cx.doc.src)))
        }
    }
}

/// One canonical word of `src′` or `out`.
#[derive(Clone, Debug)]
struct CW<'c> {
    word: Cow<'c, str>,
    /// Source token (src side) or output token (out side).
    tok: usize,
    /// Weight for equivalence tokens (number of source words they stand for).
    weight: u32,
    /// Sentence/unit id (src side only).
    unit: u32,
    /// Candidate patch for an equivalence token.
    eq: Option<usize>,
}

/// Canonical content words. `out_side = None` → `src′`; equivalence collapse when `eq`.
#[allow(clippy::too_many_arguments)]
fn canon_seq<'c>(
    g: &Ctxt<'_, 'c>,
    srcp: &[usize],
    out_side: Option<()>,
    otoks: &[Token],
    origins: &[O],
    out: &str,
    eq: bool,
) -> Vec<CW<'c>> {
    let cx = g.cx;
    let doc: &'c crate::doc::Doc<'c> = cx.doc;
    let eqs: Vec<usize> = if eq {
        (0..g.cand.len())
            .filter(|&i| equivalent(cx, &g.cand[i]))
            .collect()
    } else {
        Vec::new()
    };
    let mut seq: Vec<CW> = Vec::new();
    if out_side.is_none() {
        for &i in srcp {
            let t = &doc.toks[i];
            if !t.is_content() {
                continue;
            }
            let (ws, nw) = doc.canon_words(i);
            let words = &ws[..nw];
            if let Some(&p) = eqs.iter().find(|&&p| {
                let s = &g.cand[p].patch.span;
                s.start < t.span.end && t.span.start < s.end
            }) {
                if let Some(last) = seq.last_mut()
                    && last.eq == Some(p)
                {
                    last.weight += words.len() as u32;
                    continue;
                }
                seq.push(CW {
                    word: Cow::Owned(format!("\u{1}eq{p}")),
                    tok: i,
                    weight: words.len() as u32,
                    unit: t.sent,
                    eq: Some(p),
                });
                continue;
            }
            for w in words {
                seq.push(CW {
                    word: Cow::Borrowed(*w),
                    tok: i,
                    weight: 1,
                    unit: t.sent,
                    eq: None,
                });
            }
        }
    } else {
        for (k, t) in otoks.iter().enumerate() {
            if !t.is_content() {
                continue;
            }
            let o = origins[k];
            if let Some(p) = o.patch()
                && eqs.contains(&p)
                && !matches!(o, O::Ortho(..))
            {
                if seq.last().is_some_and(|l| l.eq == Some(p)) {
                    continue;
                }
                seq.push(CW {
                    word: Cow::Owned(format!("\u{1}eq{p}")),
                    tok: k,
                    weight: 1,
                    unit: 0,
                    eq: Some(p),
                });
                continue;
            }
            if let O::Copied(s) = o {
                // A plain copy has its source token's canonical words.
                let (ws, nw) = doc.canon_words(s);
                for w in &ws[..nw] {
                    seq.push(CW {
                        word: Cow::Borrowed(*w),
                        tok: k,
                        weight: 1,
                        unit: 0,
                        eq: None,
                    });
                }
                continue;
            }
            let src_form = o.src_tok().map(|s| doc.text(s));
            for w in token_words(t.text(out), t.kind, src_form) {
                seq.push(CW {
                    word: Cow::Owned(w),
                    tok: k,
                    weight: 1,
                    unit: 0,
                    eq: None,
                });
            }
        }
    }
    seq
}

fn token_words(text: &str, kind: TokKind, src_form: Option<&str>) -> Vec<String> {
    match kind {
        TokKind::Word => canon::words(text, src_form),
        _ => vec![text.to_string()],
    }
}

fn intern(a: &[CW], b: &[CW]) -> (Vec<u32>, Vec<u32>) {
    let mut map: FxHashMap<&str, u32> =
        FxHashMap::with_capacity_and_hasher(a.len() + 8, Default::default());
    let mut x = Vec::with_capacity(a.len());
    for c in a {
        let n = map.len() as u32;
        x.push(*map.entry(c.word.as_ref()).or_insert(n));
    }
    let mut y = Vec::with_capacity(b.len());
    for c in b {
        let n = map.len() as u32;
        y.push(*map.entry(c.word.as_ref()).or_insert(n));
    }
    (x, y)
}

/// Interns the words at `ai` in `a` and `bi` in `b`.
fn intern_idx(a: &[CW], ai: &[usize], b: &[CW], bi: &[usize]) -> (Vec<u32>, Vec<u32>) {
    let mut map: FxHashMap<&str, u32> =
        FxHashMap::with_capacity_and_hasher(ai.len() + 8, Default::default());
    let mut x = Vec::with_capacity(ai.len());
    for &i in ai {
        let n = map.len() as u32;
        x.push(*map.entry(a[i].word.as_ref()).or_insert(n));
    }
    let mut y = Vec::with_capacity(bi.len());
    for &i in bi {
        let n = map.len() as u32;
        y.push(*map.entry(b[i].word.as_ref()).or_insert(n));
    }
    (x, y)
}

fn src_span(g: &Ctxt, tok: usize) -> Range<u32> {
    g.cx.doc.toks[tok].span.clone()
}

/// A source token is still present in the output (copied or rewritten in place).
fn src_present(origins: &[O], tok: usize) -> bool {
    origins.iter().any(|o| o.src_tok() == Some(tok))
}

/// An output token that isn't a plain copy (emitted or mixed by a patch).
fn out_new(o: O) -> bool {
    matches!(o, O::Emitted(_) | O::Mixed(..))
}

#[allow(clippy::too_many_arguments)]
fn g1(
    g: &Ctxt,
    srcp: &[usize],
    in_srcp: &[bool],
    out: &str,
    otoks: &[Token],
    origins: &[O],
    v: &mut Verdict,
) {
    let cx = g.cx;
    let doc = cx.doc;
    let term_patches: Vec<&Range<u32>> = g
        .cand
        .iter()
        .filter(|c| term_patch(c.patch).is_some())
        .map(|c| &c.patch.span)
        .collect();
    // Per source token, once: inside a vocabulary term or a term patch.
    let mut src_in_term = doc.mark_within(
        doc.terms
            .iter()
            .map(|s| &s.span)
            .chain(term_patches.iter().copied()),
    );
    for (m, t) in src_in_term.iter_mut().zip(&doc.toks) {
        *m &= !t.is_ws();
    }
    let s7_spans: Vec<&Range<u32>> = g
        .cand
        .iter()
        .filter(|c| {
            c.patch.stage == Stage::S7Number
                && matches!(c.patch.evidence, Some(Evidence::NumberProof { .. }))
        })
        .map(|c| &c.patch.span)
        .collect();
    // Source side.
    let keep_src =
        |i: usize| in_srcp[i] && !src_in_term[i] && !filler_or_own_punct(&doc.toks, doc.src, i);
    let src_idx: Vec<usize> = (0..doc.toks.len())
        .filter(|&i| !doc.toks[i].is_ws() && keep_src(i))
        .collect();
    let src_items = doc.items_where(keep_src);
    let src_nums = extract(&src_items);
    // Output side.
    let masked: Vec<bool> = origins
        .iter()
        .map(|&o| {
            o.patch().is_some_and(|p| {
                let cp = &g.cand[p];
                term_patch(cp.patch).is_some()
                    || (cp.validated && s5l_role(cp.patch) == Some(ListRole::Marker))
            }) || o.src_tok().is_some_and(|s| src_in_term[s])
        })
        .collect();
    let masked_out = |k: usize| masked[k];
    let out_idx: Vec<usize> = (0..otoks.len())
        .filter(|&k| !otoks[k].is_ws() && !masked_out(k) && !filler_or_own_punct(otoks, out, k))
        .collect();
    // A plain copy of a source word has that word's text, so its lexicon test is cached.
    let out_lex = |k: usize| match origins[k] {
        O::Copied(s) if doc.toks[s].kind == TokKind::Word => doc.lex[s],
        _ => lexicon_token(otoks[k].text(out)),
    };
    let out_items = items_with(
        out,
        otoks,
        |k| !masked_out(k) && !filler_or_own_punct(otoks, out, k),
        out_lex,
    );
    let out_nums = extract(&out_items);
    let sv: Vec<&(String, bool)> = src_nums.iter().map(|(v, _)| v).collect();
    let ov: Vec<&(String, bool)> = out_nums.iter().map(|(v, _)| v).collect();
    if sv != ov {
        let k = sv
            .iter()
            .zip(ov.iter())
            .position(|(a, b)| a != b)
            .unwrap_or(sv.len().min(ov.len()));
        let srcs: Vec<Range<u32>> = src_nums
            .get(k)
            .map(|(_, r)| {
                r.clone()
                    .map(|ii| src_span(g, src_idx[ii]))
                    .filter(|s| {
                        doc.tok_starting_at(s.start)
                            .is_some_and(|t| !src_present(origins, t))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let outs: Vec<Range<usize>> = out_nums
            .get(k)
            .map(|(_, r)| {
                r.clone()
                    .filter(|&ii| out_new(origins[out_idx[ii]]))
                    .map(|ii| {
                        let t = &otoks[out_idx[ii]];
                        t.span.start as usize..t.span.end as usize
                    })
                    .collect()
            })
            .unwrap_or_default();
        let verb = match sv.len().cmp(&ov.len()) {
            std::cmp::Ordering::Less => "add",
            std::cmp::Ordering::Greater => "remove",
            std::cmp::Ordering::Equal => "change",
        };
        fail(
            v,
            GuardId::G1Numbers,
            srcs,
            outs,
            vec![],
            format!("would {verb} a number"),
        );
    }
    // QUANT words.
    let sq: Vec<(String, usize)> = srcp
        .iter()
        .filter(|&&i| doc.toks[i].kind == TokKind::Word && !src_in_term[i])
        .filter(|&&i| {
            !s7_spans
                .iter()
                .any(|s| s.start <= doc.toks[i].span.start && doc.toks[i].span.end <= s.end)
        })
        .filter(|&&i| has(QUANT, doc.low(i)))
        .map(|&i| (doc.low(i).to_string(), i))
        .collect();
    let oq: Vec<(String, usize)> = (0..otoks.len())
        .filter(|&k| otoks[k].kind == TokKind::Word && !masked_out(k))
        .filter(|&k| with_fold(otoks[k].text(out), |w| has(QUANT, w)))
        .map(|k| (fold_word(otoks[k].text(out)), k))
        .collect();
    let sw: Vec<&String> = sq.iter().map(|x| &x.0).collect();
    let ow: Vec<&String> = oq.iter().map(|x| &x.0).collect();
    if sw != ow {
        let srcs = sq
            .iter()
            .filter(|(_, i)| !src_present(origins, *i))
            .map(|(_, i)| src_span(g, *i))
            .collect();
        let outs = oq
            .iter()
            .filter(|(_, k)| out_new(origins[*k]))
            .map(|(_, k)| otoks[*k].span.start as usize..otoks[*k].span.end as usize)
            .collect();
        fail(
            v,
            GuardId::G1Numbers,
            srcs,
            outs,
            vec![],
            "would change a number",
        );
    }
}

/// A closed-set filler word or its own `,` / `…` (fillers carry no number; G1 skips them).
pub(crate) fn filler_or_own_punct(toks: &[Token], text: &str, i: usize) -> bool {
    let t = &toks[i];
    t.has(TokFlags::FILLER_FORM)
        || (t.kind == TokKind::Punct
            && matches!(t.text(text), "," | "…")
            && i > 0
            && toks[i - 1].has(TokFlags::FILLER_FORM))
}

/// Ordered `(value, percent)` numbers with the item range each came from.
pub(crate) fn extract(items: &[Item]) -> Vec<((String, bool), Range<usize>)> {
    let mut out: Vec<((String, bool), Range<usize>)> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        if items[i].kind == TokKind::Number {
            let (mut val, pct) = written_value(items[i].text);
            let mut end = i + 1;
            if let Some(next) = items.get(i + 1)
                && next.joined
                && next.kind == TokKind::Word
            {
                let w = fold_word(next.text);
                let exp = match w.as_str() {
                    "million" => Some(6),
                    "billion" => Some(9),
                    "trillion" => Some(12),
                    _ => None,
                };
                if let Some(e) = exp
                    && !pct
                {
                    let (int, frac) = val
                        .split_once('.')
                        .map_or((val.clone(), String::new()), |(a, b)| {
                            (a.to_string(), b.to_string())
                        });
                    val = crate::itn::scale(&int, &frac, e);
                    end = i + 2;
                }
            }
            out.push(((val, pct), i..end));
            i = end;
            continue;
        }
        i += 1;
    }
    for seg in number_segments(items) {
        out.push(((seg.value, seg.percent), seg.items));
    }
    out.sort_by_key(|(_, r)| r.start);
    out
}

fn g2(
    g: &Ctxt,
    src: &[CW],
    out: &[CW],
    shared: Option<&(Vec<u32>, Vec<u32>)>,
    otoks: &[Token],
    v: &mut Verdict,
) {
    let doc = g.cx.doc;
    let sn: Vec<usize> = (0..src.len())
        .filter(|&i| canon::is_negation(&src[i].word))
        .collect();
    let on: Vec<usize> = (0..out.len())
        .filter(|&i| canon::is_negation(&out[i].word))
        .collect();
    let sw: Vec<&str> = sn.iter().map(|&i| src[i].word.as_ref()).collect();
    let ow: Vec<&str> = on.iter().map(|&i| out[i].word.as_ref()).collect();
    let span_o =
        |k: usize| otoks[out[k].tok].span.start as usize..otoks[out[k].tok].span.end as usize;
    if sw != ow {
        let k = sw
            .iter()
            .zip(ow.iter())
            .position(|(a, b)| a != b)
            .unwrap_or(sw.len().min(ow.len()));
        let srcs = sn
            .get(k)
            .map(|&i| vec![doc.toks[src[i].tok].span.clone()])
            .unwrap_or_default();
        let outs = on.get(k).map(|&i| vec![span_o(i)]).unwrap_or_default();
        fail(
            v,
            GuardId::G2Negations,
            srcs,
            outs,
            vec![],
            "would change a negation",
        );
        return;
    }
    // (b) Position: align the non-negation words.
    let sx: Vec<usize> = (0..src.len()).filter(|i| !sn.contains(i)).collect();
    let ox: Vec<usize> = (0..out.len()).filter(|i| !on.contains(i)).collect();
    let (ia, ib) = match shared {
        Some((a, b)) => (
            sx.iter().map(|&i| a[i]).collect(),
            ox.iter().map(|&i| b[i]).collect(),
        ),
        None => intern_idx(src, &sx, out, &ox),
    };
    let Some(pairs) = align::lcs(&ia, &ib, u64::from(g.cx.cfg.align_cells_max)) else {
        v.over_cap = true;
        return;
    };
    // Map src position → out position for aligned non-negation words.
    let img: Vec<(usize, usize)> = pairs.iter().map(|&(i, j)| (sx[i], ox[j])).collect();
    for (k, &si) in sn.iter().enumerate() {
        let oi = on[k];
        let left = img.iter().rev().find(|(s, _)| *s < si).map(|(_, o)| *o);
        let right = img.iter().find(|(s, _)| *s > si).map(|(_, o)| *o);
        let ok = left.is_none_or(|l| l < oi) && right.is_none_or(|r| oi < r);
        if !ok {
            fail(
                v,
                GuardId::G2Negations,
                vec![doc.toks[src[si].tok].span.clone()],
                vec![span_o(oi)],
                vec![],
                "would change a negation",
            );
            return;
        }
    }
    // (c) No negation inside a deletion.
    for (pi, cp) in g.cand.iter().enumerate() {
        if cp.patch.class != PatchClass::Deletion {
            continue;
        }
        let s = &cp.patch.span;
        if doc
            .toks_within(s)
            .any(|k| doc.toks[k].has(TokFlags::NEGATION))
        {
            fail(
                v,
                GuardId::G2Negations,
                vec![],
                vec![],
                vec![pi],
                "would change a negation",
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn g3(
    g: &Ctxt,
    in_srcp: &[bool],
    out: &str,
    otoks: &[Token],
    origins: &[O],
    orig: &[Orig],
    fails: &mut Vec<Failure>,
) {
    let cx = g.cx;
    let doc = cx.doc;
    let rules = cx.rules;
    let mut push =
        |src: Vec<Range<u32>>, outs: Vec<Range<usize>>, direct: Vec<usize>, detail: String| {
            fails.push(Failure {
                guard: GuardId::G3Names,
                src,
                out: outs,
                direct,
                detail,
            });
        };
    let tok_in_srcp = |span: &Range<u32>| {
        doc.toks_within(span)
            .filter(|&i| doc.toks[i].is_content())
            .all(|i| in_srcp[i])
    };
    // (a) Origin ledger.
    let mut ledger: Vec<(u32, Range<u32>)> = doc
        .terms
        .iter()
        .filter(|t| {
            t.span.start >= g.chunk.range.start
                && t.span.end <= g.chunk.range.end
                && tok_in_srcp(&t.span)
        })
        .map(|t| (t.term, t.span.clone()))
        .collect();
    for cp in g.cand {
        if let Some(tid) = term_patch(cp.patch)
            && let Some(ti) = rules.terms.iter().position(|t| t.id == tid)
        {
            let s = &cp.patch.span;
            ledger.retain(|(_, l)| !(s.start <= l.start && l.end <= s.end));
            ledger.push((ti as u32, s.clone()));
        }
    }
    // Term occurrences in out.
    let mut ftext = String::new();
    let mut fmap = Vec::new();
    fold_with_map(out, &mut ftext, &mut fmap);
    let mut raw = Vec::new();
    rules.find_all(&ftext, &mut raw);
    let mut occ: Vec<(u32, Range<usize>)> = raw
        .into_iter()
        .filter_map(|(e, r)| match rules.entries[e].kind {
            EntryKind::Protect { term } => {
                let a = fmap[r.start] as usize;
                let b = if r.end >= ftext.len() {
                    out.len()
                } else {
                    fmap[r.end] as usize
                };
                on_word_boundaries(out, &(a as u32..b as u32)).then_some((term, a..b))
            }
            _ => None,
        })
        .collect();
    occ.sort_by_key(|(_, r)| (r.start, std::cmp::Reverse(r.end)));
    let mut sel: Vec<(u32, Range<usize>)> = Vec::new();
    for (t, r) in occ {
        if sel.last().is_none_or(|(_, l)| r.start >= l.end) {
            sel.push((t, r));
        }
    }
    // Grouped by term in ledger order, so failures, and with them the culprit
    // details, come out in the same order on every run (a hash map's order didn't).
    let mut required: Vec<(u32, Vec<Range<u32>>)> = Vec::new();
    for (t, s) in &ledger {
        match required.iter_mut().find(|(x, _)| x == t) {
            Some((_, spans)) => spans.push(s.clone()),
            None => required.push((*t, vec![s.clone()])),
        }
    }
    for (t, spans) in &required {
        let have = sel.iter().filter(|(x, _)| x == t).count();
        if have < spans.len() {
            let name = rules.terms[*t as usize].canonical.clone();
            let direct: Vec<usize> = (0..g.cand.len())
                .filter(|&p| {
                    spans
                        .iter()
                        .any(|s| crate::stages::overlaps(&g.cand[p].patch.span, s))
                        && term_patch(g.cand[p].patch).is_none()
                })
                .collect();
            push(
                spans.clone(),
                vec![],
                direct,
                format!("would lose the name {name}"),
            );
        }
    }
    // (b) No unsupported term.
    for (t, r) in &sel {
        let tid = rules.terms[*t as usize].id;
        let bytes = &orig[r.clone()];
        let from_patch = bytes.iter().any(|b| match b {
            Orig::Pat(p) => term_patch(g.cand[*p as usize].patch) == Some(tid),
            Orig::Src(_) => false,
        });
        let src_ok = bytes.iter().all(|b| match b {
            Orig::Src(s) => doc
                .terms
                .iter()
                .any(|ts| ts.term == *t && ts.span.start <= *s && *s < ts.span.end),
            Orig::Pat(p) => {
                let pp = g.cand[*p as usize].patch;
                pp.stage.is_decorator()
                    && pp.class == PatchClass::Orthographic
                    && doc.terms.iter().any(|ts| {
                        ts.term == *t
                            && ts.span.start <= pp.span.start
                            && pp.span.end <= ts.span.end
                    })
            }
        });
        if !from_patch && !src_ok {
            let name = rules.terms[*t as usize].canonical.clone();
            push(
                vec![],
                vec![r.clone()],
                vec![],
                format!("would invent the name {name}"),
            );
        }
    }
    // (c) ASR proper nouns survive with the same letters.
    let ait = cx.style == Style::AsIType;
    for p in &doc.prot {
        if p.kind != ProtectedKind::AsrProperNoun
            || p.span.start < g.chunk.range.start
            || p.span.end > g.chunk.range.end
        {
            continue;
        }
        let Some(ti) = doc.tok_starting_at(p.span.start) else {
            continue;
        };
        if !in_srcp[ti] {
            continue;
        }
        let consumed = g.cand.iter().any(|c| {
            term_patch(c.patch).is_some() && crate::stages::overlaps(&c.patch.span, &p.span)
        });
        if consumed {
            continue;
        }
        let want = doc.text(ti);
        let ok = otoks.iter().enumerate().any(|(k, t)| {
            origins[k].src_tok() == Some(ti) && !matches!(origins[k], O::Mixed(..)) && {
                let got = t.text(out);
                if ait {
                    got.eq_ignore_ascii_case(want) || fold_word(got) == fold_word(want)
                } else {
                    got == want
                }
            }
        });
        if !ok {
            push(
                vec![p.span.clone()],
                vec![],
                vec![],
                format!("would lose the name {want}"),
            );
        }
    }
    // (d) Every applied S6 snap carries passing phonetic evidence.
    for (pi, cp) in g.cand.iter().enumerate() {
        if cp.patch.stage == Stage::S6Snap && !cp.injected {
            let ok = matches!(cp.patch.evidence, Some(Evidence::Phonetic { score, .. }) if score >= cx.cfg.snap.threshold);
            if !ok {
                push(vec![], vec![], vec![pi], "would invent a name".into());
            }
        }
    }
}

fn g4(g: &Ctxt, src: &[CW], out: &[CW], otoks: &[Token], origins: &[O], v: &mut Verdict) {
    let doc = g.cx.doc;
    let exempt: Vec<&Range<u32>> = g
        .cand
        .iter()
        .filter(|c| c.patch.authority == Authority::UserRule)
        .map(|c| &c.patch.span)
        .collect();
    let src_ok = |c: &CW| {
        let t = &doc.toks[c.tok];
        !exempt
            .iter()
            .any(|s| s.start < t.span.end && t.span.start < s.end)
    };
    let out_ok = |c: &CW| {
        !origins[c.tok].patch().is_some_and(|p| {
            g.cand[p].patch.authority == Authority::UserRule
                && !matches!(origins[c.tok], O::Ortho(..))
        })
    };
    // Count first (one pass per side); only a pronoun whose counts differ collects evidence.
    let mut counts = [[0u32; 2]; PRONOUNS.len()];
    for (side, seq) in [src, out].into_iter().enumerate() {
        for c in seq {
            if let Some(k) = pronoun_index(&c.word)
                && (if side == 0 { src_ok(c) } else { out_ok(c) })
            {
                counts[k][side] += 1;
            }
        }
    }
    for (k, p) in PRONOUNS.iter().enumerate() {
        if counts[k][0] == counts[k][1] {
            continue;
        }
        let s: Vec<&CW> = src.iter().filter(|c| c.word == *p && src_ok(c)).collect();
        let o: Vec<&CW> = out.iter().filter(|c| c.word == *p && out_ok(c)).collect();
        if s.len() != o.len() {
            let srcs = s
                .iter()
                .filter(|c| !src_present(origins, c.tok))
                .map(|c| doc.toks[c.tok].span.clone())
                .collect();
            let outs = o
                .iter()
                .filter(|c| out_new(origins[c.tok]))
                .map(|c| otoks[c.tok].span.start as usize..otoks[c.tok].span.end as usize)
                .collect();
            fail(
                v,
                GuardId::G4Pronouns,
                srcs,
                outs,
                vec![],
                "would change who is speaking",
            );
        }
    }
}

fn pronoun_index(w: &str) -> Option<usize> {
    let wb = w.as_bytes();
    PRONOUNS
        .iter()
        .position(|p| p.len() == wb.len() && p.as_bytes() == wb)
}

fn is_marker_start(otoks: &[Token], k: usize) -> bool {
    otoks[k].has(TokFlags::LIST_MARKER) && (k == 0 || !otoks[k - 1].has(TokFlags::LIST_MARKER))
}

fn s5l_role(p: &Patch) -> Option<ListRole> {
    match p.reason {
        Reason::List { role, .. } => Some(role),
        _ => None,
    }
}

fn g5_ab(g: &Ctxt, out: &str, otoks: &[Token], origins: &[O], srcp: &[usize], v: &mut Verdict) {
    let doc = g.cx.doc;
    // (a) Line-leading markers the model wrote.
    let marker_text = |toks: &[Token], text: &str, k: usize| -> String {
        let mut s = String::new();
        let mut j = k;
        while j < toks.len() && toks[j].has(TokFlags::LIST_MARKER) {
            s.push_str(toks[j].text(text));
            j += 1;
        }
        s
    };
    let src_markers: Vec<(String, usize)> = srcp
        .iter()
        .copied()
        .filter(|&i| is_marker_start(&doc.toks, i))
        .map(|i| (marker_text(&doc.toks, doc.src, i), i))
        .collect();
    let s5l_marker = |k: usize| {
        origins[k].patch().is_some_and(|p| {
            let cp = &g.cand[p];
            cp.validated && s5l_role(cp.patch) == Some(ListRole::Marker)
        })
    };
    let out_markers: Vec<(String, usize)> = (0..otoks.len())
        .filter(|&k| is_marker_start(otoks, k) && !s5l_marker(k))
        .map(|k| (marker_text(otoks, out, k), k))
        .collect();
    let sm: Vec<&String> = src_markers.iter().map(|m| &m.0).collect();
    let om: Vec<&String> = out_markers.iter().map(|m| &m.0).collect();
    if sm != om {
        let srcs = src_markers
            .iter()
            .map(|(_, i)| doc.toks[*i].span.clone())
            .collect();
        let outs = out_markers
            .iter()
            .filter(|(_, k)| out_new(origins[*k]))
            .map(|(_, k)| otoks[*k].span.start as usize..otoks[*k].span.end as usize)
            .collect();
        fail(
            v,
            GuardId::G5Structure,
            srcs,
            outs,
            vec![],
            "would change list or paragraph structure",
        );
    }
    // (b) Newline policy.
    let mut sum = 0i64;
    for (pi, cp) in g.cand.iter().enumerate() {
        let p = cp.patch;
        let d = nl(&p.replacement) - nl(&doc.src[p.span.start as usize..p.span.end as usize]);
        sum += d;
        if d == 0 {
            continue;
        }
        let allowed = (p.rule.as_str().starts_with("cmd.") && cp.validated)
            || p.rule.as_str() == "style.paragraph" && !cp.injected
            || (cp.validated && s5l_role(p) == Some(ListRole::Marker) && (d == 1))
            || (cp.validated && s5l_role(p) == Some(ListRole::ListEnd) && d == 2)
            || (cp.validated && p.class == PatchClass::Deletion && d < 0);
        if !allowed {
            fail(
                v,
                GuardId::G5Structure,
                vec![],
                vec![],
                vec![pi],
                "would change list or paragraph structure",
            );
        }
    }
    let src_nl = nl(&doc.src[g.chunk.range.start as usize..g.chunk.range.end as usize]);
    if nl(out) != src_nl + sum {
        v.render_bug = Some("newline count does not match the applied patches".into());
    }
}

/// G5(c) answer units and G8 survival on one alignment.
fn g58(g: &Ctxt, src: &[CW], ids: (&[u32], &[u32]), v: &mut Verdict) {
    let cx = g.cx;
    let doc = cx.doc;
    let (a, b) = ids;
    let Some(pairs) = align::lcs(a, b, u64::from(cx.cfg.align_cells_max)) else {
        v.over_cap = true;
        return;
    };
    let mut matched = vec![false; src.len()];
    for (i, _) in &pairs {
        matched[*i] = true;
    }
    let unaligned_spans = |filter: &dyn Fn(usize) -> bool| -> Vec<Range<u32>> {
        let mut s: Vec<Range<u32>> = (0..src.len())
            .filter(|&i| !matched[i] && filter(i))
            .map(|i| doc.toks[src[i].tok].span.clone())
            .collect();
        s.dedup();
        s
    };
    // (c) Units: sentence ids of src′.
    let mut units: Vec<(u32, u32, u32)> = Vec::new(); // (unit, size, kept)
    for (i, c) in src.iter().enumerate() {
        match units.last_mut() {
            Some(u) if u.0 == c.unit => {
                u.1 += c.weight;
                if matched[i] {
                    u.2 += c.weight;
                }
            }
            _ => units.push((c.unit, c.weight, if matched[i] { c.weight } else { 0 })),
        }
    }
    let failing: Vec<u32> = units
        .iter()
        .filter(|(_, size, kept)| {
            if *size <= 4 {
                kept < size
            } else {
                (*kept as f32) < 0.9 * (*size as f32)
            }
        })
        .map(|u| u.0)
        .collect();
    if !failing.is_empty() {
        let spans = unaligned_spans(&|i| failing.contains(&src[i].unit));
        fail(
            v,
            GuardId::G5Structure,
            spans,
            vec![],
            vec![],
            "would change list or paragraph structure",
        );
    }
    // G8 survival.
    let n: u32 = src.iter().map(|c| c.weight).sum();
    let kept: u32 = src
        .iter()
        .zip(&matched)
        .filter(|(_, m)| **m)
        .map(|(c, _)| c.weight)
        .sum();
    let ok = if n == 0 {
        true
    } else if n < 10 {
        kept + 1 >= n
    } else {
        kept as f32 / n as f32 >= cx.cfg.survival_min
    };
    if !ok {
        let spans = unaligned_spans(&|_| true);
        fail(
            v,
            GuardId::G8Survival,
            spans,
            vec![],
            vec![],
            "would drop too many of your words",
        );
    }
}

/// G5(d): each applied list's markers are in order and each item's words equal the prose
/// rendering of its source item.
fn g5d(g: &Ctxt, out: &str, otoks: &[Token], origins: &[O], v: &mut Verdict) {
    let doc = g.cx.doc;
    let mut lists: Vec<u8> = g.cand.iter().filter_map(|c| c.patch.list_index()).collect();
    lists.sort_unstable();
    lists.dedup();
    for l in lists {
        let members: Vec<usize> = (0..g.cand.len())
            .filter(|&i| g.cand[i].patch.list_index() == Some(l))
            .collect();
        if members.iter().any(|&i| !g.cand[i].validated) {
            fail(
                v,
                GuardId::G5Structure,
                vec![],
                vec![],
                members.clone(),
                "list kept as said",
            );
            continue;
        }
        let markers: Vec<usize> = members
            .iter()
            .copied()
            .filter(|&i| s5l_role(g.cand[i].patch) == Some(ListRole::Marker))
            .collect();
        let kind_numbered = g.cand[members[0]].patch.rule.as_str() == "list.explicit.numbered";
        let mut ok = markers.len() >= 2;
        for (k, &m) in markers.iter().enumerate() {
            let r = g.cand[m].patch.replacement.trim_start_matches('\n');
            let want = if kind_numbered {
                format!("{}. ", k + 1)
            } else {
                "- ".to_string()
            };
            if r != want {
                ok = false;
            }
        }
        // Item words: out tokens between markers vs the source item's tokens minus consumed.
        if ok {
            for (k, &m) in markers.iter().enumerate() {
                let item_src_start = g.cand[m].patch.span.end;
                let item_src_end = markers.get(k + 1).map_or_else(
                    || {
                        members
                            .iter()
                            .filter(|&&i| s5l_role(g.cand[i].patch) == Some(ListRole::ListEnd))
                            .map(|&i| g.cand[i].patch.span.start)
                            .next()
                            .unwrap_or(g.chunk.range.end)
                    },
                    |&n| g.cand[n].patch.span.start,
                );
                let src_words: Vec<String> = doc
                    .toks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| {
                        t.is_content()
                            && t.span.start >= item_src_start
                            && t.span.end <= item_src_end
                    })
                    .filter(|(_, t)| {
                        !g.cand.iter().any(|c| {
                            c.patch.list_index() == Some(l)
                                && c.patch.class == PatchClass::Deletion
                                && c.patch.span.start <= t.span.start
                                && t.span.end <= c.patch.span.end
                        })
                    })
                    .filter(|(i, _)| {
                        origins.iter().any(|o| o.src_tok() == Some(*i))
                            || !g.cand.iter().any(|c| {
                                c.patch.span.start <= doc.toks[*i].span.start
                                    && doc.toks[*i].span.end <= c.patch.span.end
                            })
                    })
                    .map(|(i, _)| doc.low(i).to_string())
                    .collect();
                let out_words: Vec<String> = otoks
                    .iter()
                    .enumerate()
                    .filter(|(kk, t)| {
                        t.is_content()
                            && !t.has(TokFlags::LIST_MARKER)
                            && origins[*kk].src_tok().is_some_and(|s| {
                                doc.toks[s].span.start >= item_src_start
                                    && doc.toks[s].span.end <= item_src_end
                            })
                    })
                    .map(|(_, t)| fold_word(t.text(out)))
                    .collect();
                if src_words
                    .iter()
                    .map(|w| w.replace('\'', ""))
                    .collect::<Vec<_>>()
                    != out_words
                        .iter()
                        .map(|w| w.replace('\'', ""))
                        .collect::<Vec<_>>()
                {
                    ok = false;
                }
            }
        }
        if !ok {
            fail(
                v,
                GuardId::G5Structure,
                vec![],
                vec![],
                members,
                "list kept as said",
            );
        }
    }
}

fn g6(g: &Ctxt, in_srcp: &[bool], orig: &[Orig], fails: &mut Vec<Failure>) {
    let doc = g.cx.doc;
    let base = g.chunk.range.start;
    let mut map = vec![u32::MAX; (g.chunk.range.end - base) as usize];
    for (k, o) in orig.iter().enumerate() {
        if let Orig::Src(s) = o {
            map[(s - base) as usize] = k as u32;
        }
    }
    for p in &doc.prot {
        if !matches!(p.kind, ProtectedKind::Quote | ProtectedKind::Code)
            || p.span.start < base
            || p.span.end > g.chunk.range.end
        {
            continue;
        }
        // Spans inside validated S4 deletions are outside src′.
        let toks_in: Vec<usize> = (0..doc.toks.len())
            .filter(|&i| {
                !doc.toks[i].is_ws()
                    && p.span.start <= doc.toks[i].span.start
                    && doc.toks[i].span.end <= p.span.end
            })
            .collect();
        if !toks_in.is_empty() && toks_in.iter().all(|&i| !in_srcp[i]) {
            continue;
        }
        if g.cand.iter().any(|c| {
            c.patch.stage == Stage::S5Dictionary
                && c.patch.span.start <= p.span.start
                && p.span.end <= c.patch.span.end
                && !c.injected
        }) {
            continue;
        }
        let m = &map[(p.span.start - base) as usize..(p.span.end - base) as usize];
        let ok = m.iter().all(|x| *x != u32::MAX) && m.windows(2).all(|w| w[1] == w[0] + 1);
        if !ok {
            fails.push(Failure {
                guard: GuardId::G6Verbatim,
                src: vec![p.span.clone()],
                out: vec![],
                direct: vec![],
                detail: "would edit quoted or code text".into(),
            });
        }
    }
}

fn g7(g: &Ctxt, srcp: &[usize], out: &str, otoks: &[Token], origins: &[O], v: &mut Verdict) {
    let cx = g.cx;
    let doc = cx.doc;
    if !g.chunk.first {
        // Openers and preamble only make sense at the start of the take.
    }
    let out_words: Vec<String> = otoks
        .iter()
        .filter(|t| t.is_content())
        .take(3)
        .map(|t| fold_word(t.text(out)))
        .collect();
    let src_words: Vec<String> = srcp
        .iter()
        .filter(|&&i| doc.toks[i].is_content())
        .map(|&i| doc.low(i))
        .filter(|w| !has(FILLERS, w))
        .take(3)
        .map(str::to_string)
        .collect();
    let mut bad = false;
    if g.chunk.first {
        // (a) Openers.
        let opener = |w: &[String]| -> Option<String> {
            let f = w.first()?;
            if f == "of" && w.get(1).is_some_and(|x| x == "course") {
                return Some("of course".into());
            }
            has(OPENERS, f).then(|| f.clone())
        };
        if let Some(o) = opener(&out_words)
            && opener(&src_words).as_deref() != Some(o.as_str())
        {
            bad = true;
        }
        // (b) Preamble.
        let lead = out.trim_start().to_lowercase();
        let src_lead: String = src_words.join(" ");
        for p in ["here is", "here's the", "corrected text:", "sure,"] {
            let pw = p.trim_end_matches([':', ',']);
            if lead.starts_with(p) && !src_lead.starts_with(pw) {
                bad = true;
            }
        }
        let mut words = 0;
        for (k, t) in otoks.iter().enumerate() {
            if t.is_content() {
                words += 1;
                if words > 6 {
                    break;
                }
            }
            if t.kind == TokKind::Punct && t.text(out) == ":" {
                let ok = match origins[k] {
                    O::Copied(_) => true,
                    O::Emitted(p) | O::Mixed(p, _) => {
                        let cp = &g.cand[p];
                        cp.validated && s5l_role(cp.patch) == Some(ListRole::LeadIn)
                    }
                    _ => false,
                };
                if !ok {
                    bad = true;
                }
            }
        }
    }
    // (c) Sentence count.
    let out_sents = {
        let mut s: Vec<u32> = otoks
            .iter()
            .filter(|t| t.is_content())
            .map(|t| t.sent)
            .collect();
        s.dedup();
        s.len()
    };
    let src_sents = {
        let mut s: Vec<u32> = srcp
            .iter()
            .filter(|&&i| doc.toks[i].is_content())
            .map(|&i| doc.toks[i].sent)
            .collect();
        s.dedup();
        s.len()
    };
    let structural = g
        .cand
        .iter()
        .filter(|c| c.patch.class == PatchClass::Structural)
        .count();
    if out_sents > src_sents + structural {
        bad = true;
    }
    // (d) Length.
    let removed: usize = g
        .cand
        .iter()
        .filter(|c| leaves_src(c))
        .map(|c| c.patch.span.len())
        .sum();
    let src_len = (g.chunk.range.end - g.chunk.range.start) as usize
        - removed.min((g.chunk.range.end - g.chunk.range.start) as usize);
    let mut allowance: f64 = 0.0;
    for c in g.cand {
        let p = c.patch;
        let delta = p.replacement.len() as f64 - p.span.len() as f64;
        if matches!(p.stage, Stage::S5Dictionary | Stage::S7Number) {
            allowance += delta;
        }
        if p.stage == Stage::S5List
            && matches!(
                s5l_role(p),
                Some(ListRole::Marker | ListRole::LeadIn | ListRole::ListEnd)
            )
        {
            allowance += p.replacement.len() as f64;
        }
    }
    if out.len() as f64 > src_len as f64 * 1.15 + 16.0 + allowance.max(0.0) {
        bad = true;
    }
    if bad {
        v.g7 = true;
        fail(
            v,
            GuardId::G7Answered,
            vec![],
            vec![],
            vec![],
            "would answer instead of cleaning",
        );
    }
}

/// G0 render integrity only (user overrides, `render_with`).
pub(crate) fn integrity(g: &Ctxt, out: &str, orig: &[Orig]) -> Result<(), String> {
    let mut otoks = Vec::new();
    tokenize(out, &mut otoks);
    for t in &otoks {
        if origin_of(g, t, orig) == O::Bug {
            return Err(format!(
                "output token {:?} has no single origin",
                t.text(out)
            ));
        }
    }
    Ok(())
}

/// The first content origin for chunk 0 (computed from the emitted content patches).
pub(crate) fn first_origin(cx: &Ctx, patches: &[Patch], validated: &[bool]) -> Option<usize> {
    first_content_origin(cx.doc, patches, &|i| {
        validated.get(i).copied().unwrap_or(false)
    })
}
