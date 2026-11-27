//! What Studio's onboarding and Settings ask the agent for, beyond settings and History
//! (13 §2.10, §3.3.4, §3.3.6; 02b `PermissionAction`, `ListInputDevices`, `ListModels`,
//! `ModelAction`): live permission state and user-initiated requests, the inputs the
//! agent can open, and the model catalogue with pinned downloads.
//!
//! Nothing here runs on the coordinator, the HAL thread or the release path: requests are
//! served on IPC connection threads, downloads and verifications on their own thread, and
//! every OS query is a cheap preflight (08 · Permissions), probed at most about once a
//! second however often Studio asks.

use parliq_core::{LeaseId, ModelId};
use parliq_ipc::{
    CapabilityView, ErrorCode, GrantState, InputDeviceView, IpcEvent, ModelAction,
    ModelAvailability, ModelKey, ModelProgressView, ModelStage, ModelView, PermissionAction,
    PermissionCapability, PermissionSnapshot, Topic,
};
use parliq_platform::{Capability, Grant, Permissions};
use parliq_store::models::{self, ModelStatus, Registry};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A request this module refused: the IPC error code and message.
pub type Refusal = (ErrorCode, String);

/// Publishes a status-revisioned event to subscribers of `topic` (the IPC status board).
pub trait Notify: Send + Sync {
    fn notify(&self, topic: Topic, make: &dyn Fn(u64) -> IpcEvent);
}

pub type DeviceLister = Box<dyn Fn() -> Result<Vec<InputDeviceView>, String> + Send + Sync>;

/// The setup services the IPC context serves; each is optional (tests and ports run
/// without the platform ones).
#[derive(Default)]
pub struct SetupIpc {
    pub permissions: Option<Arc<PermissionBoard>>,
    pub devices: Option<DeviceLister>,
    pub models: Option<Arc<ModelHost>>,
    pub mic: Option<Arc<MicTest>>,
    /// The app the user was in before Studio: `(bundle id, display name)`.
    pub app_behind: Option<AppBehind>,
}

pub type AppBehind = Box<dyn Fn() -> Option<(String, String)> + Send + Sync>;

impl SetupIpc {
    /// Starts publishing changes through `notify` (the status board exists after these).
    pub fn connect(&self, notify: Arc<dyn Notify>) {
        if let Some(p) = &self.permissions {
            let _ = p.notify.set(notify.clone());
        }
        if let Some(m) = &self.models {
            let _ = m.notify.set(notify.clone());
        }
        if let Some(m) = &self.mic {
            let _ = m.notify.set(notify);
        }
    }
}

// ---------------------------------------------------------------- mic meter

/// Settings › Microphone's live meter (13 §3.3.4, 02b `StartMicTest`). Leases belong to
/// Studio connections; the capture owner meters while any is held and publishes levels
/// here from its ingress thread. With no lease (Studio closed, or the pane not shown)
/// nothing runs: no thread, no timer, no capture command.
#[derive(Default)]
pub struct MicTest {
    /// Turns the capture owner's meter on or off (`CaptureCmd::Meter`).
    switch: OnceLock<Box<dyn Fn(bool) + Send + Sync>>,
    leases: Mutex<Vec<LeaseId>>,
    notify: OnceLock<Arc<dyn Notify>>,
    /// Levels published since the meter last started (the log line at stop).
    reports: AtomicU64,
}

impl MicTest {
    pub fn set_switch(&self, f: Box<dyn Fn(bool) + Send + Sync>) {
        let _ = self.switch.set(f);
    }

    pub fn start(&self) -> LeaseId {
        let lease = LeaseId::new();
        let first = self.leases.lock().is_ok_and(|mut l| {
            l.push(lease);
            l.len() == 1
        });
        if first {
            self.reports.store(0, Ordering::Relaxed);
            if let Some(f) = self.switch.get() {
                f(true);
            }
            tracing::info!("mic test started");
        }
        lease
    }

