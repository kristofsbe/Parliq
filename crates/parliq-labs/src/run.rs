//! Store-backed bench runs (09 §2, 02b §Bench schema), shared by the agent's Labs host
//! (Studio's `StartBench`) and `cargo xtask bench --corpus`.
//!
//! 1. Freeze a corpus: a History corpus ([`history_corpus`]: sealed audio read under a
//!    lease and checked against the stored digest) or the built-in fixture set
//!    ([`reference_clips`]: every installed model's pinned reference clips).
//! 2. [`admit`] stores the snapshot and the run in one writer message each.
//! 3. [`run_attempts`] queues every candidate, benches each in a fresh worker, commits
//!    every unit once through [`StoreSink`], finishes each attempt with its scorecard and
//!    the run with its status, and reports progress after every unit.
//! 4. A run a stopped agent left open is rebuilt by [`resume_plan`] (audio and models
//!    checked against what was frozen) and continued by [`execute`] from its first
//!    unfinished unit; a quitting agent parks its run as `paused` (`AttemptControl::park`).

use crate::admission::BenchGuard;
use crate::bench::{
    BenchItem, Candidate, CandidateReport, Cleaned, CleanupSpec, CleanupStyle, ItemSource,
    ResultSink, RunControl, RunOptions, TakeResult, load_wav_i16, run_candidate_with, take_result,
};
use parliq_audio::spool::SpoolReader;
use parliq_core::settings::{ListsSetting, OutputStyle};
use parliq_core::{JobId, SampleIndex, TakeId, Transcript};
use parliq_ipc::bench::{BenchProgressView, BenchStage, CorpusFilter, REFERENCE_CLIPS};
use parliq_ipc::worker::{TimingMode, VerifiedModelInput, pcm_sha256};
use parliq_store::bench::{
    AttemptEnd, BenchWrite, CorpusMember, FrozenItem, NewAttempt, NewRun, ResultRow, SnapshotItem,
    snapshot_sha256,
};
use parliq_store::models::InstalledModel;
use parliq_store::{AudioLeases, LeaseHolder, MAX_LEASE_TTL, StoreHandle, StoreReader};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

/// A corpus frozen for one run: replay items, their snapshot rows and (History only) the
/// newest raw transcript of each, for Cleanup A/B.
#[derive(Debug, Default)]
pub struct Frozen {
    pub corpus_id: String,
    /// 09 `bench_corpora.kind`.
    pub corpus_kind: &'static str,
    pub items: Vec<BenchItem>,
    pub snapshot: Vec<SnapshotItem>,
    pub raws: Vec<Option<Transcript>>,
    /// Members left out: audio not sealed, expired or unreadable.
    pub skipped: u32,
}

impl Frozen {
    pub fn audio_sec(&self) -> f64 {
        self.items
            .iter()
            .map(|i| i.pcm.len() as f64 / 16_000.0)
            .sum()
    }
}

/// Decodes `transcript_versions.raw_transcript_json`, which History stores as a versioned
/// envelope `{"v": 1, "transcript": { ... }}` (02b `writer::transcript_stored`), with a
/// fallback to a bare `Transcript` for unit fixtures.
pub fn decode_raw_transcript(json: &str) -> Option<Transcript> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    if let Some(inner) = v.get("transcript") {
        serde_json::from_value(inner.clone()).ok()
    } else {
        serde_json::from_value(v).ok()
    }
}

/// 09 `bench_corpora.kind` for a corpus key.
pub fn corpus_kind(id: &str) -> &'static str {
    match id {
        "pinned" => "pinned",
        "golden" => "golden",
        _ => "external",
    }
}

/// 09 §2.1 filters over live members, in replay order: tag, reviewed references only,
/// then the newest `limit` (members arrive oldest first).
pub fn filter_members(mut members: Vec<CorpusMember>, f: &CorpusFilter) -> Vec<CorpusMember> {
    if let Some(tag) = f.tag.as_deref().filter(|t| !t.is_empty()) {
        members.retain(|m| m.tags.iter().any(|t| t == tag));
    }
    if f.reviewed_only {
        members.retain(|m| m.reference_reviewed_at_ms.is_some());
    }
    if let Some(n) = f.limit {
        let n = n as usize;
        if members.len() > n {
            members.drain(..members.len() - n);
        }
    }
    members
}

