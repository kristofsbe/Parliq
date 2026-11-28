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
//! - A run left open by a stopped or crashed agent resumes at the next launch from its first
//!   unfinished unit ([`LabsHost::resume_unfinished`]); Quit parks a running one as `paused`
//!   for that ([`park_for_quit`]). A bench never delivers text, so nothing is ever pasted.
//! - The status item's menu shows a running bench as one line ([`menu_line`], 13 §3.4).
//! - Exports are rendered from the stored rows (`parliq_labs::export`) into a short-lived
//!   in-memory lease that the client reads in chunks and writes where the user chose (02b:
//!   no private paths in DTOs).
//!
//! Nothing here runs on the coordinator, the HAL thread or the release path.

use crate::bench::BenchHost;
use parliq_core::{LeaseId, ModelId};
use parliq_ipc::bench::{
    AbSource, BenchAction, BenchChoices, BenchModelView, BenchProgressView, BenchSpec, BenchStage,
    CleanupAbSpec, CorpusFilter, CorpusView, ExportFormat, MAX_EXPORT_CHUNK, MAX_RESULTS_PAGE,
    REFERENCE_CLIPS, encode_bytes, export_digest,
};
use parliq_ipc::worker::TimingMode;
use parliq_ipc::{ErrorCode, IpcEvent, IpcRequest, IpcResponse, MAX_PAGE, Page, PageOf};
use parliq_labs::admission::BenchGuard;
use parliq_labs::bench::{BenchItem, RunOptions};
use parliq_labs::cleanup_ab::{self, AbItem};
use parliq_labs::eta::{self, Eta};
use parliq_labs::export::StoredRun;
use parliq_labs::run::{self, AttemptControl, PlannedAttempt, RunCandidate};
use parliq_labs::views;
use parliq_store::models::{InstalledModel, ModelStatus, Registry, catalog};
use parliq_store::{AudioLeases, StoreHandle, StoreReader};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// What the run thread shares with the ticker and the host.
struct RunThread {
    guard: BenchGuard,
    stop: Arc<AtomicBool>,
    park: Arc<AtomicBool>,
    progress: Arc<Mutex<BenchProgressView>>,
    eta: Arc<Mutex<Eta>>,
}

/// After launch, how long the agent waits before resuming an unfinished run: launch work
/// settles first, and a press in that time still closes admission (09 §1 rule 3).
const RESUME_DELAY: Duration = Duration::from_secs(5);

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
    exports: Mutex<Vec<ExportEntry>>,
}

struct ExportEntry {
    lease: LeaseId,
    run_id: String,
    created: Instant,
    bytes: Vec<u8>,
}

struct Active {
    run_id: String,
    stop: Arc<AtomicBool>,
    /// Set with `stop` when the agent quits: the run is left `paused` for the next launch.
    park: Arc<AtomicBool>,
    progress: Arc<Mutex<BenchProgressView>>,
    /// Time left for the menu's status line (13 §3.4).
    eta: Arc<Mutex<Eta>>,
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