    /// False when the lease wasn't held (already stopped, or another connection's).
    pub fn stop(&self, lease: LeaseId) -> bool {
        let Ok(mut l) = self.leases.lock() else {
            return false;
        };
        let Some(i) = l.iter().position(|x| *x == lease) else {
            return false;
        };
        l.swap_remove(i);
        let last = l.is_empty();
        drop(l);
        if last {
            if let Some(f) = self.switch.get() {
                f(false);
            }
            tracing::info!(
                reports = self.reports.load(Ordering::Relaxed),
                "mic test stopped"
            );
        }
        true
    }

    /// From the capture owner (ingress thread): hand off and return.
    pub fn level(&self, peak: u16, rms: u16) {
        let leases = self.leases.lock().map(|l| l.clone()).unwrap_or_default();
        let Some(n) = self.notify.get() else { return };
        self.reports.fetch_add(1, Ordering::Relaxed);
        for lease in leases {
            n.notify(Topic::Status, &|_| IpcEvent::MicMeter { lease, peak, rms });
        }
    }
}

// ---------------------------------------------------------------- permissions

/// The onboarding poll is 1 Hz (13 §3.3.6); a probe younger than this is reused.
const PROBE_EVERY: Duration = Duration::from_millis(900);
/// A failed tap start after Input Monitoring is granted is retried at most this often.
const TAP_RETRY_EVERY: Duration = Duration::from_secs(5);

fn platform(c: PermissionCapability) -> Capability {
    match c {
        PermissionCapability::Microphone => Capability::Microphone,
        PermissionCapability::Ax => Capability::Accessibility,
        PermissionCapability::Listen => Capability::ListenEvents,
        PermissionCapability::ActiveTap => Capability::ActiveTap,
        PermissionCapability::Post => Capability::PostEvents,
    }
}

#[derive(Default)]
struct BoardState {
    last: Option<(Instant, PermissionSnapshot)>,
    /// Capabilities this agent instance has asked for (after a user action).
    asked: HashSet<PermissionCapability>,
    /// Dev harness: reported `NotAsked` until requested (the `onboarding` e2e seam).
    fake_unasked: HashSet<PermissionCapability>,
    tap_retry_at: Option<Instant>,
}

/// The five capabilities, probed separately (13 §2.10 "five independent statuses").
pub struct PermissionBoard {
    os: Box<dyn Permissions>,
    /// The agent's session tap is running (the active-tap functional probe).
    tap_running: Box<dyn Fn() -> bool + Send + Sync>,
    /// Starts the tap now; called off the probing thread once listen access appears.
    retry_tap: Arc<dyn Fn() + Send + Sync>,
    state: Mutex<BoardState>,
    notify: OnceLock<Arc<dyn Notify>>,
}