/// Reads a History corpus into frozen items. With `with_audio`, only sealed takes enter,
/// each read under an audio lease and checked against the digest the store recorded.
pub fn history_corpus(
    reader: &StoreReader,
    leases: &AudioLeases,
    takes_dir: &Path,
    corpus: &str,
    filter: &CorpusFilter,
    with_audio: bool,
) -> Result<Frozen, String> {
    let members = filter_members(
        reader.bench_corpus(corpus).map_err(|e| e.to_string())?,
        filter,
    );
    let mut out = Frozen {
        corpus_id: corpus.to_owned(),
        corpus_kind: corpus_kind(corpus),
        ..Frozen::default()
    };
    for m in members {
        let mut pcm = Vec::new();
        if with_audio {
            if !m.sealed {
                out.skipped += 1;
                continue;
            }
            match read_take(reader, leases, takes_dir, m.take) {
                Ok(p) => pcm = p,
                Err(e) => {
                    tracing::info!(take = %m.take, error = %e, "bench: take skipped");
                    out.skipped += 1;
                    continue;
                }
            }
        }
        let raw: Option<Transcript> = m
            .raw_transcript_json
            .as_deref()
            .and_then(decode_raw_transcript);
        out.snapshot.push(SnapshotItem {
            take: Some(m.take),
            external_asset_id: None,
            audio_sha256: if with_audio {
                pcm_sha256(&pcm).to_string()
            } else {
                String::new()
            },
            audio_samples: pcm.len() as u64,
            key_up_offset_ms: m.key_up_sample.map(|s| s as f64 / 16.0),
            key_up_offset_kind: if m.key_up_sample.is_some() {
                "recorded"
            } else if with_audio {
                "synthetic_end"
            } else {
                "none"
            },
            reference_version_id: m.reference_version_id.clone(),
            reference_text: m.reference_text.clone(),
            reference_reviewed_at_ms: m.reference_reviewed_at_ms,
            expected_terms: m.expected_terms.clone(),
            tags: m.tags.clone(),
        });
        out.items.push(BenchItem {
            id: m.take.to_string(),
            source: ItemSource::Take(m.take.to_string()),
            pcm,
            reference: Some(m.reference_text),
            reference_reviewed: m.reference_reviewed_at_ms.is_some(),
            expected_terms: m.expected_terms,
            tags: m.tags,
            capture_start: m.capture_start,
        });
        out.raws.push(raw);
    }
    if out.items.is_empty() {
        return Err(format!(
            "corpus {corpus:?} has no usable takes ({} skipped: audio not sealed, expired or unreadable)",
            out.skipped
        ));
    }
    Ok(out)
}

/// One take's sealed canonical PCM, read under a bench lease released right after.
fn read_take(
    reader: &StoreReader,
    leases: &AudioLeases,
    takes_dir: &Path,
    take: TakeId,
) -> Result<Vec<i16>, String> {
    let lease = leases
        .lease_audio(reader, take, LeaseHolder::Bench, MAX_LEASE_TTL)
        .map_err(|e| e.to_string())?;
    let read = (|| -> Result<Vec<i16>, String> {
        leases.check(lease.id).map_err(|e| e.to_string())?;
        let mut r = SpoolReader::open(&takes_dir.join(take.to_string()), lease.digest)
            .map_err(|e| format!("spool: {e}"))?;
        r.range(SampleIndex(0)..lease.end)
            .map_err(|e| format!("spool: {e}"))
    })();
    leases.release(lease.id);
    read
}

/// The built-in fixture corpus ([`REFERENCE_CLIPS`]): each model's `reference_audio`
/// artifacts with their line in its `reference_text` file (`<file> <TEXT>`), pinned by the
/// manifest's SHA-256 like every model file. Models without both roles add nothing.
pub fn reference_clips(models: &[InstalledModel]) -> Result<Frozen, String> {
    let mut out = Frozen {
        corpus_id: REFERENCE_CLIPS.to_owned(),
        corpus_kind: "external",
        ..Frozen::default()
    };
    for m in models {
        let refs = reference_lines(m);
        for a in m
            .manifest
            .artifacts
            .iter()
            .filter(|a| a.role == "reference_audio")
        {
            let file = a.path.rsplit('/').next().unwrap_or(&a.path);
            let Some(reference) = refs.iter().find(|(f, _)| f == file).map(|(_, t)| t.clone())
            else {
                continue;
            };
            let pcm = load_wav_i16(&m.dir.join(&a.path)).map_err(|e| e.to_string())?;
            let id = format!("{}:{}", m.id, a.path);
            out.snapshot.push(SnapshotItem {
                take: None,
                external_asset_id: Some(id.clone()),
                audio_sha256: pcm_sha256(&pcm).to_string(),
                audio_samples: pcm.len() as u64,
                key_up_offset_ms: None,
                key_up_offset_kind: "synthetic_end",
                reference_version_id: None,
                reference_text: reference.clone(),
                // Published references (LibriSpeech), not the user's own review.
                reference_reviewed_at_ms: None,
                expected_terms: Vec::new(),
                tags: vec!["fixture".into()],
            });
            out.items
                .push(BenchItem::external(id, pcm, Some(reference)));
            out.raws.push(None);
        }
    }
    if out.items.is_empty() {
        return Err("no installed model ships reference clips with reference text".into());
    }
    Ok(out)
}

