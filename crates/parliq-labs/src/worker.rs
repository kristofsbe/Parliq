//! `WorkerControl`: spawns and supervises one `parliq-worker` per candidate (09 §1) over
//! its stdin/stdout pipes, with the 02b handshake, credit-controlled sample streaming,
//! hashed result staging, cooperative pause, the freeze and the hard stop.
//!
//! The pipes are std's: every descriptor std creates is close-on-exec, so the child
//! inherits only its stdio. A pause that misses its grace freezes the child through a
//! [`ProcessSuspend`] the caller supplies (`SIGSTOP` on macOS), under the lock that guards
//! the reap, so the PID is always the unreaped child's; without one, or if the freeze
//! fails, the hard stop terminates the exact owned child and reaps it. Dropping a
//! `WorkerControl` kills and reaps a child that is still running (frozen or not).
//!
//! [`WorkerHandle`] is the shareable part (10 §3.1 #8): another thread pauses, resumes or
//! hard-stops the worker while the bench thread is blocked inside
//! [`WorkerControl::run_unit`]. The reader thread records each `Paused` acknowledgement in
//! shared state, so the pausing thread sees it without touching the bench thread's queue.

use parliq_core::{JobId, ReleaseFence, SampleIndex};
use parliq_ipc::frame::{self, FrameError};
use parliq_ipc::worker::{
    CodecError, MAX_SAMPLES_FRAMES, PROTOCOL_MAJOR, PROTOCOL_MINOR, ResultAssembler,
    VerifiedModelInput, WorkInput, WorkUnit, WorkerCmd, WorkerConfig, WorkerError, WorkerInit,
    WorkerReady, WorkerResp, WorkerResult, WorkerRole, encode_pcm,
};
use parliq_platform::ProcessSuspend;
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Bytes of worker stderr kept for `bench_attempts.error_tail` (09 §1 rule 5).
const STDERR_TAIL: usize = 4096;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// 09 §1 rule 3 / 02b: overlap-eligible bench input goes in units of at most 1.12 s, so
/// each backend call (one `push` per `Samples`) is at most one encoder chunk and the next
/// safe point is near when a press asks for a pause.
const OVERLAP_FRAMES: usize = 17_920;

#[derive(Debug, thiserror::Error)]
pub enum LabsError {
    #[error("spawning the worker: {0}")]
    Spawn(std::io::Error),
    #[error("worker handshake: {0}")]
    Handshake(String),
    #[error("worker protocol: {0}")]
    Protocol(String),
    #[error("worker failed ({code:?}): {detail}")]
    Worker { code: WorkerError, detail: String },
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    #[error("worker exited: {0}")]
    Closed(String),
    #[error("result: {0}")]
    Codec(#[from] CodecError),
    #[error("writing to the worker: {0}")]
    Frame(#[from] FrameError),
    #[error("{0}")]
    Input(String),
    /// The caller asked the bench to stop.
    #[error("bench stopped")]
    Stopped,
}

/// How a pause request ended (02b: cooperative within the grace, else frozen, else a
/// hard stop).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseOutcome {
    /// The worker acknowledged at a safe point, `after` the request.
    Paused {
        through: Option<SampleIndex>,
        after: Duration,
    },
    /// No acknowledgement within the grace: the child was suspended (`SIGSTOP`) `after`
    /// the request, mid-call, with its model and the unit's state intact. Thawing lets the
    /// call finish; the still-pending pause is then acknowledged at the next safe point.
    Frozen { after: Duration },
    /// No acknowledgement within the grace: the child was terminated and reaped `after`
    /// the request.
    HardStopped { after: Duration },
}

enum Event {
    Resp(WorkerResp),
    Closed(String),
}

pub struct WorkerControl {
    shared: Arc<Shared>,
    rx: Receiver<Event>,
    /// Replies read while waiting for something else.
    pending: VecDeque<WorkerResp>,
    ready: WorkerReady,
    stderr: Arc<Mutex<VecDeque<u8>>>,
}

/// What the bench thread and a [`WorkerHandle`] share: the child, its stdin, and the last
/// pause acknowledgement the reader thread saw.
struct Shared {
    pid: u32,
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    /// Lock order: `status`, then `freeze`. A signal is sent only while `status` is held
    /// and still `None` (the child is unreaped, so its PID can't be reused).
    status: Mutex<Option<ExitStatus>>,
    freeze: Mutex<Freeze>,
    acks: Mutex<Acks>,
    cv: Condvar,
}

/// Time the child spent suspended.
#[derive(Default)]
struct Freeze {
    since: Option<Instant>,
    /// Closed intervals so far.
    total: Duration,
}

impl Freeze {
    fn close(&mut self) {
        if let Some(t) = self.since.take() {
            self.total += t.elapsed();
        }
    }