impl PermissionBoard {
    pub fn new(
        os: Box<dyn Permissions>,
        tap_running: Box<dyn Fn() -> bool + Send + Sync>,
        retry_tap: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            os,
            tap_running,
            retry_tap,
            state: Mutex::default(),
            notify: OnceLock::new(),
        }
    }

    /// Dev-harness seam: report these as never asked until Studio requests them, so the
    /// e2e can walk onboarding on a machine where every grant is given.
    #[cfg(any(test, feature = "dev-harness"))]
    pub fn fake_unasked(&self, caps: &[PermissionCapability]) {
        if let Ok(mut st) = self.state.lock() {
            st.fake_unasked.extend(caps.iter().copied());
        }
    }

    /// The current snapshot, re-probed when the last one is older than [`PROBE_EVERY`]
    /// (or `fresh`). A change is published as `PermissionChanged`.
    pub fn snapshot(&self, fresh: bool) -> PermissionSnapshot {
        let Ok(mut st) = self.state.lock() else {
            return PermissionSnapshot::default();
        };
        if !fresh
            && let Some((at, snap)) = &st.last
            && at.elapsed() < PROBE_EVERY
        {
            return snap.clone();
        }
        let snap = self.probe(&mut st);
        let changed = st.last.as_ref().is_none_or(|(_, prev)| !same(prev, &snap));
        st.last = Some((Instant::now(), snap.clone()));
        drop(st);
        if changed {
            tracing::info!(
                ok = ?snap.items.iter().filter(|v| v.ok()).map(|v| v.capability).collect::<Vec<_>>(),
                "permissions changed"
            );
            if let Some(n) = self.notify.get() {
                n.notify(Topic::Permissions, &|status_revision| {
                    IpcEvent::PermissionChanged {
                        status_revision,
                        snapshot: snap.clone(),
                    }
                });
            }
        }
        snap
    }

    /// Microphone, Accessibility and Input Monitoring all pass (the checklist's three
    /// grants, 13 §2.10). Probes now.
    pub fn grants_ok(&self) -> bool {
        let s = self.snapshot(true);
        [
            PermissionCapability::Microphone,
            PermissionCapability::Ax,
            PermissionCapability::Listen,
        ]
        .iter()
        .all(|c| s.get(*c).is_some_and(CapabilityView::ok))
    }

    /// 02b `PermissionAction`; answers the fresh snapshot.
    pub fn act(
        &self,
        cap: PermissionCapability,
        action: PermissionAction,
    ) -> Result<PermissionSnapshot, Refusal> {
        match action {
            PermissionAction::Probe => Ok(self.snapshot(false)),
            PermissionAction::Request => {
                if let Ok(mut st) = self.state.lock() {
                    st.fake_unasked.remove(&cap);
                    st.asked.insert(cap);
                }
                tracing::info!(?cap, "permission request from Studio");
                if cap == PermissionCapability::ActiveTap {
                    (self.retry_tap)();
                } else {
                    self.os.request(platform(cap));
                }
                Ok(self.snapshot(true))
            }
            PermissionAction::OpenSettings => {
                self.os
                    .open_settings(platform(cap))
                    .map_err(|e| (ErrorCode::Io, e))?;
                Ok(self.snapshot(true))
            }
            PermissionAction::Repair => Err((
                ErrorCode::Unsupported,
                "stale-grant repair isn't built yet; reset the grant in System Settings".into(),
            )),
        }
    }

    fn probe(&self, st: &mut BoardState) -> PermissionSnapshot {
        let now_ms = parliq_store::now_ms();
        let os_grant = |c: PermissionCapability| -> GrantState {
            match self.os.status(platform(c)) {
                Grant::Granted => GrantState::Granted,
                Grant::Denied => GrantState::Denied,
                Grant::Restricted => GrantState::Restricted,
                Grant::Unknown => GrantState::Unknown,
                // The mic prompt is still up after a request; the others can't say, and
                // after we asked the user has to go to System Settings.
                Grant::NotDetermined
                    if st.asked.contains(&c) && c != PermissionCapability::Microphone =>
                {
                    GrantState::Denied
                }
                Grant::NotDetermined => GrantState::NotAsked,
            }
        };
        let tap = (self.tap_running)();
        let mut items = Vec::with_capacity(5);
        for c in PermissionCapability::ALL {
            // The tap's state follows listen access while that is faked.
            let fake = st.fake_unasked.contains(&c)
                || (c == PermissionCapability::ActiveTap
                    && st.fake_unasked.contains(&PermissionCapability::Listen));
            let (grant, working, reason) = if fake {
                (
                    GrantState::NotAsked,
                    None,
                    Some("harness: reported not asked".into()),
                )
            } else if c == PermissionCapability::ActiveTap {
                let listen = os_grant(PermissionCapability::Listen);
                if tap {
                    (GrantState::Granted, Some(true), None)
                } else if listen == GrantState::Granted {
                    (
                        GrantState::Denied,
                        Some(false),
                        Some("the talk-key tap isn't running".into()),
                    )
                } else {
                    (listen, Some(false), Some("needs input monitoring".into()))
                }
            } else {
                (os_grant(c), None, None)
            };
            items.push(CapabilityView {
                capability: c,
                grant,
                working,
                probed_at_ms: Some(now_ms),
                reason,
                possibly_stale: false,
            });
        }
        // Input Monitoring was granted after launch: start the tap now (13 §2.10 step 3),
        // off this thread, at most every few seconds.
        let listen_ok = !st.fake_unasked.contains(&PermissionCapability::Listen)
            && self.os.status(Capability::ListenEvents) == Grant::Granted;
        if listen_ok
            && !tap
            && st
                .tap_retry_at
                .is_none_or(|t| t.elapsed() >= TAP_RETRY_EVERY)
        {
            st.tap_retry_at = Some(Instant::now());
            let retry = self.retry_tap.clone();
            let _ = std::thread::Builder::new()
                .name("parliq-tap-retry".into())
                .spawn(move || retry());
        }
        PermissionSnapshot { items }
    }
}