/// `(file name, reference)` pairs from a model's `reference_text` artifacts.
pub fn reference_lines(m: &InstalledModel) -> Vec<(String, String)> {
    m.manifest
        .artifacts
        .iter()
        .filter(|a| a.role == "reference_text")
        .filter_map(|a| std::fs::read_to_string(m.dir.join(&a.path)).ok())
        .flat_map(|t| {
            t.lines()
                .filter_map(|l| {
                    let (f, text) = l.trim().split_once(' ')?;
                    Some((f.to_owned(), text.trim().to_owned()))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// A registry model as a bench candidate.
pub fn candidate(m: &InstalledModel) -> Candidate {
    Candidate {
        model: VerifiedModelInput {
            model: m.id.clone(),
            root_sha256: m.manifest.root_sha256,
            adapter_id: m.manifest.adapter_id.clone(),
            root: m.dir.clone(),
        },
        backend: m.manifest.backend.clone(),
        runtime: String::new(),
    }
}

/// The 02b cleanup choice as the frozen spec (`None` = Labs' `off`).
pub fn cleanup_spec(style: Option<OutputStyle>, lists: Option<ListsSetting>) -> CleanupSpec {
    CleanupSpec {
        style: match style {
            None => CleanupStyle::Off,
            Some(OutputStyle::Verbatim) => CleanupStyle::Verbatim,
            Some(OutputStyle::Light) => CleanupStyle::Light,
            Some(OutputStyle::AsIType) => CleanupStyle::AsIType,
        },
        lists,
        ..CleanupSpec::default()
    }
}

/// A run stored and ready for its attempts.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredRun {
    pub run_id: String,
    pub snapshot_id: String,
    pub snapshot_sha256: String,
    pub passes: u16,
}

fn timing_name(t: TimingMode) -> &'static str {
    match t {
        TimingMode::Background => "background",
        TimingMode::Interactive => "interactive",
    }
}

/// Freezes the snapshot and creates the `queued` run (02b: inputs frozen at admission).
pub fn admit(
    h: &StoreHandle,
    frozen: &Frozen,
    timing: TimingMode,
    passes: u16,
    env_stamp_json: String,
) -> Result<StoredRun, String> {
    let snapshot_id = JobId::new().to_string();
    let run_id = JobId::new().to_string();
    h.bench_blocking(BenchWrite::FreezeSnapshot {
        snapshot_id: snapshot_id.clone(),
        corpus_id: frozen.corpus_id.clone(),
        corpus_kind: frozen.corpus_kind,
        items: frozen.snapshot.clone(),
    })
    .map_err(|e| e.to_string())?;
    h.bench_blocking(BenchWrite::CreateRun(NewRun {
        run_id: run_id.clone(),
        snapshot_id: snapshot_id.clone(),
        replay_mode: "offline",
        timing_mode: timing_name(timing),
        passes_k: passes.max(1),
        env_stamp_json,
    }))
    .map_err(|e| e.to_string())?;
    Ok(StoredRun {
        run_id,
        snapshot_id,
        snapshot_sha256: snapshot_sha256(&frozen.snapshot).to_string(),
        passes: passes.max(1),
    })
}

/// Commits each unit to `bench_take_results` through the writer (09: once per unit), and
/// counts it for progress.
pub struct StoreSink<'a> {
    pub h: StoreHandle,
    pub attempt: String,
    pub committed: BTreeSet<(u32, u16)>,
    pub on_commit: Option<&'a mut dyn FnMut()>,
}

impl ResultSink for StoreSink<'_> {
    fn committed(&self) -> BTreeSet<(u32, u16)> {
        self.committed.clone()
    }

    fn commit(&mut self, r: &TakeResult) -> Result<(), String> {
        let (take, external) = match &r.source {
            ItemSource::Take(t) => (t.parse().ok().map(TakeId), None),
            ItemSource::External(a) => (None, Some(a.clone())),
        };
        self.h
            .bench_blocking(BenchWrite::CommitResult(Box::new(ResultRow {
                attempt_id: self.attempt.clone(),
                snapshot_ordinal: r.ordinal,
                take,
                external_asset_id: external,
                pass_index: r.pass,
                raw_text: r.raw_text.clone(),
                cleaned_text: r.cleaned_text.clone(),
                patches_json: r.patches.to_string(),
                ref_word_count: r.ref_word_count,
                class_a_ref_count: r.class_a_ref_count,
                wer: r.wer.and_then(|w| w.wer()),
                cwer: r.cwer.and_then(|c| c.cwer()),
                ner_score: r.ner_score,
                raw_penalty: r.raw_penalty,
                clean_penalty: r.clean_penalty,
                negation_errors: r.negation_errors,
                number_errors: r.number_errors,
                term_hits: r.term_hits,
                term_expected: r.term_expected,
                false_term_inserts: r.false_term_inserts,
                held_back_patches: r.held_back_patches,
                total_proposed_patches: r.total_proposed_patches,
                sim_keyup_to_text_ms: r.sim_keyup_to_text_ms,
                encode_ms: r.encode_ms,
                decode_ms: r.decode_ms,
                rescore_ms: r.rescore_ms,
                cleanup_ms: r.cleanup_ms,
                rtf: r.rtf,
                fallback_reason: r.fallback_reason.clone(),
                completed_at_ms: r.completed_at_ms as i64,
            })))
            .map_err(|e| e.to_string())?;
        if let Some(f) = self.on_commit.as_mut() {
            f();
        }
        Ok(())
    }
}

/// One candidate of a run: the model and its frozen cleanup config.
#[derive(Clone, Debug)]
pub struct RunCandidate {
    pub candidate: Candidate,
    pub cleanup: CleanupSpec,
}

/// Dictation, stop and progress hooks for [`run_attempts`].
#[derive(Default)]
pub struct AttemptControl<'a> {
    pub guard: Option<&'a BenchGuard>,
    pub stop: Option<&'a AtomicBool>,
    /// Set together with `stop` when the agent quits: the run is left `paused` (resumed
    /// at the next launch) instead of `cancelled`.
    pub park: Option<&'a AtomicBool>,
    /// Called after every committed unit and at every candidate boundary.
    pub progress: Option<&'a dyn Fn(&BenchProgressView)>,
}

