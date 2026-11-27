//! The bench runner (09 §1, §4): offline replay of a frozen item list through one fresh
//! worker per candidate, each result scored (09 §3) and optionally cleaned with a frozen
//! cleanup config, summarised as a 09 §2.3 [`Scorecard`], with Markdown and CSV exports.
//!
//! - Items come from History (a corpus snapshot read under audio leases by the caller, see
//!   `parliq_store::bench`) or from fixture specs; the runner only sees canonical PCM.
//! - A [`ResultSink`] receives each committed unit (09: `bench_take_results`, one row per
//!   `(attempt, ordinal, pass)`), and reports what's already committed so a run resumes.
//! - With a [`BenchGuard`], every unit and frame waits for admission, a cooperative pause or
//!   a freeze is resumed after the quiet interval on the same worker, and a hard stop
//!   respawns the worker and retries the unit from the last committed one (09 §1 rule 3).
//!   A unit the worker spent frozen in has its timings invalidated (09 §1 rule 4): they
//!   are stored as NULL with `frozen_ms`, so the scorecard never averages a freeze in.
//!
//! `sim_keyup_to_text` is the offline-replay figure: all audio was pushed before the
//! simulated key-up, so it is the `finalize` cost (tail flush + last decode) with streaming
//! caught up, not a real end-to-end trace (those live in 10).

use crate::admission::BenchGuard;
use crate::metrics::{self, CerCounts, CwerCounts};
use crate::score::{WerCounts, wer_raw};
use crate::{LabsError, PauseOutcome, WorkerControl, WorkerHandle};
use parliq_clean::{CleanConfig, CleanInput, Lists, Rules, Scratch, StageSet, Style, Target};
use parliq_core::{JobId, LeaseId, Transcript};
use parliq_ipc::worker::{
    Footprint, InputSource, ReplayMode, TimingMode, VerifiedModelInput, WorkInput, WorkUnit,
    WorkerConfig, WorkerResult, pcm_sha256,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 2: full 09 scorecard, per-take rows mirroring `bench_take_results`.
pub const REPORT_SCHEMA: u16 = 2;
/// Recorded with each attempt (02b: "scorer version").
pub const SCORER_VERSION: &str = "parliq-labs-metrics/1";
const MIB: f64 = 1024.0 * 1024.0;
/// A worker hard-stopped for dictation is respawned at most this often per attempt.
const MAX_RESPAWNS: u32 = 64;

/// Where an item comes from (09 `bench_corpus_snapshot_items`: a History take or an
/// external asset).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemSource {
    Take(String),
    External(String),
}

/// One frozen item: canonical 16 kHz PCM, its reference and scoring inputs.
#[derive(Clone, Debug)]
pub struct BenchItem {
    pub id: String,
    pub source: ItemSource,
    pub pcm: Vec<i16>,
    pub reference: Option<String>,
    /// The reference was confirmed against the audio (09 gold-reference gate).
    pub reference_reviewed: bool,
    pub expected_terms: Vec<String>,
    pub tags: Vec<String>,
    /// `warm` / `cold` for rapid-start takes (09 §3.6).
    pub capture_start: Option<String>,
}

impl BenchItem {
    /// A fixture clip (an external asset). Fixture references are curated, so reviewed.
    pub fn external(id: impl Into<String>, pcm: Vec<i16>, reference: Option<String>) -> Self {
        let id = id.into();
        Self {
            source: ItemSource::External(id.clone()),
            id,
            pcm,
            reference_reviewed: reference.is_some(),
            reference,
            expected_terms: Vec::new(),
            tags: Vec::new(),
            capture_start: None,
        }
    }
}

/// Reads a 16 kHz mono WAV as canonical PCM.
pub fn load_wav_i16(path: &Path) -> Result<Vec<i16>, LabsError> {
    let f = parliq_audio::wav::read_mono_16k(path)
        .map_err(|e| LabsError::Input(format!("{}: {e}", path.display())))?;
    Ok(f.iter()
        .map(|&x| (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16)
        .collect())
}

/// 09 `bench_attempts.cleanup_style`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupStyle {
    /// Labs-only: `clean` is not called; `cleaned_text = raw_text` (09 §3.4).
    Off,
    Verbatim,
    Light,
    AsIType,
}

impl CleanupStyle {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "off" => Self::Off,
            "verbatim" => Self::Verbatim,
            "light" => Self::Light,
            "as_i_type" | "as-i-type" => Self::AsIType,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Verbatim => "verbatim",
            Self::Light => "light",
            Self::AsIType => "as_i_type",
        }
    }

    fn style(self) -> Option<Style> {
        match self {
            Self::Off => None,
            Self::Verbatim => Some(Style::Verbatim),
            Self::Light => Some(Style::Light),
            Self::AsIType => Some(Style::AsIType),
        }
    }
}

/// The frozen cleanup config of a candidate (09 `cleanup_config_json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CleanupSpec {
    pub style: CleanupStyle,
    /// `None` = the style default (07 §S5L).
    #[serde(default)]
    pub lists: Option<Lists>,
    #[serde(default)]
    pub stages: StageSet,
}

impl Default for CleanupSpec {
    fn default() -> Self {
        Self {
            style: CleanupStyle::Off,
            lists: None,
            stages: StageSet::default(),
        }
    }
}

/// What cleanup made of one raw transcript.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cleaned {
    pub text: String,
    /// `{"applied": [...], "held_back": [...]}` (09 `patches_json`).
    pub patches: serde_json::Value,
    pub applied: u32,
    pub held_back: u32,
    /// `(rule id, guard)` per held-back patch, for per-rule rates.
    pub held_rules: Vec<(String, String)>,
    pub applied_rules: Vec<String>,
    pub cleanup_ms: Option<f64>,
    pub path: Option<String>,
}