/// Equal apart from probe times.
fn same(a: &PermissionSnapshot, b: &PermissionSnapshot) -> bool {
    let strip = |s: &PermissionSnapshot| {
        s.items
            .iter()
            .map(|v| (v.capability, v.grant, v.working, v.reason.clone()))
            .collect::<Vec<_>>()
    };
    strip(a) == strip(b)
}

// ---------------------------------------------------------------- models

/// Progress events at most this often while a download runs.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

struct Job {
    id: ModelId,
    state: ModelProgressView,
    /// Set by `Pause`: the download stops at its next chunk and keeps its prefix.
    stop: Arc<AtomicBool>,
}

/// What a [`ModelHost::act`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum ModelDone {
    /// A download, resume or verification started; progress follows as events.
    Started,
    /// The running download will stop at its next chunk (then `ModelStage::Paused`).
    Pausing,
    /// The files are gone; this many bytes were freed.
    Deleted { freed_bytes: u64 },
}

/// Says why a model may not be deleted now (a Labs bench using it), or `None`.
pub type InUse = Box<dyn Fn(&ModelId) -> Option<String> + Send + Sync>;

/// The model catalogue and the one download or verification at a time (04 §6.3).
pub struct ModelHost {
    registry: Registry,
    daily: ModelId,
    /// The adapter the agent's daily engine implements (others are Labs-only).
    agent_adapter: &'static str,
    /// Verified copies to clone from before downloading (the S1 fetch).
    seeds: Vec<PathBuf>,
    job: Arc<Mutex<Option<Job>>>,
    revision: Arc<AtomicU64>,
    notify: OnceLock<Arc<dyn Notify>>,
    in_use: Option<InUse>,
}

impl ModelHost {
    pub fn new(
        registry: Registry,
        daily: ModelId,
        agent_adapter: &'static str,
        seeds: Vec<PathBuf>,
    ) -> Self {
        Self {
            registry,
            daily,
            agent_adapter,
            seeds,
            job: Arc::default(),
            revision: Arc::new(AtomicU64::new(1)),
            notify: OnceLock::new(),
            in_use: None,
        }
    }

    /// Refuses deletes while `in_use` names a reason (a running Labs bench).
    pub fn with_in_use(mut self, in_use: InUse) -> Self {
        self.in_use = Some(in_use);
        self
    }

    /// The daily model is installed (no hashing).
    pub fn daily_ready(&self) -> bool {
        matches!(self.registry.status(&self.daily), ModelStatus::Ready { .. })
    }

