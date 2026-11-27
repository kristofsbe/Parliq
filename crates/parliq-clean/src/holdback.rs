//! The hold-back algorithm (07 §6.4): one verified render per candidate, culprits from
//! guard evidence, risk-order escalation, atomic lists, chunking and the fallback ladder.

use parliq_core::text::{
    CleanPath, GuardId, GuardReport, HeldBack, HeldBy, ListRole, Patch, PatchClass, PatchId,
    ProtectedKind, Reason, Stage, Suggestion,
};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

use crate::Scratch;
use crate::decor::{self, Deco, VetoKey};
use crate::doc::intersects;
use crate::guards::{self, CandPatch, Chunk, Ctxt, Failure, Verdict};
use crate::pipeline::{Ctx, validate};
use crate::render::{self, Orig};
use crate::stages::{Content, overlaps};
use crate::tokenize::TokFlags;

pub(crate) struct Outcome {
    /// `None` on the identity path (text = source).
    pub text: Option<String>,
    pub path: CleanPath,
    pub applied: Vec<Patch>,
    pub held_back: Vec<HeldBack>,
    pub suggestions: Vec<Suggestion>,
    pub report: GuardReport,
    pub lists_held: u32,
}

fn detail_protect(kind: ProtectedKind, text: &str) -> String {
    match kind {
        ProtectedKind::Negation => format!("would remove or move a \"{text}\""),
        ProtectedKind::Number => format!("would change the number {text}"),
        ProtectedKind::Quote | ProtectedKind::Code => "would edit quoted or code text".into(),
        ProtectedKind::Quantifier => format!("would change \"{text}\""),
        ProtectedKind::Term => format!("would change the name {text}"),
        ProtectedKind::AsrProperNoun => format!("would change the name {text}"),
    }
}

fn case_only(a: &str, b: &str) -> bool {
    a != b && a.to_lowercase() == b.to_lowercase()
}

/// The local check (07 §6.4 step 1): is `p` allowed by protected span `kind` at `ps`?
fn allowed(cx: &Ctx, p: &Patch, kind: ProtectedKind, ps: &Range<u32>) -> bool {
    let src = cx.doc.src;
    let contains = p.span.start <= ps.start && ps.end <= p.span.end && !p.span.is_empty();
    let s4_x = p.stage == Stage::S4Repair
        && p.authority == parliq_core::text::Authority::Verified
        && p.class == PatchClass::Deletion;
    let deco_case = p.stage.is_decorator()
        && p.class == PatchClass::Orthographic
        && case_only(
            &src[p.span.start as usize..p.span.end as usize],
            &p.replacement,
        );
    let ait_strip = p.stage == Stage::S8Style
        && p.class == PatchClass::Orthographic
        && cx.ait()
        && matches!(p.reason, Reason::Style(ops) if ops.intersects(parliq_core::text::StyleOp::APOSTROPHE_STRIP | parliq_core::text::StyleOp::LOWERCASE));
    match kind {
        ProtectedKind::Negation => deco_case || ait_strip,
        ProtectedKind::Quantifier => deco_case,
        ProtectedKind::Number => {
            p.stage == Stage::S7Number
                || (p.stage == Stage::S5Dictionary && contains)
                || s4_x
                || (p.stage == Stage::S5List
                    && p.class == PatchClass::Deletion
                    && matches!(
                        p.reason,
                        Reason::List {
                            role: ListRole::Label,
                            ..
                        }
                    ))
                || deco_case
        }
        ProtectedKind::Term => (p.stage == Stage::S5Dictionary && contains) || s4_x || deco_case,
        ProtectedKind::Quote => false,
        ProtectedKind::Code => {
            (p.stage == Stage::S5Dictionary && contains)
                || (s4_x
                    && matches!(
                        p.reason,
                        Reason::Repair {
                            class: parliq_core::text::RepairClass::Version,
                            ..
                        }
                    ))
        }
        ProtectedKind::AsrProperNoun => {
            matches!(p.stage, Stage::S5Dictionary | Stage::S6Snap) || s4_x || ait_strip || deco_case
        }
    }
}