    /// Resumes the newest run an earlier agent left unfinished (stopped, quit or crashed)
    /// after [`RESUME_DELAY`], on a thread of its own; older unfinished runs are cancelled.
    /// Committed units stay; the run continues from its first unfinished unit under the
    /// same guard as any run. A bench never delivers text, so nothing is pasted.
    pub fn resume_unfinished(self: &Arc<Self>, reader: StoreReader) {
        let host = self.clone();
        let spawned = std::thread::Builder::new()
            .name("parliq-labs-resume".into())
            .spawn(move || {
                std::thread::sleep(RESUME_DELAY);
                if let Err(e) = host.resume_newest(&reader) {
                    tracing::warn!(error = %e, "labs: unfinished runs not resumed");
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "labs: resume thread failed to start");
        }
    }

    fn resume_newest(self: &Arc<Self>, reader: &StoreReader) -> Result<(), String> {
        let mut runs = Vec::new();
        for id in reader.bench_unfinished_runs().map_err(|e| e.to_string())? {
            if let Some(r) = reader.bench_run(&id).map_err(|e| e.to_string())? {
                runs.push(r);
            }
        }
        if runs.is_empty() {
            return Ok(());
        }
        // A run Studio started since launch is running, not stale: leave everything for
        // the next launch.
        if self.active.lock().map(|a| a.is_some()).unwrap_or(true) || self.bench.looping() {
            tracing::info!("labs: a bench is running; unfinished runs wait");
            return Ok(());
        }
        runs.sort_by_key(|r| std::cmp::Reverse((r.created_at_ms, r.run_id.clone())));
        for older in &runs[1..] {
            tracing::info!(run = %older.run_id, "labs: older unfinished run cancelled");
            run::finish_open(
                &self.store,
                reader,
                &older.run_id,
                "cancelled",
                "the agent stopped during this attempt; only the newest run resumes",
            )?;
        }
        let run_id = runs[0].run_id.clone();
        let plan = run::resume_plan(
            reader,
            &self.leases,
            &self.takes_dir,
            &self.installed(),
            &run_id,
        );
        let r = match plan {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(run = %run_id, error = %e, "labs: run can't be resumed");
                return run::finish_open(
                    &self.store,
                    reader,
                    &run_id,
                    "failed",
                    &format!("not resumed after the agent stopped: {e}"),
                );
            }
        };
        let guard = self.bench.labs_guard()?;
        let done = r.done();
        let total = r.items.len() as u32 * u32::from(r.run.passes) * r.plan.len() as u32;
        tracing::info!(run = %run_id, done, total, "labs: bench resumed");
        if let Err(e) = self.launch(r.run, r.timing, r.plan, r.items, guard, done) {
            // Taken in the meantime: the run stays open for the next launch.
            tracing::info!(run = %run_id, error = %e, "labs: resume deferred");
        }
        Ok(())
    }

