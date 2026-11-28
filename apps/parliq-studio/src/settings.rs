//! Studio › Settings state (13 §3.3.4) and the agent replies Settings and onboarding share.
//!
//! Studio never writes settings itself: every change is one complete group replaced
//! through the agent's compare-and-set `UpdateSettings` on the revision Studio last read
//! (02b). The agent validates and commits; it applies the revision between gestures, so
//! the next take follows it without a restart. Any committed revision, from Studio or
//! anyone else, arrives as an invalidation and Studio re-reads. A conflict re-reads and
//! says so; a validation error names the field. Neither is swallowed.

use crate::app::{Studio, Tab};
use crate::setup_link::{SetupCall, SetupEvent, SetupReply};
use parliq_core::settings::{
    AudioSettings, CleanupSettings, DeviceSelection, InputSettings, KeyName, OutputStyle,
    SettingsPatch, SettingsV1, WarmWindow,
};
use parliq_core::{LeaseId, ModelId, SettingsRevision};
use parliq_ipc::{
    ErrorCode, InputDeviceView, LoginItemState, ModelAction, ModelProgressView, ModelStage,
    ModelView, PermissionAction, PermissionCapability, PermissionSnapshot,
};
use rune::{TextEdit, Tx};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The live meter (13 §3.3.4, §2.10 step 1): on while the Settings pane is shown or
/// onboarding's microphone row meters, off otherwise (or when Studio closes, which ends
/// the agent's lease with the socket).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum MeterState {
    #[default]
    Off,
    /// `StartMicTest` sent; the lease hasn't come back yet.
    Starting,
    On(LeaseId),
    /// The agent refused or didn't answer; not retried while Studio runs.
    Unavailable(String),
}

#[derive(Clone, Debug, Default)]
pub struct Meter {
    pub state: MeterState,
    pub peak: u16,
    pub rms: u16,
    /// Since the meter started, for the log line and the dev harness.
    pub max_peak: u16,
    pub reports: u32,
}

/// A status line under the form: what was saved, or why it wasn't.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Ok(String),
    Err(String),
}

pub struct SettingsPane {
    /// The agent's current revision and record.
    pub current: Option<(SettingsRevision, SettingsV1)>,
    requested: bool,
    /// The change in flight, for the notice line.
    pub pending: Option<String>,
    pub notice: Option<Notice>,
    pub devices: Vec<InputDeviceView>,
    pub models: Vec<ModelView>,
    pub progress: HashMap<ModelId, ModelProgressView>,
    pub permissions: Option<PermissionSnapshot>,
    /// Settings › General "open at login": the OS's state, as the agent last read it.
    pub login: Option<LoginItemState>,
    /// A login-item change in flight (the toggle shows `saving…`).
    pub login_pending: bool,
    pub meter: Meter,
    /// Permissions: the capability whose `[repair…]` waits for its confirmation.
    pub confirm_repair: Option<PermissionCapability>,
    /// `[fix stale grant]` / onboarding's `[fix stale permissions]`: offer `[repair…]` on
    /// every failing grant, not only the ones the agent reads as possibly stale.
    pub reveal_repair: bool,
    /// The repair in flight; its answer sets the notice.
    pub repairing: Option<PermissionCapability>,
    /// Repairs the agent answered (the dev harness waits on them).
    pub repairs: u32,
    /// Settings › Model: the model whose `[delete]` waits for its confirmation (13 §2.11).
    pub confirm_delete: Option<ModelId>,
    /// Deletes and pauses that landed (the dev harness waits on them).
    pub deleted: u32,
    pub paused: u32,
    /// Settings › Output › per-app style: the bundle ID to add.
    pub new_app: TextEdit,
    /// Settings › Model: the row whose details are open (sources, license page).
    pub expanded: Option<ModelId>,
    /// Settings › Model › add (ADR-111): the pasted Hugging Face link, its listing, and
    /// whether a lookup is on its way.
    pub hf_link: TextEdit,
    pub hf_listing: Option<parliq_ipc::HfListingView>,
    pub hf_busy: bool,
    /// Settings › Model › from disk: the path of a `.gguf` file.
    pub disk_path: TextEdit,
    /// Adds the agent finished (the dev harness waits on them) and refused.
    pub added: u32,
    pub add_refused: u32,
    /// Dev harness: send the next write against an older revision (a CAS conflict).
    pub stale_next: bool,
    /// Counted for the dev harness's waits and the log.
    pub saved: u32,
    pub refused: u32,
    pub conflicts: u32,
    pub reloads: u32,
}