    pub fn list(&self) -> Vec<ModelView> {
        let busy = self
            .job
            .lock()
            .ok()
            .and_then(|j| j.as_ref().map(|j| j.id.clone()));
        let revision = self.revision.load(Ordering::Acquire);
        models::catalog::all()
            .map(|m| {
                let availability = if busy.as_ref() == Some(&m.id) {
                    ModelAvailability::Busy
                } else {
                    match self.registry.status(&m.id) {
                        ModelStatus::Ready { receipt_current } => {
                            ModelAvailability::Ready { receipt_current }
                        }
                        ModelStatus::Outdated => ModelAvailability::Outdated,
                        ModelStatus::Partial {
                            present_bytes,
                            total_bytes,
                        } => ModelAvailability::Partial {
                            present_bytes,
                            total_bytes,
                        },
                        ModelStatus::Missing => ModelAvailability::Missing,
                    }
                };
                let languages = m.capabilities["languages"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|l| l.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                ModelView {
                    model: ModelKey {
                        id: m.id.clone(),
                        sha256: m.root_sha256,
                    },
                    display_name: m.display_name.clone(),
                    revision,
                    runtime: m.backend.clone(),
                    languages,
                    bytes: m.total_bytes(),
                    availability,
                    daily: m.id == self.daily,
                    runnable: m.adapter_id == self.agent_adapter,
                }
            })
            .collect()
    }

    /// 02b `ModelAction` (13 §2.11): starts a download, resume or verification on its own
    /// thread, pauses the running download, or deletes a model that isn't in use.
    pub fn act(
        &self,
        model: &ModelKey,
        expected: u64,
        action: ModelAction,
    ) -> Result<ModelDone, Refusal> {
        let manifest = models::catalog::get(&model.id)
            .filter(|m| m.root_sha256 == model.sha256)
            .ok_or_else(|| {
                (
                    ErrorCode::Missing,
                    format!("{} isn't in this build's catalogue", model.id),
                )
            })?;
        // Pause acts on the running job, whatever list revision the client saw.
        if action == ModelAction::Pause {
            return self.pause(&model.id);
        }
        let current = self.revision.load(Ordering::Acquire);
        if expected != current {
            return Err((
                ErrorCode::Conflict,
                format!("model list revision {current} is current"),
            ));
        }
        if action == ModelAction::Delete {
            return self.delete(&model.id);
        }
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut job = self
                .job
                .lock()
                .map_err(|_| (ErrorCode::Io, "poisoned".into()))?;
            if let Some(j) = job.as_ref() {
                return Err((ErrorCode::Busy, format!("{} is already in progress", j.id)));
            }
            *job = Some(Job {
                id: model.id.clone(),
                state: progress(ModelStage::Queued, None, Some(manifest.total_bytes())),
                stop: stop.clone(),
            });
        }
        self.bump();
        let ctx = JobCtx {
            registry: self.registry.clone(),
            seeds: self.seeds.clone(),
            job: self.job.clone(),
            revision: self.revision.clone(),
            notify: self.notify.get().cloned(),
            key: model.clone(),
            stop,
        };
        let total = manifest.total_bytes();
        let spawned = std::thread::Builder::new()
            .name("parliq-model-job".into())
            .spawn(move || ctx.run(action, total));
        if let Err(e) = spawned {
            if let Ok(mut j) = self.job.lock() {
                *j = None;
            }
            return Err((ErrorCode::Io, e.to_string()));
        }
        tracing::info!(model = %model.id, ?action, "model job started");
        Ok(ModelDone::Started)
    }

    fn pause(&self, id: &ModelId) -> Result<ModelDone, Refusal> {
        let job = self
            .job
            .lock()
            .map_err(|_| (ErrorCode::Io, "poisoned".into()))?;
        match job.as_ref() {
            Some(j)
                if &j.id == id
                    && matches!(j.state.stage, ModelStage::Queued | ModelStage::Downloading) =>
            {
                j.stop.store(true, Ordering::Release);
                tracing::info!(model = %id, "model download pausing");
                Ok(ModelDone::Pausing)
            }
            _ => Err((ErrorCode::Precondition, format!("{id} isn't downloading"))),
        }
    }

