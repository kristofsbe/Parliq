//! Cleanup A/B (09 §5.1): frozen raw transcripts (word timings and confidences intact)
//! replayed through two `parliq-clean` configs. CPU-only, no worker, no audio.
//!
//! Per config it reports the 09 scorecard rows that depend on cleanup (NER cleanup delta,
//! CWER, held takes, held patch rate, first-word deletions, cleanup time). Between the two
//! it reports, per rule, how often A and B applied it, how often each held it back and by
//! which guard, and the takes whose delivered text differs (the side-by-side diff).
//!
//! **Survival** here is 09's per-rule survival: of the patches a rule proposed, the share
//! that reached the delivered text (applied / (applied + held)). 07's G8 *token* survival
//! is internal to `parliq-clean` and not exposed, so `token_survival` stays `None`.

use crate::bench::{
    BenchItem, CleanupSpec, Scorecard, TakeResult, run_cleanup, summarize, take_result,
};
use parliq_clean::Rules;
use parliq_core::Transcript;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// One frozen input: the raw transcript and what scores it.
#[derive(Clone, Debug)]
pub struct AbItem {
    pub item: BenchItem,
    pub raw: Transcript,
}

/// Per-rule counts under one config.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleCounts {
    pub applied: u32,
    pub held: u32,
    /// Held-back patches by guard.
    pub held_by: BTreeMap<String, u32>,
}

impl RuleCounts {
    /// Applied / proposed, `None` when the rule proposed nothing.
    pub fn survival(&self) -> Option<f64> {
        let p = self.applied + self.held;
        (p > 0).then(|| f64::from(self.applied) / f64::from(p))
    }

    pub fn hold_back_rate(&self) -> Option<f64> {
        self.survival().map(|s| 1.0 - s)
    }
}

/// One side of the comparison.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AbSide {
    pub label: String,
    pub cleanup: CleanupSpec,
    pub scorecard: Scorecard,
    pub rules: BTreeMap<String, RuleCounts>,
    pub items: Vec<TakeResult>,
}

/// A take whose delivered text differs between A and B.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AbDiff {
    pub id: String,
    pub raw: String,
    pub a: String,
    pub b: String,
    pub a_rules: Vec<String>,
    pub b_rules: Vec<String>,
    pub a_held: Vec<(String, String)>,
    pub b_held: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AbReport {
    pub a: AbSide,
    pub b: AbSide,
    pub diffs: Vec<AbDiff>,
    /// CWER(B) − CWER(A), on the delivered text.
    pub cwer_delta: Option<f64>,
    /// NER cleanup delta(B) − (A): negative means B loses less meaning to cleanup.
    pub ner_cleanup_delta_delta: f64,
}

fn side(
    label: &str,
    spec: &CleanupSpec,
    items: &[AbItem],
    rules: &Rules,
    vocab: &[String],
) -> AbSide {
    let mut rows = Vec::with_capacity(items.len());
    let mut per_rule: BTreeMap<String, RuleCounts> = BTreeMap::new();
    for (i, it) in items.iter().enumerate() {
        let cleaned = run_cleanup(&it.raw, spec, rules);
        for r in &cleaned.applied_rules {
            per_rule.entry(r.clone()).or_default().applied += 1;
        }
        for (r, g) in &cleaned.held_rules {
            let e = per_rule.entry(r.clone()).or_default();
            e.held += 1;
            *e.held_by.entry(g.clone()).or_default() += 1;
        }
        let mut row = take_result(&it.item, i as u32, 0, &it.raw, cleaned, vocab);
        // Text-only: no audio replay metrics (09 aggregation rule: NULL, never 0).
        row.raw_transcript = None;
        rows.push(row);
    }
    AbSide {
        label: label.to_owned(),
        cleanup: spec.clone(),
        scorecard: summarize(&rows, None, None),
        rules: per_rule,
        items: rows,
    }
}

/// Runs both configs over the same frozen transcripts.
pub fn compare(
    items: &[AbItem],
    a: (&str, &CleanupSpec),
    b: (&str, &CleanupSpec),
    vocab: &[String],
) -> Result<AbReport, String> {
    let rules = Rules::compile(&[], &[])
        .map_err(|e| format!("cleanup rules: {e:?}"))?
        .0;
    let sa = side(a.0, a.1, items, &rules, vocab);
    let sb = side(b.0, b.1, items, &rules, vocab);
    let diffs = sa
        .items
        .iter()
        .zip(&sb.items)
        .filter(|(x, y)| x.cleaned_text != y.cleaned_text)
        .map(|(x, y)| AbDiff {
            id: x.id.clone(),
            raw: x.raw_text.clone(),
            a: x.cleaned_text.clone(),
            b: y.cleaned_text.clone(),
            a_rules: x.applied_rules.clone(),
            b_rules: y.applied_rules.clone(),
            a_held: x.held_rules.clone(),
            b_held: y.held_rules.clone(),
        })
        .collect();
    Ok(AbReport {
        cwer_delta: sb.scorecard.cwer.zip(sa.scorecard.cwer).map(|(b, a)| b - a),
        ner_cleanup_delta_delta: sb.scorecard.ner_cleanup_delta - sa.scorecard.ner_cleanup_delta,
        a: sa,
        b: sb,
        diffs,
    })
}