    /// Quit (06): parks a running bench as `paused` so the next launch resumes it, waiting
    /// at most `bound` for the run thread to store that.
    pub fn park_for_quit(&self, bound: Duration) {
        let Some(flags) = self
            .active
            .lock()
            .ok()
            .and_then(|a| a.as_ref().map(|a| (a.park.clone(), a.stop.clone())))
        else {
            return;
        };
        flags.0.store(true, Ordering::Release);
        flags.1.store(true, Ordering::Release);
        let t0 = Instant::now();
        while t0.elapsed() < bound && self.active.lock().map(|a| a.is_some()).unwrap_or(false) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The menu's bench status line (13 §3.4), `None` without a running bench. Read on
    /// main when the menu opens: two short locks, no store access.
    pub fn menu_line(&self) -> Option<String> {
        let a = self.active.lock().ok()?;
        let a = a.as_ref()?;
        let p = a.progress.lock().ok()?.clone();
        let left = a
            .eta
            .lock()
            .ok()
            .and_then(|e| e.left(Instant::now(), p.done, p.total));
        eta::status_line(&p, left)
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
                sha256: Some(m.manifest.root_sha256),
                needs: crate::daily_engine::needs(
                    &m.manifest.adapter_id,
                    crate::daily_engine::DAILY_ADAPTERS,
                ),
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
        let plan = match run::queue(&self.store, &stored, &cands) {
            Ok(p) => p,
            Err(e) => return IpcResponse::error(ErrorCode::Io, e),
        };
        tracing::info!(
            run = %stored.run_id,
            corpus = %spec.corpus,
            items = items.len(),
            candidates = cands.len(),
            passes = stored.passes,
            "labs: bench started"
        );
        match self.launch(stored, spec.timing, plan, items, guard, 0) {
            Ok(run_id) => IpcResponse::BenchAccepted { run: run_id },
            Err(e) => IpcResponse::error(ErrorCode::Io, e),
        }
    }

    /// Takes the one bench slot and runs `plan` on the run thread; `done` units are
    /// already committed (a resumed run).
    fn launch(
        self: &Arc<Self>,
        stored: run::StoredRun,
        timing: TimingMode,
        plan: Vec<PlannedAttempt>,
        items: Vec<BenchItem>,
        guard: BenchGuard,
        done: u32,
    ) -> Result<String, String> {
        let total = (items.len() * plan.len()) as u32 * u32::from(stored.passes);
        let first = plan
            .iter()
            .position(|p| matches!(p.status.as_str(), "queued" | "running" | "paused"))
            .unwrap_or(0);
        let progress = Arc::new(Mutex::new(BenchProgressView {
            stage: BenchStage::Running,
            candidate: first as u32,
            candidates: plan.len() as u32,
            model: plan
                .get(first)
                .map(|p| p.cand.candidate.model.model.to_string())
                .unwrap_or_default(),
            done,
            total,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let park = Arc::new(AtomicBool::new(false));
        let eta = Arc::new(Mutex::new(Eta::start(Instant::now(), done)));
        {
            let mut a = self.active.lock().map_err(|_| "labs state poisoned")?;
            if a.is_some() || !self.bench.set_labs_running(true) {
                return Err("a bench is already running".into());
            }
            *a = Some(Active {
                run_id: stored.run_id.clone(),
                stop: stop.clone(),
                park: park.clone(),
                progress: progress.clone(),
                eta: eta.clone(),
            });
        }
        let host = self.clone();
        let opts = RunOptions {
            worker_exe: self.worker.clone(),
            worker_env: vec![("PARLIQ_WORKER_LOG".into(), "warn".into())],
            passes: stored.passes,
            timing_mode: timing,
            engine_threads: None,
            prepare_timeout: Duration::from_secs(180),
            unit_timeout: Duration::from_secs(600),
            warmup: timing == TimingMode::Interactive,
            cleanup: Default::default(),
            vocab: Vec::new(),
            repeat: false,
        };
        let run_id = stored.run_id.clone();
        let ctl = RunThread {
            guard,
            stop,
            park,
            progress,
            eta,
        };
        let spawned = std::thread::Builder::new()
            .name("parliq-labs-run".into())
            .spawn(move || host.run(stored, opts, plan, items, ctl));
        if let Err(e) = spawned {
            tracing::error!(error = %e, "labs: run thread failed to start");
            if let Ok(mut a) = self.active.lock() {
                *a = None;
            }
            self.bench.set_labs_running(false);
            return Err(e.to_string());
        }
        Ok(run_id)
    }

    fn run(
        self: Arc<Self>,
        stored: run::StoredRun,
        opts: RunOptions,
        plan: Vec<PlannedAttempt>,
        items: Vec<BenchItem>,
        ctl: RunThread,
    ) {
        let RunThread {
            guard,
            stop,
            park,
            progress,
            eta,
        } = ctl;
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
            let (t, g, p, host, id, eta) = (
                ticking.clone(),
                guard.clone(),
                progress.clone(),
                self.clone(),
                run_id.clone(),
                eta.clone(),
            );
            std::thread::Builder::new()
                .name("parliq-labs-tick".into())
                .spawn(move || {
                    while t.load(Ordering::Acquire) {
                        std::thread::sleep(TICK);
                        let want = if g.admitted() {
                            BenchStage::Running
                        } else {
                            if let Ok(mut e) = eta.lock() {
                                e.add_paused(TICK);
                            }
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
                    if stage != cur.stage {
                        tracing::info!(?stage, "labs: bench progress");
                    }
                    *cur = BenchProgressView { stage, ..p.clone() };
                    cur.clone()
                }
                Err(_) => p.clone(),
            };
            emit(&state);
        };
        let result = run::execute(
            &self.store,
            &stored,
            &opts,
            &plan,
            &items,
            AttemptControl {
                guard: Some(&guard),
                stop: Some(&stop),
                park: Some(&park),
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
        self.bench.set_labs_running(false);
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
        let limit = page.limit.clamp(1, MAX_PAGE);
        match views::runs(reader, page.cursor.as_deref(), u32::from(limit)) {
            Ok((items, next_cursor)) => IpcResponse::BenchRuns(PageOf {
                items,
                next_cursor,
                commit_revision: 0,
            }),
            Err(e) => IpcResponse::error(ErrorCode::Io, e),
        }
    }

    fn get_run(&self, reader: &StoreReader, run_id: &str) -> IpcResponse {
        match views::run(reader, run_id) {
            Ok(Some((mut run, attempts))) => {
                run.progress = self.progress_of(run_id);
                IpcResponse::BenchRun {
                    run: Box::new(run),
                    attempts: PageOf {
                        items: attempts,
                        next_cursor: None,
                        commit_revision: 0,
                    },
                }
            }
            Ok(None) => IpcResponse::error(ErrorCode::Gone, "this run is gone"),
            Err(e) => IpcResponse::error(ErrorCode::Io, e),
        }
    }

    fn results(&self, reader: &StoreReader, attempt: &str, page: &Page) -> IpcResponse {
        let limit = page.limit.clamp(1, MAX_RESULTS_PAGE);
        match views::results(reader, attempt, page.cursor.as_deref(), u32::from(limit)) {
            Ok((items, next_cursor)) => IpcResponse::BenchResults(PageOf {
                items,
                next_cursor,
                commit_revision: 0,
            }),
            Err(e) => IpcResponse::error(ErrorCode::Io, e),
        }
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
            ex.retain(|e| e.created.elapsed() < EXPORT_TTL);
            while ex.len() >= MAX_EXPORTS {
                ex.remove(0);
            }
            ex.push(ExportEntry {
                lease,
                run_id: run_id.to_owned(),
                created: Instant::now(),
                bytes,
            });
        }
        tracing::info!(run = %run_id, ?format, bytes = length, "labs: export rendered");
        IpcResponse::ExportLease {
            lease,
            suggested_name: run.file_name(format),
            length,
            digest,
        }
    }

    /// Drops any in-memory export lease whose source run was deleted (02b rule 5).
    pub fn revoke_stale_exports(&self, reader: &StoreReader) {
        if let Ok(mut ex) = self.exports.lock() {
            ex.retain(|e| {
                e.created.elapsed() < EXPORT_TTL
                    && matches!(reader.bench_run(&e.run_id), Ok(Some(_)))
            });
        }
    }

    fn read_export(
        &self,
        reader: &StoreReader,
        lease: LeaseId,
        offset: u64,
        limit: u32,
    ) -> IpcResponse {
        let Ok(mut ex) = self.exports.lock() else {
            return IpcResponse::error(ErrorCode::Io, "labs state poisoned");
        };
        let Some(i) = ex
            .iter()
            .position(|e| e.lease == lease && e.created.elapsed() < EXPORT_TTL)
        else {
            return IpcResponse::error(ErrorCode::LeaseRevoked, "export lease expired");
        };
        // 02b rule 5: if the source take (and therefore its bench run) was deleted or
        // expired, revoke the lease immediately and evict the cached bytes.
        if !matches!(reader.bench_run(&ex[i].run_id), Ok(Some(_))) {
            ex.remove(i);
            return IpcResponse::error(ErrorCode::LeaseRevoked, "export source was deleted");
        }
        let bytes = &ex[i].bytes;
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
            AbSource::Attempt { attempt } => match views::attempt_ab_items(reader, attempt) {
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
/// one in e2e runs), the bundle's worker, `Topic::Bench` events through the IPC hub.
/// Resumes the newest run a previous agent left unfinished.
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
        Ok(r) => host.resume_unfinished(r),
        Err(e) => tracing::warn!(error = %e, "labs: no reader"),
    }
    tracing::info!(worker = %host.worker.display(), "labs ready");
    install(host);
}

/// `Contents/Helpers/parliq-worker` beside `Contents/MacOS/parliq` in a bundle (08); the
/// sibling binary in an unbundled build.
pub fn worker_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    let dir = exe.parent().map(PathBuf::from).unwrap_or_default();
    let bundled = dir.parent().map(|c| c.join("Helpers/parliq-worker"));
    match bundled {
        Some(p) if p.exists() => p,
        _ => dir.join("parliq-worker"),
    }
}

/// Quit (06): parks a running Labs bench for the next launch, within `bound`.
pub fn park_for_quit(bound: Duration) {
    if let Some(h) = HOST.get() {
        h.park_for_quit(bound);
    }
}

/// The menu's bench status line (13 §3.4); `None` when no Labs run is going.
pub fn menu_line() -> Option<String> {
    HOST.get().and_then(|h| h.menu_line())
}

/// Drops in-memory export leases whose source run was deleted (02b rule 5).
pub fn revoke_stale_exports(reader: &StoreReader) {
    if let Some(h) = HOST.get() {
        h.revoke_stale_exports(reader);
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
        } => host.read_export(reader, lease, offset, limit),
        IpcRequest::RunCleanupAb { spec } => host.cleanup_ab(reader, &spec),
        _ => IpcResponse::error(ErrorCode::Unsupported, "not a Labs request"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_core::{AudioArtifactId, CaptureStart, DumpId, OnsetReport, StartCoverage, TakeId};
    use parliq_store::{NewTake, Store, StoreCmd, StoreOptions, TargetApp};

    // review 2026-11-28 C6b: deleting a source take drops its bench run and revokes any
    // in-memory Labs export lease for that run.
    #[test]
    fn export_lease_revoked_when_source_take_is_deleted() {
        let dir = std::env::temp_dir().join(format!(
            "parliq-labs-export-rev-{}",
            parliq_core::RequestId::new()
        ));
        let (store, _) = Store::open(&dir, StoreOptions::default()).unwrap();
        let h = store.handle();
        let take = TakeId::new();
        h.post_blocking(StoreCmd::TakeAccepted(Box::new(NewTake {
            take,
            dump: DumpId::new(),
            audio_artifact: AudioArtifactId::new(),
            accepted_at_ms: 1_000,
            key_down_host_ns: 1,
            settings_revision: None,
            rules_revision: None,
            resolved_settings: serde_json::json!({}),
            model: None,
            target: TargetApp::default(),
        })))
        .unwrap();
        h.post_blocking(StoreCmd::OnsetReported {
            take,
            onset: OnsetReport {
                start: CaptureStart::Warm,
                coverage: StartCoverage::Full,
                start_uncovered_us: 0,
                sample_ready_us: 0,
                ready_cue_us: Some(0),
                clip_suspected: None,
            },
        })
        .unwrap();
        h.flush_blocking().unwrap();

        h.bench_blocking(parliq_store::bench::BenchWrite::FreezeSnapshot {
            snapshot_id: "s1".into(),
            corpus_id: "pinned".into(),
            corpus_kind: "pinned",
            items: vec![parliq_store::bench::SnapshotItem {
                take: Some(take),
                external_asset_id: None,
                audio_sha256: "x".into(),
                audio_samples: 1,
                key_up_offset_ms: None,
                key_up_offset_kind: "none",
                reference_version_id: None,
                reference_text: "hello".into(),
                reference_reviewed_at_ms: None,
                expected_terms: Vec::new(),
                tags: Vec::new(),
            }],
        })
        .unwrap();
        h.bench_blocking(parliq_store::bench::BenchWrite::CreateRun(
            parliq_store::bench::NewRun {
                run_id: "r1".into(),
                snapshot_id: "s1".into(),
                replay_mode: "offline",
                timing_mode: "background",
                passes_k: 1,
                env_stamp_json: "{}".into(),
            },
        ))
        .unwrap();
        h.bench_blocking(parliq_store::bench::BenchWrite::FinishRun {
            run_id: "r1".into(),
            status: "completed",
        })
        .unwrap();

        let host = LabsHost::new(
            store.handle(),
            store.leases(),
            dir.join("takes"),
            Registry::new(&dir),
            vec![],
            PathBuf::new(),
            Arc::new(BenchHost::default()),
            Box::new(|_| {}),
            Box::new(|| 0),
            "test",
        );
        let reader = store.reader().unwrap();
        let lease = match host.export(&reader, "r1", ExportFormat::Markdown) {
            IpcResponse::ExportLease { lease, .. } => lease,
            other => panic!("expected ExportLease, got {other:?}"),
        };

        // Delete the source take → drops bench_runs 'r1'.
        h.post_blocking(StoreCmd::DeleteTake { take, at_ms: 2_000 })
            .unwrap();
        h.flush_blocking().unwrap();

        // Reading the lease must now fail with LeaseRevoked (never serve deleted take's text).
        assert!(matches!(
            host.read_export(&reader, lease, 0, 1024),
            IpcResponse::Error {
                code: ErrorCode::LeaseRevoked,
                ..
            }
        ));
        // And revoke_stale_exports clears any unpolled leases too.
        let _ = std::fs::remove_dir_all(&dir);
    }
}
