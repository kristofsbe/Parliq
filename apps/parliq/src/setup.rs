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
use parliq_platform::{AppIdentity, Capability, Grant, Permissions};
use parliq_store::models::{self, ModelStatus, Registry};
use std::collections::{HashMap, HashSet};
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
    /// Settings › General "open at login" (ADR-106): the OS's login item for the agent.
    pub autostart: Option<Arc<dyn parliq_platform::Autostart>>,
    /// `QuitWhenIdle` (08 §Install, `cargo xtask update`): asks the coordinator to quit
    /// once no take is running; returns whether one is running now.
    pub quit_when_idle: Option<QuitWhenIdle>,
}

pub type AppBehind = Box<dyn Fn() -> Option<(String, String)> + Send + Sync>;
pub type QuitWhenIdle = Box<dyn Fn() -> bool + Send + Sync>;

/// The IPC view of the OS's login-item state.
pub fn login_item_state(s: parliq_platform::AutostartState) -> parliq_ipc::LoginItemState {
    use parliq_ipc::LoginItemState as L;
    use parliq_platform::AutostartState as A;
    match s {
        A::Enabled => L::Enabled,
        A::Off => L::Off,
        A::RequiresApproval => L::RequiresApproval,
        A::NotFound => L::NotFound,
    }
}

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
    /// Dev harness: reported denied and possibly stale until repaired (`stale-grant`).
    fake_stale: HashSet<PermissionCapability>,
    tap_retry_at: Option<Instant>,
    /// The running app's identity, read once.
    identity: Option<Option<AppIdentity>>,
    /// The identity and capabilities of the last successful probes (08), read once.
    record: Option<Option<GrantRecord>>,
    /// After a repair, until the capability passes: what the user does next.
    repaired: HashMap<PermissionCapability, String>,
}

/// 08: "record the last successfully verified bundle path, requirement and permission
/// results locally". One small JSON file beside the store, written only when it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GrantRecord {
    pub path: String,
    pub requirement: String,
    /// Capabilities that passed under this identity.
    pub ok: Vec<PermissionCapability>,
}

/// Set by every probe: a possibly stale grant was seen (the menu's `⚠ permissions`).
pub static STALE_GRANT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 13 §2.10's copy for a possibly stale grant.
pub const STALE_REASON: &str = "this may be a permission from an older parliq build";

/// Which capabilities read as possibly stale: one that passed under a recorded identity
/// and fails now, while the app's identity (path or designated requirement) differs. A
/// capability that fails under the same identity was revoked, not stale.
pub fn stale_caps(
    record: Option<&GrantRecord>,
    now: Option<&AppIdentity>,
    ok_now: &HashSet<PermissionCapability>,
) -> HashSet<PermissionCapability> {
    let (Some(r), Some(id)) = (record, now) else {
        return HashSet::new();
    };
    if r.path == id.path && r.requirement == id.requirement {
        return HashSet::new();
    }
    r.ok.iter()
        .filter(|c| !ok_now.contains(c))
        .copied()
        .collect()
}

