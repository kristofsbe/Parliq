//! Studio › Labs in the agent (09 §1, 13 §2.13, 02b Labs requests): the agent freezes the
//! corpus, stores the run and runs every candidate in a fresh `parliq-worker` on its own
//! thread; Studio only shows progress and reads results. Closing Studio doesn't stop a run.
//!
//! - The run thread uses the same [`BenchGuard`] the coordinator's busy edge feeds
//!   ([`crate::bench::BenchHost::labs_guard`]), so dictation pre-empts it exactly like the
//!   harness's looping bench (09 §1 rule 3). One bench at a time.
//! - Progress goes to `Topic::Bench` subscribers as `BenchProgress` after every committed
//!   unit; a small ticker, alive only during a run, reports `paused · dictating` while the
//!   guard holds admission closed.
//! - Exports are rendered from the stored rows (`parliq_labs::export`) into a short-lived
//!   in-memory lease that the client reads in chunks and writes where the user chose (02b:
//!   no private paths in DTOs).
//!
//! Nothing here runs on the coordinator, the HAL thread or the release path.

use crate::bench::BenchHost;
use parliq_core::{LeaseId, ModelId};
use parliq_ipc::bench::{
    AbSource, BenchAction, BenchAttemptView, BenchChoices, BenchModelView, BenchProgressView,
    BenchRunSummary, BenchRunView, BenchSpec, BenchStage, BenchTakeResultView, CleanupAbSpec,
    CorpusFilter, CorpusView, ExportFormat, MAX_EXPORT_CHUNK, MAX_RESULTS_PAGE, REFERENCE_CLIPS,
    encode_bytes, excerpt, export_digest,
};
use parliq_ipc::worker::TimingMode;
use parliq_ipc::{ErrorCode, IpcEvent, IpcRequest, IpcResponse, MAX_PAGE, Page, PageOf};
use parliq_labs::admission::BenchGuard;
use parliq_labs::bench::{BenchItem, RunOptions};
use parliq_labs::cleanup_ab::{self, AbItem};
use parliq_labs::export::StoredRun;
use parliq_labs::run::{self, AttemptControl, RunCandidate};
use parliq_store::models::{InstalledModel, ModelStatus, Registry, catalog};
use parliq_store::{AudioLeases, StoreHandle, StoreReader};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// At most this many candidates per run (a frame holds their attempt views).
const MAX_CANDIDATES: usize = 8;
const MAX_PASSES: u16 = 7;
/// Rendered exports kept for reading; the oldest goes first.
const MAX_EXPORTS: usize = 6;
const EXPORT_TTL: Duration = Duration::from_secs(300);
/// How often the ticker looks at the guard while a run is active.
const TICK: Duration = Duration::from_millis(200);

static HOST: OnceLock<Arc<LabsHost>> = OnceLock::new();

/// Installs the agent's Labs host (once, at IPC start).
pub fn install(host: Arc<LabsHost>) {
    let _ = HOST.set(host);
}

/// Publishes one event to subscribers of `Topic::Bench`.
pub type Publish = Box<dyn Fn(IpcEvent) + Send + Sync>;

pub struct LabsHost {
    pub store: StoreHandle,
    pub leases: AudioLeases,
    pub takes_dir: PathBuf,
    pub registry: Registry,
    pub legacy_models: Vec<PathBuf>,
    /// `Contents/Helpers/parliq-worker` (or the dev build's sibling binary).
    pub worker: PathBuf,
    pub bench: Arc<BenchHost>,
    pub publish: Publish,
    /// The current status revision for `BenchProgress` (02b).
    pub status_revision: Box<dyn Fn() -> u64 + Send + Sync>,
    pub build_id: &'static str,
    active: Mutex<Option<Active>>,
    exports: Mutex<Vec<(LeaseId, Instant, Vec<u8>)>>,
}

struct Active {
    run_id: String,
    stop: Arc<AtomicBool>,
    progress: Arc<Mutex<BenchProgressView>>,
}

