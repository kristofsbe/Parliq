//! Orchestration: S0 → content stages → chunked hold-back (07 §6.2.6, §6.4).

use parliq_core::text::{CleanPath, GuardReport, ListRole, Patch, PatchClass, Reason, Stage};
use std::borrow::Cow;
use std::time::Instant;

use crate::decor;
use crate::doc::Doc;
use crate::holdback;
use crate::normalize::{is_silence, normalize};
use crate::render::{self, Orig};
use crate::rules::Rules;
use crate::stages::{self, Content, s5l_list};
use crate::tokenize::{TokFlags, TokKind};
use crate::{
    CleanConfig, CleanCounters, CleanInput, CleanResult, Lists, RenderBug, Scratch, Style, Target,
};

pub(crate) struct Ctx<'c> {
    pub input: &'c CleanInput<'c>,
    pub rules: &'c Rules,
    pub cfg: &'c CleanConfig,
    pub doc: &'c Doc<'c>,
    pub style: Style,
    pub lists: Lists,
    pub en: bool,
    pub single_line: bool,
    /// The transcript carries at least one word confidence.
    pub has_conf: bool,
}

impl Ctx<'_> {
    pub fn ait(&self) -> bool {
        self.style == Style::AsIType
    }
}

fn is_english(lang: Option<&str>) -> bool {
    match lang {
        None => true,
        Some(l) => {
            let l = l.to_ascii_lowercase();
            l == "en" || l.starts_with("en-") || l.starts_with("en_")
        }
    }
}

/// The take's first content origin (07 §6.5 G0, R2b): skip leading closed-set fillers
/// deleted by a validated `filler.*`, validated S2 command spans and S5L command/label
/// words. Stutters need no rule: `dup.*` deletes later copies, so the first copy is it.
pub(crate) fn first_content_origin(
    doc: &Doc,
    patches: &[Patch],
    validated: &dyn Fn(usize) -> bool,
) -> Option<usize> {
    for (i, t) in doc.toks.iter().enumerate() {
        if !t.is_content() || t.has(TokFlags::LIST_MARKER) {
            continue;
        }
        let skip = patches.iter().enumerate().any(|(pi, p)| {
            if !(p.span.start <= t.span.start && t.span.end <= p.span.end) || !validated(pi) {
                return false;
            }
            let r = p.rule.as_str();
            (r.starts_with("filler.") && t.has(TokFlags::FILLER_FORM))
                || r.starts_with("cmd.")
                || matches!(
                    p.reason,
                    Reason::List {
                        role: ListRole::Command | ListRole::Label,
                        ..
                    }
                )
        });
        if !skip {
            return Some(i);
        }
    }
    None
}

/// Re-derives the validated evidence for every content patch (07 §6.5).
pub(crate) fn validate(cx: &Ctx, content: &Content) -> Vec<bool> {
    let doc = cx.doc;
    let cmds = stages::detect_commands(doc, cx.single_line);
    let dups = stages_dup_pairs(doc);
    let lists =
        if cx.en && cx.style != Style::Verbatim && cx.lists != Lists::Off && cx.cfg.stages.lists {
            s5l_list::derive(cx, &content_without_lists(content))
        } else {
            Vec::new()
        };
    content
        .patches
        .iter()
        .map(|p| {
            let r = p.rule.as_str();
            if r.starts_with("filler.")
                && p.class == PatchClass::Deletion
                && p.stage == Stage::S3Filler
            {
                let others: Vec<&Patch> = content
                    .patches
                    .iter()
                    .filter(|q| {
                        // What S3 saw when it emitted this filler: S2 commands and earlier fillers.
                        q.id != p.id
                            && (q.stage == Stage::S2Command
                                || q.rule.as_str().starts_with("dup.")
                                || (q.stage == Stage::S3Filler && q.span.start < p.span.start))
                    })
                    .collect();
                let covered = |s: &std::ops::Range<u32>| {
                    others
                        .iter()
                        .any(|q| q.span.start <= s.start && s.end <= q.span.end)
                };
                return stages::filler_span_ok(doc, &p.span, &covered)
                    && r == format!("filler.{}", word_in(doc, &p.span).unwrap_or_default());
            }
            if let Some(w) = r.strip_prefix("dup.") {
                return p.class == PatchClass::Deletion
                    && dups.iter().any(|&(a, b)| {
                        doc.toks[a].span.end == p.span.start
                            && doc.toks[b].span.end == p.span.end
                            && doc.low(b) == w
                    });
            }
            if r == "repair.typed" {
                return p.class == PatchClass::Deletion
                    && p.authority == parliq_core::text::Authority::Verified
                    && stages::revalidate_repair(doc, cx.rules, &p.span);
            }
            if r.starts_with("cmd.") {
                return cmds
                    .iter()
                    .any(|c| c.span == p.span && *c.replacement == *p.replacement);
            }
            if r.starts_with("list.explicit.") {
                return lists.iter().any(|l| {
                    l.patches.iter().any(|q| {
                        q.span == p.span && q.replacement == p.replacement && q.reason == p.reason
                    })
                });
            }
            false
        })
        .collect()
}

