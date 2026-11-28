//! What Studio › Labs shows, as plain strings (13 §3.3.5): the scorecard table's columns
//! with their honest labels and `n/K` cohorts (09 §2.3), the best value per column, deltas
//! against the baseline row, run-to-run comparison, the progress row, and Cleanup A/B rule
//! lines. No Rune here, so the edge cases are testable.

use parliq_core::bench::Scorecard;
use parliq_ipc::bench::{AbRuleCounts, BenchAttemptView, BenchProgressView, BenchStage};

/// Which way is better for a column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Better {
    Higher,
    Lower,
}

/// One summary column (13 §3.3.5 table; labels say what was measured).
pub struct Col {
    pub head: &'static str,
    /// The `measured_counts` key for `n/K`, if the metric has a take cohort.
    pub cohort: Option<&'static str>,
    pub better: Better,
    pub get: fn(&Scorecard) -> Option<f64>,
    pub fmt: fn(f64) -> String,
    /// Delta text for `x − base` (same unit as the column).
    pub delta: fn(f64) -> String,
}

fn pct1(x: f64) -> String {
    format!("{x:.1}")
}
fn ratio1(x: f64) -> String {
    format!("{:.1}%", x * 100.0)
}
fn ms0(x: f64) -> String {
    format!("{x:.0}")
}
fn rtf(x: f64) -> String {
    let s = format!("{x:.3}");
    s.strip_prefix('0').map(str::to_owned).unwrap_or(s)
}
fn mib(x: f64) -> String {
    format!("{x:.0}MB")
}
fn cpu(x: f64) -> String {
    format!("{x:.1}s")
}
fn joules(mj: f64) -> String {
    format!("{:.1}J", mj / 1000.0)
}

/// `+0.4` / `−12` (13: deltas as text, U+2212 for minus, no colours).
pub fn signed(x: f64, digits: usize) -> String {
    let s = format!("{:.digits$}", x.abs());
    if s.trim_start_matches(['0', '.']).is_empty() {
        format!("±{s}")
    } else if x < 0.0 {
        format!("−{s}")
    } else {
        format!("+{s}")
    }
}

pub const COLS: [Col; 10] = [
    Col {
        head: "NER",
        cohort: Some("ner_score"),
        better: Better::Higher,
        get: |s| s.ner_score,
        fmt: pct1,
        delta: |d| signed(d, 1),
    },
    Col {
        head: "WER",
        cohort: Some("wer_raw"),
        better: Better::Lower,
        get: |s| s.wer_raw,
        fmt: ratio1,
        delta: |d| signed(d * 100.0, 1),
    },
    Col {
        head: "CWER",
        cohort: Some("ner_score"),
        better: Better::Lower,
        get: |s| s.cwer,
        fmt: ratio1,
        delta: |d| signed(d * 100.0, 1),
    },
    Col {
        head: "HELD%",
        cohort: Some("held_takes_pct"),
        better: Better::Lower,
        get: |s| s.held_takes_pct,
        fmt: |x| format!("{x:.1}%"),
        delta: |d| signed(d, 1),
    },
    Col {
        head: "P50",
        cohort: Some("sim_keyup_to_text"),
        better: Better::Lower,
        get: |s| s.sim_keyup_to_text_p50_ms,
        fmt: ms0,
        delta: |d| signed(d, 0),
    },
    Col {
        head: "P95",
        cohort: Some("sim_keyup_to_text"),
        better: Better::Lower,
        get: |s| s.sim_keyup_to_text_p95_ms,
        fmt: ms0,
        delta: |d| signed(d, 0),
    },
    Col {
        head: "RTF",
        cohort: Some("rtf"),
        better: Better::Lower,
        get: |s| s.rtf_median,
        fmt: rtf,
        delta: |d| signed(d, 3),
    },
    Col {
        head: "PEAK",
        cohort: None,
        better: Better::Lower,
        get: |s| s.phys_footprint_peak_mib,
        fmt: mib,
        delta: |d| signed(d, 0),
    },
    Col {
        head: "CPU/min",
        cohort: None,
        better: Better::Lower,
        get: |s| s.cpu_s_per_audio_min,
        fmt: cpu,
        delta: |d| signed(d, 1),
    },
    Col {
        head: "PB E/min",
        cohort: None,
        better: Better::Lower,
        get: |s| s.process_billed_energy_mj_per_min,
        fmt: joules,
        delta: |d| signed(d / 1000.0, 1),
    },
];