/// 09 `bench_runs.status` from the attempts' statuses: cancelled if any was cancelled,
/// completed if all completed, failed if none did, partial otherwise.
pub fn run_status(attempts: &[&str]) -> &'static str {
    if attempts.contains(&"cancelled") {
        "cancelled"
    } else if attempts.iter().all(|s| *s == "completed") {
        "completed"
    } else if attempts.contains(&"completed") {
        "partial"
    } else {
        "failed"
    }
}

/// One candidate of a stored run as the runner executes it: a fresh attempt, or one a
/// stopped agent left with some units committed.
#[derive(Clone, Debug)]
pub struct PlannedAttempt {
    pub attempt_id: String,
    pub cand: RunCandidate,
    /// The stored status: `queued`, `running` or `paused` still run; `completed`,
    /// `failed` and `cancelled` are kept as they are.
    pub status: String,
    /// Units already committed, rebuilt from their rows so the scorecard covers them.
    pub prior: Vec<TakeResult>,
}

impl PlannedAttempt {
    fn open(&self) -> bool {
        matches!(self.status.as_str(), "queued" | "running" | "paused")
    }
}

fn new_attempt(run: &StoredRun, ordinal: usize, c: &RunCandidate) -> Result<NewAttempt, String> {
    Ok(NewAttempt {
        attempt_id: JobId::new().to_string(),
        run_id: run.run_id.clone(),
        candidate_ordinal: ordinal as u32,
        model_id: c.candidate.model.model.to_string(),
        model_sha256: c.candidate.model.root_sha256.to_string(),
        adapter_id: c.candidate.model.adapter_id.clone(),
        backend: c.candidate.backend.clone(),
        cleanup_style: c.cleanup.style.name().into(),
        cleanup_config_json: serde_json::to_string(&c.cleanup).map_err(|e| e.to_string())?,
        vocab_enabled: false,
        vocab_revision: 0,
        vocab_sha256: String::new(),
    })
}

