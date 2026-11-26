//! Content stages S2–S7 (incl. S5L), in pipeline order (07 §6.3).

mod s2_command;
mod s3_filler;
mod s4_repair;
mod s5_dict;
pub(crate) mod s5l_list;
mod s6_snap;
mod s7_itn;

pub(crate) use s2_command::detect as detect_commands;
pub(crate) use s3_filler::{dup_pairs as dup_pairs_pub, filler_span_ok};
pub(crate) use s4_repair::revalidate as revalidate_repair;

use parliq_core::text::{
    Authority, Evidence, HeldBy, Patch, PatchClass, PatchId, Reason, RuleId, Stage, Suggestion,
};
use std::ops::Range;

use crate::pipeline::Ctx;
use crate::tokenize::TokFlags;

/// One S5L list as emitted.
#[derive(Clone, Debug)]
pub(crate) struct ListInfo {
    /// From the first list patch to the last (chunk legality, no paragraphs inside).
    pub region: Range<u32>,
}

/// Content patches of one take, fixed once emitted apart from hold-back.
#[derive(Default, Debug)]
pub(crate) struct Content {
    pub patches: Vec<Patch>,
    /// Patches emitted already held (S4 refusals, S5L refusals).
    pub pre_held: Vec<(usize, HeldBy, Box<str>)>,
    pub lists: Vec<ListInfo>,
    pub suggestions: Vec<Suggestion>,
    /// Per patch: an injected patch that skips the local check.
    pub bypass_local: Vec<bool>,
    /// Per patch: injected (test-only).
    pub injected: Vec<bool>,
    /// The take's last content token sits inside an S5L list candidate (applied or held).
    pub ends_in_list_candidate: bool,
}

pub(crate) fn overlaps(a: &Range<u32>, b: &Range<u32>) -> bool {
    match (a.is_empty(), b.is_empty()) {
        (false, false) => a.start < b.end && b.start < a.end,
        (true, false) => b.start < a.start && a.start < b.end,
        (false, true) => a.start < b.start && b.start < a.end,
        (true, true) => a.start == b.start,
    }
}

impl Content {
    pub fn overlaps_any(&self, span: &Range<u32>) -> bool {
        self.patches.iter().any(|p| overlaps(&p.span, span))
    }

    /// Adds a patch unless it overlaps an existing one (07 §6.3 overlap rule).
    pub fn push(&mut self, mut p: Patch) -> Option<usize> {
        if self.overlaps_any(&p.span) {
            return None;
        }
        let i = self.patches.len();
        p.id = PatchId(i as u16);
        self.patches.push(p);
        self.bypass_local.push(false);
        self.injected.push(false);
        Some(i)
    }

    /// Removes patch `i` (an S3 filler an S7 run subsumes), keeping ids dense.
    pub fn remove(&mut self, i: usize) {
        self.patches.remove(i);
        self.bypass_local.remove(i);
        self.injected.remove(i);
        for (k, p) in self.patches.iter_mut().enumerate() {
            p.id = PatchId(k as u16);
        }
        self.pre_held.retain(|(j, _, _)| *j != i);
        for (j, _, _) in &mut self.pre_held {
            if *j > i {
                *j -= 1;
            }
        }
    }

    pub fn push_held(&mut self, p: Patch, by: HeldBy, detail: &str) -> Option<usize> {
        let i = self.push(p)?;
        self.pre_held.push((i, by, detail.into()));
        Some(i)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mk(
    span: Range<u32>,
    replacement: impl Into<Box<str>>,
    stage: Stage,
    rule: RuleId,
    class: PatchClass,
    authority: Authority,
    reason: Reason,
    evidence: Option<Evidence>,
) -> Patch {
    Patch {
        id: PatchId(0),
        span,
        replacement: replacement.into(),
        stage,
        rule,
        class,
        authority,
        reason,
        evidence,
    }
}

/// Runs S2–S7 (S5L included) for the take's language and style.
pub(crate) fn run_content(cx: &Ctx) -> Content {
    let mut c = Content::default();
    let verbatim = cx.style == crate::Style::Verbatim;
    let st = cx.cfg.stages;
    inject(cx, &mut c, Stage::S2Command);
    if cx.en && !verbatim && st.commands {
        s2_command::run(cx, &mut c);
    }
    inject(cx, &mut c, Stage::S3Filler);
    if cx.en && !verbatim && st.fillers {
        s3_filler::run(cx, &mut c);
    }
    inject(cx, &mut c, Stage::S4Repair);
    if cx.en && !verbatim && st.repairs {
        s4_repair::run(cx, &mut c);
    }
    inject(cx, &mut c, Stage::S5Dictionary);
    if !verbatim && st.dictionary {
        s5_dict::run(cx, &mut c);
    }
    inject(cx, &mut c, Stage::S5List);
    // Never in Verbatim, whatever `cleanup.lists` says (07 §6.7, C138).
    if cx.en && !verbatim && st.lists && cx.lists != crate::Lists::Off {
        s5l_list::run(cx, &mut c);
    }
    inject(cx, &mut c, Stage::S6Snap);
    if cx.en && !verbatim && st.snap {
        s6_snap::run(cx, &mut c);
    }
    inject(cx, &mut c, Stage::S7Number);
    if cx.en && !verbatim && st.numbers {
        s7_itn::run(cx, &mut c);
    }
    c
}

/// Emits test-only injected content patches for `stage` before the real stage runs.
#[cfg(any(test, feature = "fault-inject"))]
fn inject(cx: &Ctx, c: &mut Content, stage: Stage) {
    use crate::InjectOp;
    for inj in &cx.cfg.inject {
        if inj.stage != stage || stage.is_decorator() {
            continue;
        }
        let InjectOp::Replace { find, replace } = &inj.op else {
            continue;
        };
        let Some(pos) = cx.doc.src.find(find.as_str()) else {
            continue;
        };
        let span = pos as u32..(pos + find.len()) as u32;
        let reason = match inj.list {
            Some(list) => Reason::List {
                list,
                kind: parliq_core::text::ListKind::Numbered,
                role: parliq_core::text::ListRole::Command,
            },
            None => Reason::Injected,
        };
        let p = mk(
            span,
            replace.as_str(),
            stage,
            inj.rule.clone(),
            inj.class,
            Authority::Rule,
            reason,
            None,
        );
        if let Some(i) = c.push(p) {
            c.bypass_local[i] = inj.bypass_local;
            c.injected[i] = true;
        }
    }
}

#[cfg(not(any(test, feature = "fault-inject")))]
fn inject(_cx: &Ctx, _c: &mut Content, _stage: Stage) {}

/// Token is a filler word (skipped by S2/S5L boundary tests).
pub(crate) fn is_filler(cx: &Ctx, i: usize) -> bool {
    cx.doc.toks[i].has(TokFlags::FILLER_FORM)
}