/// First protected span the patch may not touch, if any.
fn local_check(cx: &Ctx, p: &Patch) -> Option<(ProtectedKind, String)> {
    let src = cx.doc.src;
    cx.doc
        .prot
        .iter()
        .find(|ps| intersects(&p.span, &ps.span) && !allowed(cx, p, ps.kind, &ps.span))
        .map(|ps| {
            (
                ps.kind,
                src[ps.span.start as usize..ps.span.end as usize].to_string(),
            )
        })
}

/// Risk order for escalation (07 §6.4 step 5); lower = held first.
fn risk_rank(p: &Patch, injected: bool) -> Option<u8> {
    if injected {
        return Some(0);
    }
    let r = p.rule.as_str();
    Some(match p.stage {
        Stage::S6Snap => 1,
        Stage::S4Repair => 2,
        Stage::S5List => 3,
        Stage::S2Command => 4,
        Stage::S5Dictionary if r == "dict.user_rule" => 5,
        Stage::S5Dictionary if r == "dict.sounds_like" => 6,
        Stage::S8Style if r == "style.paragraph" => 7,
        Stage::S7Number => 8,
        Stage::S3Filler if r.starts_with("dup.") => 9,
        _ => return None,
    })
}

fn guard_detail(g: GuardId, f: &Failure) -> String {
    let _ = g;
    f.detail.clone()
}

#[derive(Default)]
struct ChunkOut {
    text: String,
    applied: Vec<Patch>,
    held: Vec<HeldBack>,
    candidates: u16,
    rounds: u8,
    ran: [bool; 9],
    failed: [u16; 9],
    bug: Option<String>,
    path: Option<CleanPath>,
}

pub(crate) fn run(cx: &Ctx, content: Content, scratch: &mut Scratch) -> Outcome {
    let _ = &mut scratch.folded;
    let doc = cx.doc;
    let validated = validate(cx, &content);
    let full = 0..doc.src.len() as u32;
    // Identity path: zero patches emitted, applied or held.
    if content.patches.is_empty() {
        let refs: Vec<&Patch> = Vec::new();
        let decos = decor::decorators(cx, &content, &refs, full.clone(), true, true, &[]);
        if decos.is_empty() {
            return Outcome {
                text: None,
                path: CleanPath::Identity,
                applied: Vec::new(),
                held_back: Vec::new(),
                suggestions: content.suggestions,
                report: GuardReport {
                    verified: true,
                    chunks: 1,
                    ..GuardReport::default()
                },
                lists_held: 0,
            };
        }
    }
    let first_origin = guards::first_origin(cx, &content.patches, &validated);
    let chunks = chunk_bounds(cx, &content);
    let n = chunks.len();
    let mut outs: Vec<ChunkOut> = Vec::with_capacity(n);
    let mut next_id = content.patches.len() as u16;
    for (ci, range) in chunks.iter().enumerate() {
        let chunk = Chunk {
            range: range.clone(),
            first: ci == 0,
        };
        outs.push(guard_chunk(
            cx,
            &content,
            &validated,
            &chunk,
            ci + 1 == n,
            first_origin,
            &mut next_id,
        ));
    }
    let mut report = GuardReport {
        chunks: n as u16,
        verified: true,
        ..GuardReport::default()
    };
    let mut text = String::new();
    let mut applied = Vec::new();
    let mut held_back = Vec::new();
    let mut path = CleanPath::Patched;
    for o in outs {
        text.push_str(&o.text);
        applied.extend(o.applied);
        held_back.extend(o.held);
        report.candidates += o.candidates;
        report.rounds = report.rounds.max(o.rounds);
        for k in 0..9 {
            report.ran[k] |= o.ran[k];
            report.failed[k] += o.failed[k];
        }
        if let Some(b) = o.bug {
            report.pipeline_bug = Some(b.into());
        }
        match o.path {
            Some(CleanPath::Verbatim) => {
                path = CleanPath::Verbatim;
                report.verified = false;
            }
            Some(CleanPath::SafeSet) if path != CleanPath::Verbatim => path = CleanPath::SafeSet,
            _ => {}
        }
    }
    applied.sort_by_key(|p| (p.span.start, p.span.end, p.stage));
    let mut lists: Vec<u8> = applied.iter().filter_map(Patch::list_index).collect();
    lists.sort_unstable();
    lists.dedup();
    report.lists = lists.len() as u8;
    let mut held_lists: Vec<u8> = held_back
        .iter()
        .filter_map(|h| h.patch.list_index())
        .collect();
    held_lists.sort_unstable();
    held_lists.dedup();
    Outcome {
        text: Some(text),
        path,
        applied,
        held_back,
        suggestions: content.suggestions,
        report,
        lists_held: held_lists.len() as u32,
    }
}