impl Default for SettingsPane {
    fn default() -> Self {
        Self {
            current: None,
            requested: false,
            pending: None,
            notice: None,
            devices: Vec::new(),
            models: Vec::new(),
            progress: HashMap::new(),
            permissions: None,
            login: None,
            login_pending: false,
            meter: Meter::default(),
            confirm_repair: None,
            reveal_repair: false,
            repairing: None,
            repairs: 0,
            confirm_delete: None,
            deleted: 0,
            paused: 0,
            new_app: TextEdit::new(""),
            expanded: None,
            hf_link: TextEdit::new(""),
            hf_listing: None,
            hf_busy: false,
            disk_path: TextEdit::new(""),
            added: 0,
            add_refused: 0,
            stale_next: false,
            saved: 0,
            refused: 0,
            conflicts: 0,
            reloads: 0,
        }
    }
}

impl SettingsPane {
    /// What the form shows: the agent's record, or the defaults while it loads (then
    /// every control is read-only).
    pub fn shown(&self) -> SettingsV1 {
        self.current
            .as_ref()
            .map(|c| c.1.clone())
            .unwrap_or_default()
    }

    pub fn device(&self) -> Option<&InputDeviceView> {
        self.devices.iter().find(|d| d.selected)
    }

    /// Friendly display name for `id` when the model list knows it (screen review 2026-11-28 #5).
    pub fn model_label(&self, id: &ModelId) -> String {
        self.models
            .iter()
            .find(|m| m.model.id == *id)
            .map(crate::settings_view::model_name)
            .unwrap_or(id.as_str())
            .to_owned()
    }

    /// Resolves a setup request's `what` string when it names a registry model id
    /// (e.g. `custom-…` or `use custom-…`) into its display name.
    pub fn resolve_what(&self, what: &str) -> String {
        if let Some(rest) = what.strip_prefix("use ")
            && let Some(m) = self.models.iter().find(|m| m.model.id.as_str() == rest)
        {
            return format!("use {}", crate::settings_view::model_name(m));
        }
        self.models
            .iter()
            .find(|m| m.model.id.as_str() == what)
            .map(|m| crate::settings_view::model_name(m).to_owned())
            .unwrap_or_else(|| what.to_owned())
    }
}

fn send(s: &mut Studio, call: SetupCall) -> bool {
    match s.link.setup() {
        Some(c) => c.send(call),
        None => false,
    }
}

/// First use of Settings or onboarding: read settings, devices, models and permissions.
pub fn ensure_loaded(s: &mut Studio) {
    if s.settings.requested || s.link.setup().is_none() {
        return;
    }
    s.settings.requested = true;
    for call in [
        SetupCall::GetSettings,
        SetupCall::Devices,
        SetupCall::Models,
        SetupCall::Permission {
            capability: PermissionCapability::Microphone,
            action: PermissionAction::Probe,
        },
        SetupCall::LoginItem(None),
    ] {
        send(s, call);
    }
}

/// Settings › General and onboarding's last row: open Parliq at login, or not. The agent
/// registers its own bundle with the OS (ADR-106); the answer is the OS's state.
pub fn set_login(s: &mut Studio, on: bool) {
    tracing::info!(on, "open at login");
    if send(s, SetupCall::LoginItem(Some(on))) {
        s.settings.login_pending = true;
    } else {
        s.settings.notice = Some(Notice::Err("open at login · needs the agent".into()));
    }
}

/// How a login-item state reads in Settings and onboarding.
pub fn login_word(state: Option<LoginItemState>) -> &'static str {
    match state {
        None => "checking…",
        Some(LoginItemState::Enabled) => "on: parliq opens when you log in",
        Some(LoginItemState::Off) => "off",
        Some(LoginItemState::RequiresApproval) => {
            "waiting for you: allow parliq in system settings › general › login items"
        }
        Some(LoginItemState::NotFound) => {
            "macos can't find this parliq: open it from ~/Applications, then try again"
        }
    }
}

