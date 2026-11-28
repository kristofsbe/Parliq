//! 02b Labs payloads (`StartBench`, `ListBenchRuns`, `GetBenchRun`, `GetBenchResults`,
//! `ControlBench`, `ExportBench`/`ReadExport`, `RunCleanupAb`) and the `BenchProgress`
//! event (09, 13 §3.3.5). The agent runs every bench (09 §1); Studio only shows these.
//!
//! IDs are the store's ULID strings (`bench_runs.run_id`, `bench_attempts.attempt_id`).
//! Per-take views carry text excerpts (02b "page excerpts"), so a page fits a frame.

use crate::worker::TimingMode;
use parliq_core::bench::Scorecard;
use parliq_core::settings::{ListsSetting, OutputStyle};
use parliq_core::{ModelId, Sha256, TakeId};
use serde::{Deserialize, Serialize};

/// The built-in fixture corpus: every installed model's pinned reference clips and their
/// reference text (manifest roles `reference_audio` / `reference_text`).
pub const REFERENCE_CLIPS: &str = "fixtures:reference-clips";
/// Per-take text excerpts in views stop at this many bytes (on a char boundary).
pub const EXCERPT_BYTES: usize = 1200;
/// `GetBenchResults` page size limit (keeps a page well under the frame limit).
pub const MAX_RESULTS_PAGE: u16 = 25;
/// `ReadExport` returns at most this many bytes per chunk (before base64).
pub const MAX_EXPORT_CHUNK: u32 = 96 * 1024;

/// History-corpus filters (09 §2.1): the newest `limit` members, reviewed references only
/// (the `golden` gate), and one tag.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusFilter {
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub reviewed_only: bool,
    #[serde(default)]
    pub tag: Option<String>,
}

/// One candidate: a registry model and its frozen cleanup config. `cleanup: None` is
/// Labs' `off` (09 §3.4: cleaned = raw).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchCandidate {
    pub model: ModelId,
    #[serde(default)]
    pub cleanup: Option<OutputStyle>,
    #[serde(default)]
    pub lists: Option<ListsSetting>,
}

/// 02b `BenchSpec`: a corpus key, ordered candidates, timing mode and pass count. Replay is
/// offline whole-clip (09 §4.1 mode 1; paced replay isn't built).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchSpec {
    /// `pinned`, `golden`, any stored corpus id, or [`REFERENCE_CLIPS`].
    pub corpus: String,
    #[serde(default)]
    pub filter: CorpusFilter,
    pub candidates: Vec<BenchCandidate>,
    pub passes: u16,
    pub timing: TimingMode,
}

/// A corpus the agent can freeze now, with its live size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusView {
    pub id: String,
    pub name: String,
    /// 09 `bench_corpora.kind`: `pinned` | `golden` | `external` | `text_only`.
    pub kind: String,
    /// Members now (before filters).
    pub items: u32,
    /// Members with sealed audio (what an audio run can replay).
    pub with_audio: u32,
    /// Members whose reference was confirmed against the audio.
    pub reviewed: u32,
    pub tags: Vec<String>,
}

/// A model the bench can run (installed and verified in the registry).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchModelView {
    pub id: ModelId,
    pub display_name: String,
    pub backend: String,
    pub adapter_id: String,
    /// The root digest, so Labs' `Make active` can name the model (additive, ADR-110).
    #[serde(default)]
    pub sha256: Option<parliq_core::Sha256>,
    /// Why the agent can't run it as the daily model (`None` = it can).
    #[serde(default)]
    pub needs: Option<String>,
}

/// The Labs pickers in one reply: corpora and models.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchChoices {
    pub corpora: Vec<CorpusView>,
    pub models: Vec<BenchModelView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BenchRunSummary {
    pub run_id: String,
    pub created_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    /// 09 `bench_runs.status`.
    pub status: String,
    pub corpus_id: String,
    pub item_count: u32,
    pub total_audio_sec: f64,
    pub passes: u16,
    pub timing_mode: String,
    pub replay_mode: String,
    /// The candidates' model ids, in order.
    pub models: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BenchRunView {
    pub summary: BenchRunSummary,
    pub snapshot_id: String,
    pub snapshot_sha256: String,
    /// Where it was measured (`env_stamp_json`): label, CPU, OS, git rev.
    pub host_label: String,
    pub host_detail: String,
    /// Live progress while this agent runs it.
    pub progress: Option<BenchProgressView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BenchAttemptView {
    pub attempt_id: String,
    pub ordinal: u32,
    pub model_id: String,
    pub model_sha256: String,
    pub adapter_id: String,
    pub backend: String,
    pub cleanup_style: String,
    /// 09 `bench_attempts.status`.
    pub status: String,
    pub committed_units: u32,
    /// Items × passes.
    pub total_units: u32,
    pub scorecard: Option<Box<Scorecard>>,
    pub error: Option<String>,
}

/// One stored unit (09 `bench_take_results`), text as excerpts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BenchTakeResultView {
    pub attempt_id: String,
    pub ordinal: u32,
    pub pass: u16,
    pub take: Option<TakeId>,
    pub external_asset_id: Option<String>,
    pub reference: String,
    pub reviewed: bool,
    pub raw_text: String,
    pub cleaned_text: String,
    pub wer: Option<f64>,
    pub cwer: Option<f64>,
    pub ner_score: Option<f64>,
    pub negation_errors: u32,
    pub number_errors: u32,
    pub false_term_inserts: u32,
    pub held_back_patches: u32,
    pub total_proposed_patches: u32,
    pub sim_keyup_to_text_ms: Option<f64>,
    pub rtf: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchStage {
    Running,
    /// Dictation pre-empted the bench (09 §1 rule 3): `paused · dictating`.
    PausedForDictation,
    Completed,
    Partial,
    Failed,
    Cancelled,
}

impl BenchStage {
    pub fn finished(self) -> bool {
        !matches!(self, BenchStage::Running | BenchStage::PausedForDictation)
    }
}

/// 02b `BenchProgressView`: stage, completed/total units, which candidate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchProgressView {
    pub stage: BenchStage,
    /// 0-based candidate in progress, of `candidates`.
    pub candidate: u32,
    pub candidates: u32,
    pub model: String,
    /// Units committed across the run, of `total` (items × passes × candidates).
    pub done: u32,
    pub total: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchAction {
    Pause,
    Resume,
    Cancel,
    RetryFailed,
}

/// 02b `ExportFormat`, plus the per-metric scorecard CSV `xtask bench` also writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    /// One row per stored unit (`bench_take_results`).
    Csv,
    Markdown,
    /// One row per scorecard metric, a value and `n` column per candidate.
    ScorecardCsv,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 3] = [
        ExportFormat::Markdown,
        ExportFormat::Csv,
        ExportFormat::ScorecardCsv,
    ];

    /// File name suffix after the run's stem.
    pub fn suffix(self) -> &'static str {
        match self {
            ExportFormat::Csv => "-takes.csv",
            ExportFormat::Markdown => ".md",
            ExportFormat::ScorecardCsv => "-scorecard.csv",
        }
    }
}