/// Runs every candidate over `items` and stores attempts, units and the run's end. Every
/// candidate is stored `queued` first, so a run interrupted by a stopped agent can be
/// resumed whole ([`resume_plan`]). A candidate's failure is stored and the next one
/// still runs; a stop cancels the rest.
pub fn run_attempts(
    h: &StoreHandle,
    run: &StoredRun,
    opts: &RunOptions,
    cands: &[RunCandidate],
    items: &[BenchItem],
    ctl: AttemptControl<'_>,
) -> Result<Vec<CandidateReport>, String> {
    let plan = queue(h, run, cands)?;
    execute(h, run, opts, &plan, items, ctl)
}

/// Stores every candidate of a fresh run as a `queued` attempt, in order.
pub fn queue(
    h: &StoreHandle,
    run: &StoredRun,
    cands: &[RunCandidate],
) -> Result<Vec<PlannedAttempt>, String> {
    let mut plan = Vec::new();
    for (ordinal, c) in cands.iter().enumerate() {
        let a = new_attempt(run, ordinal, c)?;
        let attempt_id = a.attempt_id.clone();
        h.bench_blocking(BenchWrite::QueueAttempt(a))
            .map_err(|e| e.to_string())?;
        plan.push(PlannedAttempt {
            attempt_id,
            cand: c.clone(),
            status: "queued".into(),
            prior: Vec::new(),
        });
    }
    Ok(plan)
}

/// Gives the runner the units an attempt already committed: skipped, and counted in the
/// scorecard.
struct ResumeSink<'a> {
    inner: StoreSink<'a>,
    prior: Vec<TakeResult>,
}

impl ResultSink for ResumeSink<'_> {
    fn committed(&self) -> BTreeSet<(u32, u16)> {
        self.inner.committed()
    }

    fn prior(&self) -> Vec<TakeResult> {
        self.prior.clone()
    }

    fn commit(&mut self, r: &TakeResult) -> Result<(), String> {
        self.inner.commit(r)
    }
}

/// Runs the open attempts of `plan` in order and finishes the run. Units an attempt
/// already committed are skipped (09: resume by querying missing units), and the progress
/// starts at them.
pub fn execute(
    h: &StoreHandle,
    run: &StoredRun,
    opts: &RunOptions,
    plan: &[PlannedAttempt],
    items: &[BenchItem],
    ctl: AttemptControl<'_>,
) -> Result<Vec<CandidateReport>, String> {
    let per = items.len() as u32 * u32::from(run.passes);
    let total = per * plan.len() as u32;
    let mut done: u32 = plan
        .iter()
        .map(|p| {
            if p.open() {
                (p.prior.len() as u32).min(per)
            } else {
                per
            }
        })
        .sum();
    let parking = || {
        ctl.park
            .is_some_and(|p| p.load(std::sync::atomic::Ordering::Acquire))
    };
    let mut reports = Vec::new();
    let mut statuses: Vec<String> = Vec::new();
    for (ordinal, p) in plan.iter().enumerate() {
        let c = &p.cand;
        if !p.open() {
            statuses.push(p.status.clone());
            continue;
        }
        if parking() {
            break;
        }
        let stopped = ctl
            .stop
            .is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire));
        let progress = |done: u32, stage: BenchStage| {
            if let Some(f) = ctl.progress {
                f(&BenchProgressView {
                    stage,
                    candidate: ordinal as u32,
                    candidates: plan.len() as u32,
                    model: c.candidate.model.model.to_string(),
                    done,
                    total,
                });
            }
        };
        if !stopped {
            h.bench_blocking(BenchWrite::BeginAttempt {
                attempt_id: p.attempt_id.clone(),
            })
            .map_err(|e| e.to_string())?;
        }
        progress(done, BenchStage::Running);
        let before = done;
        let report = if stopped {
            None
        } else {
            let mut count = done;
            let mut tick = || {
                count += 1;
                progress(count, BenchStage::Running);
            };
            let mut sink = ResumeSink {
                inner: StoreSink {
                    h: h.clone(),
                    attempt: p.attempt_id.clone(),
                    committed: p.prior.iter().map(|r| (r.ordinal, r.pass)).collect(),
                    on_commit: Some(&mut tick),
                },
                prior: p.prior.clone(),
            };
            let mut o = opts.clone();
            o.cleanup = c.cleanup.clone();
            o.passes = run.passes;
            Some(run_candidate_with(
                &o,
                &c.candidate,
                items,
                RunControl {
                    guard: ctl.guard,
                    stop: ctl.stop,
                    sink: Some(&mut sink),
                },
            ))
        };
        if parking() {
            // The agent is quitting: this attempt stays open, the next launch resumes it.
            break;
        }
        let status = match report.as_ref().map(|r| r.status.as_str()) {
            Some("completed") => "completed",
            Some("cancelled") | None => "cancelled",
            Some(_) => "failed",
        };
        h.bench_blocking(BenchWrite::FinishAttempt(AttemptEnd {
            attempt_id: p.attempt_id.clone(),
            status,
            worker_pid: report.as_ref().and_then(|r| r.worker_pid),
            completed_passes: if status == "completed" { run.passes } else { 0 },
            scorecard_json: match &report {
                Some(r) => Some(serde_json::to_string(&r.scorecard).map_err(|e| e.to_string())?),
                None => None,
            },
            error_tail: report
                .as_ref()
                .and_then(|r| r.error_tail.clone().or(r.error.clone())),
        }))
        .map_err(|e| e.to_string())?;
        statuses.push(status.to_owned());
        done = (before - (p.prior.len() as u32).min(per) + per).min(total);
        if let Some(r) = report {
            reports.push(r);
        }
    }
    if parking() {
        h.bench_blocking(BenchWrite::PauseRun {
            run_id: run.run_id.clone(),
        })
        .map_err(|e| e.to_string())?;
        tracing::info!(run = %run.run_id, "bench: run paused for quit");
        return Ok(reports);
    }
    let statuses: Vec<&str> = statuses.iter().map(String::as_str).collect();
    let status = run_status(&statuses);
    h.bench_blocking(BenchWrite::FinishRun {
        run_id: run.run_id.clone(),
        status,
    })
    .map_err(|e| e.to_string())?;
    if let Some(f) = ctl.progress {
        f(&BenchProgressView {
            stage: match status {
                "completed" => BenchStage::Completed,
                "partial" => BenchStage::Partial,
                "cancelled" => BenchStage::Cancelled,
                _ => BenchStage::Failed,
            },
            candidate: plan.len().saturating_sub(1) as u32,
            candidates: plan.len() as u32,
            model: plan
                .last()
                .map(|p| p.cand.candidate.model.model.to_string())
                .unwrap_or_default(),
            done: if status == "completed" { total } else { done },
            total,
        });
    }
    Ok(reports)
}