/// The record to keep after a probe: unchanged while anything reads stale (it's the
/// evidence); else this identity with what passes now (plus what passed before under it).
pub fn next_record(
    record: Option<&GrantRecord>,
    now: &AppIdentity,
    ok_now: &HashSet<PermissionCapability>,
    stale: &HashSet<PermissionCapability>,
) -> Option<GrantRecord> {
    if !stale.is_empty() || ok_now.is_empty() {
        return None;
    }
    let same = record.is_some_and(|r| r.path == now.path && r.requirement == now.requirement);
    let mut ok: Vec<PermissionCapability> = PermissionCapability::ALL
        .into_iter()
        .filter(|c| ok_now.contains(c) || (same && record.is_some_and(|r| r.ok.contains(c))))
        .collect();
    ok.dedup();
    let next = GrantRecord {
        path: now.path.clone(),
        requirement: now.requirement.clone(),
        ok,
    };
    (record != Some(&next)).then_some(next)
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
    /// Where the [`GrantRecord`] lives; `None` keeps it in memory only (tests).
    record_path: Option<PathBuf>,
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
            record_path: None,
        }
    }

    /// Keeps the [`GrantRecord`] in `path` (the profile's data directory).
    pub fn with_record(mut self, path: PathBuf) -> Self {
        self.record_path = Some(path);
        self
    }

    /// Dev-harness seam: report these as denied and possibly stale (an identity change)
    /// until repaired; the repair is then a dry run (no `tccutil`), so `e2e stale-grant`
    /// never touches the machine's real grants.
    #[cfg(any(test, feature = "dev-harness"))]
    pub fn fake_stale(&self, caps: &[PermissionCapability]) {
        if let Ok(mut st) = self.state.lock() {
            st.fake_stale.extend(caps.iter().copied());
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
            PermissionAction::Repair => self.repair(cap),
        }
    }

    /// 13 §2.10 / 08 repair: explicit and per service. Resets this capability's grant for
    /// this bundle only, then asks again (the OS prompt), and says what to do next. A
    /// failed probe never gets here by itself; only Studio's `[repair…]` does.
    fn repair(&self, cap: PermissionCapability) -> Result<PermissionSnapshot, Refusal> {
        let target = self.os.repair_target(platform(cap)).ok_or_else(|| {
            (
                ErrorCode::Unsupported,
                format!(
                    "{} has no reset of its own: open System Settings, turn parliq off and on there, then try again",
                    cap_word(cap)
                ),
            )
        })?;
        let fake = self
            .state
            .lock()
            .is_ok_and(|mut st| st.fake_stale.remove(&cap));
        let command = if fake {
            let line = format!("tccutil reset {} {}", target.service, target.bundle_id);
            tracing::info!(command = %line, "harness: repair dry run");
            line
        } else {
            self.os.reset(platform(cap)).map_err(|e| {
                (
                    ErrorCode::Io,
                    format!(
                        "{e} · do it by hand: in System Settings › Privacy & Security › {}, remove parliq with −, add it again with +, then quit and reopen parliq",
                        pane_word(cap)
                    ),
                )
            })?
        };
        if let Ok(mut st) = self.state.lock() {
            st.asked.insert(cap);
            st.repaired.insert(
                cap,
                format!(
                    "reset ({command}) · allow parliq in the prompt or in System Settings › Privacy & Security › {}",
                    pane_word(cap)
                ),
            );
        }
        tracing::info!(?cap, command = %command, "permission repaired; asking again");
        if !fake {
            self.os.request(platform(cap));
        }
        Ok(self.snapshot(true))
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
                // screen review 2026-11-28 #18: never leak internal harness strings into the UI.
                (GrantState::NotAsked, None, None)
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
            let (grant, reason) = if st.fake_stale.contains(&c) {
                (
                    GrantState::Denied,
                    Some("harness: identity changed since the last grant".into()),
                )
            } else {
                (grant, reason)
            };
            items.push(CapabilityView {
                capability: c,
                grant,
                working,
                probed_at_ms: Some(now_ms),
                reason,
                possibly_stale: st.fake_stale.contains(&c),
                repair: self
                    .os
                    .repair_target(platform(c))
                    .map(|t| parliq_ipc::RepairHint {
                        service: t.service,
                        bundle_id: t.bundle_id,
                    }),
            });
        }
        self.mark_stale(st, &mut items);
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

impl PermissionBoard {
    /// 08 stale-grant comparison: the record of the last successful probe against this
    /// identity. Marks the stale ones, keeps a repaired capability's next step until it
    /// passes, updates the record when nothing reads stale, and sets the menu flag.
    fn mark_stale(&self, st: &mut BoardState, items: &mut [CapabilityView]) {
        if st.identity.is_none() {
            st.identity = Some(self.os.identity());
        }
        if st.record.is_none() {
            st.record =
                Some(self.record_path.as_ref().and_then(|p| {
                    serde_json::from_slice::<GrantRecord>(&std::fs::read(p).ok()?).ok()
                }));
        }
        let ok_now: HashSet<PermissionCapability> = items
            .iter()
            .filter(|v| v.ok() && !st.fake_stale.contains(&v.capability))
            .map(|v| v.capability)
            .collect();
        let id = st.identity.clone().flatten();
        let record = st.record.clone().flatten();
        let mut stale = stale_caps(record.as_ref(), id.as_ref(), &ok_now);
        stale.extend(st.fake_stale.iter().copied());
        st.repaired.retain(|c, _| !ok_now.contains(c));
        for v in items.iter_mut() {
            if let Some(next) = st.repaired.get(&v.capability) {
                v.reason = Some(next.clone());
                v.possibly_stale = false;
            } else if stale.contains(&v.capability) {
                v.possibly_stale = true;
                v.reason = Some(STALE_REASON.into());
            }
        }
        let any = items.iter().any(|v| v.possibly_stale);
        if STALE_GRANT.swap(any, Ordering::Relaxed) != any {
            tracing::info!(stale = any, "possibly stale grant");
        }
        if let Some(id) = &id
            && st.fake_stale.is_empty()
            && let Some(next) = next_record(record.as_ref(), id, &ok_now, &stale)
        {
            if let Some(p) = &self.record_path {
                let write = serde_json::to_vec_pretty(&next)
                    .map_err(std::io::Error::other)
                    .and_then(|b| std::fs::write(p, b));
                if let Err(e) = write {
                    tracing::warn!(error = %e, "permission record not saved");
                }
            }
            tracing::info!(ok = ?next.ok, "permission record updated");
            st.record = Some(Some(next));
        }
    }
}

