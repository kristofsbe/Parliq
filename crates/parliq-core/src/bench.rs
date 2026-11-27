//! The Labs scorecard (09 §2.3), shared by the bench runner (`parliq-labs`), its IPC views
//! (`parliq-ipc`) and Studio's Labs tab, with the labelled rows every export and view
//! shows (09 §2.3 aggregation rule: `n/K` next to each aggregate, `—` for `None`).

use fmt::{opt, pct_s, ratio_pct};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 09 §2.3 `Scorecard`. Every aggregate uses measured values only and reports its cohort
/// in `measured_counts`; `None` means nothing was measured (shown as `—`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Scorecard {
    pub take_count: u32,
    pub total_audio_sec: f64,

    pub wer_raw: Option<f64>,
    /// Not computed yet: needs the active vocabulary's compound spacing (09 §3.1 step C).
    pub wer_term_norm: Option<f64>,
    pub cer: Option<f64>,
    pub cwer: Option<f64>,
    pub ner_score: Option<f64>,
    pub ner_raw_penalty: f64,
    pub ner_clean_penalty: f64,
    pub ner_cleanup_delta: f64,

    pub negation_errors: u32,
    pub number_errors: u32,
    pub term_recall_pct: Option<f64>,
    pub false_term_insertions: u32,

    pub first_word_recall_warm_pct: Option<f64>,
    pub first_word_recall_cold_pct: Option<f64>,
    /// Diagnostic over every take with a reference (raw text): the 09 §3.6 gates use the
    /// rapid-start cohorts above.
    pub first_word_recall_all_pct: Option<f64>,
    pub partial_coverage_unmarked: Option<u32>,
    pub cleanup_first_word_deletions: u32,

    pub enum_comma_recall_pct: Option<f64>,
    pub explicit_list_hits: Option<(u32, u32)>,
    pub false_lists: Option<(u32, u32)>,

    pub held_takes_pct: Option<f64>,
    pub held_patch_rate: Option<f64>,
    pub token_survival: Option<f64>,
    pub fallback_rate: Option<f64>,

    pub sim_keyup_to_text_p50_ms: Option<f64>,
    pub sim_keyup_to_text_p95_ms: Option<f64>,
    pub sim_keyup_to_text_max_ms: Option<f64>,
    pub rtf_median: Option<f64>,
    pub rtfx_median: Option<f64>,
    pub cold_load_ms: Option<f64>,
    pub warm_reload_ms: Option<f64>,
    pub cleanup_p95_ms: Option<f64>,

    pub phys_footprint_peak_mib: Option<f64>,
    pub neural_footprint_peak_mib: Option<f64>,
    pub aned_footprint_delta_mib: Option<f64>,
    /// Δ`ri_energy_nj` of the worker over the measured passes, per minute of that wall
    /// time: **process-billed** energy, never "CPU energy" or SoC energy (09 §4.3, S6).
    pub process_billed_energy_mj_per_min: Option<f64>,
    /// Worker CPU seconds (rusage user + system) per minute of audio replayed: the
    /// attribution available on every OS (S6, rusage-based).
    pub cpu_s_per_audio_min: Option<f64>,
    /// Worker CPU time over the measured wall time, % of one core.
    pub cpu_util_pct: Option<f64>,
    /// `sudo powermetrics` (09 §4.3 gold standard); filled only by the S6 calibration.
    pub soc_energy_raw_j_per_min: Option<f64>,
    pub soc_energy_net_j_per_min: Option<f64>,

    pub measured_counts: BTreeMap<String, u32>,
}