fn content_without_lists(c: &Content) -> Vec<Patch> {
    c.patches
        .iter()
        .filter(|p| p.stage < Stage::S5List && !p.rule.as_str().starts_with("test."))
        .cloned()
        .collect()
}

fn stages_dup_pairs(doc: &Doc) -> Vec<(usize, usize)> {
    crate::stages::dup_pairs_pub(doc)
}

fn word_in(doc: &Doc, span: &std::ops::Range<u32>) -> Option<String> {
    doc.toks
        .iter()
        .enumerate()
        .find(|(_, t)| {
            t.kind == TokKind::Word && t.span.start >= span.start && t.span.end <= span.end
        })
        .map(|(i, _)| doc.low(i).to_string())
}

pub(crate) fn clean<'a>(
    input: &CleanInput<'a>,
    rules: &Rules,
    cfg: &CleanConfig,
    scratch: &mut Scratch,
) -> CleanResult<'a> {
    let t0 = Instant::now();
    let raw: &'a str = &input.transcript.text;
    let language = input.transcript.language.clone();
    if is_silence(raw) {
        return heard_nothing(raw, rules, language, t0);
    }
    let norm = normalize(raw);
    if norm.source.is_empty() {
        return heard_nothing(raw, rules, language, t0);
    }
    let source = norm.source;
    let mut counters = CleanCounters {
        control_removed: norm.control_removed,
        ..CleanCounters::default()
    };
    let outcome = {
        let doc = Doc::build(&source, &norm.map, input.transcript, rules, cfg.low_conf);
        counters.word_byte_range_fallback = doc.byte_range_fallback;
        counters.word_unaligned = doc.unaligned;
        let cx = Ctx {
            input,
            rules,
            cfg,
            doc: &doc,
            style: input.style,
            lists: input.lists.unwrap_or(Lists::default_for(input.style)),
            en: is_english(input.transcript.language.as_deref()),
            single_line: input.target.single_line(),
            has_conf: input
                .transcript
                .words
                .iter()
                .any(|w| w.confidence.is_some()),
        };
        let content = stages::run_content(&cx);
        holdback::run(&cx, content, scratch)
    };
    let mut report = outcome.report;
    report.micros = t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
    counters.list_formatted = u32::from(report.lists);
    counters.list_held = outcome.lists_held;
    let text = match outcome.text {
        None => source.clone(),
        Some(t) => Cow::Owned(t),
    };
    CleanResult {
        source,
        text,
        path: outcome.path,
        applied: outcome.applied,
        held_back: outcome.held_back,
        suggestions: outcome.suggestions,
        heard_nothing: false,
        report,
        counters,
        rules_revision: rules.revision(),
        language,
    }
}

fn heard_nothing<'a>(
    raw: &'a str,
    rules: &Rules,
    language: Option<String>,
    t0: Instant,
) -> CleanResult<'a> {
    let report = GuardReport {
        verified: true,
        micros: t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32,
        ..GuardReport::default()
    };
    let _ = raw;
    CleanResult {
        source: Cow::Borrowed(""),
        text: Cow::Borrowed(""),
        path: CleanPath::Identity,
        applied: Vec::new(),
        held_back: Vec::new(),
        suggestions: Vec::new(),
        heard_nothing: true,
        report,
        counters: CleanCounters::default(),
        rules_revision: rules.revision(),
        language,
    }
}