impl LabsHost {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: StoreHandle,
        leases: AudioLeases,
        takes_dir: PathBuf,
        registry: Registry,
        legacy_models: Vec<PathBuf>,
        worker: PathBuf,
        bench: Arc<BenchHost>,
        publish: Publish,
        status_revision: Box<dyn Fn() -> u64 + Send + Sync>,
        build_id: &'static str,
    ) -> Self {
        Self {
            store,
            leases,
            takes_dir,
            registry,
            legacy_models,
            worker,
            bench,
            publish,
            status_revision,
            build_id,
            active: Mutex::new(None),
            exports: Mutex::new(Vec::new()),
        }
    }

    /// Runs an earlier agent left unfinished are cancelled (no resume yet).
    pub fn close_stale(&self, reader: &StoreReader) {
        match run::close_stale(&self.store, reader) {
            Ok(0) => {}
            Ok(n) => tracing::info!(runs = n, "labs: closed unfinished bench runs"),
            Err(e) => tracing::warn!(error = %e, "labs: unfinished runs not closed"),
        }
    }

    fn progress_of(&self, run_id: &str) -> Option<BenchProgressView> {
        let a = self.active.lock().ok()?;
        let a = a.as_ref().filter(|a| a.run_id == run_id)?;
        a.progress.lock().ok().map(|p| p.clone())
    }

    /// Installed models the bench can run: catalog models that are ready, then imports.
    fn installed(&self) -> Vec<InstalledModel> {
        let mut ids: Vec<ModelId> = catalog::all()
            .map(|m| m.id)
            .filter(|id| matches!(self.registry.status(id), ModelStatus::Ready { .. }))
            .collect();
        if let Ok(rd) = std::fs::read_dir(self.registry.root().join("custom")) {
            let mut custom: Vec<ModelId> = rd
                .filter_map(|e| e.ok())
                .filter_map(|e| ModelId::new(e.file_name().to_string_lossy().into_owned()).ok())
                .filter(|id| matches!(self.registry.status(id), ModelStatus::Ready { .. }))
                .collect();
            custom.sort_by(|a, b| a.as_str().cmp(b.as_str()));
            ids.extend(custom);
        }
        ids.iter()
            .filter_map(|id| {
                self.registry
                    .resolve(id, &self.legacy_models)
                    .map_err(|e| tracing::warn!(model = %id, error = %e, "labs: model skipped"))
                    .ok()
            })
            .collect()
    }

    fn choices(&self, reader: &StoreReader) -> Result<BenchChoices, String> {
        let mut ids = vec!["pinned".to_owned()];
        for id in reader.bench_corpus_ids().map_err(|e| e.to_string())? {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let mut corpora = Vec::new();
        for id in ids {
            let members = reader.bench_corpus(&id).map_err(|e| e.to_string())?;
            let mut tags: Vec<String> = members.iter().flat_map(|m| m.tags.clone()).collect();
            tags.sort();
            tags.dedup();
            corpora.push(CorpusView {
                name: match id.as_str() {
                    "pinned" => "pinned takes (last 50)".into(),
                    "golden" => "golden".into(),
                    other => other.into(),
                },
                kind: run::corpus_kind(&id).into(),
                items: members.len() as u32,
                with_audio: members.iter().filter(|m| m.sealed).count() as u32,
                reviewed: members
                    .iter()
                    .filter(|m| m.reference_reviewed_at_ms.is_some())
                    .count() as u32,
                tags,
                id,
            });
        }
        let installed = self.installed();
        let clips: u32 = installed
            .iter()
            .map(|m| {
                let refs = run::reference_lines(m);
                m.manifest
                    .artifacts
                    .iter()
                    .filter(|a| a.role == "reference_audio")
                    .filter(|a| {
                        let f = a.path.rsplit('/').next().unwrap_or(&a.path);
                        refs.iter().any(|(r, _)| r == f)
                    })
                    .count() as u32
            })
            .sum();
        corpora.push(CorpusView {
            id: REFERENCE_CLIPS.into(),
            name: "fixture clips (models' reference audio)".into(),
            kind: "external".into(),
            items: clips,
            with_audio: clips,
            reviewed: 0,
            tags: vec!["fixture".into()],
        });
        let models = installed
            .iter()
            .map(|m| BenchModelView {
                id: m.id.clone(),
                display_name: m.manifest.display_name.clone(),
                backend: m.manifest.backend.clone(),
                adapter_id: m.manifest.adapter_id.clone(),
            })
            .collect();
        Ok(BenchChoices { corpora, models })
    }

    fn freeze(
        &self,
        reader: &StoreReader,
        corpus: &str,
        filter: &CorpusFilter,
        with_audio: bool,
    ) -> Result<run::Frozen, String> {
        if corpus == REFERENCE_CLIPS {
            run::reference_clips(&self.installed())
        } else {
            run::history_corpus(
                reader,
                &self.leases,
                &self.takes_dir,
                corpus,
                filter,
                with_audio,
            )
        }
    }

    fn start(self: &Arc<Self>, reader: &StoreReader, spec: BenchSpec) -> IpcResponse {
        let bad = |m: &str| IpcResponse::error(ErrorCode::InvalidArgument, m);
        if spec.candidates.is_empty() || spec.candidates.len() > MAX_CANDIDATES {
            return bad("choose 1–8 models");
        }
        if spec.passes == 0 || spec.passes > MAX_PASSES {
            return bad("passes must be 1–7");
        }
        if self.active.lock().map(|a| a.is_some()).unwrap_or(true) || self.bench.looping() {
            return IpcResponse::error(ErrorCode::Busy, "a bench is already running");
        }
        if !self.worker.exists() {
            return IpcResponse::error(
                ErrorCode::ModelUnavailable,
                format!("no bench worker at {}", self.worker.display()),
            );
        }
        let mut cands = Vec::new();
        for c in &spec.candidates {
            match self.registry.resolve(&c.model, &self.legacy_models) {
                Ok(m) => cands.push(RunCandidate {
                    candidate: run::candidate(&m),
                    cleanup: run::cleanup_spec(c.cleanup, c.lists),
                }),
                Err(e) => {
                    return IpcResponse::error(
                        ErrorCode::ModelUnavailable,
                        format!("{}: {e}", c.model),
                    );
                }
            }
        }
        let guard = match self.bench.labs_guard() {
            Ok(g) => g,
            Err(e) => return IpcResponse::error(ErrorCode::Io, e),
        };
        let mut frozen = match self.freeze(reader, &spec.corpus, &spec.filter, true) {
            Ok(f) => f,
            Err(e) => return IpcResponse::error(ErrorCode::Precondition, e),
        };
        let stamp = env_stamp(self.build_id);
        let stored = match run::admit(&self.store, &frozen, spec.timing, spec.passes, stamp) {
            Ok(s) => s,
            Err(e) => return IpcResponse::error(ErrorCode::Io, e),
        };
        let items = std::mem::take(&mut frozen.items);
        let total = (items.len() * cands.len()) as u32 * u32::from(stored.passes);
        let progress = Arc::new(Mutex::new(BenchProgressView {
            stage: BenchStage::Running,
            candidate: 0,
            candidates: cands.len() as u32,
            model: cands[0].candidate.model.model.to_string(),
            done: 0,
            total,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        if let Ok(mut a) = self.active.lock() {
            *a = Some(Active {
                run_id: stored.run_id.clone(),
                stop: stop.clone(),
                progress: progress.clone(),
            });
        }
        tracing::info!(
            run = %stored.run_id,
            corpus = %spec.corpus,
            items = items.len(),
            candidates = cands.len(),
            passes = stored.passes,
            "labs: bench started"
        );
        let host = self.clone();
        let opts = RunOptions {
            worker_exe: self.worker.clone(),
            worker_env: vec![("PARLIQ_WORKER_LOG".into(), "warn".into())],
            passes: stored.passes,
            timing_mode: spec.timing,
            engine_threads: None,
            prepare_timeout: Duration::from_secs(180),
            unit_timeout: Duration::from_secs(600),
            warmup: spec.timing == TimingMode::Interactive,
            cleanup: Default::default(),
            vocab: Vec::new(),
        };
        let run_id = stored.run_id.clone();
        let spawned = std::thread::Builder::new()
            .name("parliq-labs-run".into())
            .spawn(move || host.run(stored, opts, cands, items, guard, stop, progress));
        if let Err(e) = spawned {
            tracing::error!(error = %e, "labs: run thread failed to start");
            if let Ok(mut a) = self.active.lock() {
                *a = None;
            }
            return IpcResponse::error(ErrorCode::Io, e.to_string());
        }
        IpcResponse::BenchAccepted { run: run_id }
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        self: Arc<Self>,
        stored: run::StoredRun,
        opts: RunOptions,
        cands: Vec<RunCandidate>,
        items: Vec<BenchItem>,
        guard: BenchGuard,
        stop: Arc<AtomicBool>,
        progress: Arc<Mutex<BenchProgressView>>,
    ) {
        let run_id = stored.run_id.clone();
        let emit = |p: &BenchProgressView| {
            (self.publish)(IpcEvent::BenchProgress {
                status_revision: (self.status_revision)(),
                run: run_id.clone(),
                state: p.clone(),
            });
        };
        // The ticker: `paused · dictating` while the guard keeps admission closed.
        let ticking = Arc::new(AtomicBool::new(true));
        let ticker = {
            let (t, g, p, host, id) = (
                ticking.clone(),
                guard.clone(),
                progress.clone(),
                self.clone(),
                run_id.clone(),
            );
            std::thread::Builder::new()
                .name("parliq-labs-tick".into())
                .spawn(move || {
                    while t.load(Ordering::Acquire) {
                        std::thread::sleep(TICK);
                        let want = if g.admitted() {
                            BenchStage::Running
                        } else {
                            BenchStage::PausedForDictation
                        };
                        let changed = p.lock().ok().and_then(|mut p| {
                            (!p.stage.finished() && p.stage != want).then(|| {
                                p.stage = want;
                                p.clone()
                            })
                        });
                        if let Some(state) = changed {
                            tracing::info!(stage = ?state.stage, "labs: bench progress");
                            (host.publish)(IpcEvent::BenchProgress {
                                status_revision: (host.status_revision)(),
                                run: id.clone(),
                                state,
                            });
                        }
                    }
                })
                .ok()
        };
        let on_progress = |p: &BenchProgressView| {
            let state = match progress.lock() {
                Ok(mut cur) => {
                    let stage = if !p.stage.finished() && !guard.admitted() {
                        BenchStage::PausedForDictation
                    } else {
                        p.stage
                    };
                    *cur = BenchProgressView { stage, ..p.clone() };
                    cur.clone()
                }
                Err(_) => p.clone(),
            };
            emit(&state);
        };
        let result = run::run_attempts(
            &self.store,
            &stored,
            &opts,
            &cands,
            &items,
            AttemptControl {
                guard: Some(&guard),
                stop: Some(&stop),
                progress: Some(&on_progress),
            },
        );
        ticking.store(false, Ordering::Release);
        if let Some(t) = ticker {
            let _ = t.join();
        }
        match &result {
            Ok(reports) => tracing::info!(
                run = %run_id,
                statuses = ?reports.iter().map(|r| r.status.as_str()).collect::<Vec<_>>(),
                "labs: bench finished"
            ),
            Err(e) => {
                tracing::error!(run = %run_id, error = %e, "labs: bench failed");
                let state = progress.lock().ok().map(|mut p| {
                    p.stage = BenchStage::Failed;
                    p.clone()
                });
                if let Some(s) = state {
                    emit(&s);
                }
            }
        }
        if let Ok(mut a) = self.active.lock() {
            *a = None;
        }
    }

    fn control(&self, run_id: &str, action: BenchAction) -> IpcResponse {
        let Ok(active) = self.active.lock() else {
            return IpcResponse::error(ErrorCode::Io, "labs state poisoned");
        };
        let Some(a) = active.as_ref().filter(|a| a.run_id == run_id) else {
            return IpcResponse::error(ErrorCode::Precondition, "that run isn't running");
        };
        match action {
            BenchAction::Cancel => {
                a.stop.store(true, Ordering::Release);
                tracing::info!(run = %run_id, "labs: bench stop requested");
                IpcResponse::Ack {
                    entity: None,
                    revision: None,
                }
            }
            // 09 §1 rule 3: the bench pauses for dictation on its own; a user pause and
            // retry aren't built.
            BenchAction::Pause | BenchAction::Resume | BenchAction::RetryFailed => {
                IpcResponse::error(ErrorCode::Unsupported, "only stop is built")
            }
        }
    }

    fn runs(&self, reader: &StoreReader, page: &Page) -> IpcResponse {
        let before = page.cursor.as_deref().and_then(|c| {
            let (ms, id) = c.split_once(':')?;
            Some((ms.parse::<i64>().ok()?, id.to_owned()))
        });
        let limit = page.limit.clamp(1, MAX_PAGE);
        let rows = match reader.bench_runs(
            before.as_ref().map(|(ms, id)| (*ms, id.as_str())),
            u32::from(limit),
        ) {
            Ok(r) => r,
            Err(e) => return IpcResponse::error(ErrorCode::Io, e.to_string()),
        };
        let mut items = Vec::new();
        for r in &rows {
            match summary(reader, r) {
                Ok(s) => items.push(s),
                Err(e) => return IpcResponse::error(ErrorCode::Io, e),
            }
        }
        let next_cursor = (rows.len() == usize::from(limit))
            .then(|| {
                rows.last()
                    .map(|r| format!("{}:{}", r.created_at_ms, r.run_id))
            })
            .flatten();
        IpcResponse::BenchRuns(PageOf {
            items,
            next_cursor,
            commit_revision: 0,
        })
    }

    fn get_run(&self, reader: &StoreReader, run_id: &str) -> IpcResponse {
        let row = match reader.bench_run(run_id) {
            Ok(Some(r)) => r,
            Ok(None) => return IpcResponse::error(ErrorCode::Gone, "this run is gone"),
            Err(e) => return IpcResponse::error(ErrorCode::Io, e.to_string()),
        };
        let attempts = match reader.bench_attempts(run_id) {
            Ok(a) => a,
            Err(e) => return IpcResponse::error(ErrorCode::Io, e.to_string()),
        };
        let s = match summary(reader, &row) {
            Ok(s) => s,
            Err(e) => return IpcResponse::error(ErrorCode::Io, e),
        };
        let stamp: serde_json::Value =
            serde_json::from_str(&row.env_stamp_json).unwrap_or_default();
        let st = |k: &str| stamp[k].as_str().unwrap_or("").to_owned();
        let total_units = row.item_count * u32::from(row.passes_k);
        let views = attempts
            .into_iter()
            .map(|a| BenchAttemptView {
                scorecard: a
                    .scorecard_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str(j).ok())
                    .map(Box::new),
                error: a.error_tail.as_deref().map(excerpt),
                attempt_id: a.attempt_id,
                ordinal: a.candidate_ordinal,
                model_id: a.model_id,
                model_sha256: a.model_sha256,
                adapter_id: a.adapter_id,
                backend: a.backend,
                cleanup_style: a.cleanup_style,
                status: a.status,
                committed_units: a.committed_units,
                total_units,
            })
            .collect();
        IpcResponse::BenchRun {
            run: Box::new(BenchRunView {
                summary: s,
                snapshot_id: row.snapshot_id.clone(),
                snapshot_sha256: row.snapshot_sha256.clone(),
                host_label: st("label"),
                host_detail: format!(
                    "{} · {} · {} · git {}",
                    st("cpu"),
                    st("os"),
                    st("arch"),
                    st("git_rev")
                ),
                progress: self.progress_of(run_id),
            }),
            attempts: PageOf {
                items: views,
                next_cursor: None,
                commit_revision: 0,
            },
        }
    }

    fn results(&self, reader: &StoreReader, attempt: &str, page: &Page) -> IpcResponse {
        let after = page.cursor.as_deref().and_then(|c| {
            let (o, p) = c.split_once(':')?;
            Some((o.parse::<u32>().ok()?, p.parse::<u16>().ok()?))
        });
        let limit = page.limit.clamp(1, MAX_RESULTS_PAGE);
        let rows = match reader.bench_results(attempt, after, u32::from(limit)) {
            Ok(r) => r,
            Err(e) => return IpcResponse::error(ErrorCode::Io, e.to_string()),
        };
        // The references come from the run's frozen snapshot.
        let snapshot = reader
            .bench_attempts_run(attempt)
            .ok()
            .flatten()
            .and_then(|run| reader.bench_run(&run).ok().flatten())
            .map(|r| r.snapshot_id);
        let refs = snapshot
            .and_then(|s| reader.bench_snapshot_refs(&s).ok())
            .unwrap_or_default();
        let next_cursor = (rows.len() == usize::from(limit))
            .then(|| {
                rows.last()
                    .map(|r| format!("{}:{}", r.snapshot_ordinal, r.pass_index))
            })
            .flatten();
        let items = rows
            .into_iter()
            .map(|r| {
                let rf = refs.iter().find(|x| x.ordinal == r.snapshot_ordinal);
                BenchTakeResultView {
                    attempt_id: r.attempt_id,
                    ordinal: r.snapshot_ordinal,
                    pass: r.pass_index,
                    take: r.take,
                    external_asset_id: r.external_asset_id,
                    reference: excerpt(rf.map_or("", |x| x.reference_text.as_str())),
                    reviewed: rf.is_some_and(|x| x.reviewed),
                    raw_text: excerpt(&r.raw_text),
                    cleaned_text: excerpt(&r.cleaned_text),
                    wer: r.wer,
                    cwer: r.cwer,
                    ner_score: r.ner_score,
                    negation_errors: r.negation_errors,
                    number_errors: r.number_errors,
                    false_term_inserts: r.false_term_inserts,
                    held_back_patches: r.held_back_patches,
                    total_proposed_patches: r.total_proposed_patches,
                    sim_keyup_to_text_ms: r.sim_keyup_to_text_ms,
                    rtf: r.rtf,
                }
            })
            .collect();
        IpcResponse::BenchResults(PageOf {
            items,
            next_cursor,
            commit_revision: 0,
        })
    }

    fn export(&self, reader: &StoreReader, run_id: &str, format: ExportFormat) -> IpcResponse {
        let run = match StoredRun::load(reader, run_id) {
            Ok(Some(r)) => r,
            Ok(None) => return IpcResponse::error(ErrorCode::Gone, "this run is gone"),
            Err(e) => return IpcResponse::error(ErrorCode::Io, e),
        };
        if matches!(run.run.status.as_str(), "queued" | "running" | "paused") {
            return IpcResponse::error(ErrorCode::Precondition, "the run is still going");
        }
        let bytes = run.render(format).into_bytes();
        let lease = LeaseId::new();
        let (length, digest) = (bytes.len() as u64, export_digest(&bytes));
        if let Ok(mut ex) = self.exports.lock() {
            ex.retain(|(_, at, _)| at.elapsed() < EXPORT_TTL);
            while ex.len() >= MAX_EXPORTS {
                ex.remove(0);
            }
            ex.push((lease, Instant::now(), bytes));
        }
        tracing::info!(run = %run_id, ?format, bytes = length, "labs: export rendered");
        IpcResponse::ExportLease {
            lease,
            suggested_name: run.file_name(format),
            length,
            digest,
        }
    }

    fn read_export(&self, lease: LeaseId, offset: u64, limit: u32) -> IpcResponse {
        let Ok(mut ex) = self.exports.lock() else {
            return IpcResponse::error(ErrorCode::Io, "labs state poisoned");
        };
        let Some(i) = ex
            .iter()
            .position(|(l, at, _)| *l == lease && at.elapsed() < EXPORT_TTL)
        else {
            return IpcResponse::error(ErrorCode::LeaseRevoked, "export lease expired");
        };
        let bytes = &ex[i].2;
        let start = (offset as usize).min(bytes.len());
        let end = (start + limit.clamp(1, MAX_EXPORT_CHUNK) as usize).min(bytes.len());
        let chunk = encode_bytes(&bytes[start..end]);
        let next = (end < bytes.len()).then_some(end as u64);
        if next.is_none() {
            ex.remove(i);
        }
        IpcResponse::ExportChunk {
            offset: start as u64,
            bytes_base64: chunk,
            next_offset: next,
        }
    }

    fn cleanup_ab(&self, reader: &StoreReader, spec: &CleanupAbSpec) -> IpcResponse {
        let (items, title): (Vec<AbItem>, String) = match &spec.source {
            AbSource::Corpus { corpus, filter } => {
                let f = match self.freeze(reader, corpus, filter, false) {
                    Ok(f) => f,
                    Err(e) => return IpcResponse::error(ErrorCode::Precondition, e),
                };
                let items = f
                    .items
                    .into_iter()
                    .zip(f.raws)
                    .filter_map(|(item, raw)| Some(AbItem { item, raw: raw? }))
                    .collect();
                (items, format!("corpus {corpus}"))
            }
            AbSource::Attempt { attempt } => match attempt_items(reader, attempt) {
                Ok(x) => x,
                Err(e) => return IpcResponse::error(ErrorCode::Precondition, e),
            },
        };
        if items.is_empty() {
            return IpcResponse::error(
                ErrorCode::Precondition,
                "no frozen raw transcripts to compare",
            );
        }
        let label = |c: &parliq_ipc::bench::AbConfig| {
            let spec = run::cleanup_spec(c.style, c.lists);
            match c.lists {
                Some(l) => format!(
                    "{} lists={}",
                    spec.style.name(),
                    serde_json::to_value(l)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default()
                ),
                None => spec.style.name().to_owned(),
            }
        };
        let (la, lb) = (label(&spec.a), label(&spec.b));
        let (a, b) = (
            run::cleanup_spec(spec.a.style, spec.a.lists),
            run::cleanup_spec(spec.b.style, spec.b.lists),
        );
        let t0 = Instant::now();
        match cleanup_ab::compare(&items, (&la, &a), (&lb, &b), &[]) {
            Ok(report) => {
                tracing::info!(
                    takes = items.len(),
                    differing = report.diffs.len(),
                    ms = t0.elapsed().as_secs_f64() * 1e3,
                    "labs: cleanup a/b"
                );
                IpcResponse::CleanupAb(Box::new(cleanup_ab::view(&report, &title)))
            }
            Err(e) => IpcResponse::error(ErrorCode::Io, e),
        }
    }
}

/// A stored attempt's raw texts as frozen A/B inputs (no word timings: the store keeps the
/// raw text per unit, pass 0 only), scored against the snapshot's references.
fn attempt_items(reader: &StoreReader, attempt: &str) -> Result<(Vec<AbItem>, String), String> {
    let run_id = reader
        .bench_attempts_run(attempt)
        .map_err(|e| e.to_string())?
        .ok_or("that attempt is gone")?;
    let run = reader
        .bench_run(&run_id)
        .map_err(|e| e.to_string())?
        .ok_or("that run is gone")?;
    let refs = reader
        .bench_snapshot_refs(&run.snapshot_id)
        .map_err(|e| e.to_string())?;
    let model = reader
        .bench_attempts(&run_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|a| a.attempt_id == attempt)
        .map(|a| a.model_id)
        .unwrap_or_default();
    let rows = reader
        .bench_results(attempt, None, u32::MAX)
        .map_err(|e| e.to_string())?;
    let items = rows
        .into_iter()
        .filter(|r| r.pass_index == 0)
        .map(|r| {
            let rf = refs.iter().find(|x| x.ordinal == r.snapshot_ordinal);
            let id = match (&r.take, &r.external_asset_id) {
                (Some(t), _) => t.to_string(),
                (None, Some(e)) => e.clone(),
                (None, None) => r.snapshot_ordinal.to_string(),
            };
            let mut item =
                BenchItem::external(id, Vec::new(), rf.map(|x| x.reference_text.clone()));
            if let Some(t) = r.take {
                item.source = parliq_labs::bench::ItemSource::Take(t.to_string());
            }
            item.reference_reviewed = rf.is_some_and(|x| x.reviewed);
            AbItem {
                item,
                raw: parliq_core::Transcript {
                    text: r.raw_text,
                    words: Vec::new(),
                    language: None,
                    audio_end: parliq_core::SampleIndex(0),
                    fallback_reason: None,
                    stats: Default::default(),
                },
            }
        })
        .collect();
    Ok((items, format!("run {} · {model}", run.corpus_id)))
}

fn summary(
    reader: &StoreReader,
    r: &parliq_store::bench::RunRow,
) -> Result<BenchRunSummary, String> {
    let models = reader
        .bench_attempts(&r.run_id)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|a| a.model_id)
        .collect();
    Ok(BenchRunSummary {
        run_id: r.run_id.clone(),
        created_at_ms: r.created_at_ms,
        completed_at_ms: r.completed_at_ms,
        status: r.status.clone(),
        corpus_id: r.corpus_id.clone(),
        item_count: r.item_count,
        total_audio_sec: r.total_audio_sec,
        passes: r.passes_k,
        timing_mode: r.timing_mode.clone(),
        replay_mode: r.replay_mode.clone(),
        models,
    })
}

/// `env_stamp_json` in `xtask bench`'s `HostStamp` shape, so exports read both alike.
fn env_stamp(build_id: &str) -> String {
    let get = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    let cpu = if cfg!(target_os = "macos") {
        get("/usr/sbin/sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("model name"))
                    .map(|v| v.trim_start_matches([' ', '\t', ':']).to_owned())
            })
            .unwrap_or_default()
    };
    serde_json::json!({
        "label": get("hostname", &["-s"]),
        "os": get("uname", &["-sr"]),
        "arch": std::env::consts::ARCH,
        "cpu": cpu,
        "logical_cpus": std::thread::available_parallelism().map_or(0, |n| n.get()),
        "git_rev": build_id,
        "source": "agent",
    })
    .to_string()
}