/// The footnote the table always carries (09 §4.3, 13 §3.3.5): what the columns are.
pub const TABLE_NOTE: &str = "P50/P95: simulated replay key-up→text ms (09), not 10's observed-in-target metric · HELD%: takes with ≥1 held edit · CPU/min: worker CPU s per audio minute (rusage) · PB E/min: process-billed energy (rusage, not SoC; macOS only)";

/// A cell: the value, or `—` when nothing was measured (never 0, 09 §2.3).
pub fn cell(sc: Option<&Scorecard>, c: &Col) -> String {
    sc.and_then(|s| (c.get)(s))
        .map_or_else(|| "—".to_owned(), c.fmt)
}

/// `n/K` for a column, empty when the metric has no take cohort or all takes counted.
pub fn cohort(sc: &Scorecard, c: &Col) -> Option<String> {
    let n = *sc.measured_counts.get(c.cohort?)?;
    (n != sc.take_count).then(|| format!("{n}/{}", sc.take_count))
}

/// For each column, the row holding the single best value: only with at least two
/// measured values and no tie for best (13: best value per column inverse).
pub fn best(rows: &[Option<&Scorecard>]) -> Vec<Option<usize>> {
    COLS.iter()
        .map(|c| {
            let vals: Vec<(usize, f64)> = rows
                .iter()
                .enumerate()
                .filter_map(|(i, s)| s.and_then(|s| (c.get)(s)).map(|v| (i, v)))
                .filter(|(_, v)| v.is_finite())
                .collect();
            if vals.len() < 2 {
                return None;
            }
            let key = |v: f64| match c.better {
                Better::Higher => -v,
                Better::Lower => v,
            };
            let top = vals
                .iter()
                .map(|(_, v)| key(*v))
                .fold(f64::INFINITY, f64::min);
            let mut at = vals.iter().filter(|(_, v)| (key(*v) - top).abs() < 1e-12);
            match (at.next(), at.next()) {
                (Some((i, _)), None) => Some(*i),
                _ => None,
            }
        })
        .collect()
}

/// `x − base` as delta text for a column, when both were measured.
pub fn delta(base: Option<&Scorecard>, x: Option<&Scorecard>, c: &Col) -> Option<String> {
    let (b, v) = ((c.get)(base?)?, (c.get)(x?)?);
    Some((c.delta)(v - b))
}

/// `MODEL [style]` for a table row.
#[allow(dead_code)]
pub fn row_label(a: &BenchAttemptView) -> String {
    row_label_with(a, |id| id)
}

/// `MODEL [style]` using a resolved display name (screen review 2026-11-28 #18).
pub fn row_label_with<'a>(a: &'a BenchAttemptView, name: impl Fn(&'a str) -> &'a str) -> String {
    format!("{} [{}]", name(&a.model_id), a.cleanup_style)
}

/// One candidate across two runs: this run's attempt and the other run's.
pub struct ComparePair<'a> {
    pub label: String,
    pub this: Option<&'a Scorecard>,
    pub other: Option<&'a Scorecard>,
}

/// Run A vs run B, candidate by candidate: the same model with the same cleanup style
/// first, else the same model (so a light run compares with an off run), else alone.
#[allow(dead_code)]
pub fn compare<'a>(a: &'a [BenchAttemptView], b: &'a [BenchAttemptView]) -> Vec<ComparePair<'a>> {
    compare_with(a, b, |id| id)
}

/// [`compare`] with a model display-name resolver (screen review 2026-11-28 #18).
pub fn compare_with<'a>(
    a: &'a [BenchAttemptView],
    b: &'a [BenchAttemptView],
    name: impl Fn(&'a str) -> &'a str,
) -> Vec<ComparePair<'a>> {
    let mut used = vec![false; b.len()];
    let mut out = Vec::new();
    for x in a {
        let exact = b.iter().enumerate().position(|(i, y)| {
            !used[i] && y.model_id == x.model_id && y.cleanup_style == x.cleanup_style
        });
        let pick = exact.or_else(|| {
            b.iter()
                .enumerate()
                .position(|(i, y)| !used[i] && y.model_id == x.model_id)
        });
        let other = pick.map(|i| {
            used[i] = true;
            &b[i]
        });
        out.push(ComparePair {
            label: match other {
                Some(o) if o.cleanup_style != x.cleanup_style => {
                    format!(
                        "{} [{} → {}]",
                        name(&x.model_id),
                        x.cleanup_style,
                        o.cleanup_style
                    )
                }
                _ => row_label_with(x, &name),
            },
            this: x.scorecard.as_deref(),
            other: other.and_then(|o| o.scorecard.as_deref()),
        });
    }
    for (y, _) in b.iter().zip(&used).filter(|(_, u)| !**u) {
        out.push(ComparePair {
            label: format!("{} (other run only)", row_label_with(y, &name)),
            this: None,
            other: y.scorecard.as_deref(),
        });
    }
    out
}