/// Replaces one settings group through the agent's compare-and-set. `make` builds the
/// patch from the record Studio shows.
pub fn edit(s: &mut Studio, what: &str, make: impl FnOnce(&SettingsV1) -> SettingsPatch) {
    let Some((rev, cur)) = s.settings.current.clone() else {
        s.settings.notice = Some(Notice::Err(format!(
            "{what} · needs the agent: settings are read-only until it answers"
        )));
        return;
    };
    let mut expected = rev;
    if std::mem::take(&mut s.settings.stale_next) {
        let other = if rev.get() > 1 { rev.get() - 1 } else { 2 };
        expected = SettingsRevision::new(other).unwrap_or(rev);
    }
    let patch = make(&cur);
    tracing::info!(what, expected = expected.get(), "settings change");
    if send(
        s,
        SetupCall::UpdateSettings {
            expected,
            patch: Box::new(patch),
            what: what.to_owned(),
        },
    ) {
        s.settings.pending = Some(what.to_owned());
    } else {
        s.settings.notice = Some(Notice::Err(format!("{what} · needs the agent")));
    }
}

pub fn set_talk_key(s: &mut Studio, key: KeyName) {
    edit(s, "talk key", |c| SettingsPatch {
        input: Some(InputSettings {
            talk_key: parliq_core::settings::TalkKey {
                key,
                ..c.input.talk_key
            },
            ..c.input.clone()
        }),
        ..SettingsPatch::default()
    });
}

pub fn set_input(s: &mut Studio, what: &str, f: impl FnOnce(&mut InputSettings)) {
    edit(s, what, |c| {
        let mut g = c.input.clone();
        f(&mut g);
        SettingsPatch {
            input: Some(g),
            ..SettingsPatch::default()
        }
    });
}

pub fn set_audio(s: &mut Studio, what: &str, f: impl FnOnce(&mut AudioSettings)) {
    edit(s, what, |c| {
        let mut g = c.audio.clone();
        f(&mut g);
        SettingsPatch {
            audio: Some(g),
            ..SettingsPatch::default()
        }
    });
}

pub fn set_warm(s: &mut Studio, w: WarmWindow) {
    set_audio(s, "warm mic", |a| a.warm_window = w);
}

pub fn set_device(s: &mut Studio, uid: Option<String>) {
    set_audio(s, "input device", |a| {
        a.device = match uid {
            Some(uid) => DeviceSelection::Explicit { uid },
            None => DeviceSelection::SystemDefault {
                prefer_non_bluetooth: true,
            },
        };
    });
}

pub fn set_cleanup(s: &mut Studio, what: &str, f: impl FnOnce(&mut CleanupSettings)) {
    edit(s, what, |c| {
        let mut g = c.cleanup.clone();
        f(&mut g);
        SettingsPatch {
            cleanup: Some(g),
            ..SettingsPatch::default()
        }
    });
}

/// Settings › Output › per-app style (13 §3.3.4): an exact bundle-ID rule.
pub fn set_app_style(s: &mut Studio, bundle: &str, style: OutputStyle) {
    let b = bundle.to_owned();
    set_cleanup(s, &format!("style for {bundle}"), move |c| {
        c.per_app_style.insert(b, style);
    });
}

pub fn remove_app(s: &mut Studio, bundle: &str) {
    let b = bundle.to_owned();
    set_cleanup(s, &format!("remove {bundle}"), move |c| {
        c.per_app_style.remove(&b);
    });
}

/// `[add]`: the typed bundle ID as an As I type rule; the agent validates it.
pub fn add_app(s: &mut Studio) {
    let id = s.settings.new_app.text.trim().to_owned();
    if id.is_empty() {
        s.settings.notice = Some(Notice::Err("type an exact bundle ID first".into()));
        return;
    }
    set_app_style(s, &id, OutputStyle::AsIType);
}

/// `[+ frontmost app]` (13 §3.3.4): asks the agent which app the user was in before
/// Studio and adds its exact bundle ID as an As I type rule.
pub fn add_frontmost(s: &mut Studio) {
    if !send(s, SetupCall::Frontmost) {
        s.settings.notice = Some(Notice::Err("frontmost app · needs the agent".into()));
    }
}