fn cap_word(c: PermissionCapability) -> &'static str {
    match c {
        PermissionCapability::Microphone => "microphone",
        PermissionCapability::Ax => "accessibility",
        PermissionCapability::Listen => "input monitoring",
        PermissionCapability::ActiveTap => "the talk-key tap",
        PermissionCapability::Post => "posting events",
    }
}

fn pane_word(c: PermissionCapability) -> &'static str {
    match c {
        PermissionCapability::Microphone => "Microphone",
        PermissionCapability::Listen | PermissionCapability::ActiveTap => "Input Monitoring",
        PermissionCapability::Ax | PermissionCapability::Post => "Accessibility",
    }
}

/// Equal apart from probe times.
fn same(a: &PermissionSnapshot, b: &PermissionSnapshot) -> bool {
    let strip = |s: &PermissionSnapshot| {
        s.items
            .iter()
            .map(|v| {
                (
                    v.capability,
                    v.grant,
                    v.working,
                    v.reason.clone(),
                    v.possibly_stale,
                )
            })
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

/// The model catalogue, the user's added models, and the one download, verification or
/// add at a time (04 §6.3, ADR-111).
pub struct ModelHost {
    registry: Registry,
    /// The model dictation runs now (follows `[use]`); the default until one is chosen.
    daily: crate::daily_engine::DailyCell,
    /// The adapters the agent's daily engine implements (others are Labs-only).
    runnable: Vec<&'static str>,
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
        daily: crate::daily_engine::DailyCell,
        runnable: Vec<&'static str>,
        seeds: Vec<PathBuf>,
    ) -> Self {
        Self {
            registry,
            daily,
            runnable,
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

    fn daily_id(&self) -> ModelId {
        self.daily.id().unwrap_or_else(models::default_model)
    }

    /// The daily model is installed (no hashing).
    pub fn daily_ready(&self) -> bool {
        matches!(
            self.registry.status(&self.daily_id()),
            ModelStatus::Ready { .. }
        )
    }

    /// Every model Settings lists: the catalogue, then the user's added pins, then other
    /// imports installed under `custom/`.
    fn manifests(&self) -> Vec<(models::Manifest, Option<String>)> {
        let mut out: Vec<(models::Manifest, Option<String>)> = self
            .registry
            .catalog()
            .iter()
            .map(|m| (m.clone(), None))
            .collect();
        for m in self.registry.user_entries() {
            let added = match (&m.source.export_repo, &m.source.export_sha) {
                (Some(repo), Some(c)) => {
                    format!("hugging face {repo} @ {}", &c[..c.len().min(7)])
                }
                (Some(repo), None) => format!("hugging face {repo}"),
                _ => "added".into(),
            };
            out.push((m, Some(added)));
        }
        for id in self.registry.custom_installed() {
            if out.iter().any(|(m, _)| m.id == id) {
                continue;
            }
            if let Some(mut m) = self.registry.manifest(&id) {
                let from_disk = m.source.export_repo.as_deref() == Some(models::gguf::LOCAL_FILE);
                // An import keeps its registry id (`custom-<16hex>`), whatever it declared.
                m.id = id;
                out.push((
                    m,
                    Some(if from_disk { "from disk" } else { "imported" }.into()),
                ));
            }
        }
        out
    }

    pub fn list(&self) -> Vec<ModelView> {
        let busy = self
            .job
            .lock()
            .ok()
            .and_then(|j| j.as_ref().map(|j| j.id.clone()));
        let revision = self.revision.load(Ordering::Acquire);
        let daily = self.daily_id();
        self.manifests()
            .into_iter()
            .map(|(m, added)| {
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
                let caps = m.caps();
                let needs = crate::daily_engine::needs(&m.adapter_id, &self.runnable);
                let card = m.card.clone().unwrap_or_default();
                let family = if m.adapter_id == models::gguf::ADAPTER_ID {
                    models::gguf::family_name(&m.family).to_owned()
                } else {
                    m.family.clone()
                };
                ModelView {
                    model: ModelKey {
                        id: m.id.clone(),
                        sha256: m.root_sha256,
                    },
                    display_name: m.display_name.clone(),
                    revision,
                    runtime: m.backend.clone(),
                    languages: caps.languages.clone(),
                    bytes: m.total_bytes(),
                    availability,
                    daily: m.id == daily,
                    runnable: needs.is_none(),
                    needs,
                    adapter_id: m.adapter_id.clone(),
                    family,
                    streams: caps.streams,
                    language_choices: caps.language_choices(),
                    license: m.license.upstream.clone(),
                    published: card
                        .error_rates
                        .iter()
                        .map(|r| parliq_ipc::PublishedView {
                            label: r.label(),
                            source: r.source.clone(),
                        })
                        .collect(),
                    speed: card.speed.as_ref().map(|s| parliq_ipc::PublishedView {
                        label: format!("{} real time", s.realtime),
                        source: s.source.clone(),
                    }),
                    source_url: card.source_url.clone(),
                    added,
                }
            })
            .collect()
    }

    /// Friendly display name for `id` (falls back to the registry id only if unknown;
    /// screen review 2026-11-28 #5).
    fn label(&self, id: &ModelId) -> String {
        self.manifests()
            .into_iter()
            .find(|(m, _)| &m.id == id)
            .map(|(m, _)| m.display_name)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| id.to_string())
    }

    /// `SelectDailyModel` (13 §2.11 `[use]`): the model's manifest when it is installed,
    /// matches the key the client saw, and this agent's engine runs it.
    pub fn check_daily(&self, model: &ModelKey) -> Result<models::Manifest, Refusal> {
        let m = self
            .registry
            .manifest(&model.id)
            .filter(|m| m.root_sha256 == model.sha256)
            .ok_or_else(|| {
                (
                    ErrorCode::Missing,
                    format!("{} isn't in the model list", self.label(&model.id)),
                )
            })?;
        let name = if m.display_name.trim().is_empty() {
            m.id.as_str()
        } else {
            m.display_name.as_str()
        };
        if !matches!(self.registry.status(&model.id), ModelStatus::Ready { .. }) {
            return Err((
                ErrorCode::Precondition,
                format!("{name} isn't installed; get it first"),
            ));
        }
        if let Some(why) = crate::daily_engine::needs(&m.adapter_id, &self.runnable) {
            return Err((ErrorCode::ModelUnavailable, format!("{name}: {why}")));
        }
        Ok(m)
    }

    /// The list changed (a model was chosen, added or removed).
    pub fn touch(&self) {
        self.bump();
    }

    /// 02b `ModelAction` (13 §2.11): starts a download, resume or verification on its own
    /// thread, pauses the running download, or deletes a model that isn't in use.
    pub fn act(
        &self,
        model: &ModelKey,
        expected: u64,
        action: ModelAction,
    ) -> Result<ModelDone, Refusal> {
        // Match against `self.manifests()` (what `list()` sent): an outdated model's
        // installed `manifest.json` has the old digest, while `list()` advertises the
        // current pinned digest, so Delete and Download must both match the advertised key.
        let manifest = self
            .manifests()
            .into_iter()
            .map(|(m, _)| m)
            .find(|m| m.id == model.id && m.root_sha256 == model.sha256)
            .ok_or_else(|| {
                (
                    ErrorCode::Missing,
                    format!("{} isn't in the model list", model.id),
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
        let ctx = self.job_ctx(model.clone(), stop);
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

    fn job_ctx(&self, key: ModelKey, stop: Arc<AtomicBool>) -> JobCtx {
        JobCtx {
            registry: self.registry.clone(),
            seeds: self.seeds.clone(),
            job: self.job.clone(),
            revision: self.revision.clone(),
            notify: self.notify.get().cloned(),
            key,
            stop,
        }
    }

    /// `ResolveHfLink` (ADR-111): the repository at a commit and its `.gguf` files. Runs on
    /// the IPC thread: two small metadata requests, only when the user asks.
    pub fn resolve_hf(&self, link: &str) -> Result<parliq_ipc::HfListingView, Refusal> {
        use models::hf;
        let link = hf::parse_link(link).map_err(|e| (ErrorCode::InvalidArgument, e.to_string()))?;
        let listing = hf::HfClient::new()
            .resolve(&link)
            .map_err(|e| (ErrorCode::Io, e.to_string()))?;
        tracing::info!(repo = %listing.repo, commit = %listing.commit, files = listing.files.len(), "hugging face link resolved");
        if listing.files.is_empty() {
            return Err((
                ErrorCode::Missing,
                format!(
                    "{} has no .gguf files at {}",
                    listing.repo,
                    &listing.commit[..7]
                ),
            ));
        }
        Ok(parliq_ipc::HfListingView {
            repo: listing.repo,
            commit: listing.commit,
            license: listing.license,
            files: listing
                .files
                .into_iter()
                .map(|f| parliq_ipc::HfFileView {
                    quant: models::gguf::quant_from_name(&f.path),
                    path: f.path,
                    bytes: f.bytes,
                })
                .collect(),
        })
    }

    /// `AddHfModel` (ADR-111): on its own thread, re-reads the file's pins at the commit,
    /// checks its GGUF header with one `Range` read, saves the pins and downloads it through
    /// the registry fetch (resume, pause and delete work as for the catalogue). The result
    /// arrives as `ModelAdded`, then `ModelProgress`.
    pub fn add_hf(&self, repo: String, commit: String, path: String) -> Result<(), Refusal> {
        if !models::hf::is_commit(&commit) {
            return Err((
                ErrorCode::InvalidArgument,
                "the commit must be 40 hex digits (resolve the link first)".into(),
            ));
        }
        let link = models::hf::HfLink {
            repo: repo.clone(),
            revision: Some(commit.clone()),
            file: Some(path.clone()),
        };
        // `parse_link` holds the name rules; a repo or path it refuses is refused here.
        models::hf::parse_link(&format!(
            "https://huggingface.co/{repo}/resolve/{commit}/{path}"
        ))
        .map_err(|e| (ErrorCode::InvalidArgument, e.to_string()))?;
        let stop = self.reserve(&format!("custom-adding-{}", &commit[..8]))?;
        let ctx = self.job_ctx(
            ModelKey {
                id: ModelId::new(format!("custom-adding-{}", &commit[..8]))
                    .map_err(|e| (ErrorCode::InvalidArgument, e.to_string()))?,
                sha256: parliq_core::Sha256([0; 32]),
            },
            stop,
        );
        let spawned = std::thread::Builder::new()
            .name("parliq-model-add".into())
            .spawn(move || ctx.add_hf(&link));
        self.spawned(spawned)
    }

    /// `ImportModelFile` (ADR-111): hashes the file, checks its header and copies it into
    /// the registry on its own thread; `ModelAdded` reports the result.
    pub fn import_file(&self, path: String) -> Result<(), Refusal> {
        let p = PathBuf::from(path.trim());
        let gguf = p
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("gguf"));
        if !p.is_absolute() || !gguf {
            return Err((
                ErrorCode::InvalidArgument,
                "give the full path of a .gguf file (e.g. /Users/you/Downloads/model.gguf)".into(),
            ));
        }
        if !p.is_file() {
            return Err((ErrorCode::Missing, format!("no file at {}", p.display())));
        }
        let stop = self.reserve("custom-importing")?;
        let ctx = self.job_ctx(
            ModelKey {
                id: ModelId::new("custom-importing")
                    .map_err(|e| (ErrorCode::InvalidArgument, e.to_string()))?,
                sha256: parliq_core::Sha256([0; 32]),
            },
            stop,
        );
        let spawned = std::thread::Builder::new()
            .name("parliq-model-import".into())
            .spawn(move || ctx.import_file(&p));
        self.spawned(spawned)
    }

    /// Takes the one job slot under a placeholder id (an add has no model id yet).
    fn reserve(&self, placeholder: &str) -> Result<Arc<AtomicBool>, Refusal> {
        let id =
            ModelId::new(placeholder).map_err(|e| (ErrorCode::InvalidArgument, e.to_string()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut job = self
            .job
            .lock()
            .map_err(|_| (ErrorCode::Io, "poisoned".into()))?;
        if let Some(j) = job.as_ref() {
            let active = self.label(&j.id);
            return Err((
                ErrorCode::Busy,
                format!("{active} is in progress; wait for it or pause it"),
            ));
        }
        *job = Some(Job {
            id,
            state: progress(ModelStage::Queued, None, None),
            stop: stop.clone(),
        });
        Ok(stop)
    }

    fn spawned(&self, r: std::io::Result<std::thread::JoinHandle<()>>) -> Result<(), Refusal> {
        if let Err(e) = r {
            if let Ok(mut j) = self.job.lock() {
                *j = None;
            }
            return Err((ErrorCode::Io, e.to_string()));
        }
        Ok(())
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
            _ => Err((
                ErrorCode::Precondition,
                format!("{} isn't downloading", self.label(id)),
            )),
        }
    }

    /// Never the daily model (the engine runs it), never one a job or a bench is using.
    fn delete(&self, id: &ModelId) -> Result<ModelDone, Refusal> {
        let name = self.label(id);
        if id == &self.daily_id() {
            return Err((
                ErrorCode::Precondition,
                format!("{name} is the model in use; it can't be deleted"),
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
                format!("{name} is downloading; pause it first"),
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
    /// Frees the job slot, bumps the list and tells subscribers what an add came to.
    fn added(&self, source: &str, result: Result<ModelKey, String>) {
        if let Ok(mut j) = self.job.lock() {
            *j = None;
        }
        self.revision.fetch_add(1, Ordering::AcqRel);
        match &result {
            Ok(k) => tracing::info!(model = %k.id, source, "model added"),
            Err(e) => tracing::warn!(source, error = %e, "model add refused"),
        }
        if let Some(n) = &self.notify {
            let (model, error) = match &result {
                Ok(k) => (Some(k.clone()), None),
                Err(e) => (None, Some(e.clone())),
            };
            n.notify(Topic::Models, &|status_revision| IpcEvent::ModelAdded {
                status_revision,
                source: source.to_owned(),
                model: model.clone(),
                error: error.clone(),
            });
        }
    }

    /// The Hugging Face add (ADR-111): pins from the API (never from the client), the
    /// header check, the user pins, then the same fetch as a catalogue download.
    fn add_hf(mut self, link: &models::hf::HfLink) {
        use models::{gguf, hf};
        let source = match &link.file {
            Some(f) => format!("{}/{f}", link.repo),
            None => link.repo.clone(),
        };
        let checked = (|| -> Result<models::Manifest, String> {
            let client = hf::HfClient::new();
            let listing = client.resolve(link).map_err(|e| e.to_string())?;
            let path = link.file.as_deref().unwrap_or_default();
            let file = listing
                .files
                .iter()
                .find(|f| f.path == path)
                .ok_or_else(|| {
                    format!("{path} isn't a .gguf file of {} at that commit", link.repo)
                })?;
            // The keys sit before the tokenizer: 1 MiB holds them in every file seen so far.
            let head = client
                .head(&listing.repo, &listing.commit, &file.path, 1 << 20)
                .map_err(|e| e.to_string())?;
            let header = gguf::parse_header(&head).map_err(|e| e.to_string())?;
            gguf::user_manifest(
                &header,
                &gguf::FileOrigin {
                    repo: Some(listing.repo.clone()),
                    commit: Some(listing.commit.clone()),
                    path: file.path.clone(),
                    bytes: file.bytes,
                    sha256: file.sha256,
                    card_license: listing.license.clone(),
                },
            )
            .map_err(|e| e.to_string())
        })();
        let m = match checked.and_then(|m| {
            self.registry.add_user(&m).map_err(|e| e.to_string())?;
            Ok(m)
        }) {
            Ok(m) => m,
            Err(e) => return self.added(&source, Err(e)),
        };
        let key = ModelKey {
            id: m.id.clone(),
            sha256: m.root_sha256,
        };
        // The slot passes to the download under the model's own id.
        if let Ok(mut j) = self.job.lock()
            && let Some(j) = j.as_mut()
        {
            j.id = m.id.clone();
            j.state = progress(ModelStage::Queued, None, Some(m.total_bytes()));
        }
        self.revision.fetch_add(1, Ordering::AcqRel);
        if let Some(n) = &self.notify {
            n.notify(Topic::Models, &|status_revision| IpcEvent::ModelAdded {
                status_revision,
                source: source.clone(),
                model: Some(key.clone()),
                error: None,
            });
        }
        tracing::info!(model = %m.id, source, "model pins added; downloading");
        self.key = key;
        self.run(ModelAction::Download, m.total_bytes());
    }

    /// A GGUF from disk (ADR-111): hashed, checked and copied by the registry.
    fn import_file(self, path: &std::path::Path) {
        let source = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let r = self
            .registry
            .import_gguf_file(path)
            .map(|m| ModelKey {
                id: m.id.clone(),
                sha256: m.manifest.root_sha256,
            })
            .map_err(|e| e.to_string());
        self.added(&source, r);
    }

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
        assert!(
            matches!(
                b.act(P::Ax, PermissionAction::Repair),
                Err((ErrorCode::Unsupported, _))
            ),
            "no repair target on the fake OS"
        );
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
        let cell = crate::daily_engine::DailyCell::new(Some(parliq_store::ModelRef {
            id: daily.clone(),
            sha256: models::catalog::get(&daily).unwrap().root_sha256,
        }));
        let host = ModelHost::new(Registry::new(&dir), cell.clone(), vec!["x"], Vec::new());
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
        let host = ModelHost::new(Registry::new(&dir), cell, vec!["x"], Vec::new())
            .with_in_use(Box::new(|_| Some("a Labs bench is running".into())));
        assert_eq!(
            code(host.act(&int8, rev, ModelAction::Delete)),
            Err(ErrorCode::Busy)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // review 2026-11-28 C16: ModelHost::act(Delete) matches list()'s pinned ModelKey for
    // an Outdated model and deletes its old files on disk.
    #[test]
    fn delete_outdated_model_through_model_host() {
        let dir = std::env::temp_dir().join(format!(
            "parliq-setup-outdated-{}",
            parliq_core::RequestId::new()
        ));
        let make_manifest = |id: &str, name: &str, len: u64, sha_hex: &str| {
            let sha: parliq_core::Sha256 = sha_hex.parse().unwrap();
            let art = models::Artifact {
                role: "encoder".into(),
                path: name.into(),
                bytes: len,
                sha256: sha,
            };
            let root = models::manifest::root_sha256(std::slice::from_ref(&art));
            let text = serde_json::json!({
                "schema_version": 1,
                "id": id,
                "display_name": id,
                "adapter_id": "coreml-nemotron-en-v2",
                "family": "fastconformer-rnnt",
                "backend": "coreml-ane",
                "license": { "upstream": "MIT" },
                "source": { "upstream_repo": "fixture/fixture", "upstream_sha": "0" },
                "audio": { "sample_rate": 16000, "lead_in_ms": 240, "n_mels": 128 },
                "root_sha256": root,
                "artifacts": [art],
            });
            models::Manifest::parse(&text.to_string()).unwrap()
        };
        // Standard SHA-256 of b"a" and b"ab".
        let v1 = make_manifest(
            "m-outdated",
            "old.bin",
            1,
            "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb",
        );
        let v2 = make_manifest(
            "m-outdated",
            "new.bin",
            2,
            "fb8e20fc2e4c3f248c60c39bd652f3c1347298bb977b8b4d5903b85055620603",
        );
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("old.bin"), b"a").unwrap();
        let reg1 = Registry::with_catalog(&dir, vec![v1]);
        reg1.import(&src, None).unwrap();

        let reg2 = Registry::with_catalog(&dir, vec![v2.clone()]);
        let host = ModelHost::new(
            reg2.clone(),
            crate::daily_engine::DailyCell::default(),
            vec!["coreml-nemotron-en-v2"],
            Vec::new(),
        );
        let listed = host.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].availability, ModelAvailability::Outdated);
        let done = host
            .act(&listed[0].model, listed[0].revision, ModelAction::Delete)
            .unwrap();
        assert!(matches!(done, ModelDone::Deleted { freed_bytes } if freed_bytes > 0));
        assert_eq!(reg2.status(&v2.id), ModelStatus::Missing);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Protects 13 §2.11 `[use]` (ADR-110): only an installed model whose adapter the daily
    // engine runs can be chosen, named by the key the client saw; the list says why not.
    #[test]
    fn daily_choice_refusals() {
        let dir = std::env::temp_dir().join(format!("parliq-daily-{}", std::process::id()));
        let reg = Registry::new(&dir);
        let host = ModelHost::new(
            reg.clone(),
            crate::daily_engine::DailyCell::default(),
            vec!["coreml-nemotron-en-v2"],
            Vec::new(),
        );
        let key = |id: &str| {
            let m = models::catalog::get(&ModelId::new(id).unwrap()).unwrap();
            ModelKey {
                id: m.id.clone(),
                sha256: m.root_sha256,
            }
        };
        let code = |r: Result<models::Manifest, Refusal>| r.map(|_| ()).map_err(|e| e.0);
        let daily = key(models::DEFAULT_MODEL);
        assert_eq!(code(host.check_daily(&daily)), Err(ErrorCode::Precondition));
        let stale = ModelKey {
            sha256: parliq_core::Sha256([1; 32]),
            ..daily.clone()
        };
        assert_eq!(code(host.check_daily(&stale)), Err(ErrorCode::Missing));
        // An installed GGUF model is refused by a build whose daily engines don't run it,
        // and chosen by this one (the daily worker runs transcribe.cpp, ADR-108).
        let file = dir.join("w.gguf");
        let mut b = b"GGUF".to_vec();
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&1u64.to_le_bytes());
        for v in ["general.architecture", "whisper"] {
            if v == "whisper" {
                b.extend_from_slice(&8u32.to_le_bytes());
            }
            b.extend_from_slice(&(v.len() as u64).to_le_bytes());
            b.extend_from_slice(v.as_bytes());
        }
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, &b).unwrap();
        let m = reg.import_gguf_file(&file).unwrap();
        let gguf = ModelKey {
            id: m.id.clone(),
            sha256: m.manifest.root_sha256,
        };
        assert_eq!(
            code(host.check_daily(&gguf)),
            Err(ErrorCode::ModelUnavailable)
        );
        let row = host.list().into_iter().find(|v| v.model == gguf).unwrap();
        assert!(!row.runnable && row.needs.as_deref().unwrap().contains("no adapter"));
        assert_eq!(row.added.as_deref(), Some("from disk"));
        let agent = ModelHost::new(
            reg.clone(),
            crate::daily_engine::DailyCell::default(),
            crate::daily_engine::DAILY_ADAPTERS.to_vec(),
            Vec::new(),
        );
        assert!(agent.check_daily(&gguf).is_ok());
        let row = agent.list().into_iter().find(|v| v.model == gguf).unwrap();
        assert!(row.runnable && row.needs.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Protects AC-17.3 / 13 §2.10 "possible stale grant": a capability that passed under a
    // recorded identity and fails after the path or requirement changed reads stale; one
    // that fails under the same identity was revoked (not stale); while anything reads
    // stale the record is kept as evidence, else it follows the current identity.
    #[test]
    fn stale_grant_comparison() {
        use PermissionCapability as P;
        let id = |path: &str, req: &str| AppIdentity {
            path: path.into(),
            requirement: req.into(),
        };
        let rec = GrantRecord {
            path: "/Applications/Parliq Dev.app".into(),
            requirement: "identifier app.parliq.agent.dev and certificate leaf = H\"aa\"".into(),
            ok: vec![P::Microphone, P::Ax, P::Listen],
        };
        let set = |c: &[P]| c.iter().copied().collect::<HashSet<_>>();
        let same = id(&rec.path, &rec.requirement);
        let moved = id("/Users/k/Code/t/x/Parliq Dev.app", &rec.requirement);
        let resigned = id(
            &rec.path,
            "identifier app.parliq.agent.dev and certificate leaf = H\"bb\"",
        );
        let cases: &[(&str, &AppIdentity, &[P], &[P])] = &[
            ("all pass", &same, &[P::Microphone, P::Ax, P::Listen], &[]),
            (
                "revoked, same identity",
                &same,
                &[P::Microphone, P::Listen],
                &[],
            ),
            (
                "path changed",
                &moved,
                &[P::Microphone],
                &[P::Ax, P::Listen],
            ),
            (
                "re-signed",
                &resigned,
                &[P::Microphone, P::Ax, P::Listen],
                &[],
            ),
            (
                "re-signed, AX lost",
                &resigned,
                &[P::Microphone, P::Listen],
                &[P::Ax],
            ),
        ];
        for (name, now, ok, want) in cases {
            let ok = set(ok);
            let stale = stale_caps(Some(&rec), Some(now), &ok);
            assert_eq!(stale, set(want), "{name}");
            let next = next_record(Some(&rec), now, &ok, &stale);
            if !want.is_empty() {
                assert_eq!(next, None, "{name}: the evidence is kept");
            }
        }
        assert!(
            stale_caps(None, Some(&moved), &set(&[])).is_empty(),
            "no record, no claim"
        );
        // A re-signed build that passes everything takes over the record.
        let next = next_record(
            Some(&rec),
            &resigned,
            &set(&[P::Microphone, P::Ax]),
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(
            (next.requirement.as_str(), next.ok.as_slice()),
            (resigned.requirement.as_str(), &[P::Microphone, P::Ax][..])
        );
        // The same identity keeps what passed before (a revoked grant stays recorded).
        let next = next_record(
            Some(&rec),
            &same,
            &set(&[P::Microphone, P::Post]),
            &HashSet::new(),
        )
        .unwrap();
        assert_eq!(next.ok, [P::Microphone, P::Ax, P::Listen, P::Post]);
    }

    // Protects the `stale-grant` e2e seam: a faked stale capability reads denied and
    // possibly stale, its repair is a dry run (no reset, no prompt) that names the
    // service, and the capability then shows its real (granted) state.
    #[test]
    fn harness_stale_repair_is_a_dry_run() {
        use PermissionCapability as P;
        struct Os(FakeOs);
        impl Permissions for Os {
            fn status(&self, c: Capability) -> Grant {
                self.0.status(c)
            }
            fn request(&self, c: Capability) {
                self.0.request(c)
            }
            fn open_settings(&self, c: Capability) -> Result<(), String> {
                self.0.open_settings(c)
            }
            fn repair_target(&self, c: Capability) -> Option<parliq_platform::RepairTarget> {
                (c == Capability::Accessibility).then(|| parliq_platform::RepairTarget {
                    service: "Accessibility".into(),
                    bundle_id: "app.parliq.agent.dev".into(),
                })
            }
            fn reset(&self, _: Capability) -> Result<String, String> {
                panic!("the harness repair must not reset")
            }
        }
        let os = Os(FakeOs {
            granted: Mutex::new(
                [Capability::Microphone, Capability::Accessibility]
                    .into_iter()
                    .collect(),
            ),
            requested: Mutex::default(),
        });
        let b = PermissionBoard::new(Box::new(os), Box::new(|| true), Arc::new(|| {}));
        b.fake_stale(&[P::Ax]);
        let s = b.snapshot(true);
        let ax = s.get(P::Ax).unwrap();
        assert!(
            ax.possibly_stale && ax.grant == GrantState::Denied,
            "{ax:?}"
        );
        assert_eq!(
            ax.repair.as_ref().map(|r| r.service.as_str()),
            Some("Accessibility")
        );
        let s = b.act(P::Ax, PermissionAction::Repair).unwrap();
        let ax = s.get(P::Ax).unwrap();
        assert!(ax.ok() && !ax.possibly_stale, "{ax:?}");
        assert!(matches!(
            b.act(P::Microphone, PermissionAction::Repair),
            Err((ErrorCode::Unsupported, _))
        ));
    }
}