/// `[▒▒▒▒░░░░]`: a 50 % dither fill while running, solid when done (13 §3.3.5).
pub fn bar(done: u32, total: u32, width: usize, finished: bool) -> String {
    let filled = if total == 0 {
        0
    } else {
        ((u64::from(done.min(total)) * width as u64) / u64::from(total)) as usize
    };
    let fill = if finished { "█" } else { "▒" };
    format!("[{}{}]", fill.repeat(filled), "░".repeat(width - filled))
}

/// The progress row: `model  [▒▒▒░░] 3/12 · candidate 1/2 · paused · dictating`.
#[allow(dead_code)]
pub fn progress_line(p: &BenchProgressView) -> String {
    progress_line_with(p, |id| id, false)
}

/// [`progress_line`] using a display-name resolver and deferring `"done"` while the
/// selected run's scorecard header is still catching up from `"running"`
/// (screen review 2026-11-28 #18).
pub fn progress_line_with<'a>(
    p: &'a BenchProgressView,
    name: impl Fn(&'a str) -> &'a str,
    run_still_active: bool,
) -> String {
    let finished = p.stage.finished() && !run_still_active;
    let state = if p.stage.finished() && run_still_active {
        "finishing…"
    } else {
        match p.stage {
            BenchStage::Running => "running",
            BenchStage::PausedForDictation => "paused · dictating",
            BenchStage::Completed => "done",
            BenchStage::Partial => "partial",
            BenchStage::Failed => "failed",
            BenchStage::Cancelled => "stopped",
        }
    };
    format!(
        "{}  {} {}/{} · candidate {}/{} · {state}",
        name(&p.model),
        bar(p.done, p.total, 30, finished),
        p.done,
        p.total,
        p.candidate + 1,
        p.candidates.max(1),
    )
}

/// Cleanup A/B delta summary line with non-breaking spaces before each signed value so
/// `±0.00` never orphans onto a new line (screen review 2026-11-28 #18).
pub fn ab_delta_line(cwer_delta: Option<f64>, ner_cleanup_delta_delta: f64) -> String {
    let cwer = cwer_delta.map_or("—".into(), |d| signed(d * 100.0, 2));
    let ner = signed(ner_cleanup_delta_delta, 2);
    format!("CWER Δ(B−A)\u{00A0}{cwer} · NER cleanup Δ(B−A)\u{00A0}{ner}")
}

/// The header's `bench 33/50` while a run goes (13 §3.3.1).
pub fn header(p: &BenchProgressView) -> Option<String> {
    (!p.stage.finished()).then(|| {
        let paused = if p.stage == BenchStage::PausedForDictation {
            " · paused"
        } else {
            ""
        };
        format!("bench {}/{}{paused}", p.done, p.total)
    })
}

fn opt_pct(v: Option<f64>) -> String {
    v.map_or("—".into(), |x| format!("{:.0}%", x * 100.0))
}

/// One Cleanup A/B rule line's cells: applied, held, survival and hold-back per side, and
/// the guards that held it (09 §5.1, §3.5 per rule).
pub fn ab_cells(c: &AbRuleCounts) -> [String; 4] {
    [
        c.applied.to_string(),
        c.held.to_string(),
        opt_pct(c.survival()),
        opt_pct(c.hold_back_rate()),
    ]
}