pub fn edit_output(
    s: &mut Studio,
    what: &str,
    f: impl FnOnce(&mut parliq_core::settings::OutputSettings),
) {
    edit(s, what, |c| {
        let mut g = c.output.clone();
        f(&mut g);
        SettingsPatch {
            output: Some(g),
            ..SettingsPatch::default()
        }
    });
}

pub fn edit_engine(
    s: &mut Studio,
    what: &str,
    f: impl FnOnce(&mut parliq_core::settings::EngineSettings),
) {
    edit(s, what, |c| {
        let mut g = c.engine.clone();
        f(&mut g);
        SettingsPatch {
            engine: Some(g),
            ..SettingsPatch::default()
        }
    });
}

pub fn edit_retention(
    s: &mut Studio,
    what: &str,
    f: impl FnOnce(&mut parliq_core::settings::RetentionSettings),
) {
    edit(s, what, |c| {
        let mut g = c.retention;
        f(&mut g);
        SettingsPatch {
            retention: Some(g),
            ..SettingsPatch::default()
        }
    });
}

pub fn permission(s: &mut Studio, capability: PermissionCapability, action: PermissionAction) {
    if !send(s, SetupCall::Permission { capability, action }) {
        s.settings.notice = Some(Notice::Err("permissions · needs the agent".into()));
    }
}

/// `[repair…]` asks first (13 §2.10: it names the service and bundle); `None` cancels.
pub fn ask_repair(s: &mut Studio, cap: Option<PermissionCapability>) {
    s.settings.confirm_repair = cap;
}

/// The confirmed repair: the agent resets this one grant for its own bundle and asks
/// again (08). Studio never touches TCC itself.
pub fn repair(s: &mut Studio, cap: PermissionCapability) {
    s.settings.confirm_repair = None;
    tracing::info!(?cap, "permission repair confirmed");
    if send(
        s,
        SetupCall::Permission {
            capability: cap,
            action: PermissionAction::Repair,
        },
    ) {
        s.settings.repairing = Some(cap);
    } else {
        s.settings.notice = Some(Notice::Err("permissions · needs the agent".into()));
    }
}

/// `[get]`, `[verify]`, `[pause]`, `[resume]` and the confirmed `[delete]` on a catalogue
/// model (13 §2.11). The agent does the work; progress and the new list come back.
pub fn model_action(s: &mut Studio, view: &ModelView, action: ModelAction) {
    if action == ModelAction::Delete {
        s.settings.confirm_delete = None;
    }
    let call = SetupCall::Model {
        model: view.model.clone(),
        expected: view.revision,
        action,
    };
    if !send(s, call) {
        s.settings.notice = Some(Notice::Err("model · needs the agent".into()));
        return;
    }
    s.settings.notice = None;
    tracing::info!(model = %view.model.id, ?action, "model action");
    if matches!(
        action,
        ModelAction::Download | ModelAction::Resume | ModelAction::Verify
    ) {
        let done = match view.availability {
            parliq_ipc::ModelAvailability::Partial { present_bytes, .. } => Some(present_bytes),
            _ => None,
        };
        s.settings.progress.insert(
            view.model.id.clone(),
            ModelProgressView {
                stage: ModelStage::Queued,
                completed_bytes: done,
                total_bytes: Some(view.bytes),
                bytes_per_second: None,
                error: None,
            },
        );
    }
}

/// `[use]` (13 §2.11) and Labs' `Make active`: the agent saves `engine.daily_model` as a
/// revision and switches at the next take; it refuses a model it can't run.
pub fn use_model(s: &mut Studio, model: parliq_ipc::ModelKey) {
    let name = s.settings.model_label(&model.id);
    let Some((rev, _)) = s.settings.current.clone() else {
        s.settings.notice = Some(Notice::Err(format!(
            "use {name} · needs the agent: settings are read-only until it answers"
        )));
        return;
    };
    tracing::info!(model = %model.id, expected = rev.get(), "use model");
    let what = format!("use {name}");
    if send(
        s,
        SetupCall::SelectDaily {
            model,
            expected: rev,
        },
    ) {
        s.settings.notice = None;
        s.settings.pending = Some(what);
    } else {
        s.settings.notice = Some(Notice::Err(format!("{what} · needs the agent")));
    }
}

