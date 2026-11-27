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
mod fasthash;
mod guards;
mod holdback;
mod itn;
mod normalize;
mod phonetic;
mod pipeline;
mod render;
mod rules;
mod stages;
pub mod teach;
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

/// Output style (07 §6.7) and the `cleanup.lists` setting (07 §S5L): one type each,
/// defined in `parliq-core` with the settings that store them (02b `OutputStyle` is a type
/// alias for 07's `Style`). Wire names are snake-case (`light`, `as_i_type`, `verbatim`;
/// `off`, `labels`, `labels+commands`). Labs' "cleanup off" means "don't call `clean`".
pub use parliq_core::settings::{ListsSetting as Lists, OutputStyle as Style};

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

impl StageSet {
    /// Settings › Cleanup per-stage toggles (02b `cleanup.stages`, S2–S8) onto the
    /// pipeline's stages. S5L follows S5 (it is part of the dictionary stage's list rules;
    /// `cleanup.lists` chooses its mode), and S9 join stays on: 07 owns it, not a toggle.
    pub fn from_settings(s: &parliq_core::settings::CleanupStages) -> Self {
        Self {
            commands: s.s2,
            fillers: s.s3,
            repairs: s.s4,
            dictionary: s.s5,
            lists: s.s5,
            snap: s.s6,
            numbers: s.s7,
            style: s.s8,
            join: true,
        }
    }
}

/// The current `clean_profile` format (02b: "the complete validated `CleanConfig` from 07
/// with a version").
pub const CLEAN_PROFILE_VERSION: u32 = 1;

/// 02b `cleanup.clean_profile`: the tunable part of [`CleanConfig`] with its version.
/// Stages come from `cleanup.stages`, Labs flags from `labs.*`; neither is repeated here.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanProfile {
    pub version: u32,
    pub low_conf: f32,
    pub snap: SnapConfig,
    pub paragraph: ParagraphConfig,
    pub survival_min: f32,
    pub chunk_graphemes: u32,
    pub align_cells_max: u32,
    pub max_rounds: u8,
}

impl Default for CleanProfile {
    fn default() -> Self {
        let c = CleanConfig::default();
        Self {
            version: CLEAN_PROFILE_VERSION,
            low_conf: c.low_conf,
            snap: c.snap,
            paragraph: c.paragraph,
            survival_min: c.survival_min,
            chunk_graphemes: c.chunk_graphemes,
            align_cells_max: c.align_cells_max,
            max_rounds: c.max_rounds,
        }
    }
}

/// Why a saved `clean_profile` was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("clean_profile: {0}")]
pub struct ProfileError(pub String);

impl CleanProfile {
    /// Decodes and validates a saved profile. Ranges are the ones 07's guards stay sound
    /// in: a survival floor below 0.9 or a fourth candidate round would weaken G-checks.
    pub fn from_json(v: &serde_json::Value) -> Result<Self, ProfileError> {
        let p: CleanProfile =
            serde_json::from_value(v.clone()).map_err(|e| ProfileError(e.to_string()))?;
        p.validate()?;
        Ok(p)
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        let bad = |m: &str| Err(ProfileError(m.into()));
        if self.version != CLEAN_PROFILE_VERSION {
            return bad("unsupported version");
        }
        if !(0.0..=1.0).contains(&self.low_conf) {
            return bad("low_conf outside 0..=1");
        }
        if !(0.9..=1.0).contains(&self.survival_min) {
            return bad("survival_min outside 0.9..=1");
        }
        if !(0.5..=1.0).contains(&self.snap.threshold) || !(0.0..=0.5).contains(&self.snap.margin) {
            return bad("snap threshold or margin out of range");
        }
        if self.max_rounds == 0 || self.max_rounds > 3 {
            return bad("max_rounds outside 1..=3");
        }
        if self.chunk_graphemes < 100 || self.align_cells_max < 10_000 {
            return bad("chunk_graphemes or align_cells_max too small");
        }
        Ok(())
    }

    /// The pipeline config for these values and stages; Labs flags stay at their defaults.
    pub fn to_config(&self, stages: StageSet) -> CleanConfig {
        CleanConfig {
            stages,
            low_conf: self.low_conf,
            snap: self.snap,
            paragraph: self.paragraph,
            survival_min: self.survival_min,
            chunk_graphemes: self.chunk_graphemes,
            align_cells_max: self.align_cells_max,
            max_rounds: self.max_rounds,
            ..CleanConfig::default()
        }
    }
}

/// [`CleanResult::render_with`] on a stored record (02b `ResolveHeld` from History): the
/// record's source, applied and held-back patches, re-rendered with `extra` applied. The
/// input must be the record's own raw transcript, style and lists, and `rules` must be at
/// the record's `rules_revision`; a source mismatch is a [`RenderBug`], never a guess.
pub fn render_record_with(
    record: &CleanRecord,
    input: &CleanInput,
    rules: &Rules,
    cfg: &CleanConfig,
    extra: &[PatchId],
) -> Result<String, RenderBug> {
    let held = pipeline::Held {
        source: &record.source,
        applied: &record.applied,
        held_back: &record.held_back,
        heard_nothing: record.heard_nothing,
    };
    pipeline::render_with(held, input, rules, cfg, extra)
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
        let held = pipeline::Held {
            source: &self.source,
            applied: &self.applied,
            held_back: &self.held_back,
            heard_nothing: self.heard_nothing,
        };
        pipeline::render_with(held, input, rules, cfg, extra)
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

#[cfg(test)]
mod profile_tests {
    use super::*;

    // Protects 02b `cleanup.clean_profile` and `cleanup.stages`: the default profile
    // reproduces `CleanConfig::default()`, a profile that would weaken the guards is
    // refused, and each S2–S8 toggle reaches exactly its stage (S9 join stays on).
    #[test]
    fn profile_and_stages() {
        let p = CleanProfile::default();
        let back = CleanProfile::from_json(&serde_json::to_value(p).unwrap()).unwrap();
        let (c, d) = (back.to_config(StageSet::default()), CleanConfig::default());
        assert_eq!(
            (c.low_conf, c.survival_min, c.max_rounds, c.chunk_graphemes),
            (d.low_conf, d.survival_min, d.max_rounds, d.chunk_graphemes)
        );
        for bad in [
            serde_json::json!({ "survival_min": 0.5 }),
            serde_json::json!({ "max_rounds": 4 }),
            serde_json::json!({ "version": 2 }),
            serde_json::json!({ "unknown": 1 }),
        ] {
            let mut v = serde_json::to_value(p).unwrap();
            for (k, x) in bad.as_object().unwrap() {
                v[k] = x.clone();
            }
            assert!(CleanProfile::from_json(&v).is_err(), "{bad}");
        }
        let all = parliq_core::settings::CleanupStages::default();
        assert_eq!(StageSet::from_settings(&all), StageSet::default());
        let off = |f: fn(&mut parliq_core::settings::CleanupStages)| {
            let mut s = all;
            f(&mut s);
            StageSet::from_settings(&s)
        };
        assert!(!off(|s| s.s2 = false).commands);
        assert!(!off(|s| s.s3 = false).fillers);
        assert!(!off(|s| s.s4 = false).repairs);
        let s5 = off(|s| s.s5 = false);
        assert!(!s5.dictionary && !s5.lists);
        assert!(!off(|s| s.s6 = false).snap);
        assert!(!off(|s| s.s7 = false).numbers);
        let s8 = off(|s| s.s8 = false);
        assert!(!s8.style && s8.join);
    }
}