impl Scorecard {
    /// `(metric, value, n measured)` rows shared by the Markdown and CSV exports.
    pub fn rows(&self) -> Vec<(&'static str, String, String)> {
        let n = |k: &str| {
            self.measured_counts
                .get(k)
                .map_or(String::new(), |v| format!("{v}/{}", self.take_count))
        };
        // Cohorts that aren't takes: patches, and the attempt's one rusage window.
        let patches = |k: &str| {
            self.measured_counts
                .get(k)
                .map_or(String::new(), |v| format!("{v} patches"))
        };
        let window = |k: &str| match self.measured_counts.get(k) {
            Some(1) => "rusage window".to_owned(),
            Some(_) => String::new(),
            None => String::new(),
        };
        vec![
            ("takes × passes", self.take_count.to_string(), String::new()),
            (
                "audio s",
                format!("{:.1}", self.total_audio_sec),
                String::new(),
            ),
            ("WER-raw", ratio_pct(self.wer_raw), n("wer_raw")),
            ("CER", ratio_pct(self.cer), n("wer_raw")),
            ("CWER", ratio_pct(self.cwer), n("ner_score")),
            ("NER score", pct_s(self.ner_score), n("ner_score")),
            (
                "NER penalty raw / clean / Δ",
                format!(
                    "{:.2} / {:.2} / {:+.2}",
                    self.ner_raw_penalty, self.ner_clean_penalty, self.ner_cleanup_delta
                ),
                n("ner_score"),
            ),
            (
                "negation errors",
                self.negation_errors.to_string(),
                String::new(),
            ),
            (
                "number errors",
                self.number_errors.to_string(),
                String::new(),
            ),
            ("term recall", pct_s(self.term_recall_pct), String::new()),
            (
                "false term insertions",
                self.false_term_insertions.to_string(),
                String::new(),
            ),
            (
                "first-word recall warm / cold (rapid-start)",
                format!(
                    "{} / {}",
                    pct_s(self.first_word_recall_warm_pct),
                    pct_s(self.first_word_recall_cold_pct)
                ),
                format!(
                    "{} / {}",
                    n("first_word_recall_warm_pct"),
                    n("first_word_recall_cold_pct")
                ),
            ),
            (
                "first-word recall, all takes (diagnostic)",
                pct_s(self.first_word_recall_all_pct),
                n("first_word_recall_all_pct"),
            ),
            (
                "cleanup first-word deletions",
                self.cleanup_first_word_deletions.to_string(),
                String::new(),
            ),
            (
                "held takes",
                pct_s(self.held_takes_pct),
                n("held_takes_pct"),
            ),
            (
                "held patch rate",
                ratio_pct(self.held_patch_rate),
                patches("held_patch_rate"),
            ),
            (
                "cleanup p95",
                opt(self.cleanup_p95_ms, 2) + " ms",
                n("cleanup_ms"),
            ),
            (
                "sim key-up → text p50 / p95 / max",
                format!(
                    "{} / {} / {} ms",
                    opt(self.sim_keyup_to_text_p50_ms, 1),
                    opt(self.sim_keyup_to_text_p95_ms, 1),
                    opt(self.sim_keyup_to_text_max_ms, 1)
                ),
                n("sim_keyup_to_text"),
            ),
            (
                "RTF median (RTFx)",
                format!(
                    "{} ({}×)",
                    opt(self.rtf_median, 3),
                    opt(self.rtfx_median, 1)
                ),
                n("rtf"),
            ),
            (
                "fallback rate",
                ratio_pct(self.fallback_rate),
                n("fallback_rate"),
            ),
            (
                "cold load + prewarm",
                opt(self.cold_load_ms, 0) + " ms",
                String::new(),
            ),
            (
                "peak footprint",
                opt(self.phys_footprint_peak_mib, 0) + " MiB",
                String::new(),
            ),
            (
                "process-billed energy (rusage, not SoC)",
                opt(self.process_billed_energy_mj_per_min, 0) + " mJ/min",
                window("process_billed_energy_mj_per_min"),
            ),
            (
                "worker CPU per audio minute (rusage)",
                opt(self.cpu_s_per_audio_min, 2) + " s",
                window("cpu_s_per_audio_min"),
            ),
            (
                "worker CPU utilisation (rusage)",
                opt(self.cpu_util_pct, 0) + " % of a core",
                String::new(),
            ),
            (
                "SoC energy raw / net (powermetrics)",
                format!(
                    "{} / {} J/min",
                    opt(self.soc_energy_raw_j_per_min, 1),
                    opt(self.soc_energy_net_j_per_min, 1)
                ),
                String::new(),
            ),
        ]
    }
}

/// Number formatting shared by the scorecard rows, the exports and Studio: `None` is `—`.
pub mod fmt {
    pub fn opt(v: Option<f64>, digits: usize) -> String {
        v.map_or("—".into(), |x| format!("{x:.digits$}"))
    }

    pub fn pct_s(v: Option<f64>) -> String {
        v.map_or("—".into(), |x| format!("{x:.2}%"))
    }

    pub fn ratio_pct(v: Option<f64>) -> String {
        v.map_or("—".into(), |x| format!("{:.2}%", x * 100.0))
    }
}