/// The language under the model (`None` = auto), for models that take a hint.
pub fn set_language(s: &mut Studio, language: Option<String>) {
    let what = format!("language {}", language.as_deref().unwrap_or("auto"));
    edit_engine(s, &what, move |e| e.language = language);
}

/// A row's details (published figures with their sources, the license page).
pub fn toggle_details(s: &mut Studio, id: ModelId) {
    s.settings.expanded = match &s.settings.expanded {
        Some(cur) if *cur == id => None,
        _ => Some(id),
    };
}

/// `[look up]`: the agent resolves the pasted link to a commit and lists its `.gguf` files.
pub fn resolve_hf(s: &mut Studio) {
    let link = s.settings.hf_link.text.trim().to_owned();
    if link.is_empty() {
        s.settings.notice = Some(Notice::Err(
            "paste a hugging face link first (https://huggingface.co/<org>/<repo>)".into(),
        ));
        return;
    }
    if send(s, SetupCall::ResolveHf(link)) {
        // screen review 2026-11-28 #5: clear any stale notice from an earlier attempt.
        s.settings.notice = None;
        s.settings.hf_busy = true;
        s.settings.hf_listing = None;
    } else {
        s.settings.notice = Some(Notice::Err("hugging face link · needs the agent".into()));
    }
}

/// `[add]` on one listed file: pinned to the listing's commit (trust on first use).
pub fn add_hf(s: &mut Studio, path: &str) {
    let Some(l) = s.settings.hf_listing.clone() else {
        return;
    };
    tracing::info!(repo = %l.repo, commit = %l.commit, path, "add from hugging face");
    if send(
        s,
        SetupCall::AddHf {
            repo: l.repo,
            commit: l.commit,
            path: path.to_owned(),
        },
    ) {
        s.settings.notice = None;
    } else {
        s.settings.notice = Some(Notice::Err("add · needs the agent".into()));
    }
}

/// `[add from disk]`: the agent reads the named `.gguf`, checks and copies it.
pub fn import_file(s: &mut Studio) {
    let path = s.settings.disk_path.text.trim().to_owned();
    if path.is_empty() {
        s.settings.notice = Some(Notice::Err(
            "type the full path of a .gguf file first".into(),
        ));
        return;
    }
    if send(s, SetupCall::ImportFile(path)) {
        s.settings.notice = None;
    } else {
        s.settings.notice = Some(Notice::Err("add from disk · needs the agent".into()));
    }
}

/// `[delete]` asks first (13 §2.11: confirmation with the freed size); the model in use
/// has no delete.
pub fn ask_delete(s: &mut Studio, id: Option<ModelId>) {
    s.settings.confirm_delete = id;
}

/// The onboarding checklist polls permissions at 1 Hz while visible (13 §3.3.6).
const POLL: Duration = Duration::from_secs(1);

/// Before every frame: agent replies for Settings and onboarding, and onboarding's poll.
pub fn poll(s: &mut Studio, tx: &mut Tx) -> bool {
    // Settings, onboarding, History's re-run chooser and Labs' Make active all read the
    // model list and settings: load them once, whatever tab opens first.
    ensure_loaded(s);
    let mut changed = false;
    if let Some(o) = s.onboarding.as_mut()
        && o.poll_at.is_none_or(|t| t.elapsed() >= POLL)
    {
        o.poll_at = Some(Instant::now());
        send(
            s,
            SetupCall::Permission {
                capability: PermissionCapability::Microphone,
                action: PermissionAction::Probe,
            },
        );
    }
    if s.onboarding.is_some() {
        tx.wake_after(POLL);
    }
    let replies = s.link.setup().map(|c| c.drain()).unwrap_or_default();
    for r in replies {
        changed = true;
        apply(s, r);
    }
    changed |= drive_meter(s);
    if let Some(o) = s.onboarding.as_mut() {
        changed |= o.tick(&s.settings, tx);
    }
    changed
}

/// Whether the live meter should run: while the Settings pane is shown, or while
/// onboarding's microphone row shows it (granted, before "try it").
pub fn meter_wanted(s: &Studio) -> bool {
    match &s.onboarding {
        Some(o) => o.meter_wanted(&s.settings),
        None => s.tab == Tab::Settings,
    }
}