/// Builds and installs the agent's Labs host: the profile's registry, History (a run-local
/// one in e2e runs), the
/// bundle's worker, `Topic::Bench` events through the IPC hub. Closes runs a previous agent
/// left unfinished.
pub fn start(
    store: &parliq_store::Store,
    bench: Arc<BenchHost>,
    hub: Arc<crate::ipc::Hub>,
    status: Arc<crate::ipc::StatusBoard>,
    history_dir: &std::path::Path,
    models_dir: &std::path::Path,
    build_id: &'static str,
) {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let host = Arc::new(LabsHost::new(
        store.handle(),
        store.leases(),
        history_dir.join("takes"),
        Registry::new(models_dir),
        parliq_store::models::legacy_s1_dirs(std::env::var_os("PARLIQ_MODELS"), &home),
        worker_path(),
        bench,
        Box::new(move |e| hub.publish(&[parliq_ipc::Topic::Bench], &e)),
        Box::new(move || status.snapshot().map_or(0, |s| s.status_revision)),
        build_id,
    ));
    match store.reader() {
        Ok(r) => host.close_stale(&r),
        Err(e) => tracing::warn!(error = %e, "labs: no reader"),
    }
    tracing::info!(worker = %host.worker.display(), "labs ready");
    install(host);
}

/// `Contents/Helpers/parliq-worker` beside `Contents/MacOS/parliq` in a bundle (08); the
/// sibling binary in an unbundled build.
fn worker_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(PathBuf::from).unwrap_or_default();
    let bundled = dir.parent().map(|c| c.join("Helpers/parliq-worker"));
    match bundled {
        Some(p) if p.exists() => p,
        _ => dir.join("parliq-worker"),
    }
}