/// A stored run ready to continue: its frozen items read back and checked, and its
/// candidates with what they already committed.
#[derive(Debug)]
pub struct Resumable {
    pub run: StoredRun,
    pub timing: TimingMode,
    pub items: Vec<BenchItem>,
    pub plan: Vec<PlannedAttempt>,
}

impl Resumable {
    /// Units already committed across the run.
    pub fn done(&self) -> u32 {
        self.plan.iter().map(|p| p.prior.len() as u32).sum()
    }
}

/// Rebuilds an unfinished run (09: resume from the last committed unit): the snapshot's
/// audio is read again (History takes under a lease, fixture clips from the installed
/// models) and must match the frozen SHA-256; each open candidate must still be installed
/// with the same root SHA-256; committed rows are re-scored from their text so the
/// scorecard covers the whole attempt. Any mismatch fails the resume instead of benching
/// other inputs under the old run.
pub fn resume_plan(
    reader: &StoreReader,
    leases: &AudioLeases,
    takes_dir: &Path,
    installed: &[InstalledModel],
    run_id: &str,
) -> Result<Resumable, String> {
    let mut clips: Option<Frozen> = None;
    let load = |f: &FrozenItem| -> Result<Vec<i16>, String> {
        match (&f.take, &f.external_asset_id) {
            (Some(take), _) => read_take(reader, leases, takes_dir, *take),
            (None, Some(asset)) => {
                if clips.is_none() {
                    clips = Some(reference_clips(installed)?);
                }
                clips
                    .as_ref()
                    .and_then(|c| c.items.iter().find(|i| i.id == *asset))
                    .map(|i| i.pcm.clone())
                    .ok_or_else(|| format!("fixture clip {asset} isn't installed any more"))
            }
            (None, None) => Err(format!("item {} has no source", f.ordinal)),
        }
    };
    let resolve = |model_id: &str, sha: &str| -> Result<Candidate, String> {
        match installed.iter().find(|m| m.id.as_str() == model_id) {
            Some(m) if m.manifest.root_sha256.to_string() == sha => Ok(candidate(m)),
            Some(_) => Err(format!("{model_id} changed since the run started")),
            None => Err(format!("{model_id} isn't installed any more")),
        }
    };
    resume_plan_with(reader, run_id, load, resolve)
}