pub fn guards(a: &AbRuleCounts, b: &AbRuleCounts) -> String {
    let mut g: Vec<String> = a
        .held_by
        .iter()
        .map(|(k, n)| format!("A:{k}×{n}"))
        .chain(b.held_by.iter().map(|(k, n)| format!("B:{k}×{n}")))
        .collect();
    g.dedup();
    g.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sc(ner: Option<f64>, p50: Option<f64>) -> Scorecard {
        Scorecard {
            take_count: 4,
            ner_score: ner,
            sim_keyup_to_text_p50_ms: p50,
            measured_counts: [("ner_score".to_owned(), 3)].into_iter().collect(),
            ..Scorecard::default()
        }
    }

    // 13 §3.3.5 best value inverse: higher NER wins, lower P50 wins; a tie, a single
    // measured value or an unmeasured cell (None, 09 §2.3) never gets the highlight.
    #[test]
    fn best_per_column() {
        let a = sc(Some(98.6), Some(58.0));
        let b = sc(Some(98.4), Some(92.0));
        let c = sc(Some(98.6), None);
        let ner = COLS.iter().position(|c| c.head == "NER").unwrap_or(0);
        let p50 = COLS.iter().position(|c| c.head == "P50").unwrap_or(0);
        let best2 = best(&[Some(&a), Some(&b)]);
        assert_eq!((best2[ner], best2[p50]), (Some(0), Some(0)));
        let tie = best(&[Some(&a), Some(&b), Some(&c)]);
        assert_eq!(tie[ner], None, "98.6 twice is a tie");
        assert_eq!(tie[p50], Some(0));
        let lone = best(&[Some(&c), None, Some(&b)]);
        assert_eq!(lone[p50], None, "one measured P50 has nothing to beat");
    }

    // 13: deltas as `+0.4` / `−12` text against the baseline row, `—` without both values;
    // 09 §2.3: `n/K` only when not every take was measured.
    #[test]
    fn deltas_and_cohorts() {
        let a = sc(Some(98.6), Some(58.0));
        let b = sc(Some(98.4), Some(70.0));
        let ner = &COLS[0];
        let p50 = COLS.iter().find(|c| c.head == "P50");
        assert_eq!(delta(Some(&a), Some(&b), ner).as_deref(), Some("−0.2"));
        assert_eq!(
            p50.and_then(|c| delta(Some(&a), Some(&b), c)).as_deref(),
            Some("+12")
        );
        assert_eq!(delta(Some(&a), Some(&a), ner).as_deref(), Some("±0.0"));
        assert_eq!(delta(Some(&a), Some(&sc(None, None)), ner), None);
        assert_eq!(cohort(&a, ner).as_deref(), Some("3/4"));
        assert_eq!(cell(Some(&sc(None, None)), ner), "—");
    }

    fn attempt(model: &str, style: &str, ner: f64) -> BenchAttemptView {
        BenchAttemptView {
            attempt_id: format!("{model}-{style}"),
            ordinal: 0,
            model_id: model.into(),
            model_sha256: String::new(),
            adapter_id: String::new(),
            backend: String::new(),
            cleanup_style: style.into(),
            status: "completed".into(),
            committed_units: 1,
            total_units: 1,
            scorecard: Some(Box::new(sc(Some(ner), None))),
            error: None,
        }
    }

    // Run-to-run comparison: the same model and style pair first, then the same model
    // across styles (a light run against an off run), and leftovers stand alone.
    #[test]
    fn compare_matches_candidates() {
        let a = [attempt("m1", "light", 98.0), attempt("m2", "light", 97.0)];
        let b = [
            attempt("m2", "off", 96.0),
            attempt("m1", "light", 99.0),
            attempt("m3", "off", 90.0),
        ];
        let pairs = compare(&a, &b);
        let labels: Vec<&str> = pairs.iter().map(|p| p.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "m1 [light]",
                "m2 [light → off]",
                "m3 [off] (other run only)"
            ]
        );
        assert_eq!(pairs[0].other.and_then(|s| s.ner_score), Some(99.0));
        assert!(pairs[2].this.is_none());
    }

    // 13 §3.3.5 progress bar: dither while running, solid when done, never past full.
    #[test]
    fn progress_bar() {
        assert_eq!(bar(1, 4, 8, false), "[▒▒░░░░░░]");
        assert_eq!(bar(9, 4, 4, true), "[████]");
        assert_eq!(bar(0, 0, 3, false), "[░░░]");
    }

    // screen review 2026-11-28 #18: progress_line_with uses display names and waits on the
    // scorecard status before showing "done"; ab_delta_line binds signed values with NBSP.
    #[test]
    fn progress_sync_and_ab_delta_line_no_orphan() {
        let p = BenchProgressView {
            stage: BenchStage::Completed,
            candidate: 0,
            candidates: 1,
            model: "nemotron-en".into(),
            done: 2,
            total: 2,
        };
        let syncing = progress_line_with(&p, |_| "Nemotron Speech 0.6B (0.56s)", true);
        assert!(syncing.starts_with("Nemotron Speech 0.6B (0.56s)"));
        assert!(syncing.ends_with("finishing…"), "{syncing}");
        let done = progress_line_with(&p, |_| "Nemotron Speech 0.6B (0.56s)", false);
        assert!(done.ends_with("done"), "{done}");

        let delta = ab_delta_line(Some(0.0), 0.0);
        assert!(delta.contains("Δ(B−A)\u{00A0}±0.00"), "{delta}");
    }
}