/// Splits the take at legal sentence ends near each multiple of `chunk_graphemes`.
fn chunk_bounds(cx: &Ctx, content: &Content) -> Vec<Range<u32>> {
    let doc = cx.doc;
    let src = doc.src;
    let len = src.len() as u32;
    let limit = cx.cfg.chunk_graphemes.max(1) as usize;
    // A grapheme is at least one byte, so a short take is one chunk without counting.
    if src.len() <= limit {
        return std::iter::once(0..len).collect();
    }
    let starts: Vec<usize> = if src.is_ascii() {
        // ASCII: every byte starts a grapheme except the `\n` of a `\r\n` pair.
        let b = src.as_bytes();
        (0..b.len())
            .filter(|&i| !(b[i] == b'\n' && i > 0 && b[i - 1] == b'\r'))
            .collect()
    } else {
        src.grapheme_indices(true).map(|(i, _)| i).collect()
    };
    if starts.len() <= limit {
        return std::iter::once(0..len).collect();
    }
    let g_of = |b: u32| starts.partition_point(|&s| s < b as usize);
    // Candidate boundaries: the start of the first token after each sentence end.
    let mut cands: Vec<u32> = Vec::new();
    for (i, t) in doc.toks.iter().enumerate() {
        if t.has(TokFlags::SENT_END)
            && let Some(nx) = doc.next_content(i)
        {
            cands.push(doc.toks[nx].span.start);
        }
    }
    cands.dedup();
    let crosses = |r: &Range<u32>, b: u32| r.start < b && b < r.end;
    let cmds = crate::stages::detect_commands(doc, cx.single_line);
    let legal = |b: u32| {
        !doc.prot.iter().any(|p| crosses(&p.span, b))
            && !content.patches.iter().any(|p| crosses(&p.span, b))
            && !content.lists.iter().any(|l| crosses(&l.region, b))
            && !cmds.iter().any(|c| crosses(&c.span, b))
            && !doc.quotes.iter().any(|q| crosses(q, b))
    };
    let mut bounds: Vec<u32> = Vec::new();
    let total = starts.len();
    let mut k = 1;
    while k * limit < total {
        let target = k * limit;
        let mut best: Option<(usize, u32)> = None;
        for &b in &cands {
            let gb = g_of(b);
            let d = gb.abs_diff(target);
            if d > limit / 2
                || !legal(b)
                || bounds.last().is_some_and(|&l| b <= l)
                || b == 0
                || b >= len
            {
                continue;
            }
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, b));
            }
        }
        if let Some((_, b)) = best {
            bounds.push(b);
        }
        k += 1;
    }
    let mut out = Vec::new();
    let mut s = 0;
    for b in bounds {
        out.push(s..b);
        s = b;
    }
    out.push(s..len);
    out
}

struct Held {
    by: HeldBy,
    detail: String,
}