/// [`resume_plan`] with the audio loader and the model resolver passed in.
pub fn resume_plan_with(
    reader: &StoreReader,
    run_id: &str,
    mut load: impl FnMut(&FrozenItem) -> Result<Vec<i16>, String>,
    resolve: impl Fn(&str, &str) -> Result<Candidate, String>,
) -> Result<Resumable, String> {
    let row = reader
        .bench_run(run_id)
        .map_err(|e| e.to_string())?
        .ok_or("the run is gone")?;
    if row.replay_mode != "offline" {
        return Err(format!("{} runs can't be resumed", row.replay_mode));
    }
    let timing = match row.timing_mode.as_str() {
        "interactive" => TimingMode::Interactive,
        _ => TimingMode::Background,
    };
    let frozen = reader
        .bench_snapshot_items(&row.snapshot_id)
        .map_err(|e| e.to_string())?;
    let mut items = Vec::with_capacity(frozen.len());
    for f in &frozen {
        let (id, source) = match (&f.take, &f.external_asset_id) {
            (Some(take), _) => (take.to_string(), ItemSource::Take(take.to_string())),
            (None, Some(asset)) => (asset.clone(), ItemSource::External(asset.clone())),
            (None, None) => return Err(format!("item {} has no source", f.ordinal)),
        };
        let pcm = load(f)?;
        if pcm_sha256(&pcm).to_string() != f.audio_sha256 {
            return Err(format!(
                "item {id}: the audio changed since the run started"
            ));
        }
        items.push(BenchItem {
            id,
            source,
            pcm,
            reference: Some(f.reference_text.clone()),
            reference_reviewed: f.reviewed,
            expected_terms: f.expected_terms.clone(),
            tags: f.tags.clone(),
            capture_start: f.capture_start.clone(),
        });
    }
    let mut plan = Vec::new();
    for a in reader.bench_attempts(run_id).map_err(|e| e.to_string())? {
        let cleanup: CleanupSpec = serde_json::from_str(&a.cleanup_config_json)
            .map_err(|e| format!("{}: cleanup config: {e}", a.model_id))?;
        let open = matches!(a.status.as_str(), "queued" | "running" | "paused");
        let candidate = if open {
            resolve(&a.model_id, &a.model_sha256)?
        } else {
            // A finished attempt keeps its stored result; it only needs a label.
            Candidate {
                model: VerifiedModelInput {
                    model: parliq_core::ModelId::new(a.model_id.clone())
                        .map_err(|e| e.to_string())?,
                    root_sha256: a.model_sha256.parse().map_err(|_| "bad model sha")?,
                    adapter_id: a.adapter_id.clone(),
                    root: Default::default(),
                },
                backend: a.backend.clone(),
                runtime: String::new(),
            }
        };
        let prior = if open {
            reader
                .bench_results(&a.attempt_id, None, u32::MAX)
                .map_err(|e| e.to_string())?
                .iter()
                .filter_map(|r| {
                    let item = items.get(r.snapshot_ordinal as usize)?;
                    Some(result_from_row(item, r))
                })
                .collect()
        } else {
            Vec::new()
        };
        plan.push(PlannedAttempt {
            attempt_id: a.attempt_id,
            cand: RunCandidate { candidate, cleanup },
            status: a.status,
            prior,
        });
    }
    if plan.is_empty() {
        return Err("the run has no stored candidates".into());
    }
    Ok(Resumable {
        run: StoredRun {
            run_id: row.run_id,
            snapshot_id: row.snapshot_id,
            snapshot_sha256: row.snapshot_sha256,
            passes: row.passes_k.max(1),
        },
        timing,
        items,
        plan,
    })
}