/// Cleans `raw` as a standalone multi-line take under `spec` (09 §5.1: the same
/// `parliq_clean::clean` the agent calls, with no caret context).
pub fn run_cleanup(raw: &Transcript, spec: &CleanupSpec, rules: &Rules) -> Cleaned {
    let Some(style) = spec.style.style() else {
        return Cleaned {
            text: raw.text.clone(),
            patches: serde_json::json!({ "applied": [], "held_back": [] }),
            ..Cleaned::default()
        };
    };
    let cfg = CleanConfig {
        stages: spec.stages,
        ..CleanConfig::default()
    };
    let input = CleanInput {
        transcript: raw,
        style,
        target: Target::Standalone { single_line: false },
        screen_terms: &[],
        lists: spec.lists,
    };
    let t0 = Instant::now();
    let res = parliq_clean::clean(&input, rules, &cfg, &mut Scratch::new());
    let cleanup_ms = t0.elapsed().as_secs_f64() * 1e3;
    let held_rules = res
        .held_back
        .iter()
        .map(|h| (h.patch.rule.as_str().to_owned(), format!("{:?}", h.by)))
        .collect();
    Cleaned {
        text: res.text.to_string(),
        patches: serde_json::json!({ "applied": res.applied, "held_back": res.held_back }),
        applied: res.applied.len() as u32,
        held_back: res.held_back.len() as u32,
        held_rules,
        applied_rules: res
            .applied
            .iter()
            .map(|p| p.rule.as_str().to_owned())
            .collect(),
        cleanup_ms: Some(cleanup_ms),
        path: Some(format!("{:?}", res.path)),
    }
}

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub worker_exe: PathBuf,
    pub worker_env: Vec<(String, String)>,
    pub passes: u16,
    pub timing_mode: TimingMode,
    pub engine_threads: Option<u16>,
    pub prepare_timeout: Duration,
    pub unit_timeout: Duration,
    /// One unmeasured pass over the first item before the measured passes (09 §4.2; only
    /// the first item, to keep quick runs quick). It is the energy and CPU baseline.
    pub warmup: bool,
    pub cleanup: CleanupSpec,
    /// Active vocabulary terms, for false insertions (09 `false_term_insertions`).
    pub vocab: Vec<String>,
}

/// One scored unit (09 `bench_take_results`, plus diagnostics the table doesn't hold).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TakeResult {
    pub id: String,
    pub ordinal: u32,
    pub pass: u16,
    pub source: ItemSource,
    pub tags: Vec<String>,
    pub audio_sec: f64,
    pub raw_text: String,
    pub cleaned_text: String,
    pub patches: serde_json::Value,
    pub reference: Option<String>,
    pub reference_reviewed: bool,
    pub ref_word_count: u32,
    pub class_a_ref_count: u32,
    /// WER-raw on `raw_text`.
    pub wer: Option<WerCounts>,
    pub cer: Option<CerCounts>,
    /// CWER on the delivered text (`cleaned_text`; equal to raw with cleanup off).
    pub cwer: Option<CwerCounts>,
    pub ner_score: Option<f64>,
    pub raw_penalty: f64,
    pub clean_penalty: f64,
    pub cleanup_delta: f64,
    pub negation_errors: u32,
    pub number_errors: u32,
    pub term_hits: u32,
    pub term_expected: u32,
    pub false_term_inserts: u32,
    pub held_back_patches: u32,
    pub total_proposed_patches: u32,
    pub held_rules: Vec<(String, String)>,
    pub applied_rules: Vec<String>,
    pub first_word_raw: Option<bool>,
    pub first_word_clean: Option<bool>,
    pub capture_start: Option<String>,
    pub cleanup_first_word_deleted: bool,
    pub sim_keyup_to_text_ms: Option<f64>,
    pub compute_ms: Option<f64>,
    pub frontend_ms: Option<f64>,
    pub encode_ms: Option<f64>,
    pub decode_ms: Option<f64>,
    pub rescore_ms: Option<f64>,
    pub cleanup_ms: Option<f64>,
    pub rtf: Option<f64>,
    pub fallback_reason: Option<String>,
    pub footprint_mib: Option<f64>,
    pub peak_footprint_mib: Option<f64>,
    pub completed_at_ms: u64,
    /// Time the worker spent frozen for dictation while this unit was in flight. Its
    /// worker-measured timings include that wall-clock time, so they are all `None`.
    #[serde(default)]
    pub frozen_ms: Option<f64>,
    /// The raw transcript with word timings and confidences, for Cleanup A/B replays.
    pub raw_transcript: Option<Transcript>,
}