/// Starts the live meter while [`meter_wanted`] and stops it when not.
fn drive_meter(s: &mut Studio) -> bool {
    let want = meter_wanted(s);
    match (&s.settings.meter.state, want) {
        (MeterState::Off, true) if s.link.setup().is_some() => {
            let device = s.settings.shown().audio.device;
            if send(s, SetupCall::StartMeter(device)) {
                s.settings.meter = Meter {
                    state: MeterState::Starting,
                    ..Meter::default()
                };
                return true;
            }
            false
        }
        (MeterState::On(lease), false) => {
            let lease = *lease;
            send(s, SetupCall::StopMeter(lease));
            let m = &s.settings.meter;
            tracing::info!(
                reports = m.reports,
                max_peak = m.max_peak,
                "mic meter stopped"
            );
            s.settings.meter.state = MeterState::Off;
            true
        }
        _ => false,
    }
}

/// Agent events for Settings and onboarding (from `AgentLink::poll`).
pub fn on_event(s: &mut Studio, e: SetupEvent) {
    match e {
        SetupEvent::SettingsChanged => {
            // Live invalidation (02b): whoever committed, re-read; the daily model may have
            // changed (`[use]`, Labs' Make active), so the list too.
            send(s, SetupCall::GetSettings);
            send(s, SetupCall::Models);
        }
        SetupEvent::Permissions(p) => s.settings.permissions = Some(p),
        SetupEvent::Meter { lease, peak, rms } => {
            let m = &mut s.settings.meter;
            if m.state == MeterState::On(lease) {
                if m.reports == 0 {
                    tracing::info!(peak, rms, "mic meter first level");
                }
                m.peak = peak;
                m.rms = rms;
                m.max_peak = m.max_peak.max(peak);
                m.reports += 1;
            }
        }
        SetupEvent::ModelAdded {
            source,
            model,
            error,
        } => {
            match (model, error) {
                (Some(k), _) => {
                    s.settings.added += 1;
                    s.settings.hf_listing = None;
                    // screen review 2026-11-28 #5: never show raw `custom-<16hex>` ids in
                    // user-facing notices; fall back to `source` until the model list refreshes.
                    let label = s.settings.model_label(&k.id);
                    let notice = if label == k.id.as_str() && label.starts_with("custom-") {
                        format!("added {source}")
                    } else {
                        format!("added {label} from {source}")
                    };
                    s.settings.notice = Some(Notice::Ok(notice));
                }
                (None, e) => {
                    s.settings.add_refused += 1;
                    s.settings.notice = Some(Notice::Err(format!(
                        "! add {source}: {}",
                        e.unwrap_or_else(|| "refused".into())
                    )));
                }
            }
            send(s, SetupCall::Models);
        }
        SetupEvent::ModelProgress { model, state } => {
            let end = matches!(
                state.stage,
                ModelStage::Ready | ModelStage::Failed | ModelStage::Paused
            );
            let name = s.settings.model_label(&model.id);
            if state.stage == ModelStage::Paused {
                s.settings.paused += 1;
                s.settings.notice = Some(Notice::Ok(format!(
                    "{name} · paused at {} · resume continues from there",
                    crate::settings_view::mb(state.completed_bytes.unwrap_or(0))
                )));
            }
            if let Some(e) = &state.error {
                s.settings.notice = Some(Notice::Err(format!("{name} · {e}")));
            }
            s.settings.progress.insert(model.id, state);
            if end {
                send(s, SetupCall::Models);
            }
        }
    }
}