#[allow(clippy::too_many_arguments)]
fn guard_chunk(
    cx: &Ctx,
    content: &Content,
    validated: &[bool],
    chunk: &Chunk,
    last: bool,
    first_origin: Option<usize>,
    next_id: &mut u16,
) -> ChunkOut {
    let doc = cx.doc;
    let src = doc.src;
    let in_chunk = |p: &Patch| {
        p.span.start >= chunk.range.start
            && p.span.end <= chunk.range.end
            && !(p.span.is_empty() && p.span.start == chunk.range.end && !last)
    };
    let mine: Vec<usize> = (0..content.patches.len())
        .filter(|&i| in_chunk(&content.patches[i]))
        .collect();
    let mut held: Vec<Option<Held>> = (0..content.patches.len()).map(|_| None).collect();
    for (i, by, detail) in &content.pre_held {
        held[*i] = Some(Held {
            by: by.clone(),
            detail: detail.to_string(),
        });
    }
    // Local check on content patches.
    for &i in &mine {
        if held[i].is_some() || content.bypass_local[i] {
            continue;
        }
        if let Some((kind, text)) = local_check(cx, &content.patches[i]) {
            held[i] = Some(Held {
                by: HeldBy::Protect(kind),
                detail: detail_protect(kind, &text),
            });
        }
    }
    close_lists(content, &mut held);
    let mut vetoed: Vec<VetoKey> = Vec::new();
    let mut vetoed_held: Vec<HeldBack> = Vec::new();
    let mut co = ChunkOut::default();
    let mut last_decos: Vec<Deco> = Vec::new();
    let mut break_guard: Option<GuardId> = None;

    for round in 0..=cx.cfg.max_rounds {
        let applied: Vec<usize> = mine
            .iter()
            .copied()
            .filter(|&i| held[i].is_none())
            .collect();
        let decos = build_decos(
            cx,
            content,
            &applied,
            chunk,
            last,
            &mut vetoed,
            &mut vetoed_held,
        );
        let cand = candidate(content, validated, &applied, &decos);
        let ws_only = cand.iter().all(|c| c.patch.class == PatchClass::Whitespace);
        let g = Ctxt {
            cx,
            chunk,
            cand: &cand,
            first_origin,
            whitespace_only: ws_only,
        };
        let v = guards::verify(&g);
        co.candidates += 1;
        co.rounds = round;
        tally(&mut co, &v);
        if v.pass() {
            return finish(
                co,
                v,
                &cand,
                held,
                &mine,
                content,
                vetoed_held,
                CleanPath::Patched,
                next_id,
                src,
            );
        }
        if let Some(b) = &v.render_bug {
            co.bug = Some(b.clone());
            break_guard = Some(GuardId::G0Provenance);
            last_decos = decos;
            break;
        }
        if v.g7 {
            co.bug = Some("G7: answered instead of cleaned".into());
            break_guard = Some(GuardId::G7Answered);
            last_decos = decos;
            break;
        }
        if v.over_cap {
            break_guard = v.failures.first().map(|f| f.guard);
            last_decos = decos;
            break;
        }
        // Culprits: patches touching src evidence or emitting out evidence.
        let mut new: Vec<(usize, GuardId, String)> = Vec::new();
        for f in &v.failures {
            for ci in culprits(f, &cand, &v.orig) {
                if new.iter().any(|(c, _, _)| *c == ci) {
                    continue;
                }
                new.push((ci, f.guard, guard_detail(f.guard, f)));
            }
        }
        let is_new = |ci: usize| match cand[ci].content {
            Some(i) => held[i].is_none(),
            None => {
                let p = cand[ci].patch;
                !vetoed.iter().any(|(r, s)| *r == p.rule && *s == p.span)
            }
        };
        new.retain(|(ci, _, _)| is_new(*ci));
        if new.is_empty() {
            // Escalate: hold the whole next risk class present in the candidate.
            let f0 = &v.failures[0];
            let ranks: Vec<(usize, u8)> = (0..cand.len())
                .filter(|&ci| is_new(ci))
                .filter_map(|ci| risk_rank(cand[ci].patch, cand[ci].injected).map(|r| (ci, r)))
                .collect();
            if let Some(min) = ranks.iter().map(|(_, r)| *r).min() {
                for (ci, r) in ranks {
                    if r == min {
                        new.push((ci, f0.guard, f0.detail.clone()));
                    }
                }
            }
        }
        if new.is_empty() {
            break_guard = v.failures.first().map(|f| f.guard);
            last_decos = decos;
            break;
        }
        for (ci, gid, detail) in new {
            let p = cand[ci].patch;
            match cand[ci].content {
                Some(i) => {
                    held[i] = Some(Held {
                        by: HeldBy::Guard(gid),
                        detail,
                    })
                }
                None => {
                    vetoed.push((p.rule.clone(), p.span.clone()));
                    let mut hp = p.clone();
                    hp.id = PatchId(*next_id);
                    *next_id = next_id.wrapping_add(1);
                    vetoed_held.push(HeldBack {
                        patch: hp,
                        by: HeldBy::Guard(gid),
                        detail: detail.into(),
                    });
                }
            }
        }
        close_lists(content, &mut held);
        last_decos = decos;
        break_guard = v.failures.first().map(|f| f.guard);
    }

    // Fallback ladder: safe set, then the empty candidate, then Verbatim.
    let gid = break_guard.unwrap_or(GuardId::G8Survival);
    let safe: Vec<usize> = mine
        .iter()
        .copied()
        .filter(|&i| {
            held[i].is_none()
                && validated[i]
                && content.patches[i].rule.as_str().starts_with("filler.")
        })
        .collect();
    let decos: Vec<Deco> = build_decos(
        cx,
        content,
        &safe,
        chunk,
        last,
        &mut vetoed,
        &mut vetoed_held,
    )
    .into_iter()
    .filter(|d| {
        matches!(
            d.patch.rule.as_str(),
            "style.spacing" | "style.sentence_case" | "join.space" | "join.case"
        )
    })
    .collect();
    let mut rungs: Vec<(Vec<usize>, Vec<Deco>)> = vec![(safe, decos), (Vec::new(), Vec::new())];
    for (applied, decos) in rungs.drain(..) {
        let cand = candidate(content, validated, &applied, &decos);
        let g = Ctxt {
            cx,
            chunk,
            cand: &cand,
            first_origin,
            whitespace_only: false,
        };
        let v = guards::verify(&g);
        co.candidates += 1;
        tally(&mut co, &v);
        if v.pass() {
            // Everything emitted but not in this rung is kept as said.
            for &i in &mine {
                if held[i].is_none() && !applied.contains(&i) {
                    held[i] = Some(Held {
                        by: HeldBy::Guard(gid),
                        detail: "kept as said".into(),
                    });
                }
            }
            for d in &last_decos {
                let in_rung = decos.iter().any(|x| {
                    x.patch.rule == d.patch.rule
                        && x.patch.span == d.patch.span
                        && x.patch.replacement == d.patch.replacement
                });
                let already = vetoed_held
                    .iter()
                    .any(|h| h.patch.rule == d.patch.rule && h.patch.span == d.patch.span);
                if !in_rung && !already {
                    let mut hp = d.patch.clone();
                    hp.id = PatchId(*next_id);
                    *next_id = next_id.wrapping_add(1);
                    vetoed_held.push(HeldBack {
                        patch: hp,
                        by: HeldBy::Guard(gid),
                        detail: "kept as said".into(),
                    });
                }
            }
            return finish(
                co,
                v,
                &cand,
                held,
                &mine,
                content,
                vetoed_held,
                CleanPath::SafeSet,
                next_id,
                src,
            );
        }
    }
    // Only a renderer bug gets here.
    co.bug
        .get_or_insert_with(|| "even the plain source failed G0".into());
    for &i in &mine {
        if held[i].is_none() {
            held[i] = Some(Held {
                by: HeldBy::Guard(GuardId::G0Provenance),
                detail: "kept as said".into(),
            });
        }
    }
    co.text = src[chunk.range.start as usize..chunk.range.end as usize].to_string();
    co.path = Some(CleanPath::Verbatim);
    co.held = collect_held(held, &mine, content, vetoed_held);
    co
}