    /// Never the daily model (the engine runs it), never one a job or a bench is using.
    fn delete(&self, id: &ModelId) -> Result<ModelDone, Refusal> {
        if id == &self.daily {
            return Err((
                ErrorCode::Precondition,
                format!("{id} is the model in use; it can't be deleted"),
            ));
        }
        if let Some(why) = self.in_use.as_ref().and_then(|f| f(id)) {
            return Err((ErrorCode::Busy, why));
        }
        let job = self
            .job
            .lock()
            .map_err(|_| (ErrorCode::Io, "poisoned".into()))?;
        if job.as_ref().is_some_and(|j| &j.id == id) {
            return Err((
                ErrorCode::Busy,
                format!("{id} is downloading; pause it first"),
            ));
        }
        // Holding the job lock: no download of it can start while the files go.
        let freed = self.registry.remove(id).map_err(|e| match e {
            models::ModelError::NotInstalled(_) => (ErrorCode::Missing, e.to_string()),
            models::ModelError::Busy(_) => (ErrorCode::Busy, e.to_string()),
            _ => (ErrorCode::Io, e.to_string()),
        })?;
        drop(job);
        self.bump();
        tracing::info!(model = %id, freed, "model deleted from Settings");
        Ok(ModelDone::Deleted { freed_bytes: freed })
    }

    fn bump(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
    }
}

fn progress(stage: ModelStage, done: Option<u64>, total: Option<u64>) -> ModelProgressView {
    ModelProgressView {
        stage,
        completed_bytes: done,
        total_bytes: total,
        bytes_per_second: None,
        error: None,
    }
}

/// What a model job thread owns.
struct JobCtx {
    registry: Registry,
    seeds: Vec<PathBuf>,
    job: Arc<Mutex<Option<Job>>>,
    revision: Arc<AtomicU64>,
    notify: Option<Arc<dyn Notify>>,
    key: ModelKey,
    stop: Arc<AtomicBool>,
}

impl JobCtx {
    fn publish(&self, state: &ModelProgressView) {
        if let Ok(mut j) = self.job.lock()
            && let Some(j) = j.as_mut()
        {
            j.state = state.clone();
        }
        if let Some(n) = &self.notify {
            n.notify(Topic::Models, &|status_revision| IpcEvent::ModelProgress {
                status_revision,
                model: self.key.clone(),
                state: state.clone(),
            });
        }
    }

    fn run(self, action: ModelAction, total: u64) {
        let id = self.key.id.clone();
        let result = match action {
            ModelAction::Verify => {
                self.publish(&progress(ModelStage::Verifying, None, Some(total)));
                self.registry.verify(&id).map(|_| ())
            }
            _ => self.download(total),
        };
        // The list shows the new registry state from here on.
        if let Ok(mut j) = self.job.lock() {
            *j = None;
        }
        self.revision.fetch_add(1, Ordering::AcqRel);
        let end = match result {
            Ok(()) => {
                tracing::info!(model = %id, "model ready");
                progress(ModelStage::Ready, Some(total), Some(total))
            }
            Err(models::ModelError::Paused) => {
                let present = match self.registry.status(&id) {
                    ModelStatus::Partial { present_bytes, .. } => Some(present_bytes),
                    _ => None,
                };
                tracing::info!(model = %id, present = ?present, "model download paused");
                progress(ModelStage::Paused, present, Some(total))
            }
            Err(e) => {
                tracing::warn!(model = %id, error = %e, "model job failed");
                ModelProgressView {
                    error: Some(e.to_string()),
                    ..progress(ModelStage::Failed, None, Some(total))
                }
            }
        };
        self.publish(&end);
    }