fn p(v: Option<f64>) -> String {
    v.map_or("—".into(), |x| format!("{:.1}%", x * 100.0))
}

fn md(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', "⏎")
}

impl AbReport {
    pub fn to_markdown(&self, title: &str) -> String {
        let (a, b) = (&self.a, &self.b);
        let mut s = format!(
            "# Cleanup A/B · {title}\n\nA = `{}` ({}), B = `{}` ({}), {} frozen transcript(s). \
             Text-only: no audio, no worker.\n\n| metric | A | B |\n|---|---|---|\n",
            a.label,
            a.cleanup.style.name(),
            b.label,
            b.cleanup.style.name(),
            a.items.len()
        );
        let rows_a = a.scorecard.rows();
        let rows_b = b.scorecard.rows();
        for ((k, va, _), (_, vb, _)) in rows_a.iter().zip(&rows_b) {
            if matches!(
                *k,
                "CWER"
                    | "NER score"
                    | "NER penalty raw / clean / Δ"
                    | "negation errors"
                    | "number errors"
                    | "cleanup first-word deletions"
                    | "held takes"
                    | "held patch rate"
                    | "cleanup p95"
            ) {
                let _ = writeln!(s, "| {k} | {va} | {vb} |");
            }
        }
        let _ = writeln!(
            s,
            "| CWER delta (B − A) | | {} |\n| NER cleanup delta (B − A) | | {:+.2} |",
            self.cwer_delta
                .map_or("—".into(), |d| format!("{:+.2}%", d * 100.0)),
            self.ner_cleanup_delta_delta
        );
        s += "\n## Per rule\n\n| rule | A applied | A held | A survival | B applied | B held | B survival | held by guard (A / B) |\n|---|---|---|---|---|---|---|---|\n";
        let mut names: Vec<&String> = a.rules.keys().chain(b.rules.keys()).collect();
        names.sort();
        names.dedup();
        let empty = RuleCounts::default();
        for r in names {
            let x = a.rules.get(r).unwrap_or(&empty);
            let y = b.rules.get(r).unwrap_or(&empty);
            let g = |c: &RuleCounts| {
                c.held_by
                    .iter()
                    .map(|(k, v)| format!("{k}×{v}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            let _ = writeln!(
                s,
                "| `{r}` | {} | {} | {} | {} | {} | {} | {} / {} |",
                x.applied,
                x.held,
                p(x.survival()),
                y.applied,
                y.held,
                p(y.survival()),
                g(x),
                g(y)
            );
        }
        let _ = writeln!(s, "\n## Diffs ({} take(s) differ)\n", self.diffs.len());
        if !self.diffs.is_empty() {
            s += "| take | raw | A | B |\n|---|---|---|---|\n";
            for d in &self.diffs {
                let _ = writeln!(
                    s,
                    "| {} | {} | {} | {} |",
                    d.id,
                    md(&d.raw),
                    md(&d.a),
                    md(&d.b)
                );
            }
        }
        s
    }

    /// CSV: one row per rule, both configs.
    pub fn rules_csv(&self) -> String {
        let mut s = String::from("rule,a_applied,a_held,a_survival,b_applied,b_held,b_survival\n");
        let mut names: Vec<&String> = self.a.rules.keys().chain(self.b.rules.keys()).collect();
        names.sort();
        names.dedup();
        let empty = RuleCounts::default();
        let f = |v: Option<f64>| v.map_or(String::new(), |x| format!("{x:.4}"));
        for r in names {
            let x = self.a.rules.get(r).unwrap_or(&empty);
            let y = self.b.rules.get(r).unwrap_or(&empty);
            let _ = writeln!(
                s,
                "{r},{},{},{},{},{},{}",
                x.applied,
                x.held,
                f(x.survival()),
                y.applied,
                y.held,
                f(y.survival())
            );
        }
        s
    }
}

/// Takes kept for one rule's drill-down even when A and B agree on them.
const EXAMPLES_PER_RULE: usize = 3;
/// Drill-down items in one view (a frame holds them as excerpts).
const MAX_VIEW_ITEMS: usize = 60;

/// The 02b view of a report for Studio's Cleanup A/B card: per-rule counts on both sides
/// and a drill-down of takes that differ, had something held back, or are one of a rule's
/// first examples.
pub fn view(report: &AbReport, title: &str) -> parliq_ipc::bench::CleanupAbView {
    use parliq_ipc::bench::{AbItemView, AbRuleCounts, AbRuleView, CleanupAbView, excerpt};
    let counts = |c: Option<&RuleCounts>| {
        c.map(|c| AbRuleCounts {
            applied: c.applied,
            held: c.held,
            held_by: c.held_by.iter().map(|(g, n)| (g.clone(), *n)).collect(),
        })
        .unwrap_or_default()
    };
    let mut names: Vec<&String> = report.a.rules.keys().chain(report.b.rules.keys()).collect();
    names.sort();
    names.dedup();
    let rules: Vec<AbRuleView> = names
        .iter()
        .map(|r| AbRuleView {
            rule: (*r).clone(),
            a: counts(report.a.rules.get(*r)),
            b: counts(report.b.rules.get(*r)),
        })
        .collect();
    let pairs: Vec<_> = report.a.items.iter().zip(&report.b.items).collect();
    let fired = |x: &TakeResult, rule: &str| {
        x.applied_rules.iter().any(|r| r == rule) || x.held_rules.iter().any(|(r, _)| r == rule)
    };
    let mut keep: Vec<bool> = pairs
        .iter()
        .map(|(a, b)| {
            a.cleaned_text != b.cleaned_text || !a.held_rules.is_empty() || !b.held_rules.is_empty()
        })
        .collect();
    for r in &names {
        for (i, _) in pairs
            .iter()
            .enumerate()
            .filter(|(_, (a, b))| fired(a, r) || fired(b, r))
            .take(EXAMPLES_PER_RULE)
        {
            keep[i] = true;
        }
    }
    let items = pairs
        .iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .take(MAX_VIEW_ITEMS)
        .map(|((a, b), _)| AbItemView {
            id: a.id.clone(),
            take: match &a.source {
                crate::bench::ItemSource::Take(t) => t.parse().ok().map(parliq_core::TakeId),
                crate::bench::ItemSource::External(_) => None,
            },
            reference: excerpt(a.reference.as_deref().unwrap_or("")),
            raw: excerpt(&a.raw_text),
            a: excerpt(&a.cleaned_text),
            b: excerpt(&b.cleaned_text),
            a_rules: a.applied_rules.clone(),
            b_rules: b.applied_rules.clone(),
            a_held: a.held_rules.clone(),
            b_held: b.held_rules.clone(),
            differs: a.cleaned_text != b.cleaned_text,
        })
        .collect();
    CleanupAbView {
        title: title.to_owned(),
        a_label: report.a.label.clone(),
        b_label: report.b.label.clone(),
        takes: report.a.items.len() as u32,
        a: Box::new(report.a.scorecard.clone()),
        b: Box::new(report.b.scorecard.clone()),
        cwer_delta: report.cwer_delta,
        ner_cleanup_delta_delta: report.ner_cleanup_delta_delta,
        rules,
        differing: report.diffs.len() as u32,
        items,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::bench::CleanupStyle;
    use parliq_core::SampleIndex;

    fn t(text: &str) -> Transcript {
        Transcript {
            text: text.into(),
            words: Vec::new(),
            language: Some("en".into()),
            audio_end: SampleIndex(16_000),
            fallback_reason: None,
            stats: Default::default(),
        }
    }

    // 09 §5.1: cleanup off vs Light over the same frozen transcripts: off never calls
    // `clean` (no patches, delivered = raw), Light's applied patches show up per rule with
    // their survival, and the takes whose delivered text differs are listed as diffs.
    #[test]
    fn off_vs_light() {
        let items: Vec<AbItem> = [("um so we ship it today", "So we ship it today.")]
            .iter()
            .enumerate()
            .map(|(i, (raw, reference))| AbItem {
                item: BenchItem::external(format!("t{i}"), Vec::new(), Some((*reference).into())),
                raw: t(raw),
            })
            .collect();
        let off = CleanupSpec::default();
        let light = CleanupSpec {
            style: CleanupStyle::Light,
            ..CleanupSpec::default()
        };
        let r = compare(&items, ("off", &off), ("light", &light), &[]).unwrap();
        assert!(r.a.rules.is_empty());
        assert_eq!(r.a.items[0].cleaned_text, "um so we ship it today");
        assert!(r.b.rules.values().any(|c| c.applied > 0), "{:?}", r.b.rules);
        assert_eq!(r.diffs.len(), 1);
        assert!(!r.b.items[0].cleanup_first_word_deleted);
        assert!(r.to_markdown("t").contains("## Per rule"));
    }
}