fn tally(co: &mut ChunkOut, v: &Verdict) {
    for k in 0..9 {
        co.ran[k] |= v.ran[k];
    }
    for f in &v.failures {
        co.failed[f.guard.index()] += 1;
    }
}

/// Decorators for this round, minus vetoed keys; the local check vetoes the rest.
fn build_decos(
    cx: &Ctx,
    content: &Content,
    applied: &[usize],
    chunk: &Chunk,
    last: bool,
    vetoed: &mut Vec<VetoKey>,
    vetoed_held: &mut Vec<HeldBack>,
) -> Vec<Deco> {
    let refs: Vec<&Patch> = applied.iter().map(|&i| &content.patches[i]).collect();
    let decos = decor::decorators(
        cx,
        content,
        &refs,
        chunk.range.clone(),
        chunk.first,
        last,
        vetoed,
    );
    let mut keep = Vec::with_capacity(decos.len());
    for d in decos {
        if !d.bypass_local
            && let Some((kind, text)) = local_check(cx, &d.patch)
        {
            vetoed.push((d.patch.rule.clone(), d.patch.span.clone()));
            vetoed_held.push(HeldBack {
                patch: d.patch.clone(),
                by: HeldBy::Protect(kind),
                detail: detail_protect(kind, &text).into(),
            });
            continue;
        }
        keep.push(d);
    }
    keep
}