/// A committed row as the runner's result: its text re-scored against the item (the
/// scorer is deterministic, so the counts match what was stored), its stored timings.
/// Footprint, compute time and word timings aren't stored, so they stay `None`.
pub fn result_from_row(item: &BenchItem, r: &ResultRow) -> TakeResult {
    let patches: serde_json::Value = serde_json::from_str(&r.patches_json).unwrap_or_default();
    let applied = patches["applied"].as_array().map_or(0, Vec::len) as u32;
    let raw = Transcript {
        text: r.raw_text.clone(),
        words: Vec::new(),
        language: None,
        audio_end: SampleIndex(item.pcm.len() as u64),
        fallback_reason: None,
        stats: Default::default(),
    };
    let cleaned = Cleaned {
        text: r.cleaned_text.clone(),
        patches,
        applied,
        held_back: r.held_back_patches,
        held_rules: Vec::new(),
        applied_rules: Vec::new(),
        cleanup_ms: r.cleanup_ms,
        path: None,
    };
    let mut t = take_result(item, r.snapshot_ordinal, r.pass_index, &raw, cleaned, &[]);
    // The stored scalars win over the re-score (they are what History shows).
    t.ref_word_count = r.ref_word_count;
    t.class_a_ref_count = r.class_a_ref_count;
    t.ner_score = r.ner_score;
    t.raw_penalty = r.raw_penalty;
    t.clean_penalty = r.clean_penalty;
    t.cleanup_delta = r.clean_penalty - r.raw_penalty;
    t.negation_errors = r.negation_errors;
    t.number_errors = r.number_errors;
    t.term_hits = r.term_hits;
    t.term_expected = r.term_expected;
    t.false_term_inserts = r.false_term_inserts;
    t.held_back_patches = r.held_back_patches;
    t.total_proposed_patches = r.total_proposed_patches;
    t.sim_keyup_to_text_ms = r.sim_keyup_to_text_ms;
    t.encode_ms = r.encode_ms;
    t.decode_ms = r.decode_ms;
    t.rescore_ms = r.rescore_ms;
    t.rtf = r.rtf;
    t.fallback_reason = r.fallback_reason.clone();
    t.completed_at_ms = r.completed_at_ms.max(0) as u64;
    t.raw_transcript = None;
    t
}

/// Ends an unfinished run that won't be resumed: its open attempts get `status`
/// (`cancelled` or `failed`) with `reason` as their error tail; the run is `cancelled`, or
/// for a failure takes its status from all its attempts.
pub fn finish_open(
    h: &StoreHandle,
    reader: &StoreReader,
    run_id: &str,
    status: &'static str,
    reason: &str,
) -> Result<(), String> {
    let mut statuses = Vec::new();
    for a in reader.bench_attempts(run_id).map_err(|e| e.to_string())? {
        if matches!(a.status.as_str(), "queued" | "running" | "paused") {
            h.bench_blocking(BenchWrite::FinishAttempt(AttemptEnd {
                attempt_id: a.attempt_id,
                status,
                worker_pid: a.worker_pid,
                completed_passes: 0,
                scorecard_json: a.scorecard_json,
                error_tail: Some(reason.to_owned()),
            }))
            .map_err(|e| e.to_string())?;
            statuses.push(status.to_owned());
        } else {
            statuses.push(a.status);
        }
    }
    let statuses: Vec<&str> = statuses.iter().map(String::as_str).collect();
    let run_status = if status == "cancelled" || statuses.is_empty() {
        "cancelled"
    } else {
        run_status(&statuses)
    };
    h.bench_blocking(BenchWrite::FinishRun {
        run_id: run_id.to_owned(),
        status: run_status,
    })
    .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn member(tags: &[&str], reviewed: bool) -> CorpusMember {
        CorpusMember {
            take: TakeId::new(),
            reference_text: String::new(),
            reference_version_id: None,
            reference_reviewed_at_ms: reviewed.then_some(1),
            expected_terms: Vec::new(),
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            audio_sha256: None,
            audio_samples: None,
            sealed: true,
            key_up_sample: None,
            capture_start: None,
            start_coverage: None,
            raw_transcript_json: None,
        }
    }

    // 09 §2.1 corpus filters: tag and reviewed-only narrow first, then `limit` keeps the
    // newest members (the list is oldest first) without reordering them.
    #[test]
    fn filters_keep_the_newest_matching_members() {
        let ms = vec![
            member(&["numbers"], true),
            member(&[], true),
            member(&["numbers"], false),
            member(&["numbers"], true),
        ];
        let ids: Vec<_> = ms.iter().map(|m| m.take).collect();
        let f = CorpusFilter {
            limit: Some(1),
            reviewed_only: true,
            tag: Some("numbers".into()),
        };
        let got: Vec<_> = filter_members(ms.clone(), &f)
            .iter()
            .map(|m| m.take)
            .collect();
        assert_eq!(got, [ids[3]]);
        let got: Vec<_> = filter_members(
            ms,
            &CorpusFilter {
                limit: Some(3),
                ..CorpusFilter::default()
            },
        )
        .iter()
        .map(|m| m.take)
        .collect();
        assert_eq!(got, ids[1..]);
    }

    // 09 bench_runs.status: a stop wins, all-completed is completed, some is partial.
    #[test]
    fn run_status_from_attempts() {
        assert_eq!(run_status(&["completed", "completed"]), "completed");
        assert_eq!(run_status(&["completed", "failed"]), "partial");
        assert_eq!(run_status(&["failed", "failed"]), "failed");
        assert_eq!(run_status(&["completed", "cancelled"]), "cancelled");
    }
}