fn apply(s: &mut Studio, r: SetupReply) {
    let p = &mut s.settings;
    match r {
        SetupReply::Settings { revision, settings } => {
            let first = p.current.is_none();
            p.current = Some((revision, *settings));
            p.reloads += 1;
            tracing::info!(revision = revision.get(), first, "settings read");
        }
        SetupReply::Saved { revision, what } => {
            p.saved += 1;
            p.pending = None;
            let what_label = p.resolve_what(&what);
            p.notice = Some(Notice::Ok(format!(
                "{what_label}: saved · revision {revision}"
            )));
            tracing::info!(revision, what, "settings saved by the agent");
            // The invalidation re-reads too; this covers a lost event.
            send(s, SetupCall::GetSettings);
        }
        SetupReply::Refused { what, message, .. } if what == "mic meter" => {
            p.meter.state = MeterState::Unavailable(message);
        }
        SetupReply::Refused {
            what,
            code,
            current_revision,
            message,
        } => {
            p.pending = None;
            p.login_pending = false;
            let adding = what == "hugging face link" || what.starts_with("add");
            if adding {
                p.hf_busy = false;
                p.add_refused += 1;
            }
            let what_label = p.resolve_what(&what);
            let line = format_refusal(&what_label, code, current_revision, &message, adding);
            match code {
                ErrorCode::Conflict => p.conflicts += 1,
                _ => p.refused += 1,
            }
            tracing::info!(?code, what, %message, "agent refused a setup request");
            if p.repairing
                .is_some_and(|c| format!("{c:?}").to_lowercase() == what)
            {
                p.repairing = None;
            }
            // A refused model job never started: drop its queued placeholder.
            p.progress
                .retain(|id, g| !(id.as_str() == what && g.stage == ModelStage::Queued));
            p.notice = Some(Notice::Err(line));
            if code == ErrorCode::Conflict {
                send(s, SetupCall::GetSettings);
            }
        }
        SetupReply::Permissions(snap) => {
            // A repair's answer: what to do next is in the capability's reason.
            if let Some(cap) = p.repairing.take() {
                p.repairs += 1;
                let next = snap
                    .get(cap)
                    .and_then(|v| v.reason.clone())
                    .unwrap_or_else(|| "repaired".into());
                tracing::info!(next = %next, "permission repair answered");
                p.notice = Some(Notice::Ok(next));
            }
            p.permissions = Some(snap);
        }
        SetupReply::Devices(d) => p.devices = d,
        SetupReply::Models(m) => {
            // A finished job's progress gives way to the registry state.
            for v in &m {
                if !matches!(v.availability, parliq_ipc::ModelAvailability::Busy)
                    && p.progress.get(&v.model.id).is_some_and(|g| {
                        matches!(
                            g.stage,
                            ModelStage::Ready | ModelStage::Queued | ModelStage::Paused
                        )
                    })
                {
                    p.progress.remove(&v.model.id);
                }
            }
            p.models = m;
        }
        SetupReply::ModelStarted(m) => tracing::info!(model = %m.id, "model job accepted"),
        SetupReply::HfListing(l) => {
            tracing::info!(repo = %l.repo, commit = %l.commit, files = l.files.len(), "hugging face listing");
            p.hf_busy = false;
            p.notice = Some(Notice::Ok(format!(
                "{} @ {} · {} .gguf file{} · pinned to this commit when you add one",
                l.repo,
                &l.commit[..7.min(l.commit.len())],
                l.files.len(),
                if l.files.len() == 1 { "" } else { "s" }
            )));
            p.hf_listing = Some(l);
        }
        SetupReply::AddStarted(what) => {
            tracing::info!(what, "model add accepted");
            p.notice = Some(Notice::Ok(format!("{what}: checking…")));
        }
        SetupReply::MeterLease(lease) => {
            if meter_wanted(s) && s.settings.meter.state == MeterState::Starting {
                tracing::info!("mic meter started");
                s.settings.meter.state = MeterState::On(lease);
            } else {
                // The pane closed while the lease was on its way.
                send(s, SetupCall::StopMeter(lease));
                s.settings.meter.state = MeterState::Off;
            }
        }
        SetupReply::MeterStopped => {}
        SetupReply::Frontmost { bundle_id, name } => {
            tracing::info!(bundle = %bundle_id, %name, "frontmost app");
            let has = s
                .settings
                .shown()
                .cleanup
                .per_app_style
                .contains_key(&bundle_id);
            if has {
                s.settings.notice = Some(Notice::Ok(format!(
                    "{name} ({bundle_id}) already has a rule · change its style below"
                )));
            } else {
                let b = bundle_id.clone();
                set_cleanup(s, &format!("add {name} ({bundle_id})"), move |c| {
                    c.per_app_style.insert(b, OutputStyle::AsIType);
                });
            }
        }
        SetupReply::ModelDeleted { model, freed_bytes } => {
            p.deleted += 1;
            p.progress.remove(&model.id);
            let name = p.model_label(&model.id);
            // The agent removed what the registry owns, so the row reads `not installed` in
            // the frame that shows the notice; the re-read below brings the new revision.
            let row_updated = match p.models.iter_mut().find(|v| v.model.id == model.id) {
                Some(v) => {
                    v.availability = parliq_ipc::ModelAvailability::Missing;
                    true
                }
                None => false,
            };
            tracing::info!(model = %model.id, freed_bytes, row_updated, "model deleted");
            p.notice = Some(Notice::Ok(format!(
                "deleted {name} · {} freed",
                crate::settings_view::mb(freed_bytes)
            )));
            send(s, SetupCall::Models);
        }
        SetupReply::LoginItem { state, changed } => {
            p.login = Some(state);
            if changed {
                p.login_pending = false;
                p.notice = Some(Notice::Ok(format!(
                    "open at login: {}",
                    login_word(Some(state))
                )));
            }
        }
        SetupReply::Take(d) => {
            if let Some(o) = s.onboarding.as_mut() {
                o.try_detail(d);
            }
        }
        SetupReply::Failed { what, message } if what == "mic meter" => {
            p.meter.state = MeterState::Unavailable(message);
        }
        SetupReply::Failed { what, message } => {
            p.pending = None;
            p.login_pending = false;
            p.hf_busy = false;
            let what_label = p.resolve_what(&what);
            p.notice = Some(Notice::Err(format!("! {what_label}: {message}")));
        }
    }
}

