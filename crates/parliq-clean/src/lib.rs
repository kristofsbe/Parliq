//! Guarded typed-patch cleanup (07 · Cleanup and meaning guards).
//!
//! `parliq-clean` turns one finished [`Transcript`] into the text Parliq delivers. It may
//! make text look nicer; it may never change what was said. Every edit is a typed
//! [`Patch`] over a source span. A patch a guard can't prove safe is held back ("kept as
//! said") and the source words stay. The returned text is always the exact bytes of a
//! candidate that passed every guard, except on the explicit `Verbatim` renderer-bug path.
//!
//! Pure Rust: no platform code, no I/O, no threads.

mod align;
mod canon;
pub mod classify;
mod decor;
mod doc;
mod guards;
mod holdback;
mod itn;
mod normalize;
mod phonetic;
mod pipeline;
mod render;
mod rules;
mod stages;
mod tokenize;
mod wordlists;

use parliq_core::text::{
    CleanPath, CleanRecord, GuardReport, HeldBack, Patch, PatchId, Suggestion,
};
#[cfg(any(test, feature = "fault-inject"))]
use parliq_core::text::{PatchClass, RuleId, Stage};
use parliq_core::{TermId, Transcript};
use std::borrow::Cow;

pub use rules::{Owner, Rules, RulesError, RulesWarning, TermSpec, UserRuleSpec};
pub use wordlists::CommonWords;

/// Output style (07 §6.7). Labs' "cleanup off" means "don't call `clean`".
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Style {
    Light,
    AsIType,
    Verbatim,
}

/// The `cleanup.lists` setting (07 §S5L, 02b owns storage).
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum Lists {
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "labels")]
    Labels,
    #[serde(rename = "labels+commands")]
    LabelsCommands,
}

impl Lists {
    /// Per-style default: Light `labels+commands`, As I type `labels`, Verbatim `off`.
    pub fn default_for(style: Style) -> Self {
        match style {
            Style::Light => Lists::LabelsCommands,
            Style::AsIType => Lists::Labels,
            Style::Verbatim => Lists::Off,
        }
    }
}

/// Caret context read during speech (06 prepared delivery), borrowed from
/// `parliq_core::CaretContext` by the caller.
#[derive(Clone, Copy, Debug)]
pub struct CaretView<'a> {
    pub before: &'a str,
    pub after: &'a str,
    pub single_line: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    /// Caret context read during speech, or the editor's own text.
    Caret(CaretView<'a>),
    /// Verified continuation: the previous Parliq insertion, same input revision.
    Continuation {
        previous: &'a str,
        single_line: bool,
    },
    /// No safe context: standalone text, no guessed leading space, no mid-sentence case.
    Standalone { single_line: bool },
}

impl Target<'_> {
    pub fn single_line(&self) -> bool {
        match self {
            Target::Caret(c) => c.single_line,
            Target::Continuation { single_line, .. } | Target::Standalone { single_line } => {
                *single_line
            }
        }
    }
}

pub struct CleanInput<'a> {
    pub transcript: &'a Transcript,
    pub style: Style,
    pub target: Target<'a>,
    /// Labs › Words on screen; empty by default.
    pub screen_terms: &'a [TermId],
    /// `cleanup.lists` for this take; `None` = the style default.
    pub lists: Option<Lists>,
}

/// Per-stage toggles (Settings › Cleanup). All on by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StageSet {
    pub commands: bool,
    pub fillers: bool,
    pub repairs: bool,
    pub dictionary: bool,
    pub lists: bool,
    pub snap: bool,
    pub numbers: bool,
    pub style: bool,
    pub join: bool,
}