/// Serves one Labs request (from `ipc::Session::handle`).
pub fn handle(req: IpcRequest, reader: &StoreReader) -> IpcResponse {
    let Some(host) = HOST.get() else {
        return IpcResponse::error(ErrorCode::Unsupported, "Labs isn't available in this agent");
    };
    match req {
        IpcRequest::ListBenchCorpora { .. } => match host.choices(reader) {
            Ok(c) => IpcResponse::Corpora(c),
            Err(e) => IpcResponse::error(ErrorCode::Io, e),
        },
        IpcRequest::ListBenchRuns { page } => host.runs(reader, &page),
        IpcRequest::StartBench { spec } => host.start(reader, spec),
        IpcRequest::GetBenchRun { run, .. } => host.get_run(reader, &run),
        IpcRequest::GetBenchResults { attempt, page } => host.results(reader, &attempt, &page),
        IpcRequest::ControlBench { run, action, .. } => host.control(&run, action),
        IpcRequest::ExportBench { run, format, .. } => host.export(reader, &run, format),
        IpcRequest::ReadExport {
            lease,
            offset,
            limit,
        } => host.read_export(lease, offset, limit),
        IpcRequest::RunCleanupAb { spec } => host.cleanup_ab(reader, &spec),
        _ => IpcResponse::error(ErrorCode::Unsupported, "not a Labs request"),
    }
}