    fn total_now(&self) -> Duration {
        self.total + self.since.map_or(Duration::ZERO, |t| t.elapsed())
    }
}

#[derive(Default)]
struct Acks {
    /// The highest generation acknowledged as `Paused`, with its safe point.
    paused: Option<(u64, Option<SampleIndex>)>,
    closed: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding these locks leaves only plain bookkeeping behind.
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Shared {
    fn send(&self, cmd: &WorkerCmd) -> Result<(), LabsError> {
        let mut stdin = lock(&self.stdin);
        let w = stdin
            .as_mut()
            .ok_or_else(|| LabsError::Closed("stdin already closed".into()))?;
        frame::write(w, cmd).map_err(|e| LabsError::Closed(e.to_string()))
    }

    fn reap_now(&self) -> Option<ExitStatus> {
        let mut status = lock(&self.status);
        if status.is_none() {
            // SIGKILL ends a stopped process too; no thaw needed first.
            *lock(&self.stdin) = None;
            *status = kill_and_reap(&mut lock(&self.child));
            lock(&self.freeze).close();
        }
        *status
    }

    /// Suspends the unreaped child. Already frozen is fine.
    fn freeze(&self, suspend: &dyn ProcessSuspend) -> std::io::Result<()> {
        let status = lock(&self.status);
        if status.is_some() {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        let mut f = lock(&self.freeze);
        if f.since.is_none() {
            suspend.suspend(self.pid)?;
            f.since = Some(Instant::now());
        }
        Ok(())
    }

    /// Continues a frozen child; returns how long this freeze lasted (`None` if it
    /// wasn't frozen). Idempotent: the guard and the bench thread may both call it.
    fn thaw(&self, suspend: &dyn ProcessSuspend) -> std::io::Result<Option<Duration>> {
        let status = lock(&self.status);
        let mut f = lock(&self.freeze);
        let Some(since) = f.since else {
            return Ok(None);
        };
        if status.is_none() {
            suspend.resume(self.pid)?;
        }
        f.close();
        Ok(Some(since.elapsed()))
    }

    fn pause(
        &self,
        job: JobId,
        generation: u64,
        grace: Duration,
        suspend: Option<&dyn ProcessSuspend>,
    ) -> Result<PauseOutcome, LabsError> {
        let t0 = Instant::now();
        self.send(&WorkerCmd::Pause { job, generation })?;
        let mut acks = lock(&self.acks);
        loop {
            if let Some((g, through)) = acks.paused
                && g >= generation
            {
                return Ok(PauseOutcome::Paused {
                    through,
                    after: t0.elapsed(),
                });
            }
            if acks.closed {
                return Err(LabsError::Closed("worker exited while pausing".into()));
            }
            let left = grace.saturating_sub(t0.elapsed());
            if left.is_zero() {
                break;
            }
            acks = self
                .cv
                .wait_timeout(acks, left)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        drop(acks);
        if let Some(s) = suspend {
            match self.freeze(s) {
                Ok(()) => {
                    let after = t0.elapsed();
                    // Acknowledged between the grace and the stop: it is parked at a safe
                    // point anyway, so thaw and report the cooperative pause it made.
                    let acked = lock(&self.acks).paused;
                    if let Some((g, through)) = acked
                        && g >= generation
                        && self.thaw(s).is_ok()
                    {
                        return Ok(PauseOutcome::Paused { through, after });
                    }
                    return Ok(PauseOutcome::Frozen { after });
                }
                Err(e) => tracing::warn!(error = %e, "freeze failed; hard stop"),
            }
        }
        self.reap_now();
        Ok(PauseOutcome::HardStopped {
            after: t0.elapsed(),
        })
    }
}

/// A `Clone + Send + Sync` handle on one worker for a thread other than the bench thread:
/// pause within a grace (falling back to a freeze or the hard stop), thaw, resume, or
/// hard-stop at once.
#[derive(Clone)]
pub struct WorkerHandle(Arc<Shared>);

impl WorkerHandle {
    pub fn pid(&self) -> u32 {
        self.0.pid
    }

    /// Requests a pause and waits up to `grace` for the safe-point acknowledgement;
    /// without one, terminates and reaps the worker (02b: 40 ms initial grace).
    pub fn pause(
        &self,
        job: JobId,
        generation: u64,
        grace: Duration,
    ) -> Result<PauseOutcome, LabsError> {
        self.0.pause(job, generation, grace, None)
    }

    /// [`pause`](Self::pause), but a missed grace freezes the worker through `suspend`
    /// ([`PauseOutcome::Frozen`]); the hard stop remains the fallback if the freeze fails.
    pub fn pause_or_freeze(
        &self,
        job: JobId,
        generation: u64,
        grace: Duration,
        suspend: &dyn ProcessSuspend,
    ) -> Result<PauseOutcome, LabsError> {
        self.0.pause(job, generation, grace, Some(suspend))
    }

    /// Suspends the worker now, without a pause request (one is already pending).
    pub fn freeze(&self, suspend: &dyn ProcessSuspend) -> std::io::Result<()> {
        self.0.freeze(suspend)
    }

    /// Continues a frozen worker; the length of the freeze it ended, if it was frozen.
    pub fn thaw(&self, suspend: &dyn ProcessSuspend) -> std::io::Result<Option<Duration>> {
        self.0.thaw(suspend)
    }

    /// When the current freeze began, if the worker is frozen now.
    pub fn frozen_since(&self) -> Option<Instant> {
        lock(&self.0.freeze).since
    }

    /// Total time frozen so far, the current freeze included: the bench subtracts the
    /// delta over a unit or a resource window (09 §1 rule 4).
    pub fn frozen_total(&self) -> Duration {
        lock(&self.0.freeze).total_now()
    }

    pub fn resume(&self, job: JobId, generation: u64) -> Result<(), LabsError> {
        self.0.send(&WorkerCmd::Resume { job, generation })
    }

    /// Terminates the owned child at once and reaps it.
    pub fn hard_stop(&self) {
        self.0.reap_now();
    }

    /// The child has exited (hard-stopped, crashed or shut down).
    pub fn is_gone(&self) -> bool {
        lock(&self.0.status).is_some() || lock(&self.0.acks).closed
    }
}

fn kill_and_reap(child: &mut Child) -> Option<ExitStatus> {
    let _ = child.kill();
    child.wait().ok()
}

impl WorkerControl {
    /// Spawns `exe` as a bench worker and completes the handshake.
    pub fn spawn(exe: &Path, env: &[(&str, &str)]) -> Result<Self, LabsError> {
        Self::spawn_with(exe, env, &|_| {})
    }

    /// [`spawn`](Self::spawn), letting the caller configure the command first (a freezing
    /// guard isolates the child, [`ProcessSuspend::isolate_child`]).
    pub fn spawn_with(
        exe: &Path,
        env: &[(&str, &str)],
        prepare: &dyn Fn(&mut Command),
    ) -> Result<Self, LabsError> {
        Self::spawn_role(exe, env, WorkerRole::Bench, prepare)
    }

    /// Spawns `exe` in `role` (the daily engine uses [`WorkerRole::Daily`], 04 §5.2) and
    /// completes the handshake.
    pub fn spawn_role(
        exe: &Path,
        env: &[(&str, &str)],
        role: WorkerRole,
        prepare: &dyn Fn(&mut Command),
    ) -> Result<Self, LabsError> {
        let mut cmd = Command::new(exe);
        prepare(&mut cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(LabsError::Spawn)?;
        let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            kill_and_reap(&mut child);
            return Err(LabsError::Handshake("stdio pipes missing".into()));
        };
        let tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL)));
        {
            let tail = tail.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 1024];
                while let Ok(n) = stderr.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut t = tail.lock().unwrap_or_else(|p| p.into_inner());
                    t.extend(&buf[..n]);
                    let over = t.len().saturating_sub(STDERR_TAIL);
                    t.drain(..over);
                }
            });
        }
        let nonce = JobId::new().to_string();
        if let Err(e) = frame::write(
            &mut stdin,
            &WorkerInit {
                protocol_major: PROTOCOL_MAJOR,
                protocol_minor: PROTOCOL_MINOR,
                nonce: nonce.clone(),
                role,
            },
        ) {
            kill_and_reap(&mut child);
            return Err(e.into());
        }
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            pid: child.id(),
            child: Mutex::new(child),
            stdin: Mutex::new(Some(stdin)),
            status: Mutex::new(None),
            freeze: Mutex::new(Freeze::default()),
            acks: Mutex::new(Acks::default()),
            cv: Condvar::new(),
        });
        let sh = shared.clone();
        std::thread::spawn(move || {
            match frame::read::<_, WorkerReady>(&mut stdout) {
                Ok(r) => {
                    let _ = ready_tx.send(Ok(r));
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            }
            loop {
                let ev = match frame::read::<_, WorkerResp>(&mut stdout) {
                    // Pause acknowledgements go to the shared state, not the queue: the
                    // thread that paused waits for them there.
                    Ok(WorkerResp::Paused {
                        generation,
                        through,
                        ..
                    }) => {
                        let mut a = lock(&sh.acks);
                        if a.paused.is_none_or(|(g, _)| generation >= g) {
                            a.paused = Some((generation, through));
                        }
                        sh.cv.notify_all();
                        continue;
                    }
                    Ok(r) => Event::Resp(r),
                    Err(FrameError::Eof) => Event::Closed("stdout closed".into()),
                    Err(e) => Event::Closed(format!("bad frame: {e}")),
                };
                let closed = matches!(ev, Event::Closed(_));
                if closed {
                    lock(&sh.acks).closed = true;
                    sh.cv.notify_all();
                }
                if tx.send(ev).is_err() || closed {
                    return;
                }
            }
        });
        let mut me = Self {
            shared,
            rx,
            pending: VecDeque::new(),
            ready: WorkerReady {
                protocol_major: 0,
                protocol_minor: 0,
                nonce: String::new(),
                capabilities: Vec::new(),
                pid: 0,
            },
            stderr: tail,
        };
        let ready = match ready_rx.recv_timeout(HANDSHAKE_TIMEOUT) {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                me.shared.reap_now();
                return Err(LabsError::Handshake(format!("{e}: {}", me.stderr_tail())));
            }
            Err(_) => return Err(LabsError::Handshake("no Ready within 10 s".into())),
        };
        if ready.nonce != nonce || ready.protocol_major != PROTOCOL_MAJOR {
            return Err(LabsError::Handshake("nonce or protocol mismatch".into()));
        }
        me.ready = ready;
        Ok(me)
    }

    pub fn pid(&self) -> u32 {
        self.shared.pid
    }

    /// A shareable handle for pausing or stopping this worker from another thread.
    pub fn handle(&self) -> WorkerHandle {
        WorkerHandle(self.shared.clone())
    }

    /// Adapter ids the worker build can load.
    pub fn capabilities(&self) -> &[String] {
        &self.ready.capabilities
    }

    /// The last ≤ 4 KiB of the worker's stderr.
    pub fn stderr_tail(&self) -> String {
        let t = self.stderr.lock().unwrap_or_else(|p| p.into_inner());
        String::from_utf8_lossy(&t.iter().copied().collect::<Vec<_>>()).into_owned()
    }

    pub fn send(&mut self, cmd: &WorkerCmd) -> Result<(), LabsError> {
        self.shared.send(cmd)
    }

    /// The next reply if one is already waiting (never blocks).
    pub fn try_recv(&mut self) -> Result<Option<WorkerResp>, LabsError> {
        if let Some(r) = self.pending.pop_front() {
            return Ok(Some(r));
        }
        match self.rx.try_recv() {
            Ok(Event::Resp(r)) => Ok(Some(r)),
            Ok(Event::Closed(why)) => Err(LabsError::Closed(format!(
                "{why}; stderr: {}",
                self.stderr_tail()
            ))),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(LabsError::Closed("reader gone".into())),
        }
    }

    /// The next reply, waiting at most `timeout`.
    pub fn recv(&mut self, timeout: Duration) -> Result<WorkerResp, LabsError> {
        if let Some(r) = self.pending.pop_front() {
            return Ok(r);
        }
        match self.rx.recv_timeout(timeout) {
            Ok(Event::Resp(r)) => Ok(r),
            Ok(Event::Closed(why)) => Err(LabsError::Closed(format!(
                "{why}; stderr: {}",
                self.stderr_tail()
            ))),
            Err(RecvTimeoutError::Timeout) => Err(LabsError::Timeout("a worker reply")),
            Err(RecvTimeoutError::Disconnected) => Err(LabsError::Closed("reader gone".into())),
        }
    }

    /// Loads the candidate; returns the worker-measured load (+ prewarm) time in µs and the
    /// backend runtime it reports.
    pub fn prepare(
        &mut self,
        job: JobId,
        model: VerifiedModelInput,
        config: WorkerConfig,
        timeout: Duration,
    ) -> Result<(u64, String), LabsError> {
        self.send(&WorkerCmd::Prepare { job, model, config })?;
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.recv(left)? {
                WorkerResp::Prepared {
                    load_us, runtime, ..
                } => return Ok((load_us, runtime)),
                WorkerResp::Failed { code, detail, .. } => {
                    return Err(LabsError::Worker { code, detail });
                }
                other => tracing::debug!(?other, "ignored while preparing"),
            }
        }
    }

    /// One `Samples` command for `pcm`, starting at take sample `start`.
    pub fn samples_cmd(unit: WorkUnit, start: u64, pcm: &[i16]) -> Result<WorkerCmd, LabsError> {
        Ok(WorkerCmd::Samples {
            unit,
            start: SampleIndex(start),
            frames: u32::try_from(pcm.len()).map_err(|e| LabsError::Input(e.to_string()))?,
            pcm_s16le_base64: encode_pcm(pcm)?,
        })
    }

    /// Streams one unit within the worker's credit, ends it at the clip end and returns
    /// the verified result (acknowledged with `ResultCommitted`).
    pub fn run_unit(
        &mut self,
        unit: WorkUnit,
        input: WorkInput,
        pcm: &[i16],
        timeout: Duration,
    ) -> Result<WorkerResult, LabsError> {
        self.run_unit_gated(unit, input, pcm, timeout, &mut |_| Ok(false))
    }

    /// [`run_unit`](Self::run_unit) with an admission gate (09 §1 rule 3): `gate` runs
    /// before every `Samples` frame and on every idle quarter second while waiting for the
    /// worker. It may block (dictation is active) and resume the worker; it returns true
    /// when it waited, which restarts the unit's `timeout`.
    pub fn run_unit_gated(
        &mut self,
        unit: WorkUnit,
        input: WorkInput,
        pcm: &[i16],
        timeout: Duration,
        gate: &mut dyn FnMut(&WorkerHandle) -> Result<bool, LabsError>,
    ) -> Result<WorkerResult, LabsError> {
        const TICK: Duration = Duration::from_millis(250);
        let handle = self.handle();
        if pcm.len() as u64 != input.audio_samples {
            return Err(LabsError::Input("PCM length differs from the input".into()));
        }
        self.send(&WorkerCmd::Start { unit, input })?;
        let mut deadline = Instant::now() + timeout;
        let (mut credit, mut sent, mut ended) = (0usize, 0usize, false);
        let mut staging: Option<ResultAssembler> = None;
        loop {
            while credit > 0 && sent < pcm.len() {
                if gate(&handle)? {
                    deadline = Instant::now() + timeout;
                }
                let n = credit
                    .min(MAX_SAMPLES_FRAMES as usize)
                    .min(OVERLAP_FRAMES)
                    .min(pcm.len() - sent);
                let cmd = Self::samples_cmd(unit, sent as u64, &pcm[sent..sent + n])?;
                self.send(&cmd)?;
                sent += n;
                credit -= n;
            }
            if sent == pcm.len() && !ended {
                let end = SampleIndex(sent as u64);
                self.send(&WorkerCmd::EndInput {
                    unit,
                    fence: ReleaseFence {
                        key_up_sample: end,
                        fence_sample: end,
                        key_up_host_ns: 0,
                        extended_for_speech: false,
                    },
                })?;
                ended = true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let reply = match self.recv(left.min(TICK)) {
                Err(LabsError::Timeout(_)) if !left.is_zero() => {
                    if gate(&handle)? {
                        deadline = Instant::now() + timeout;
                    }
                    continue;
                }
                r => r?,
            };
            match reply {
                WorkerResp::Credit { frames, .. } => credit += frames as usize,
                WorkerResp::Progress { .. } | WorkerResp::Paused { .. } => {}
                WorkerResp::ResultBegin { length, digest, .. } => {
                    staging = Some(ResultAssembler::begin(length, digest)?);
                }
                WorkerResp::ResultChunk { offset, utf8, .. } => staging
                    .as_mut()
                    .ok_or_else(|| LabsError::Protocol("chunk before ResultBegin".into()))?
                    .chunk(offset, &utf8)?,
                WorkerResp::ResultEnd { .. } => {
                    let result = staging
                        .take()
                        .ok_or_else(|| LabsError::Protocol("ResultEnd before begin".into()))?
                        .finish()?;
                    self.send(&WorkerCmd::ResultCommitted { unit })?;
                    return Ok(result);
                }
                WorkerResp::Failed { code, detail, .. } => {
                    return Err(LabsError::Worker { code, detail });
                }
                other => {
                    return Err(LabsError::Protocol(format!("unexpected {other:?}")));
                }
            }
        }
    }

    /// Requests a pause and waits up to `grace` for the safe-point acknowledgement;
    /// without one, hard-stops the worker (02b: 40 ms initial grace).
    pub fn pause(
        &mut self,
        job: JobId,
        generation: u64,
        grace: Duration,
    ) -> Result<PauseOutcome, LabsError> {
        self.shared.pause(job, generation, grace, None)
    }

    pub fn resume(&mut self, job: JobId, generation: u64) -> Result<(), LabsError> {
        self.send(&WorkerCmd::Resume { job, generation })
    }

    /// Terminates the owned child at once and reaps it. The caller retries from the last
    /// committed unit with a fresh worker.
    pub fn hard_stop(&mut self) {
        self.shared.reap_now();
    }

    /// The child's exit status, once reaped.
    pub fn exit_status(&self) -> Option<ExitStatus> {
        *lock(&self.shared.status)
    }

    /// Asks the worker to exit and reaps it, killing it after `grace`.
    /// A frozen worker can't read `Shutdown`, and has nothing to flush: it is killed.
    /// Lock order (`status` → `child` / `freeze`) matches `reap_now` and `freeze`/`thaw`
    /// so `try_wait` never reaps the PID while another thread can still signal it.
    pub fn shutdown(self, grace: Duration) -> Option<ExitStatus> {
        {
            let status = lock(&self.shared.status);
            if let Some(s) = *status {
                return Some(s);
            }
            if lock(&self.shared.freeze).since.is_some() {
                drop(status);
                return self.shared.reap_now();
            }
        }
        let _ = self.shared.send(&WorkerCmd::Shutdown);
        *lock(&self.shared.stdin) = None;
        let t0 = Instant::now();
        while t0.elapsed() < grace {
            {
                let mut status = lock(&self.shared.status);
                if let Some(s) = *status {
                    return Some(s);
                }
                if let Ok(Some(s)) = lock(&self.shared.child).try_wait() {
                    *status = Some(s);
                    lock(&self.shared.freeze).close();
                    return Some(s);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.shared.reap_now()
    }
}

impl Drop for WorkerControl {
    fn drop(&mut self) {
        self.shared.reap_now();
    }
}
