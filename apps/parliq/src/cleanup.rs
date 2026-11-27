//! Cleanup between the engine transcript and delivery (07, 14 M3).
//!
//! The coordinator resolves the take's output style from the frozen target's bundle id at
//! key-down (07 §6.7, 01 F20) and runs `parliq_clean::clean` on the finalized transcript.
//! `clean` only ever returns a verified candidate; held-back patches stay in the record.
//! Portable: no platform code.

use parliq_clean::{
    CleanConfig, CleanInput, CleanProfile, Lists, Rules, Scratch, StageSet, Style, Target,
    UserRuleSpec, clean,
};
use parliq_core::Transcript;
use parliq_core::settings::{CleanupSettings, CleanupStages};
use parliq_core::text::{CleanPath, CleanRecord, HeldBy};
use parliq_platform::signpost::{Name, SignpostSpan};
use std::time::Instant;

/// The cleanup part of 02b `ResolvedTakeSettings`, frozen at key-down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeCleanup {
    pub style: Style,
    pub lists: Lists,
    /// The frozen target's bundle id the style was resolved from.
    pub bundle: Option<String>,
    pub show_held_badge: bool,
    /// Settings › Cleanup per-stage toggles in force for this take.
    pub stages: CleanupStages,
    /// The validated `clean_profile` in force, `None` = 07's defaults.
    pub profile: Option<serde_json::Value>,
}

impl TakeCleanup {
    pub fn style_name(&self) -> &'static str {
        style_name(self.style)
    }

    /// For `takes.resolved_settings_json` (02b), with the compiled `Rules::revision()`.
    pub fn to_json(&self, rules_hash: Option<u64>) -> serde_json::Value {
        serde_json::json!({
            "cleanup": {
                "style": self.style_name(),
                "lists": self.lists,
                "target_bundle": self.bundle,
                "rules_hash": rules_hash.map(|h| format!("{h:016x}")),
                "stages": self.stages,
                "clean_profile": self.profile,
            }
        })
    }

    /// Reads back what [`TakeCleanup::to_json`] stored for a take (History re-runs and
    /// held-edit applies use the take's own frozen cleanup inputs). `None` when the take
    /// was stored without cleanup.
    pub fn from_resolved(resolved: &serde_json::Value) -> Option<Self> {
        let c = resolved.get("cleanup")?;
        let style: Style = serde_json::from_value(c.get("style")?.clone()).ok()?;
        Some(Self {
            style,
            lists: c
                .get("lists")
                .and_then(|l| serde_json::from_value(l.clone()).ok())
                .unwrap_or(Lists::default_for(style)),
            bundle: c
                .get("target_bundle")
                .and_then(|b| b.as_str())
                .map(str::to_owned),
            show_held_badge: true,
            stages: c
                .get("stages")
                .and_then(|s| serde_json::from_value(s.clone()).ok())
                .unwrap_or_default(),
            profile: c.get("clean_profile").filter(|p| !p.is_null()).cloned(),
        })
    }

    /// The pipeline config this take ran (or re-runs) with.
    pub fn config(&self) -> CleanConfig {
        config_for(&self.stages, self.profile.as_ref())
    }
}

fn style_name(s: Style) -> &'static str {
    match s {
        Style::Light => "light",
        Style::AsIType => "as_i_type",
        Style::Verbatim => "verbatim",
    }
}

/// `cleanup.stages` and `cleanup.clean_profile` → the pipeline config. A saved profile
/// that fails validation is ignored (07's defaults) and logged, never half-applied.
pub fn config_for(stages: &CleanupStages, profile: Option<&serde_json::Value>) -> CleanConfig {
    let p = match profile.map(CleanProfile::from_json) {
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            tracing::warn!(error = %e, "clean_profile refused; using 07's defaults");
            CleanProfile::default()
        }
        None => CleanProfile::default(),
    };
    p.to_config(StageSet::from_settings(stages))
}