impl Default for StageSet {
    fn default() -> Self {
        Self {
            commands: true,
            fillers: true,
            repairs: true,
            dictionary: true,
            lists: true,
            snap: true,
            numbers: true,
            style: true,
            join: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SnapConfig {
    /// 0.85 (initial).
    pub threshold: f32,
    /// At most this many snaps per 100 words (3, initial).
    pub max_per_100: u32,
    /// Best must beat second-best by this much (0.05).
    pub margin: f32,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            threshold: 0.85,
            max_per_100: 3,
            margin: 0.05,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ParagraphConfig {
    pub min_take_words: u32,
    pub min_paragraph_words: u32,
    /// 24 000 samples = 1.5 s.
    pub pause_samples: u64,
}

impl Default for ParagraphConfig {
    fn default() -> Self {
        Self {
            min_take_words: 80,
            min_paragraph_words: 45,
            pause_samples: 24_000,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LabsCleanConfig {
    /// R3 phrase repair (Lab, off). Not implemented in v1; must stay false.
    pub phrase_repair: bool,
    pub stop_phrase: Option<String>,
}

/// A simulated rule bug (07 §6.9.1 fault injection). Test-only.
#[cfg(any(test, feature = "fault-inject"))]
#[derive(Clone, Debug, PartialEq)]
pub struct InjectedPatch {
    pub stage: Stage,
    pub op: InjectOp,
    pub class: PatchClass,
    pub rule: RuleId,
    /// Skip the §6.4 local protection check, so the global guards are exercised.
    pub bypass_local: bool,
    /// The S5L list index this patch joins (exercises list atomicity).
    pub list: Option<u8>,
}

#[cfg(any(test, feature = "fault-inject"))]
#[derive(Clone, Debug, PartialEq)]
pub enum InjectOp {
    /// Replace the first occurrence of `find` (a decorator at S8/S9 is re-emitted every round).
    Replace { find: String, replace: String },
    /// Delete the last word whose span hasn't been vetoed yet (moves left each round).
    DeleteWordRespawn,
}

#[derive(Clone, Debug)]
pub struct CleanConfig {
    pub stages: StageSet,
    /// 0.50 (initial, 05 §8 calibration).
    pub low_conf: f32,
    pub snap: SnapConfig,
    pub paragraph: ParagraphConfig,
    /// 0.97.
    pub survival_min: f32,
    /// 1 200.
    pub chunk_graphemes: u32,
    /// 4 000 000.
    pub align_cells_max: u32,
    /// 3 (at most 4 loop candidates).
    pub max_rounds: u8,
    pub labs: LabsCleanConfig,
    #[cfg(any(test, feature = "fault-inject"))]
    pub inject: Vec<InjectedPatch>,
}

impl Default for CleanConfig {
    fn default() -> Self {
        Self {
            stages: StageSet::default(),
            low_conf: 0.50,
            snap: SnapConfig::default(),
            paragraph: ParagraphConfig::default(),
            survival_min: 0.97,
            chunk_graphemes: 1_200,
            align_cells_max: 4_000_000,
            max_rounds: 3,
            labs: LabsCleanConfig::default(),
            #[cfg(any(test, feature = "fault-inject"))]
            inject: Vec::new(),
        }
    }
}

/// Reusable per-take buffers. Keep one per pipeline thread.
#[derive(Default)]
pub struct Scratch {
    pub(crate) render: String,
    pub(crate) folded: String,
}

impl Scratch {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Counters for one take (07 §6.10 observability).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CleanCounters {
    pub word_byte_range_fallback: u32,
    pub word_unaligned: u32,
    pub control_removed: u32,
    pub list_formatted: u32,
    pub list_held: u32,
}

/// The borrowed cleanup result.
#[derive(Clone, Debug)]
pub struct CleanResult<'a> {
    /// S0 output; patch spans index into this.
    pub source: Cow<'a, str>,
    /// What gets delivered; `Borrowed` on the identity path when S0 changed nothing.
    pub text: Cow<'a, str>,
    pub path: CleanPath,
    /// Sorted by span start, non-overlapping; exactly what `text` renders.
    pub applied: Vec<Patch>,
    pub held_back: Vec<HeldBack>,
    pub suggestions: Vec<Suggestion>,
    /// S0 silence marker or empty after S0.
    pub heard_nothing: bool,
    pub report: GuardReport,
    pub counters: CleanCounters,
    pub(crate) rules_revision: u64,
    pub(crate) language: Option<String>,
}

/// A renderer bug found while rendering a user override.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("render bug: {0}")]
pub struct RenderBug(pub String);

impl CleanResult<'_> {
    /// `source` with `applied` plus the given held-back patches, re-rendered with S8/S9
    /// recomputed. A user override ("apply"): G1–G8 are not re-run; G0 render integrity is.
    pub fn render_with(
        &self,
        input: &CleanInput,
        rules: &Rules,
        cfg: &CleanConfig,
        extra: &[PatchId],
    ) -> Result<String, RenderBug> {
        pipeline::render_with(self, input, rules, cfg, extra)
    }

    /// The owned record for persistence (02b `transcript_versions`).
    pub fn to_record(&self, rules: &Rules) -> CleanRecord {
        CleanRecord {
            source: self.source.to_string(),
            text: self.text.to_string(),
            path: self.path,
            applied: self.applied.clone(),
            held_back: self.held_back.clone(),
            suggestions: self.suggestions.clone(),
            heard_nothing: self.heard_nothing,
            report: self.report.clone(),
            rules_revision: rules.revision(),
            language: self.language.clone(),
        }
    }

    /// Revision of the `Rules` this result was computed with.
    pub fn rules_revision(&self) -> u64 {
        self.rules_revision
    }
}

/// Cleans one finished transcript (07 §6.2.6).
pub fn clean<'a>(
    input: &CleanInput<'a>,
    rules: &Rules,
    cfg: &CleanConfig,
    scratch: &mut Scratch,
) -> CleanResult<'a> {
    pipeline::clean(input, rules, cfg, scratch)
}

/// Realtime preview for the HUD: S0, S3, S5 and S8 only, no guards, no report.
/// Display only; the delivered text always comes from [`clean`].
pub fn preview(
    input: &CleanInput<'_>,
    rules: &Rules,
    cfg: &CleanConfig,
    scratch: &mut Scratch,
    out: &mut String,
) {
    pipeline::preview(input, rules, cfg, scratch, out);
}

/// Internal checks for the property tests (07 §6.9.4). Test-only, never in shipped builds.
#[cfg(any(test, feature = "fault-inject"))]
#[doc(hidden)]
pub mod testing {
    use crate::doc::{Doc, items_of};
    use crate::normalize::normalize;
    use crate::pipeline::{Ctx, first_content_origin, validate};
    use crate::tokenize::{TokKind, tokenize};
    use crate::{CleanConfig, CleanInput, CleanResult, Lists, Rules, Style, canon, stages};
    use parliq_core::text::Stage;

    /// Canonical negation words of a text, in order (G2 sequence, no provenance).
    pub fn negations(text: &str) -> Vec<String> {
        let mut toks = Vec::new();
        tokenize(text, &mut toks);
        toks.iter()
            .filter(|t| t.kind == TokKind::Word)
            .flat_map(|t| canon::words(t.text(text), None))
            .filter(|w| canon::is_negation(w))
            .collect()
    }

    /// Ordered number values of a text (G1 extraction), digits and number-word runs.
    pub fn numbers(text: &str) -> Vec<String> {
        let mut toks = Vec::new();
        tokenize(text, &mut toks);
        let items = items_of(text, &toks, |i| {
            !crate::guards::filler_or_own_punct(&toks, text, i)
        });
        crate::guards::extract(&items)
            .into_iter()
            .map(|((v, pct), _)| if pct { format!("{v}%") } else { v })
            .collect()
    }

    /// Negations of the delivered text with provenance: `style.apostrophe_strip` only drops
    /// apostrophes, so its source form (`can't`, not the ordinary word `cant`) is read.
    pub fn negations_out(res: &CleanResult) -> Vec<String> {
        let mut out = String::new();
        let mut pos = 0usize;
        for p in &res.applied {
            if p.rule.as_str() == "style.apostrophe_strip" {
                continue;
            }
            out.push_str(&res.source[pos..p.span.start as usize]);
            out.push_str(&p.replacement);
            pos = p.span.end as usize;
        }
        out.push_str(&res.source[pos..]);
        negations(&out)
    }

    /// `src′` as text (07 §6.4 step 3): the source minus the validated authorised deletions
    /// and validated S2 command spans that `res` applied.
    pub fn src_prime(
        input: &CleanInput,
        rules: &Rules,
        cfg: &CleanConfig,
        res: &CleanResult,
    ) -> String {
        let norm = normalize(&input.transcript.text);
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
            en: input
                .transcript
                .language
                .as_deref()
                .is_none_or(|l| l.starts_with("en")),
            single_line: input.target.single_line(),
            has_conf: input
                .transcript
                .words
                .iter()
                .any(|w| w.confidence.is_some()),
        };
        let content = stages::run_content(&cx);
        let val = validate(&cx, &content);
        let mut out = String::new();
        let mut pos = 0usize;
        let mut removed: Vec<&parliq_core::text::Patch> = content
            .patches
            .iter()
            .enumerate()
            .filter(|(i, p)| {
                val[*i]
                    && (p.class == parliq_core::text::PatchClass::Deletion
                        || p.rule.as_str().starts_with("cmd."))
                    && res
                        .applied
                        .iter()
                        .any(|a| a.span == p.span && a.rule == p.rule)
            })
            .map(|(_, p)| p)
            .collect();
        removed.sort_by_key(|p| p.span.start);
        for p in removed {
            out.push_str(&doc.src[pos..p.span.start as usize]);
            out.push(' ');
            pos = p.span.end as usize;
        }
        out.push_str(&doc.src[pos..]);
        out
    }

    /// The take's first content origin survives in `res` (07 §6.5 G0, property 11):
    /// no applied patch deletes it; only S5–S9 may rewrite it in place.
    pub fn first_word_kept(
        input: &CleanInput,
        rules: &Rules,
        cfg: &CleanConfig,
        res: &CleanResult,
    ) -> bool {
        if res.heard_nothing || res.path == parliq_core::text::CleanPath::Verbatim {
            return true;
        }
        let norm = normalize(&input.transcript.text);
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
            en: input
                .transcript
                .language
                .as_deref()
                .is_none_or(|l| l.starts_with("en")),
            single_line: input.target.single_line(),
            has_conf: input
                .transcript
                .words
                .iter()
                .any(|w| w.confidence.is_some()),
        };
        let content = stages::run_content(&cx);
        let val = validate(&cx, &content);
        let Some(fco) = first_content_origin(&doc, &content.patches, &|i| val[i]) else {
            return true;
        };
        let span = doc.toks[fco].span.clone();
        let _ = Style::Light;
        res.applied.iter().all(|p| {
            let touches = p.span.start < span.end && span.start < p.span.end;
            !touches
                || (matches!(
                    p.stage,
                    Stage::S5Dictionary
                        | Stage::S6Snap
                        | Stage::S7Number
                        | Stage::S8Style
                        | Stage::S9Join
                ) && !p.replacement.is_empty())
        })
    }
}