/// Realtime preview: S0, S3, S5 and S8 only, no guards.
pub(crate) fn preview(
    input: &CleanInput<'_>,
    rules: &Rules,
    cfg: &CleanConfig,
    scratch: &mut Scratch,
    out: &mut String,
) {
    out.clear();
    let raw = input.transcript.text.as_str();
    if is_silence(raw) {
        return;
    }
    let norm = normalize(raw);
    let doc = Doc::build(
        &norm.source,
        &norm.map,
        input.transcript,
        rules,
        cfg.low_conf,
    );
    let mut pcfg = cfg.clone();
    pcfg.stages.commands = false;
    pcfg.stages.repairs = false;
    pcfg.stages.lists = false;
    pcfg.stages.snap = false;
    pcfg.stages.numbers = false;
    pcfg.stages.join = false;
    #[cfg(any(test, feature = "fault-inject"))]
    pcfg.inject.clear();
    let cx = Ctx {
        input,
        rules,
        cfg: &pcfg,
        doc: &doc,
        style: input.style,
        lists: Lists::Off,
        en: is_english(input.transcript.language.as_deref()),
        single_line: input.target.single_line(),
        has_conf: input
            .transcript
            .words
            .iter()
            .any(|w| w.confidence.is_some()),
    };
    let content = stages::run_content(&cx);
    let range = 0..doc.src.len() as u32;
    let refs: Vec<&Patch> = content.patches.iter().collect();
    let decos = decor::decorators(&cx, &content, &refs, range.clone(), true, true, &[]);
    let mut all: Vec<&Patch> = refs;
    all.extend(decos.iter().map(|d| &d.patch));
    render::sort_patches(&mut all);
    let mut orig: Vec<Orig> = Vec::new();
    if render::render(doc.src, range, &all, &mut scratch.render, &mut orig).is_ok() {
        out.push_str(&scratch.render);
    } else {
        out.push_str(doc.src);
    }
}

/// What [`render_with`] needs from a cleanup result: a live `CleanResult` or a stored
/// `CleanRecord` (History's apply, 02b `ResolveHeld`).
pub(crate) struct Held<'a> {
    pub source: &'a str,
    pub applied: &'a [Patch],
    pub held_back: &'a [parliq_core::text::HeldBack],
    pub heard_nothing: bool,
}

/// User override: applied + extra held patches, S8/S9 recomputed, G0 render integrity only.
pub(crate) fn render_with(
    res: Held<'_>,
    input: &CleanInput,
    rules: &Rules,
    cfg: &CleanConfig,
    extra: &[parliq_core::text::PatchId],
) -> Result<String, RenderBug> {
    if res.heard_nothing {
        return Ok(String::new());
    }
    let norm = normalize(&input.transcript.text);
    if *norm.source != *res.source {
        return Err(RenderBug(
            "input does not match this result's source".into(),
        ));
    }
    let doc = Doc::build(
        &norm.source,
        &norm.map,
        input.transcript,
        rules,
        cfg.low_conf,
    );
    let cx = Ctx {
        input,
        rules,
        cfg,
        doc: &doc,
        style: input.style,
        lists: input.lists.unwrap_or(Lists::default_for(input.style)),
        en: is_english(input.transcript.language.as_deref()),
        single_line: input.target.single_line(),
        has_conf: input
            .transcript
            .words
            .iter()
            .any(|w| w.confidence.is_some()),
    };
    let mut content: Vec<Patch> = res
        .applied
        .iter()
        .filter(|p| !p.stage.is_decorator())
        .cloned()
        .collect();
    for h in res.held_back {
        if extra.contains(&h.patch.id) && !h.patch.stage.is_decorator() {
            // A whole list is applied together.
            if let Some(l) = h.patch.list_index() {
                for g in res.held_back {
                    if g.patch.list_index() == Some(l)
                        && !content.iter().any(|c| c.id == g.patch.id)
                    {
                        content.push(g.patch.clone());
                    }
                }
            } else if !content.iter().any(|c| c.id == h.patch.id) {
                content.push(h.patch.clone());
            }
        }
    }
    let c = Content {
        patches: content.clone(),
        ..Content::default()
    };
    let range = 0..doc.src.len() as u32;
    let refs: Vec<&Patch> = content.iter().collect();
    let decos = decor::decorators(&cx, &c, &refs, range.clone(), true, true, &[]);
    let mut all = refs;
    all.extend(decos.iter().map(|d| &d.patch));
    render::sort_patches(&mut all);
    let mut out = String::new();
    let mut orig = Vec::new();
    render::render(doc.src, range, &all, &mut out, &mut orig).map_err(RenderBug)?;
    holdback::render_integrity(&cx, &all, &out, &orig).map_err(RenderBug)?;
    let _ = Target::Standalone { single_line: false };
    Ok(out)
}