/// Resolves a take's cleanup from the settings `cleanup` group (02b Settings › Cleanup:
/// `default_style`, exact `per_app_style`, `lists`, `stages`, `show_held_badge`,
/// `clean_profile`). Exact bundle-id matches only, never by prefix or name.
pub fn resolve(settings: &CleanupSettings, bundle: Option<&str>) -> TakeCleanup {
    let style = settings.style_for(bundle);
    TakeCleanup {
        style,
        lists: settings.lists_for(style),
        bundle: bundle.map(str::to_owned),
        show_held_badge: settings.show_held_badge,
        stages: settings.stages,
        profile: settings
            .clean_profile
            .clone()
            .filter(|p| CleanProfile::from_json(p).is_ok()),
    }
}

/// One held-back edit, for observers and the future popover (13 §3.1.4).
// Read by the harness observer today; the popover (M4) reads it in every build.
#[cfg_attr(not(feature = "dev-harness"), allow(dead_code))]
#[derive(Clone, Debug)]
pub struct HeldNote {
    pub rule: String,
    pub by: String,
    pub detail: String,
    /// The source words that were kept.
    pub kept: String,
    pub proposed: String,
}

/// What cleanup did to one take.
#[cfg_attr(not(feature = "dev-harness"), allow(dead_code))]
#[derive(Clone, Debug)]
pub struct CleanSummary {
    pub style: &'static str,
    pub path: CleanPath,
    pub applied: usize,
    pub held: Vec<HeldNote>,
    pub verified: bool,
    /// Wall time of `clean` on the coordinator thread.
    pub micros: u32,
}

pub struct Cleaned {
    pub text: String,
    pub record: CleanRecord,
    pub summary: CleanSummary,
}

/// Owns the compiled rules and reusable buffers; lives on the coordinator thread.
pub struct Cleaner {
    rules: Rules,
    scratch: Scratch,
    settings: CleanupSettings,
}

impl Cleaner {
    /// No vocabulary until Settings › Vocabulary exists (M3 S2c, M4); user rules come
    /// only from the dev harness (`--user-rule`) for now.
    pub fn new(settings: CleanupSettings, user_rules: &[UserRuleSpec]) -> Option<Self> {
        let rules = compile(user_rules)?;
        let mut c = Self {
            rules,
            scratch: Scratch::new(),
            settings,
        };
        c.warm_up();
        Some(c)
    }

    /// A newly applied settings revision's `cleanup` group (between gestures only: the
    /// coordinator applies settings when no take is active or in flight).
    pub fn set_settings(&mut self, settings: &CleanupSettings) {
        self.settings = settings.clone();
    }

    /// One clean of a short sentence at startup, so the first take doesn't pay the page
    /// faults of the pipeline's code and tables on the release path (~0.35 ms on mini-m4).
    fn warm_up(&mut self) {
        let tr = Transcript {
            text: "Um, so I think we should, uh, ship it on Friday, not twenty five.".into(),
            words: Vec::new(),
            language: None,
            audio_end: parliq_core::SampleIndex(0),
            fallback_reason: None,
            stats: Default::default(),
        };
        for style in [Style::Light, Style::AsIType] {
            let input = CleanInput {
                transcript: &tr,
                style,
                target: Target::Standalone { single_line: false },
                screen_terms: &[],
                lists: None,
            };
            let _ = clean(
                &input,
                &self.rules,
                &CleanConfig::default(),
                &mut self.scratch,
            );
        }
    }

    /// Recompiles with these user rules, keeping the style table. On a compile error the
    /// current rules stay.
    pub fn set_user_rules(&mut self, user_rules: &[UserRuleSpec]) {
        if let Some(rules) = compile(user_rules) {
            self.rules = rules;
        }
    }

    pub fn resolve(&self, bundle: Option<&str>) -> TakeCleanup {
        resolve(&self.settings, bundle)
    }

    pub fn rules_revision(&self) -> u64 {
        self.rules.revision()
    }