fn candidate<'p>(
    content: &'p Content,
    validated: &[bool],
    applied: &[usize],
    decos: &'p [Deco],
) -> Vec<CandPatch<'p>> {
    let mut v: Vec<CandPatch<'p>> = applied
        .iter()
        .map(|&i| CandPatch {
            patch: &content.patches[i],
            content: Some(i),
            validated: validated[i],
            injected: content.injected[i],
        })
        .collect();
    v.extend(decos.iter().map(|d| CandPatch {
        patch: &d.patch,
        content: None,
        validated: false,
        injected: d.bypass_local
            || d.patch.rule.as_str().starts_with("test.")
            || matches!(d.patch.reason, Reason::Injected),
    }));
    v.sort_by_key(|c| (c.patch.span.start, c.patch.span.end, c.patch.stage));
    v
}

fn culprits(f: &Failure, cand: &[CandPatch], orig: &[Orig]) -> Vec<usize> {
    let mut out: Vec<usize> = f.direct.clone();
    for (ci, c) in cand.iter().enumerate() {
        if out.contains(&ci) {
            continue;
        }
        let touches_src = f.src.iter().any(|s| {
            let p = &c.patch.span;
            if p.is_empty() {
                s.start < p.start && p.start < s.end
            } else {
                overlaps(p, s)
            }
        });
        let emits_out = f
            .out
            .iter()
            .any(|o| orig[o.clone()].contains(&Orig::Pat(ci as u16)));
        if touches_src || emits_out {
            out.push(ci);
        }
    }
    out
}

/// Any held S5L patch holds its whole list (07 §6.4 step 5, `close_lists`).
fn close_lists(content: &Content, held: &mut [Option<Held>]) {
    loop {
        let mut changed = false;
        for i in 0..content.patches.len() {
            let Some(l) = content.patches[i].list_index() else {
                continue;
            };
            let Some(by) = held[i].as_ref().map(|h| h.by.clone()) else {
                continue;
            };
            for j in 0..content.patches.len() {
                if held[j].is_none() && content.patches[j].list_index() == Some(l) {
                    held[j] = Some(Held {
                        by: by.clone(),
                        detail: "list kept as said".into(),
                    });
                    changed = true;
                }
            }
            if let Some(h) = held[i].as_mut() {
                h.detail = "list kept as said".into();
            }
        }
        if !changed {
            break;
        }
    }
}

fn collect_held(
    held: Vec<Option<Held>>,
    mine: &[usize],
    content: &Content,
    vetoed_held: Vec<HeldBack>,
) -> Vec<HeldBack> {
    let mut out: Vec<HeldBack> = Vec::new();
    for (i, h) in held.into_iter().enumerate() {
        if let Some(h) = h
            && mine.contains(&i)
        {
            out.push(HeldBack {
                patch: content.patches[i].clone(),
                by: h.by,
                detail: h.detail.into(),
            });
        }
    }
    out.extend(vetoed_held);
    out
}

#[allow(clippy::too_many_arguments)]
fn finish(
    mut co: ChunkOut,
    v: Verdict,
    cand: &[CandPatch],
    held: Vec<Option<Held>>,
    mine: &[usize],
    content: &Content,
    vetoed_held: Vec<HeldBack>,
    path: CleanPath,
    next_id: &mut u16,
    _src: &str,
) -> ChunkOut {
    co.text = v.text;
    co.applied = cand
        .iter()
        .map(|c| {
            let mut p = c.patch.clone();
            if c.content.is_none() {
                p.id = PatchId(*next_id);
                *next_id = next_id.wrapping_add(1);
            }
            p
        })
        .collect();
    co.held = collect_held(held, mine, content, vetoed_held);
    co.path = Some(path);
    co
}

/// G0 render integrity for user overrides (`render_with`).
pub(crate) fn render_integrity(
    cx: &Ctx,
    all: &[&Patch],
    out: &str,
    orig: &[Orig],
) -> Result<(), String> {
    let cand: Vec<CandPatch> = all
        .iter()
        .map(|p| CandPatch {
            patch: p,
            content: None,
            validated: false,
            injected: false,
        })
        .collect();
    let chunk = Chunk {
        range: 0..cx.doc.src.len() as u32,
        first: true,
    };
    let g = Ctxt {
        cx,
        chunk: &chunk,
        cand: &cand,
        first_origin: None,
        whitespace_only: true,
    };
    let _ = render::sort_patches;
    guards::integrity(&g, out, orig)
}