    fn download(&self, total: u64) -> Result<(), models::ModelError> {
        struct Bytes {
            /// Verified artifacts so far.
            done: u64,
            /// The artifact on the wire, bytes on disk.
            current: u64,
            last: Option<Instant>,
            started: Instant,
        }
        // A resumed download starts from what's on disk; the rate counts this run only.
        let base = match self.registry.status(&self.key.id) {
            ModelStatus::Partial { present_bytes, .. } => present_bytes,
            _ => 0,
        };
        let bytes = Arc::new(Mutex::new(Bytes {
            done: 0,
            current: 0,
            last: None,
            started: Instant::now(),
        }));
        let notify = self.notify.clone();
        let key = self.key.clone();
        let job = self.job.clone();
        let b = bytes.clone();
        // HttpSource's byte callback: throttled progress (4 Hz) with the average rate.
        let on_bytes: models::OnBytes = Box::new(move |_path, on_disk, _pinned| {
            let Ok(mut b) = b.lock() else { return };
            b.current = on_disk;
            if b.last.is_some_and(|t| t.elapsed() < PROGRESS_EVERY) {
                return;
            }
            b.last = Some(Instant::now());
            let completed = b.done + b.current;
            let secs = b.started.elapsed().as_secs_f64().max(0.001);
            let state = ModelProgressView {
                bytes_per_second: Some((completed.saturating_sub(base) as f64 / secs) as u64),
                ..progress(ModelStage::Downloading, Some(completed), Some(total))
            };
            drop(b);
            if let Ok(mut j) = job.lock()
                && let Some(j) = j.as_mut()
            {
                j.state = state.clone();
            }
            if let Some(n) = &notify {
                n.notify(Topic::Models, &|status_revision| IpcEvent::ModelProgress {
                    status_revision,
                    model: key.clone(),
                    state: state.clone(),
                });
            }
        });
        tracing::info!(model = %self.key.id, base, "model download from");
        self.publish(&progress(ModelStage::Downloading, Some(base), Some(total)));
        let mut step = |a: &models::Artifact, s: models::Step<'_>| {
            if let Ok(mut b) = bytes.lock() {
                b.done += a.bytes;
                b.current = 0;
            }
            tracing::info!(path = %a.path, from = ?s, "model artifact verified");
        };
        self.registry
            .fetch(
                &self.key.id,
                &self.seeds,
                on_bytes,
                Some(self.stop.clone()),
                &mut step,
            )
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    struct FakeOs {
        granted: Mutex<HashSet<Capability>>,
        requested: Mutex<Vec<Capability>>,
    }

    impl Permissions for FakeOs {
        fn status(&self, cap: Capability) -> Grant {
            if self.granted.lock().unwrap().contains(&cap) {
                Grant::Granted
            } else {
                Grant::NotDetermined
            }
        }
        fn request(&self, cap: Capability) {
            self.requested.lock().unwrap().push(cap);
        }
        fn open_settings(&self, _: Capability) -> Result<(), String> {
            Ok(())
        }
    }

    fn board(granted: &[Capability], tap: bool) -> (PermissionBoard, Arc<AtomicBool>) {
        let os = FakeOs {
            granted: Mutex::new(granted.iter().copied().collect()),
            requested: Mutex::default(),
        };
        let retried = Arc::new(AtomicBool::new(false));
        let r = retried.clone();
        let b = PermissionBoard::new(
            Box::new(os),
            Box::new(move || tap),
            Arc::new(move || r.store(true, Ordering::SeqCst)),
        );
        (b, retried)
    }

    fn grant(s: &PermissionSnapshot, c: PermissionCapability) -> GrantState {
        s.get(c).map(|v| v.grant).unwrap()
    }