/// User-facing notice for a refused setup call: plain English, never raw `ErrorCode` names
/// like `Precondition ·` (screen review 2026-11-28 #5).
fn format_refusal(
    what: &str,
    code: ErrorCode,
    current_revision: Option<u64>,
    message: &str,
    adding: bool,
) -> String {
    match code {
        ErrorCode::Conflict => format!(
            "! {what}: settings changed elsewhere (revision {}); reloaded, nothing saved",
            current_revision.unwrap_or(0)
        ),
        ErrorCode::InvalidArgument if adding => format!("! {what}: {message}"),
        ErrorCode::InvalidArgument => format!("! {what}: not saved · {message}"),
        _ => format!("! {what}: {message}"),
    }
}

/// Onboarding's "try it": a take committed while the checklist is visible.
pub fn take_committed(s: &mut Studio, take: parliq_core::TakeId) {
    let want = s
        .onboarding
        .as_mut()
        .is_some_and(|o| o.take_committed(take));
    if want {
        send(s, SetupCall::Take(take));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parliq_core::Sha256;
    use parliq_ipc::{ModelAvailability, ModelKey};

    // screen review 2026-11-28 #5: refusal notices omit raw ErrorCode names like
    // `Precondition ·`, and model ids resolve to display names.
    #[test]
    fn refusal_and_model_label_use_plain_display_names() {
        let mut pane = SettingsPane::default();
        pane.models.push(ModelView {
            model: ModelKey {
                id: ModelId::new("custom-1234567890abcdef").unwrap(),
                sha256: Sha256([1; 32]),
            },
            display_name: "Whisper Tiny (Q5_1)".into(),
            revision: 1,
            runtime: "gguf".into(),
            languages: vec!["en".into()],
            bytes: 32_000_000,
            availability: ModelAvailability::Ready {
                receipt_current: true,
            },
            daily: true,
            runnable: true,
            needs: None,
            adapter_id: "transcribe-cpp-gguf".into(),
            family: "whisper".into(),
            streams: false,
            language_choices: vec![],
            license: "MIT".into(),
            published: vec![],
            speed: None,
            source_url: None,
            added: Some("hugging face".into()),
        });
        assert_eq!(
            pane.resolve_what("custom-1234567890abcdef"),
            "Whisper Tiny (Q5_1)"
        );
        assert_eq!(
            pane.resolve_what("use custom-1234567890abcdef"),
            "use Whisper Tiny (Q5_1)"
        );
        let msg = format_refusal(
            "Whisper Tiny (Q5_1)",
            ErrorCode::Precondition,
            None,
            "Whisper Tiny (Q5_1) is the model in use; it can't be deleted",
            false,
        );
        assert!(!msg.contains("Precondition"), "{msg}");
        assert!(msg.contains("Whisper Tiny (Q5_1)"), "{msg}");
    }
}