/// Scores a raw transcript of `item` (and its cleaned form) against the reference.
pub fn score_text(
    item_ref: Option<&str>,
    terms: &[String],
    vocab: &[String],
    raw: &str,
    cleaned: &str,
) -> ScoredText {
    let Some(reference) = item_ref else {
        return ScoredText {
            cleanup_first_word_deleted: metrics::cleanup_deleted_first_word(raw, cleaned),
            ..ScoredText::default()
        };
    };
    let r = metrics::score_hyp(reference, raw, terms, vocab);
    let c = metrics::score_hyp(reference, cleaned, terms, vocab);
    let w = wer_raw(reference, raw);
    let n = w.ref_words;
    ScoredText {
        ref_word_count: n,
        class_a_ref_count: c.cwer.critical_ref,
        wer: Some(w),
        cer: Some(metrics::cer(reference, raw)),
        ner_score: (n > 0).then(|| (f64::from(n) - c.penalty).max(0.0) / f64::from(n) * 100.0),
        raw_penalty: r.penalty,
        clean_penalty: c.penalty,
        negation_errors: c.negation_errors,
        number_errors: c.number_errors,
        term_hits: c.term_hits,
        term_expected: metrics::term_expected(reference, terms),
        false_term_inserts: c.false_term_inserts,
        first_word_raw: r.first_word_recalled,
        first_word_clean: c.first_word_recalled,
        cleanup_first_word_deleted: metrics::cleanup_deleted_first_word(raw, cleaned),
        cwer: Some(c.cwer),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScoredText {
    pub ref_word_count: u32,
    pub class_a_ref_count: u32,
    pub wer: Option<WerCounts>,
    pub cer: Option<CerCounts>,
    pub cwer: Option<CwerCounts>,
    pub ner_score: Option<f64>,
    pub raw_penalty: f64,
    pub clean_penalty: f64,
    pub negation_errors: u32,
    pub number_errors: u32,
    pub term_hits: u32,
    pub term_expected: u32,
    pub false_term_inserts: u32,
    pub first_word_raw: Option<bool>,
    pub first_word_clean: Option<bool>,
    pub cleanup_first_word_deleted: bool,
}

/// Builds the result row for one unit.
pub fn take_result(
    item: &BenchItem,
    ordinal: u32,
    pass: u16,
    raw: &Transcript,
    cleaned: Cleaned,
    vocab: &[String],
) -> TakeResult {
    let s = score_text(
        item.reference.as_deref(),
        &item.expected_terms,
        vocab,
        &raw.text,
        &cleaned.text,
    );
    TakeResult {
        id: item.id.clone(),
        ordinal,
        pass,
        source: item.source.clone(),
        tags: item.tags.clone(),
        audio_sec: item.pcm.len() as f64 / 16_000.0,
        raw_text: raw.text.clone(),
        cleaned_text: cleaned.text,
        patches: cleaned.patches,
        reference: item.reference.clone(),
        reference_reviewed: item.reference_reviewed,
        ref_word_count: s.ref_word_count,
        class_a_ref_count: s.class_a_ref_count,
        wer: s.wer,
        cer: s.cer,
        cwer: s.cwer,
        ner_score: s.ner_score,
        raw_penalty: s.raw_penalty,
        clean_penalty: s.clean_penalty,
        cleanup_delta: s.clean_penalty - s.raw_penalty,
        negation_errors: s.negation_errors,
        number_errors: s.number_errors,
        term_hits: s.term_hits,
        term_expected: s.term_expected,
        false_term_inserts: s.false_term_inserts,
        held_back_patches: cleaned.held_back,
        total_proposed_patches: cleaned.applied + cleaned.held_back,
        held_rules: cleaned.held_rules,
        applied_rules: cleaned.applied_rules,
        first_word_raw: s.first_word_raw,
        first_word_clean: s.first_word_clean,
        capture_start: item.capture_start.clone(),
        cleanup_first_word_deleted: s.cleanup_first_word_deleted,
        sim_keyup_to_text_ms: None,
        compute_ms: None,
        frontend_ms: None,
        encode_ms: None,
        decode_ms: None,
        rescore_ms: None,
        cleanup_ms: cleaned.cleanup_ms,
        rtf: None,
        fallback_reason: raw.fallback_reason.map(|f| format!("{f:?}")),
        footprint_mib: None,
        peak_footprint_mib: None,
        completed_at_ms: now_ms(),
        frozen_ms: None,
        raw_transcript: Some(raw.clone()),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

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

/// Resource counters over the measured part of an attempt (S6 rusage attribution).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ResourceWindow {
    pub wall_ms: f64,
    pub audio_sec: f64,
    pub cpu_ms: Option<f64>,
    pub energy_mj: Option<f64>,
}

/// Nearest-rank percentile of a sorted, non-empty slice.
fn percentile(sorted: &[f64], p: f64) -> f64 {
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn median(v: &[f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len();
    Some(if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    })
}

fn pct(num: u32, den: u32) -> Option<f64> {
    (den > 0).then(|| 100.0 * f64::from(num) / f64::from(den))
}

/// Aggregates result rows (09 §2.3 aggregation rule).
pub fn summarize(
    items: &[TakeResult],
    cold_load_ms: Option<f64>,
    res: Option<&ResourceWindow>,
) -> Scorecard {
    let mut n = BTreeMap::new();
    let mut count = |k: &str, v: u32| {
        n.insert(k.to_owned(), v);
    };
    let k = items.len() as u32;
    let mut wer = WerCounts::default();
    let mut cer = CerCounts::default();
    let mut cwer = CwerCounts::default();
    let (mut n_wer, mut n_ref, mut ref_words) = (0, 0, 0u32);
    let (mut raw_pen, mut clean_pen) = (0.0, 0.0);
    let (mut hits, mut expected) = (0, 0);
    let mut fw: [(u32, u32); 3] = [(0, 0); 3]; // warm, cold, all
    for i in items {
        if let Some(w) = &i.wer {
            wer.add(w);
            n_wer += 1;
        }
        if let Some(c) = &i.cer {
            cer.ref_graphemes += c.ref_graphemes;
            cer.errors += c.errors;
        }
        if let Some(c) = &i.cwer {
            cwer.add(c);
        }
        if i.reference.is_some() {
            n_ref += 1;
            ref_words += i.ref_word_count;
            raw_pen += i.raw_penalty;
            clean_pen += i.clean_penalty;
        }
        hits += i.term_hits;
        expected += i.term_expected;
        let rapid = i.tags.iter().any(|t| t == "rapid-start");
        for (slot, applies) in [
            (0, rapid && i.capture_start.as_deref() == Some("warm")),
            (1, rapid && i.capture_start.as_deref() == Some("cold")),
            (2, true),
        ] {
            if let (true, Some(r)) = (applies, i.first_word_raw) {
                fw[slot].1 += 1;
                fw[slot].0 += u32::from(r && (slot == 2 || i.first_word_clean == Some(true)));
            }
        }
    }
    count("wer_raw", n_wer);
    count("ner_score", n_ref);
    count("first_word_recall_warm_pct", fw[0].1);
    count("first_word_recall_cold_pct", fw[1].1);
    count("first_word_recall_all_pct", fw[2].1);
    let held_takes = items.iter().filter(|i| i.held_back_patches > 0).count() as u32;
    let held: u32 = items.iter().map(|i| i.held_back_patches).sum();
    let proposed: u32 = items.iter().map(|i| i.total_proposed_patches).sum();
    let cleaned = items.iter().filter(|i| i.cleanup_ms.is_some()).count() as u32;
    count("held_takes_pct", cleaned);
    count("held_patch_rate", proposed);
    let mut lat: Vec<f64> = items
        .iter()
        .filter_map(|i| i.sim_keyup_to_text_ms)
        .collect();
    lat.sort_by(f64::total_cmp);
    count("sim_keyup_to_text", lat.len() as u32);
    let rtf: Vec<f64> = items
        .iter()
        .filter_map(|i| i.rtf)
        .filter(|r| *r > 0.0)
        .collect();
    count("rtf", rtf.len() as u32);
    let mut cl: Vec<f64> = items.iter().filter_map(|i| i.cleanup_ms).collect();
    cl.sort_by(f64::total_cmp);
    count("cleanup_ms", cl.len() as u32);
    let fallback = items.iter().filter(|i| i.fallback_reason.is_some()).count() as u32;
    let audio_items = items.iter().filter(|i| i.rtf.is_some()).count() as u32;
    count("fallback_rate", audio_items);
    let peak = items
        .iter()
        .filter_map(|i| i.peak_footprint_mib.or(i.footprint_mib))
        .reduce(f64::max);
    count("phys_footprint_peak_mib", u32::from(peak.is_some()));
    let minutes = res.map(|r| r.wall_ms / 60_000.0).filter(|m| *m > 0.0);
    let energy = res
        .and_then(|r| r.energy_mj)
        .zip(minutes)
        .map(|(e, m)| e / m);
    let audio_min = res.map(|r| r.audio_sec / 60.0).filter(|m| *m > 0.0);
    let cpu_audio = res
        .and_then(|r| r.cpu_ms)
        .zip(audio_min)
        .map(|(c, m)| c / 1000.0 / m);
    let cpu_util = res
        .and_then(|r| r.cpu_ms.map(|c| (c, r.wall_ms)))
        .filter(|(_, w)| *w > 0.0)
        .map(|(c, w)| 100.0 * c / w);
    count(
        "process_billed_energy_mj_per_min",
        u32::from(energy.is_some()),
    );
    count("cpu_s_per_audio_min", u32::from(cpu_audio.is_some()));
    Scorecard {
        take_count: k,
        total_audio_sec: items.iter().map(|i| i.audio_sec).sum(),
        wer_raw: wer.wer(),
        wer_term_norm: None,
        cer: cer.cer(),
        cwer: cwer.cwer(),
        ner_score: (ref_words > 0)
            .then(|| (f64::from(ref_words) - clean_pen).max(0.0) / f64::from(ref_words) * 100.0),
        ner_raw_penalty: raw_pen,
        ner_clean_penalty: clean_pen,
        ner_cleanup_delta: clean_pen - raw_pen,
        negation_errors: items.iter().map(|i| i.negation_errors).sum(),
        number_errors: items.iter().map(|i| i.number_errors).sum(),
        term_recall_pct: pct(hits, expected),
        false_term_insertions: items.iter().map(|i| i.false_term_inserts).sum(),
        first_word_recall_warm_pct: pct(fw[0].0, fw[0].1),
        first_word_recall_cold_pct: pct(fw[1].0, fw[1].1),
        first_word_recall_all_pct: pct(fw[2].0, fw[2].1),
        partial_coverage_unmarked: None,
        cleanup_first_word_deletions: items
            .iter()
            .filter(|i| i.cleanup_first_word_deleted)
            .count() as u32,
        enum_comma_recall_pct: None,
        explicit_list_hits: None,
        false_lists: None,
        held_takes_pct: pct(held_takes, cleaned),
        held_patch_rate: (proposed > 0).then(|| f64::from(held) / f64::from(proposed)),
        token_survival: None,
        fallback_rate: (audio_items > 0).then(|| f64::from(fallback) / f64::from(audio_items)),
        sim_keyup_to_text_p50_ms: (!lat.is_empty()).then(|| percentile(&lat, 50.0)),
        sim_keyup_to_text_p95_ms: (!lat.is_empty()).then(|| percentile(&lat, 95.0)),
        sim_keyup_to_text_max_ms: lat.last().copied(),
        rtf_median: median(&rtf),
        rtfx_median: median(&rtf.iter().map(|r| 1.0 / r).collect::<Vec<_>>()),
        cold_load_ms,
        warm_reload_ms: None,
        cleanup_p95_ms: (!cl.is_empty()).then(|| percentile(&cl, 95.0)),
        phys_footprint_peak_mib: peak,
        neural_footprint_peak_mib: None,
        aned_footprint_delta_mib: None,
        process_billed_energy_mj_per_min: energy,
        cpu_s_per_audio_min: cpu_audio,
        cpu_util_pct: cpu_util,
        soc_energy_raw_j_per_min: None,
        soc_energy_net_j_per_min: None,
        measured_counts: n,
    }
}

/// One pause made while this attempt ran (10 §3.1 #8: cooperative, frozen or hard stop).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PauseEvent {
    pub cooperative: bool,
    #[serde(default)]
    pub frozen: bool,
    pub after_us: u64,
    /// How long a freeze lasted.
    #[serde(default)]
    pub frozen_ms: Option<f64>,
    /// The in-flight work was thrown away: a hard stop, or a freeze ended by a kill.
    #[serde(default)]
    pub lost_work: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateReport {
    pub model_id: String,
    pub model_sha256: String,
    pub adapter_id: String,
    pub backend: String,
    pub runtime: String,
    pub worker_pid: Option<u32>,
    /// Every worker PID the attempt used (more than one after a hard stop).
    #[serde(default)]
    pub worker_pids: Vec<u32>,
    pub effective_qos: Option<String>,
    pub cleanup: CleanupSpec,
    pub scorer: String,
    /// `completed`, `failed` or `cancelled` (09 `bench_attempts.status`).
    pub status: String,
    pub error: Option<String>,
    /// Up to 4 KiB of worker stderr on failure.
    pub error_tail: Option<String>,
    pub resources: Option<ResourceWindow>,
    #[serde(default)]
    pub pauses: Vec<PauseEvent>,
    pub scorecard: Scorecard,
    pub items: Vec<TakeResult>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostStamp {
    /// Machine label (`desk-1`, `mini-m4`); budgets apply only to the M1 Pro.
    pub label: String,
    pub os: String,
    pub arch: String,
    pub cpu: String,
    pub logical_cpus: usize,
    pub git_rev: String,
}

/// The frozen corpus a run replayed (09 `bench_corpus_snapshots`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SnapshotStamp {
    pub corpus_id: String,
    pub snapshot_id: Option<String>,
    pub snapshot_sha256: String,
    pub item_count: u32,
    pub total_audio_sec: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BenchReport {
    pub schema_version: u16,
    pub run_id: String,
    pub created_at_ms: u64,
    pub spec: String,
    #[serde(default)]
    pub snapshot: Option<SnapshotStamp>,
    pub replay_mode: String,
    pub timing_mode: TimingMode,
    pub passes: u16,
    pub host: HostStamp,
    pub candidates: Vec<CandidateReport>,
}

/// A candidate to bench: a verified model root and labels for the report.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub model: VerifiedModelInput,
    pub backend: String,
    pub runtime: String,
}

/// Receives each committed unit (09: one `bench_take_results` row per unit, committed
/// once) and reports which units are already committed, so a resumed attempt skips them.
pub trait ResultSink {
    fn committed(&self) -> BTreeSet<(u32, u16)> {
        BTreeSet::new()
    }
    fn commit(&mut self, result: &TakeResult) -> Result<(), String>;
}

/// Dictation and stop control for a run (all optional for a CLI bench).
#[derive(Default)]
pub struct RunControl<'a> {
    pub guard: Option<&'a BenchGuard>,
    pub stop: Option<&'a AtomicBool>,
    pub sink: Option<&'a mut dyn ResultSink>,
}

fn ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

/// Benches one candidate. A worker failure is recorded in the report (status `failed`,
/// stderr tail), not returned, so the remaining candidates still run.
pub fn run_candidate(opts: &RunOptions, cand: &Candidate, items: &[BenchItem]) -> CandidateReport {
    run_candidate_with(opts, cand, items, RunControl::default())
}

pub fn run_candidate_with(
    opts: &RunOptions,
    cand: &Candidate,
    items: &[BenchItem],
    mut ctl: RunControl<'_>,
) -> CandidateReport {
    let mut report = CandidateReport {
        model_id: cand.model.model.to_string(),
        model_sha256: cand.model.root_sha256.to_string(),
        adapter_id: cand.model.adapter_id.clone(),
        backend: cand.backend.clone(),
        runtime: cand.runtime.clone(),
        worker_pid: None,
        worker_pids: Vec::new(),
        effective_qos: None,
        cleanup: opts.cleanup.clone(),
        scorer: SCORER_VERSION.into(),
        status: "completed".into(),
        error: None,
        error_tail: None,
        resources: None,
        pauses: Vec::new(),
        scorecard: Scorecard::default(),
        items: Vec::new(),
    };
    let rules = match Rules::compile(&[], &[]) {
        Ok((r, _)) => r,
        Err(e) => {
            report.status = "failed".into();
            report.error = Some(format!("cleanup rules: {e:?}"));
            return report;
        }
    };
    let mut done = ctl.sink.as_ref().map(|s| s.committed()).unwrap_or_default();
    let mut cold_load = None;
    let mut meter = Meter::default();
    let pauses_before = ctl.guard.map_or(0, |g| g.records().len());
    let mut respawns = 0;
    let outcome = loop {
        match attempt_once(
            opts,
            cand,
            items,
            &rules,
            &mut ctl,
            &mut done,
            &mut report,
            &mut cold_load,
            &mut meter,
        ) {
            Ok(()) => break Ok(()),
            Err(Step::Respawn) if respawns < MAX_RESPAWNS => respawns += 1,
            Err(Step::Respawn) => break Err("too many hard stops".to_owned()),
            Err(Step::Stopped) => {
                report.status = "cancelled".into();
                break Ok(());
            }
            Err(Step::Failed(e, tail)) => {
                report.error_tail = tail;
                break Err(e);
            }
        }
    };
    if let Err(e) = outcome {
        report.status = "failed".into();
        report.error = Some(e);
    }
    if let Some(g) = ctl.guard {
        report.pauses = g.records()[pauses_before..]
            .iter()
            .filter_map(|r| {
                Some(PauseEvent {
                    cooperative: r.cooperative(),
                    frozen: r.frozen(),
                    after_us: r.total()?.as_micros() as u64,
                    frozen_ms: r.frozen_for.map(|d| d.as_secs_f64() * 1e3),
                    lost_work: r.lost_work(),
                })
            })
            .collect();
    }
    report.resources = meter.window();
    report.scorecard = summarize(&report.items, cold_load, report.resources.as_ref());
    report
}

/// Counter deltas from the warm-up baseline to the last measured unit, summed across
/// workers (each respawn starts a fresh baseline). Each point carries the worker's
/// cumulative frozen time, so a freeze never counts as wall time (a frozen process uses no
/// CPU or energy, so those counters need no correction).
#[derive(Default)]
struct Meter {
    wall: Duration,
    audio_sec: f64,
    cpu_ns: Option<u64>,
    energy_nj: Option<u64>,
    base: Option<(Instant, Duration, Footprint)>,
    last: Option<(Instant, Duration, Footprint)>,
}

impl Meter {
    fn baseline(&mut self, f: Footprint, frozen: Duration) {
        self.close();
        self.base = Some((Instant::now(), frozen, f));
    }

    fn sample(&mut self, f: Footprint, frozen: Duration, audio_sec: f64) {
        if self.base.is_some() {
            self.last = Some((Instant::now(), frozen, f));
            self.audio_sec += audio_sec;
        }
    }

    /// Ends a worker's window (a hard stop respawns with a fresh baseline). Cooperative
    /// pauses stay inside the window: only the agent's looping bench has them, and it
    /// reports no energy figures.
    fn close(&mut self) {
        if let (Some((t0, z0, a)), Some((t1, z1, b))) = (self.base.take(), self.last.take()) {
            self.wall += t1
                .saturating_duration_since(t0)
                .saturating_sub(z1.saturating_sub(z0));
            if let (Some(x), Some(y)) = (a.cpu_ns, b.cpu_ns) {
                *self.cpu_ns.get_or_insert(0) += y.saturating_sub(x);
            }
            if let (Some(x), Some(y)) = (a.energy_nj, b.energy_nj) {
                *self.energy_nj.get_or_insert(0) += y.saturating_sub(x);
            }
        }
    }

    fn window(&mut self) -> Option<ResourceWindow> {
        self.close();
        (!self.wall.is_zero()).then(|| ResourceWindow {
            wall_ms: self.wall.as_secs_f64() * 1e3,
            audio_sec: self.audio_sec,
            cpu_ms: self.cpu_ns.map(|n| n as f64 / 1e6),
            energy_mj: self.energy_nj.map(|n| n as f64 / 1e6),
        })
    }
}

enum Step {
    /// The worker was hard-stopped for dictation: spawn a fresh one and retry.
    Respawn,
    Stopped,
    Failed(String, Option<String>),
}

/// Waits for admission and settles a pause the guard made (09 §1 rule 3). Returns true
/// when it waited.
fn gate(
    guard: Option<&BenchGuard>,
    stop: Option<&AtomicBool>,
    job: JobId,
    h: &WorkerHandle,
) -> Result<bool, LabsError> {
    let Some(g) = guard else {
        return Ok(false);
    };
    let never = AtomicBool::new(false);
    let stop = stop.unwrap_or(&never);
    if stop.load(std::sync::atomic::Ordering::Acquire) {
        return Err(LabsError::Stopped);
    }
    if g.admitted() && h.is_gone() {
        return Err(LabsError::Closed("hard-stopped".into()));
    }
    let waited = !g.admitted();
    if waited && !g.wait_admitted(stop) {
        return Err(LabsError::Stopped);
    }
    // `take_pause` has already thawed a frozen worker; the pause it still holds is
    // released like a cooperative one.
    match g.take_pause() {
        Some((PauseOutcome::Paused { .. } | PauseOutcome::Frozen { .. }, generation)) => {
            h.resume(job, generation)?
        }
        Some((PauseOutcome::HardStopped { .. }, _)) => {
            return Err(LabsError::Closed("hard-stopped for dictation".into()));
        }
        None => {}
    }
    Ok(waited)
}

#[allow(clippy::too_many_arguments)]
fn attempt_once(
    opts: &RunOptions,
    cand: &Candidate,
    items: &[BenchItem],
    rules: &Rules,
    ctl: &mut RunControl<'_>,
    done: &mut BTreeSet<(u32, u16)>,
    report: &mut CandidateReport,
    cold_load: &mut Option<f64>,
    meter: &mut Meter,
) -> Result<(), Step> {
    let guard = ctl.guard;
    let stop = ctl.stop;
    let never = AtomicBool::new(false);
    if let Some(g) = guard
        && !g.wait_admitted(stop.unwrap_or(&never))
    {
        return Err(Step::Stopped);
    }
    let env: Vec<(&str, &str)> = opts
        .worker_env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let prepare = |cmd: &mut std::process::Command| {
        if let Some(g) = guard {
            g.prepare_spawn(cmd);
        }
    };
    let mut worker = WorkerControl::spawn_with(&opts.worker_exe, &env, &prepare)
        .map_err(|e| Step::Failed(e.to_string(), None))?;
    report.worker_pid.get_or_insert(worker.pid());
    report.worker_pids.push(worker.pid());
    let job = JobId::new();
    if let Some(g) = guard {
        g.attach(worker.handle(), job);
    }
    let res = attempt_in(
        &mut worker,
        opts,
        cand,
        items,
        rules,
        ctl,
        done,
        report,
        cold_load,
        meter,
        job,
    );
    if let Some(g) = guard {
        g.detach();
    }
    let hard_stopped = worker.handle().is_gone();
    let res = match res {
        Err(LabsError::Stopped) => Err(Step::Stopped),
        Err(LabsError::Closed(_)) if guard.is_some() && hard_stopped => {
            meter.close();
            Err(Step::Respawn)
        }
        Err(e) => Err(Step::Failed(e.to_string(), Some(worker.stderr_tail()))),
        Ok(()) => Ok(()),
    };
    worker.shutdown(Duration::from_secs(2));
    res
}

#[allow(clippy::too_many_arguments)]
fn attempt_in(
    worker: &mut WorkerControl,
    opts: &RunOptions,
    cand: &Candidate,
    items: &[BenchItem],
    rules: &Rules,
    ctl: &mut RunControl<'_>,
    done: &mut BTreeSet<(u32, u16)>,
    report: &mut CandidateReport,
    cold_load: &mut Option<f64>,
    meter: &mut Meter,
    job: JobId,
) -> Result<(), LabsError> {
    let (guard, stop) = (ctl.guard, ctl.stop);
    let frozen0 = worker.handle().frozen_total();
    let (load_us, runtime) = worker.prepare(
        job,
        cand.model.clone(),
        WorkerConfig {
            schema_version: 1,
            timing_mode: opts.timing_mode,
            engine_threads: opts.engine_threads,
            prewarm: true,
        },
        opts.prepare_timeout,
    )?;
    // A load the worker spent frozen in isn't a load time (09 §1 rule 4).
    if worker.handle().frozen_total() == frozen0 {
        cold_load.get_or_insert(ms(load_us));
    }
    if !runtime.is_empty() {
        report.runtime = runtime;
    }
    let lease = LeaseId::new();
    let run = |worker: &mut WorkerControl,
               ordinal: u32,
               pass: u16,
               item: &BenchItem|
     -> Result<(WorkerResult, Duration), LabsError> {
        let unit = WorkUnit {
            job,
            attempt: None,
            snapshot_ordinal: ordinal,
            pass,
            generation: 1,
            lease,
        };
        let input = WorkInput {
            source: match &item.source {
                ItemSource::External(id) => InputSource::External {
                    asset_id: id.clone(),
                },
                ItemSource::Take(id) => InputSource::External {
                    asset_id: format!("take:{id}"),
                },
            },
            audio_samples: item.pcm.len() as u64,
            audio_sha256: pcm_sha256(&item.pcm),
            key_up_offset_ms: Some(item.pcm.len() as f64 / 16.0),
            replay_mode: ReplayMode::Offline,
        };
        let mut g = |h: &WorkerHandle| gate(guard, stop, job, h);
        let h = worker.handle();
        let f0 = h.frozen_total();
        let r = worker.run_unit_gated(unit, input, &item.pcm, opts.unit_timeout, &mut g)?;
        Ok((r, h.frozen_total().saturating_sub(f0)))
    };
    let mut baseline_set = false;
    if opts.warmup
        && let Some(first) = items.first()
    {
        let (r, _) = run(worker, 0, u16::MAX, first)?;
        meter.baseline(r.footprint, worker.handle().frozen_total());
        baseline_set = true;
    }
    for pass in 0..opts.passes {
        for (ordinal, item) in items.iter().enumerate() {
            let ordinal = ordinal as u32;
            if done.contains(&(ordinal, pass)) {
                continue;
            }
            let (r, frozen) = run(worker, ordinal, pass, item)?;
            let frozen_total = worker.handle().frozen_total();
            if !baseline_set {
                // No warm-up: the first measured unit is the baseline, not counted.
                meter.baseline(r.footprint, frozen_total);
                baseline_set = true;
            } else {
                meter.sample(r.footprint, frozen_total, item.pcm.len() as f64 / 16_000.0);
            }
            report.effective_qos = Some(r.effective_qos.clone());
            let cleaned = run_cleanup(&r.transcript, &opts.cleanup, rules);
            let mut row = take_result(item, ordinal, pass, &r.transcript, cleaned, &opts.vocab);
            let s = &r.transcript.stats;
            row.sim_keyup_to_text_ms = Some(ms(r.timing.keyup_to_text_us));
            row.compute_ms = Some(ms(r.timing.compute_us));
            row.rtf = (r.timing.rtf > 0.0).then_some(r.timing.rtf);
            row.frontend_ms = s.frontend_us.map(ms);
            row.encode_ms = s.encode_us.map(ms);
            row.decode_ms = s.decode_us.map(ms);
            row.rescore_ms = s.rescore_us.map(ms);
            row.footprint_mib = r.footprint.current.map(|b| b as f64 / MIB);
            row.peak_footprint_mib = r.footprint.peak.map(|b| b as f64 / MIB);
            if !frozen.is_zero() {
                invalidate_timings(&mut row, frozen);
            }
            if let Some(sink) = ctl.sink.as_mut() {
                sink.commit(&row).map_err(LabsError::Input)?;
            }
            done.insert((ordinal, pass));
            report.items.push(row);
        }
    }
    Ok(())
}

/// 09 §1 rule 4: a press invalidates the timing interval. The worker timed its calls on a
/// wall clock that kept running while it was frozen, and which call the freeze landed in
/// isn't known, so every timing of the unit is dropped (NULL, never averaged) rather than
/// corrected. Text, scores and footprint stand.
fn invalidate_timings(row: &mut TakeResult, frozen: Duration) {
    row.frozen_ms = Some(frozen.as_secs_f64() * 1e3);
    row.sim_keyup_to_text_ms = None;
    row.compute_ms = None;
    row.frontend_ms = None;
    row.encode_ms = None;
    row.decode_ms = None;
    row.rescore_ms = None;
    row.rtf = None;
}

fn opt(v: Option<f64>, digits: usize) -> String {
    v.map_or("—".into(), |x| format!("{x:.digits$}"))
}

fn pct_s(v: Option<f64>) -> String {
    v.map_or("—".into(), |x| format!("{x:.2}%"))
}

fn ratio_pct(v: Option<f64>) -> String {
    v.map_or("—".into(), |x| format!("{:.2}%", x * 100.0))
}

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|").replace('\n', " ")
}

fn csv_cell(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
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

impl BenchReport {
    /// The Markdown scorecard (09 export), labelled with the host it was measured on.
    pub fn to_markdown(&self) -> String {
        let h = &self.host;
        let mut s = format!(
            "# Bench `{}` · {}\n\n\
             Measured on **{}** ({}, {} logical CPUs, {} {}), git `{}`. \
             Replay `{}`, timing `{:?}`, {} pass(es), scorer `{SCORER_VERSION}`.\n\n\
             > Numbers from {} only. They are not M1 Pro budgets (10-performance.md): \
             every budget is measured on the MacBook Pro M1 Pro. Energy rows are rusage \
             attribution of the worker process only (S6): process-billed energy where macOS \
             reports it, CPU time everywhere; SoC energy needs the `powermetrics` calibration.\n",
            self.spec,
            self.run_id,
            h.label,
            h.cpu,
            h.logical_cpus,
            h.os,
            h.arch,
            h.git_rev,
            self.replay_mode,
            self.timing_mode,
            self.passes,
            h.label,
        );
        if let Some(sn) = &self.snapshot {
            let _ = write!(
                s,
                "\nCorpus `{}`, snapshot {} (sha256 `{}`), {} item(s), {:.1} s of audio.\n",
                sn.corpus_id,
                sn.snapshot_id.as_deref().unwrap_or("not stored"),
                sn.snapshot_sha256,
                sn.item_count,
                sn.total_audio_sec
            );
        }
        for c in &self.candidates {
            let _ = write!(
                s,
                "\n## {} (`{}`, {})\n\n\
                 model sha `{}` · runtime {} · worker pid(s) {} · QoS {} · cleanup `{}` · \
                 status **{}**\n\n| metric | value | n |\n|---|---|---|\n",
                c.model_id,
                c.adapter_id,
                c.backend,
                c.model_sha256,
                if c.runtime.is_empty() {
                    "—"
                } else {
                    &c.runtime
                },
                if c.worker_pids.is_empty() {
                    "—".to_owned()
                } else {
                    c.worker_pids
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                },
                c.effective_qos.as_deref().unwrap_or("—"),
                c.cleanup.style.name(),
                c.status,
            );
            for (k, v, n) in c.scorecard.rows() {
                let _ = writeln!(s, "| {k} | {v} | {n} |");
            }
            if !c.pauses.is_empty() {
                let n = |f: fn(&PauseEvent) -> bool| c.pauses.iter().filter(|p| f(p)).count();
                let frozen_units = c.items.iter().filter(|i| i.frozen_ms.is_some()).count();
                let _ = writeln!(
                    s,
                    "\nPauses for dictation: {} ({} cooperative, {} frozen, {} hard stops; {} lost in-flight work). \
                     {frozen_units} units ran across a freeze; their timings are excluded.",
                    c.pauses.len(),
                    n(|p| p.cooperative),
                    n(|p| p.frozen),
                    n(|p| !p.cooperative && !p.frozen),
                    n(|p| p.lost_work),
                );
            }
            if let Some(e) = &c.error {
                let _ = writeln!(s, "\n**Failed:** {e}");
            }
            s += "\n| item | pass | audio s | key-up → text ms | RTF | WER | CWER | NER | first word | held | text |\n\
                  |---|---|---|---|---|---|---|---|---|---|---|\n";
            for i in &c.items {
                let _ = writeln!(
                    s,
                    "| {} | {} | {:.2} | {} | {} | {} | {} | {} | {} | {}/{} | {} |",
                    i.id,
                    i.pass,
                    i.audio_sec,
                    opt(i.sim_keyup_to_text_ms, 1),
                    opt(i.rtf, 3),
                    i.wer
                        .and_then(|w| w.wer().map(|r| (r, w)))
                        .map_or("—".into(), |(r, w)| {
                            format!(
                                "{:.1}% ({}S {}D {}I / {})",
                                r * 100.0,
                                w.substitutions,
                                w.deletions,
                                w.insertions,
                                w.ref_words
                            )
                        }),
                    ratio_pct(i.cwer.and_then(|c| c.cwer())),
                    pct_s(i.ner_score),
                    match i.first_word_raw {
                        Some(true) => "kept",
                        Some(false) => "**lost**",
                        None => "—",
                    },
                    i.held_back_patches,
                    i.total_proposed_patches,
                    md_cell(&i.cleaned_text),
                );
            }
        }
        s
    }

    /// CSV export (09): one row per take result, every candidate.
    pub fn takes_csv(&self) -> String {
        let mut s = String::from(
            "run_id,candidate,model_id,cleanup_style,item,source,ordinal,pass,audio_sec,ref_word_count,class_a_ref_count,wer,cer,cwer,ner_score,raw_penalty,clean_penalty,cleanup_delta,negation_errors,number_errors,term_hits,term_expected,false_term_inserts,held_back_patches,total_proposed_patches,first_word_raw,first_word_clean,cleanup_first_word_deleted,sim_keyup_to_text_ms,compute_ms,encode_ms,decode_ms,cleanup_ms,rtf,fallback_reason,peak_footprint_mib,raw_text,cleaned_text,reference\n",
        );
        let f = |v: Option<f64>| v.map_or(String::new(), |x| format!("{x:.4}"));
        let b = |v: Option<bool>| v.map_or(String::new(), |x| x.to_string());
        for (ci, c) in self.candidates.iter().enumerate() {
            for i in &c.items {
                let source = match &i.source {
                    ItemSource::Take(t) => format!("take:{t}"),
                    ItemSource::External(a) => format!("external:{a}"),
                };
                let cols = [
                    self.run_id.clone(),
                    ci.to_string(),
                    c.model_id.clone(),
                    c.cleanup.style.name().into(),
                    i.id.clone(),
                    source,
                    i.ordinal.to_string(),
                    i.pass.to_string(),
                    format!("{:.3}", i.audio_sec),
                    i.ref_word_count.to_string(),
                    i.class_a_ref_count.to_string(),
                    f(i.wer.and_then(|w| w.wer())),
                    f(i.cer.and_then(|w| w.cer())),
                    f(i.cwer.and_then(|w| w.cwer())),
                    f(i.ner_score),
                    format!("{:.2}", i.raw_penalty),
                    format!("{:.2}", i.clean_penalty),
                    format!("{:.2}", i.cleanup_delta),
                    i.negation_errors.to_string(),
                    i.number_errors.to_string(),
                    i.term_hits.to_string(),
                    i.term_expected.to_string(),
                    i.false_term_inserts.to_string(),
                    i.held_back_patches.to_string(),
                    i.total_proposed_patches.to_string(),
                    b(i.first_word_raw),
                    b(i.first_word_clean),
                    i.cleanup_first_word_deleted.to_string(),
                    f(i.sim_keyup_to_text_ms),
                    f(i.compute_ms),
                    f(i.encode_ms),
                    f(i.decode_ms),
                    f(i.cleanup_ms),
                    f(i.rtf),
                    i.fallback_reason.clone().unwrap_or_default(),
                    f(i.peak_footprint_mib),
                    i.raw_text.clone(),
                    i.cleaned_text.clone(),
                    i.reference.clone().unwrap_or_default(),
                ];
                let line: Vec<String> = cols.iter().map(|c| csv_cell(c)).collect();
                s += &line.join(",");
                s.push('\n');
            }
        }
        s
    }

    /// CSV export of the scorecards: one row per metric, one column per candidate.
    pub fn scorecard_csv(&self) -> String {
        let mut s = String::from("metric");
        for c in &self.candidates {
            let _ = write!(
                s,
                ",{}",
                csv_cell(&format!("{} [{}]", c.model_id, c.cleanup.style.name()))
            );
            let _ = write!(s, ",n");
        }
        s.push('\n');
        let rows: Vec<_> = self.candidates.iter().map(|c| c.scorecard.rows()).collect();
        if let Some(first) = rows.first() {
            for (ri, (metric, _, _)) in first.iter().enumerate() {
                s += &csv_cell(metric);
                for r in &rows {
                    let _ = write!(s, ",{},{}", csv_cell(&r[ri].1), csv_cell(&r[ri].2));
                }
                s.push('\n');
            }
        }
        s
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn row(reference: &str, raw: &str, held: u32, applied: u32) -> TakeResult {
        let item = BenchItem::external("x", vec![0; 16_000], Some(reference.into()));
        let t = Transcript {
            text: raw.into(),
            words: Vec::new(),
            language: None,
            audio_end: parliq_core::SampleIndex(16_000),
            fallback_reason: None,
            stats: Default::default(),
        };
        let mut r = take_result(
            &item,
            0,
            0,
            &t,
            Cleaned {
                text: raw.into(),
                ..Cleaned::default()
            },
            &[],
        );
        r.held_back_patches = held;
        r.total_proposed_patches = held + applied;
        r.cleanup_ms = Some(0.1);
        r
    }

    // 09 §2.3 aggregation rule and §3.5 split denominators: unmeasured metrics stay None
    // with n = 0 (never averaged as 0), corpus WER is a micro-average, held_takes_pct
    // counts takes and held_patch_rate counts patches.
    #[test]
    fn scorecard_aggregates_measured_values_only() {
        let rows = [row("a b c d", "a b c d", 1, 3), row("e f", "e", 0, 2)];
        let sc = summarize(&rows, None, None);
        assert_eq!(sc.wer_raw, Some(1.0 / 6.0));
        assert_eq!(sc.held_takes_pct, Some(50.0));
        assert_eq!(sc.held_patch_rate, Some(1.0 / 6.0));
        assert_eq!(sc.sim_keyup_to_text_p50_ms, None);
        assert_eq!(sc.measured_counts["sim_keyup_to_text"], 0);
        assert_eq!(sc.process_billed_energy_mj_per_min, None);
        assert_eq!(sc.first_word_recall_all_pct, Some(100.0));
        let res = ResourceWindow {
            wall_ms: 30_000.0,
            audio_sec: 120.0,
            cpu_ms: Some(6_000.0),
            energy_mj: Some(500.0),
        };
        let sc = summarize(&rows, None, Some(&res));
        assert_eq!(sc.process_billed_energy_mj_per_min, Some(1000.0));
        assert_eq!(sc.cpu_s_per_audio_min, Some(3.0));
        assert_eq!(sc.cpu_util_pct, Some(20.0));
    }
}