    // Protects 13 §2.10 "five independent statuses" and the `onboarding` e2e seam: a faked
    // capability reads not asked until Studio requests it, then the real grant shows; an
    // asked-but-undetermined AX grant reads denied (System Settings link), the mic prompt
    // still reads not asked; the active tap passes only on its own probe.
    #[test]
    fn five_statuses_and_the_fake_seam() {
        use PermissionCapability as P;
        let all = [
            Capability::Microphone,
            Capability::Accessibility,
            Capability::ListenEvents,
            Capability::PostEvents,
        ];
        let (b, _) = board(&all, true);
        b.fake_unasked(&[P::Microphone, P::Ax, P::Listen, P::Post]);
        let s = b.snapshot(true);
        assert!(
            s.items.iter().all(|v| v.grant == GrantState::NotAsked),
            "{s:?}"
        );
        assert!(!b.grants_ok());
        let s = b.act(P::Microphone, PermissionAction::Request).unwrap();
        assert_eq!(grant(&s, P::Microphone), GrantState::Granted);
        assert_eq!(grant(&s, P::Ax), GrantState::NotAsked);
        let s = b.act(P::Listen, PermissionAction::Request).unwrap();
        assert!(
            s.get(P::ActiveTap).unwrap().ok(),
            "listen request un-fakes the tap"
        );
        b.act(P::Ax, PermissionAction::Request).unwrap();
        assert!(b.grants_ok());

        let (b, retried) = board(&[], false);
        b.act(P::Ax, PermissionAction::Request).unwrap();
        b.act(P::Microphone, PermissionAction::Request).unwrap();
        let s = b.snapshot(true);
        assert_eq!(grant(&s, P::Ax), GrantState::Denied);
        assert_eq!(grant(&s, P::Microphone), GrantState::NotAsked);
        assert_eq!(s.get(P::ActiveTap).unwrap().working, Some(false));
        assert!(
            !retried.load(Ordering::SeqCst),
            "no tap retry without listen access"
        );
        assert!(matches!(
            b.act(P::Ax, PermissionAction::Repair),
            Err((ErrorCode::Unsupported, _))
        ));
    }

    // Protects 13 §2.10 step 3: Input Monitoring granted while the agent runs starts the
    // tap (no relaunch), and a tap that won't start reads denied with its reason.
    #[test]
    fn listen_grant_retries_the_tap() {
        let (b, retried) = board(&[Capability::ListenEvents], false);
        let s = b.snapshot(true);
        let tap = s.get(PermissionCapability::ActiveTap).unwrap();
        assert_eq!(tap.grant, GrantState::Denied);
        assert!(tap.reason.is_some());
        let t0 = Instant::now();
        while !retried.load(Ordering::SeqCst) && t0.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(retried.load(Ordering::SeqCst));
    }

    // Protects 13 §2.11: delete never removes the model in use (the daily model), waits
    // for a bench that's running, and needs something installed; pause needs a download.
    #[test]
    fn delete_and_pause_refusals() {
        let dir = std::env::temp_dir().join(format!("parliq-setup-{}", std::process::id()));
        let daily = models::default_model();
        let host = ModelHost::new(Registry::new(&dir), daily.clone(), "x", Vec::new());
        let key = |id: &str| {
            let m = models::catalog::get(&ModelId::new(id).unwrap()).unwrap();
            ModelKey {
                id: m.id.clone(),
                sha256: m.root_sha256,
            }
        };
        let rev = host.list()[0].revision;
        let code = |r: Result<ModelDone, Refusal>| r.map_err(|e| e.0);
        let int8 = key("nemotron-en-ort-1120ms-int8");
        assert_eq!(
            code(host.act(&key(daily.as_str()), rev, ModelAction::Delete)),
            Err(ErrorCode::Precondition)
        );
        assert_eq!(
            code(host.act(&int8, rev, ModelAction::Delete)),
            Err(ErrorCode::Missing)
        );
        assert_eq!(
            code(host.act(&int8, rev, ModelAction::Pause)),
            Err(ErrorCode::Precondition)
        );
        assert_eq!(
            code(host.act(&int8, rev + 7, ModelAction::Delete)),
            Err(ErrorCode::Conflict)
        );
        let host = ModelHost::new(Registry::new(&dir), daily, "x", Vec::new())
            .with_in_use(Box::new(|_| Some("a Labs bench is running".into())));
        assert_eq!(
            code(host.act(&int8, rev, ModelAction::Delete)),
            Err(ErrorCode::Busy)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
