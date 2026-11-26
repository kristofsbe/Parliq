//! The minimal bench runner: offline replay of external clips through one fresh worker per
//! candidate (09 §1 rule 2, §4.1 `offline`), scored and summarised as a [`BenchReport`]
//! (JSON) with a Markdown rendering.
//!
//! `sim_keyup_to_text` here is the offline-replay figure: all audio was pushed before the
//! simulated key-up, so it is the `finalize` cost (tail flush + last decode) with
//! streaming caught up, not a real end-to-end trace (those live in 10).

use crate::score::{WerCounts, wer_raw};
use crate::{LabsError, WorkerControl};
use parliq_core::{JobId, LeaseId};
use parliq_ipc::worker::{
    InputSource, ReplayMode, TimingMode, VerifiedModelInput, WorkInput, WorkUnit, WorkerConfig,
    pcm_sha256,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const REPORT_SCHEMA: u16 = 1;
const MIB: f64 = 1024.0 * 1024.0;

/// One clip: canonical 16 kHz PCM and an optional reviewed reference.
#[derive(Clone, Debug)]
pub struct BenchItem {
    pub id: String,
    pub pcm: Vec<i16>,
    pub reference: Option<String>,
}

/// Reads a 16 kHz mono WAV as canonical PCM.
pub fn load_wav_i16(path: &Path) -> Result<Vec<i16>, LabsError> {
    let f = parliq_audio::wav::read_mono_16k(path)
        .map_err(|e| LabsError::Input(format!("{}: {e}", path.display())))?;
    Ok(f.iter()
        .map(|&x| (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16)
        .collect())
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ItemResult {
    pub id: String,
    pub pass: u16,
    pub audio_sec: f64,
    pub text: String,
    pub reference: Option<String>,
    pub wer: Option<WerCounts>,
    /// Offline replay: `EndInput` → transcript inside the worker.
    pub sim_keyup_to_text_ms: f64,
    /// Time inside backend calls for the whole clip.
    pub compute_ms: f64,
    pub rtf: f64,
    pub frontend_ms: Option<f64>,
    pub encode_ms: Option<f64>,
    pub decode_ms: Option<f64>,
    pub footprint_mib: Option<f64>,
    pub peak_footprint_mib: Option<f64>,
}

/// The subset of 09 §2.3 `Scorecard` this runner measures; the remaining fields (CWER,
/// NER, first-word recall, punctuation floors, energy) arrive with their scorers.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Scorecard {
    pub take_count: u32,
    pub total_audio_sec: f64,
    pub wer_raw: Option<f64>,
    pub sim_keyup_to_text_p50_ms: Option<f64>,
    pub sim_keyup_to_text_p95_ms: Option<f64>,
    pub sim_keyup_to_text_max_ms: Option<f64>,
    pub rtf_median: Option<f64>,
    pub rtfx_median: Option<f64>,
    pub cold_load_ms: Option<f64>,
    pub phys_footprint_peak_mib: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CandidateReport {
    pub model_id: String,
    pub model_sha256: String,
    pub adapter_id: String,
    pub backend: String,
    pub runtime: String,
    pub worker_pid: Option<u32>,
    pub effective_qos: Option<String>,
    /// `completed` or `failed` (09 `bench_attempts.status`).
    pub status: String,
    pub error: Option<String>,
    /// Up to 4 KiB of worker stderr on failure.
    pub error_tail: Option<String>,
    pub scorecard: Scorecard,
    pub items: Vec<ItemResult>,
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BenchReport {
    pub schema_version: u16,
    pub run_id: String,
    pub created_at_ms: u64,
    pub spec: String,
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

fn ms(us: u64) -> f64 {
    us as f64 / 1000.0
}

/// Benches one candidate in a fresh worker. A worker failure is recorded in the report
/// (status `failed`, stderr tail), not returned, so the remaining candidates still run.
pub fn run_candidate(opts: &RunOptions, cand: &Candidate, items: &[BenchItem]) -> CandidateReport {
    let mut report = CandidateReport {
        model_id: cand.model.model.to_string(),
        model_sha256: cand.model.root_sha256.to_string(),
        adapter_id: cand.model.adapter_id.clone(),
        backend: cand.backend.clone(),
        runtime: cand.runtime.clone(),
        worker_pid: None,
        effective_qos: None,
        status: "completed".into(),
        error: None,
        error_tail: None,
        scorecard: Scorecard::default(),
        items: Vec::new(),
    };
    let env: Vec<(&str, &str)> = opts
        .worker_env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut worker = match WorkerControl::spawn(&opts.worker_exe, &env) {
        Ok(w) => w,
        Err(e) => {
            report.status = "failed".into();
            report.error = Some(e.to_string());
            return report;
        }
    };
    report.worker_pid = Some(worker.pid());
    let result = bench_in(&mut worker, opts, cand, items, &mut report);
    if let Err(e) = result {
        report.status = "failed".into();
        report.error = Some(e.to_string());
        report.error_tail = Some(worker.stderr_tail());
    }
    worker.shutdown(Duration::from_secs(2));
    report.scorecard = summarize(&report.items, report.scorecard.cold_load_ms);
    report
}

fn bench_in(
    worker: &mut WorkerControl,
    opts: &RunOptions,
    cand: &Candidate,
    items: &[BenchItem],
    report: &mut CandidateReport,
) -> Result<(), LabsError> {
    let job = JobId::new();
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
    report.scorecard.cold_load_ms = Some(ms(load_us));
    if !runtime.is_empty() {
        report.runtime = runtime;
    }
    let lease = LeaseId::new();
    for pass in 0..opts.passes {
        for (ordinal, item) in items.iter().enumerate() {
            let unit = WorkUnit {
                job,
                attempt: None,
                snapshot_ordinal: ordinal as u32,
                pass,
                generation: 1,
                lease,
            };
            let input = WorkInput {
                source: InputSource::External {
                    asset_id: item.id.clone(),
                },
                audio_samples: item.pcm.len() as u64,
                audio_sha256: pcm_sha256(&item.pcm),
                key_up_offset_ms: Some(item.pcm.len() as f64 / 16.0),
                replay_mode: ReplayMode::Offline,
            };
            let r = worker.run_unit(unit, input, &item.pcm, opts.unit_timeout)?;
            report.effective_qos = Some(r.effective_qos.clone());
            let s = &r.transcript.stats;
            report.items.push(ItemResult {
                id: item.id.clone(),
                pass,
                audio_sec: item.pcm.len() as f64 / 16_000.0,
                wer: item
                    .reference
                    .as_deref()
                    .map(|reference| wer_raw(reference, &r.transcript.text)),
                text: r.transcript.text,
                reference: item.reference.clone(),
                sim_keyup_to_text_ms: ms(r.timing.keyup_to_text_us),
                compute_ms: ms(r.timing.compute_us),
                rtf: r.timing.rtf,
                frontend_ms: s.frontend_us.map(ms),
                encode_ms: s.encode_us.map(ms),
                decode_ms: s.decode_us.map(ms),
                footprint_mib: r.footprint.current.map(|b| b as f64 / MIB),
                peak_footprint_mib: r.footprint.peak.map(|b| b as f64 / MIB),
            });
        }
    }
    Ok(())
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

pub fn summarize(items: &[ItemResult], cold_load_ms: Option<f64>) -> Scorecard {
    let mut lat: Vec<f64> = items.iter().map(|i| i.sim_keyup_to_text_ms).collect();
    lat.sort_by(f64::total_cmp);
    let mut wer = WerCounts::default();
    let mut scored = false;
    for w in items.iter().filter_map(|i| i.wer.as_ref()) {
        wer.add(w);
        scored = true;
    }
    let rtf: Vec<f64> = items.iter().map(|i| i.rtf).filter(|r| *r > 0.0).collect();
    Scorecard {
        take_count: items.len() as u32,
        total_audio_sec: items.iter().map(|i| i.audio_sec).sum(),
        wer_raw: if scored { wer.wer() } else { None },
        sim_keyup_to_text_p50_ms: (!lat.is_empty()).then(|| percentile(&lat, 50.0)),
        sim_keyup_to_text_p95_ms: (!lat.is_empty()).then(|| percentile(&lat, 95.0)),
        sim_keyup_to_text_max_ms: lat.last().copied(),
        rtf_median: median(&rtf),
        rtfx_median: median(&rtf.iter().map(|r| 1.0 / r).collect::<Vec<_>>()),
        cold_load_ms,
        phys_footprint_peak_mib: items
            .iter()
            .filter_map(|i| i.peak_footprint_mib.or(i.footprint_mib))
            .reduce(f64::max),
    }
}

fn opt(v: Option<f64>, digits: usize) -> String {
    v.map_or("–".into(), |x| format!("{x:.digits$}"))
}

impl BenchReport {
    /// The Markdown scorecard (09 export), labelled with the host it was measured on.
    pub fn to_markdown(&self) -> String {
        let h = &self.host;
        let mut s = format!(
            "# Bench `{}` · {}\n\n\
             Measured on **{}** ({}, {} logical CPUs, {} {}), git `{}`. \
             Replay `{}`, timing `{:?}`, {} pass(es).\n\n\
             > Numbers from {} only. They are not M1 Pro budgets (10-performance.md): \
             every budget is measured on the MacBook Pro M1 Pro.\n",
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
        for c in &self.candidates {
            let sc = &c.scorecard;
            s += &format!(
                "\n## {} (`{}`, {})\n\n\
                 model sha `{}` · runtime {} · worker pid {} · QoS {} · status **{}**\n\n\
                 | metric | value |\n|---|---|\n\
                 | clips × passes | {} |\n| audio | {:.1} s |\n| WER-raw | {} |\n\
                 | sim key-up → text p50 / p95 / max | {} / {} / {} ms |\n\
                 | RTF median (RTFx) | {} ({}×) |\n| cold load + prewarm | {} ms |\n\
                 | peak footprint | {} MiB |\n",
                c.model_id,
                c.adapter_id,
                c.backend,
                c.model_sha256,
                if c.runtime.is_empty() {
                    "–"
                } else {
                    &c.runtime
                },
                c.worker_pid.map_or("–".into(), |p| p.to_string()),
                c.effective_qos.as_deref().unwrap_or("–"),
                c.status,
                sc.take_count,
                sc.total_audio_sec,
                sc.wer_raw
                    .map_or("–".into(), |w| format!("{:.2}%", w * 100.0)),
                opt(sc.sim_keyup_to_text_p50_ms, 1),
                opt(sc.sim_keyup_to_text_p95_ms, 1),
                opt(sc.sim_keyup_to_text_max_ms, 1),
                opt(sc.rtf_median, 3),
                opt(sc.rtfx_median, 1),
                opt(sc.cold_load_ms, 0),
                opt(sc.phys_footprint_peak_mib, 0),
            );
            if let Some(e) = &c.error {
                s += &format!("\n**Failed:** {e}\n");
            }
            s += "\n| clip | pass | audio s | key-up → text ms | compute ms | RTF | WER | text |\n\
                  |---|---|---|---|---|---|---|---|\n";
            for i in &c.items {
                s += &format!(
                    "| {} | {} | {:.2} | {:.1} | {:.1} | {:.3} | {} | {} |\n",
                    i.id,
                    i.pass,
                    i.audio_sec,
                    i.sim_keyup_to_text_ms,
                    i.compute_ms,
                    i.rtf,
                    i.wer.and_then(|w| w.wer()).map_or("–".into(), |w| format!(
                        "{:.1}% ({}S {}D {}I / {})",
                        w * 100.0,
                        i.wer.map_or(0, |c| c.substitutions),
                        i.wer.map_or(0, |c| c.deletions),
                        i.wer.map_or(0, |c| c.insertions),
                        i.wer.map_or(0, |c| c.ref_words)
                    )),
                    i.text.replace('|', "\\|"),
                );
            }
        }
        s
    }
}