/// One side of a Cleanup A/B (09 §5.1). `style: None` is cleanup off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbConfig {
    pub style: Option<OutputStyle>,
    #[serde(default)]
    pub lists: Option<ListsSetting>,
}

/// Frozen raw transcripts for a Cleanup A/B: a History corpus (the newest version's raw
/// transcript) or a stored attempt's raw texts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AbSource {
    Corpus {
        corpus: String,
        #[serde(default)]
        filter: CorpusFilter,
    },
    Attempt {
        attempt: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupAbSpec {
    pub source: AbSource,
    pub a: AbConfig,
    pub b: AbConfig,
}

/// A rule's counts under one config: applied, held, held by guard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbRuleCounts {
    pub applied: u32,
    pub held: u32,
    pub held_by: Vec<(String, u32)>,
}

impl AbRuleCounts {
    /// 09 per-rule survival: applied / proposed; `None` when the rule proposed nothing.
    pub fn survival(&self) -> Option<f64> {
        let p = self.applied + self.held;
        (p > 0).then(|| f64::from(self.applied) / f64::from(p))
    }

    /// Patch-level hold-back rate for this rule (09 §3.5).
    pub fn hold_back_rate(&self) -> Option<f64> {
        self.survival().map(|s| 1.0 - s)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbRuleView {
    pub rule: String,
    pub a: AbRuleCounts,
    pub b: AbRuleCounts,
}

/// One frozen transcript in the A/B drill-down: it differs between A and B, something was
/// held back, or it's one of a rule's first examples.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbItemView {
    pub id: String,
    pub take: Option<TakeId>,
    pub reference: String,
    pub raw: String,
    pub a: String,
    pub b: String,
    pub a_rules: Vec<String>,
    pub b_rules: Vec<String>,
    /// `(rule, guard)` held back on each side.
    pub a_held: Vec<(String, String)>,
    pub b_held: Vec<(String, String)>,
    pub differs: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CleanupAbView {
    pub title: String,
    pub a_label: String,
    pub b_label: String,
    pub takes: u32,
    pub a: Box<Scorecard>,
    pub b: Box<Scorecard>,
    /// CWER(B) − CWER(A) on delivered text.
    pub cwer_delta: Option<f64>,
    /// NER cleanup delta(B) − (A); negative means B loses less meaning to cleanup.
    pub ner_cleanup_delta_delta: f64,
    pub rules: Vec<AbRuleView>,
    /// How many takes' delivered text differs (all of them, not just those in `items`).
    pub differing: u32,
    pub items: Vec<AbItemView>,
}

/// `s` cut to [`EXCERPT_BYTES`] on a char boundary, with `…` when cut.
pub fn excerpt(s: &str) -> String {
    if s.len() <= EXCERPT_BYTES {
        return s.to_owned();
    }
    let mut end = EXCERPT_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// The digest `ExportLease` names, so the client can check what it wrote.
pub fn export_digest(bytes: &[u8]) -> Sha256 {
    use sha2::Digest;
    Sha256(sha2::Sha256::digest(bytes).into())
}

/// Export bytes as padded base64 (`ExportChunk.bytes_base64`).
pub fn encode_bytes(b: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b)
}

pub fn decode_bytes(s: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.decode(s).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Protects 02b page excerpts: a long multi-byte text is cut on a char boundary.
    #[test]
    fn excerpt_cuts_on_char_boundary() {
        let s = "é".repeat(EXCERPT_BYTES);
        let e = excerpt(&s);
        assert!(e.ends_with('…'));
        assert!(e.len() <= EXCERPT_BYTES + '…'.len_utf8());
        assert_eq!(excerpt("short"), "short");
    }
}