    /// Cleans the finalized transcript. `id` keys the `clean.pipeline` signpost (gesture).
    pub fn run(&mut self, tr: &Transcript, take: &TakeCleanup, id: u64) -> Cleaned {
        let input = CleanInput {
            transcript: tr,
            style: take.style,
            // No caret context yet (06 prepared delivery reads it later): standalone text,
            // no guessed leading space, multi-line.
            target: Target::Standalone { single_line: false },
            screen_terms: &[],
            lists: Some(take.lists),
        };
        let cfg = take.config();
        let t0 = Instant::now();
        let r = {
            let _span = SignpostSpan::begin(Name::CleanPipeline, id);
            clean(&input, &self.rules, &cfg, &mut self.scratch)
        };
        let micros = t0.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
        let held = r
            .held_back
            .iter()
            .map(|h| HeldNote {
                rule: h.patch.rule.0.to_string(),
                by: held_by(&h.by),
                detail: h.detail.to_string(),
                kept: r
                    .source
                    .get(h.patch.span.start as usize..h.patch.span.end as usize)
                    .unwrap_or_default()
                    .to_owned(),
                proposed: h.patch.replacement.to_string(),
            })
            .collect();
        let summary = CleanSummary {
            style: take.style_name(),
            path: r.path,
            applied: r.applied.len(),
            held,
            verified: r.report.verified,
            micros,
        };
        tracing::info!(
            path = ?r.path,
            applied = summary.applied,
            held = summary.held.len(),
            rounds = r.report.rounds,
            candidates = r.report.candidates,
            verified = r.report.verified,
            micros,
            style = summary.style,
            "clean.pipeline"
        );
        if let Some(bug) = &r.report.pipeline_bug {
            tracing::error!(%bug, "cleanup pipeline bug: delivering the source as said");
        }
        Cleaned {
            text: r.text.to_string(),
            record: r.to_record(&self.rules),
            summary,
        }
    }
}

/// Compiles the cleanup rules (no vocabulary yet, user rules from the harness). `None` on
/// a compile error, which is logged.
pub fn compile(user_rules: &[UserRuleSpec]) -> Option<Rules> {
    match Rules::compile(&[], user_rules) {
        Ok((rules, warnings)) => {
            if !warnings.is_empty() {
                tracing::warn!(?warnings, "user rules compiled with warnings");
            }
            Some(rules)
        }
        Err(errors) => {
            tracing::error!(?errors, "cleanup rules failed to compile");
            None
        }
    }
}

fn held_by(by: &HeldBy) -> String {
    match by {
        HeldBy::Protect(k) => format!("protect:{k:?}"),
        HeldBy::Guard(g) => format!("guard:{g:?}"),
        HeldBy::Refusal(r) => format!("refusal:{}", r.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects AC-20.1 (per-app style defaults by exact bundle id) and AC-11.8
    // (`cleanup.lists` defaults per style) on 02b's revision-1 settings.
    #[test]
    fn style_table_defaults() {
        let t = CleanupSettings::default();
        for (bundle, style, lists) in [
            (Some("com.mitchellh.ghostty"), Style::AsIType, Lists::Labels),
            (Some("com.apple.Terminal"), Style::AsIType, Lists::Labels),
            (Some("com.googlecode.iterm2"), Style::AsIType, Lists::Labels),
            (Some("com.t3tools.t3code"), Style::AsIType, Lists::Labels),
            (Some("com.openai.chat"), Style::AsIType, Lists::Labels),
            (
                Some("com.anthropic.claudefordesktop"),
                Style::AsIType,
                Lists::Labels,
            ),
            (
                Some("com.apple.TextEdit"),
                Style::Light,
                Lists::LabelsCommands,
            ),
            // Exact matches only: never a shared prefix.
            (
                Some("com.apple.Terminal.helper"),
                Style::Light,
                Lists::LabelsCommands,
            ),
            (None, Style::Light, Lists::LabelsCommands),
        ] {
            let r = resolve(&t, bundle);
            assert_eq!((r.style, r.lists), (style, lists), "{bundle:?}");
        }
    }
}
