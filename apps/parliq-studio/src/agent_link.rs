//! Studio → agent requests (02b Studio IPC). Studio never mutates History itself: re-run,
//! pin, delete and held-edit actions are agent requests, and live status comes from the
//! agent. [`IpcAgent`] sends them over the agent's socket from a worker thread (the UI
//! thread never waits) and turns the agent's events into [`LinkEvent`]s. Without an agent,
//! [`Disconnected`] answers every request with [`LinkError::NotConnected`], and the view
//! says so instead of pretending.

use crate::ipc_client::{CALL_TIMEOUT, Client, refused};
use crate::setup_link::SetupEvent;
use parliq_core::{PatchId, Sha256, TakeId, TranscriptVersionId};
use parliq_ipc::{
    DeleteImpact, EntityRef, HeldAction, HistoryEntity, IpcEvent, IpcRequest, IpcResponse,
    PurgeScope, RerunKind, RerunSpec, SettingsBasis, StatusDelta, StatusSnapshot, StudioTab,
    StudioUiState, Topic,
};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A History mutation, mirroring the 02b request it becomes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentRequest {
    /// `IpcRequest::Rerun { take, expected, spec }`: `RerunKind::Speech` with
    /// `SettingsBasis::Current` (re-transcribe with the current model, then clean up; v1
    /// replaces the preview, ADR-032).
    /// `model`: a chosen installed model; `None` = the daily one (13 §2.12 step 5).
    Rerun {
        take: TakeId,
        expected: u64,
        model: Option<parliq_ipc::ModelKey>,
    },
    /// `IpcRequest::SetPin { entity: Take, expected, pinned }`.
    SetPin {
        take: TakeId,
        expected: u64,
        pinned: bool,
    },
    /// `IpcRequest::PreviewDelete { entity: Take }`: fetches linked draft and bench-run
    /// counts plus the impact digest to display in the confirmation (02b rule 4).
    PreviewDelete { take: TakeId },
    /// `IpcRequest::DeleteHistory` using the digest already previewed and confirmed.
    Delete {
        take: TakeId,
        expected: u64,
        impact: Sha256,
    },
    /// `IpcRequest::ResolveHeld { version, expected, patch, action: Copy }`: the agent
    /// stores the override as a new version; Studio then copies its text (13 §2.6).
    ApplyHeld {
        take: TakeId,
        version: TranscriptVersionId,
        expected: u64,
        patch: PatchId,
    },
}

impl AgentRequest {
    pub fn what(&self) -> &'static str {
        match self {
            AgentRequest::Rerun { .. } => "re-run",
            AgentRequest::SetPin { pinned: true, .. } => "pin to bench",
            AgentRequest::SetPin { pinned: false, .. } => "unpin",
            AgentRequest::PreviewDelete { .. } => "preview delete",
            AgentRequest::Delete { .. } => "delete",
            AgentRequest::ApplyHeld { .. } => "apply held edit",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("needs the agent: Parliq isn't running or its socket didn't answer")]
    NotConnected,
}

/// The agent's live status for the header (02b `StatusSnapshot`), as Studio shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentStatus {
    /// e.g. `agent · warm · mic on`.
    pub line: String,
}

/// What the agent told Studio since the last poll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkEvent {
    /// A request finished: `Ok` with the entity the agent named, or why it was refused.
    Done {
        req: AgentRequest,
        result: Result<Option<EntityRef>, String>,
    },
    /// `PreviewDelete` answered: linked drafts/bench-run counts and confirmation digest.
    DeletePreview {
        take: TakeId,
        result: Result<DeleteImpact, String>,
    },
    /// History changed (a take committed, a version arrived, a resnapshot): re-read.
    HistoryChanged { take: Option<TakeId> },
    /// A take was deleted: drop what Studio holds of it, audio included (02b rule 2).
    Gone(TakeId),
    /// A take's audio expired: drop its cached playback WAV (02b rule 2).
    AudioGone(TakeId),
    /// Menu › Open Studio while Studio runs: switch tab, then acknowledge.
    Navigate(StudioTab),
    /// A Labs run's progress (02b `BenchProgress`).
    Bench {
        run: String,
        state: parliq_ipc::bench::BenchProgressView,
    },
    /// Bench rows changed in the store: re-read the runs list.
    BenchChanged,
    /// The vocabulary library changed (a save from Studio or elsewhere): re-read it.
    VocabularyChanged,
    /// The agent went away.
    Lost,
    /// Settings and onboarding events (settings revisions, permissions, model progress).
    Setup(crate::setup_link::SetupEvent),
}

pub trait AgentLink {
    /// Sends a mutation. `Ok` means it was sent; its outcome arrives as
    /// [`LinkEvent::Done`], and the change itself as [`LinkEvent::HistoryChanged`].
    fn request(&mut self, req: AgentRequest) -> Result<(), LinkError>;
    /// The latest status, if connected.
    fn status(&self) -> Option<AgentStatus>;
    /// Events since the last poll (UI thread, never blocks).
    fn poll(&mut self) -> Vec<LinkEvent> {
        Vec::new()
    }
    /// The UI state saved at the last close (13 §3.3.1), if the agent kept one.
    fn saved_state(&mut self) -> Option<StudioUiState> {
        None
    }
    /// Sends the UI state on close; waits briefly (the process is about to exit).
    fn save_state(&mut self, _state: StudioUiState) {}
    /// Agent events wake the UI through this.
    fn set_waker(&mut self, _waker: rune::Waker) {}
    /// The agent connection, for tabs that run their own request worker (Vocabulary).
    fn client(&self) -> Option<Arc<Client>> {
        None
    }
    /// Settings and onboarding calls, when connected.
    fn setup(&self) -> Option<&crate::setup_link::SetupClient> {
        None
    }
}

/// No agent connection (dev runs against a seeded database, or the agent isn't running).
pub struct Disconnected;

impl AgentLink for Disconnected {
    fn request(&mut self, req: AgentRequest) -> Result<(), LinkError> {
        tracing::info!(?req, "agent request not sent: IPC not connected");
        Err(LinkError::NotConnected)
    }
    fn status(&self) -> Option<AgentStatus> {
        None
    }
}

enum Work {
    Req(AgentRequest),
    /// Async `GetStatus` after `IpcEvent::Resnapshot` so the UI thread never blocks on IPC.
    RefreshStatus,
}

/// The agent over IPC.
pub struct IpcAgent {
    client: Arc<Client>,
    work: Sender<Work>,
    done: Arc<Mutex<VecDeque<LinkEvent>>>,
    refreshed_status: Arc<Mutex<Option<StatusSnapshot>>>,
    status: Option<StatusSnapshot>,
    lost: bool,
    setup: crate::setup_link::SetupClient,
}

impl IpcAgent {
    /// Subscribes to History and status and starts the request worker.
    pub fn start(client: Arc<Client>) -> Result<Self, String> {
        let status = match client.call(IpcRequest::GetStatus, CALL_TIMEOUT)? {
            IpcResponse::Status(s) => Some(s),
            _ => None,
        };
        let sub = client.call(
            IpcRequest::Subscribe {
                after_status_revision: status.as_ref().map(|s| s.status_revision),
                topics: vec![
                    Topic::History,
                    Topic::Status,
                    Topic::Bench,
                    Topic::Vocabulary,
                    Topic::Settings,
                    Topic::Permissions,
                    Topic::Models,
                ],
            },
            CALL_TIMEOUT,
        )?;
        if let Some(m) = refused(&sub) {
            return Err(m);
        }
        let (work, rx) = mpsc::channel::<Work>();
        let done: Arc<Mutex<VecDeque<LinkEvent>>> = Arc::default();
        let refreshed_status: Arc<Mutex<Option<StatusSnapshot>>> = Arc::default();
        let (c, d, st) = (client.clone(), done.clone(), refreshed_status.clone());
        std::thread::Builder::new()
            .name("studio-agent".into())
            .spawn(move || {
                for item in rx {
                    match item {
                        Work::Req(AgentRequest::PreviewDelete { take }) => {
                            let result = preview_delete(&c, take);
                            if let Ok(mut q) = d.lock() {
                                q.push_back(LinkEvent::DeletePreview { take, result });
                            }
                        }
                        Work::Req(req) => {
                            let result = perform(&c, &req);
                            if let Ok(mut q) = d.lock() {
                                q.push_back(LinkEvent::Done { req, result });
                            }
                        }
                        Work::RefreshStatus => {
                            if let Ok(IpcResponse::Status(s)) =
                                c.call(IpcRequest::GetStatus, Duration::from_secs(2))
                                && let Ok(mut slot) = st.lock()
                            {
                                *slot = Some(s);
                            }
                        }
                    }
                    // The reply itself woke nothing: the outcome is a UI change.
                    c.wake();
                }
            })
            .map_err(|e| e.to_string())?;
        let setup = crate::setup_link::SetupClient::start(client.clone())?;
        let a = Self {
            client,
            work,
            done,
            refreshed_status,
            status,
            lost: false,
            setup,
        };
        // A navigation still pending from before this Studio connected is for it.
        if let Some(n) = a.status.as_ref().and_then(|s| s.navigation) {
            a.ack(n.ticket);
        }
        Ok(a)
    }

    fn ack(&self, ticket: u64) {
        let c = self.client.clone();
        // Off the UI thread; the outcome doesn't matter (status drops it on Ack).
        let _ = std::thread::Builder::new()
            .name("studio-ack".into())
            .spawn(move || {
                let _ = c.call(IpcRequest::AckNavigation { ticket }, CALL_TIMEOUT);
            });
    }

    fn apply_delta(&mut self, d: &StatusDelta) {
        if let Some(s) = self.status.as_mut() {
            if let Some(r) = d.residency {
                s.residency = r;
            }
            if let Some(r) = d.settings_revision {
                s.settings_revision = r;
            }
            if let Some(m) = d.mic_live {
                s.mic_live = m;
            }
        }
    }
}

fn preview_delete(c: &Client, take: TakeId) -> Result<DeleteImpact, String> {
    let resp = c.call(
        IpcRequest::PreviewDelete {
            entity: HistoryEntity::Take(take),
        },
        CALL_TIMEOUT,
    )?;
    if let Some(m) = refused(&resp) {
        return Err(m);
    }
    match resp {
        IpcResponse::DeletePreview(impact) => Ok(impact),
        _ => Err("unexpected reply".into()),
    }
}

/// One mutation, blocking on the worker thread.
fn perform(c: &Client, req: &AgentRequest) -> Result<Option<EntityRef>, String> {
    let call = |r: IpcRequest| -> Result<IpcResponse, String> {
        let resp = c.call(r, CALL_TIMEOUT)?;
        match refused(&resp) {
            Some(m) => Err(m),
            None => Ok(resp),
        }
    };
    let ack = |r: IpcResponse| match r {
        IpcResponse::Ack { entity, .. } => Ok(entity),
        _ => Err("unexpected reply".to_owned()),
    };
    match *req {
        AgentRequest::Rerun {
            take,
            expected,
            ref model,
        } => ack(call(IpcRequest::Rerun {
            take,
            expected,
            spec: RerunSpec {
                kind: RerunKind::Speech,
                basis: SettingsBasis::Current,
                source_version: None,
                model: model.clone(),
                style: None,
            },
        })?),
        AgentRequest::SetPin {
            take,
            expected,
            pinned,
        } => ack(call(IpcRequest::SetPin {
            entity: HistoryEntity::Take(take),
            expected,
            pinned,
        })?),
        AgentRequest::PreviewDelete { .. } => Err("preview handled separately".into()),
        AgentRequest::Delete {
            take,
            expected,
            impact,
        } => ack(call(IpcRequest::DeleteHistory {
            entity: HistoryEntity::Take(take),
            expected,
            impact,
        })?),
        AgentRequest::ApplyHeld {
            version,
            expected,
            patch,
            ..
        } => ack(call(IpcRequest::ResolveHeld {
            version,
            expected,
            patch,
            action: HeldAction::Copy,
        })?),
    }
}

/// Translates one IPC event into zero or more [`LinkEvent`]s without blocking the UI thread.
/// Multi-topic `StoreChanged` emits an event for every subscribed topic it names.
fn translate_event(
    e: IpcEvent,
    out: &mut Vec<LinkEvent>,
    deltas: &mut Vec<StatusDelta>,
    acks: &mut Vec<u64>,
    refresh_status: &mut bool,
) {
    match e {
        IpcEvent::TakeCommitted { take, .. } => {
            out.push(LinkEvent::HistoryChanged { take: Some(take) });
        }
        IpcEvent::StoreChanged { topics, .. } => {
            if topics.contains(&Topic::History) {
                out.push(LinkEvent::HistoryChanged { take: None });
            }
            if topics.contains(&Topic::Vocabulary) {
                out.push(LinkEvent::VocabularyChanged);
            }
            if topics.contains(&Topic::Settings) {
                out.push(LinkEvent::Setup(SetupEvent::SettingsChanged));
            }
            if topics.contains(&Topic::Bench) {
                out.push(LinkEvent::BenchChanged);
            }
        }
        IpcEvent::Tombstoned {
            entity: EntityRef::Take(t),
            scope: PurgeScope::Audio,
            ..
        } => out.push(LinkEvent::AudioGone(t)),
        IpcEvent::Tombstoned {
            entity: EntityRef::Take(t),
            ..
        } => out.push(LinkEvent::Gone(t)),
        IpcEvent::Resnapshot { .. } => {
            *refresh_status = true;
            out.push(LinkEvent::HistoryChanged { take: None });
            out.push(LinkEvent::VocabularyChanged);
            out.push(LinkEvent::Setup(SetupEvent::SettingsChanged));
            out.push(LinkEvent::BenchChanged);
        }
        IpcEvent::PermissionChanged { snapshot, .. } => {
            out.push(LinkEvent::Setup(SetupEvent::Permissions(snapshot)));
        }
        IpcEvent::ModelProgress { model, state, .. } => {
            out.push(LinkEvent::Setup(SetupEvent::ModelProgress { model, state }));
        }
        IpcEvent::ModelAdded {
            source,
            model,
            error,
            ..
        } => {
            out.push(LinkEvent::Setup(SetupEvent::ModelAdded {
                source,
                model,
                error,
            }));
        }
        IpcEvent::MicMeter { lease, peak, rms } => {
            out.push(LinkEvent::Setup(SetupEvent::Meter { lease, peak, rms }));
        }
        IpcEvent::StatusChanged { delta, .. } => deltas.push(delta),
        IpcEvent::BenchProgress { run, state, .. } => {
            out.push(LinkEvent::Bench { run, state });
        }
        IpcEvent::Navigate { ticket, tab } => {
            acks.push(ticket);
            out.push(LinkEvent::Navigate(tab));
        }
        _ => {}
    }
}

impl AgentLink for IpcAgent {
    fn request(&mut self, req: AgentRequest) -> Result<(), LinkError> {
        if self.lost || !self.client.alive() {
            return Err(LinkError::NotConnected);
        }
        tracing::info!(what = req.what(), "agent request");
        self.work
            .send(Work::Req(req))
            .map_err(|_| LinkError::NotConnected)
    }

    fn status(&self) -> Option<AgentStatus> {
        let s = self.status.as_ref()?;
        if self.lost {
            return Some(AgentStatus {
                line: "agent disconnected · History is read-only".into(),
            });
        }
        let residency = format!("{:?}", s.residency).to_lowercase();
        let mic = if s.mic_live { "mic on" } else { "mic off" };
        Some(AgentStatus {
            line: format!(
                "agent · {residency} · {mic} · settings r{}",
                s.settings_revision.get()
            ),
        })
    }

    fn poll(&mut self) -> Vec<LinkEvent> {
        if let Ok(mut slot) = self.refreshed_status.lock()
            && let Some(s) = slot.take()
        {
            self.status = Some(s);
        }
        let mut out: Vec<LinkEvent> = self
            .done
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        let mut deltas = Vec::new();
        let mut acks = Vec::new();
        let mut refresh_status = false;
        for e in self.client.drain_events() {
            translate_event(e, &mut out, &mut deltas, &mut acks, &mut refresh_status);
        }
        for d in &deltas {
            self.apply_delta(d);
        }
        for ticket in acks {
            self.ack(ticket);
        }
        if refresh_status {
            let _ = self.work.send(Work::RefreshStatus);
        }
        if !self.lost && !self.client.alive() {
            self.lost = true;
            out.push(LinkEvent::Lost);
        }
        out
    }

    fn set_waker(&mut self, waker: rune::Waker) {
        self.client.set_waker(waker);
    }

    fn client(&self) -> Option<Arc<Client>> {
        (!self.lost).then(|| self.client.clone())
    }

    fn setup(&self) -> Option<&crate::setup_link::SetupClient> {
        (!self.lost).then_some(&self.setup)
    }

    fn saved_state(&mut self) -> Option<StudioUiState> {
        match self
            .client
            .call(IpcRequest::GetStudioState, Duration::from_secs(2))
        {
            Ok(IpcResponse::StudioState(s)) => s,
            _ => None,
        }
    }

    fn save_state(&mut self, state: StudioUiState) {
        if self.client.alive() {
            let _ = self.client.call(
                IpcRequest::SaveStudioState { state },
                Duration::from_millis(500),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // review 2026-11-28 C15: StoreChanged must dispatch every topic it contains (not only
    // the first matching arm), and Resnapshot requests an async status refresh without
    // blocking the UI thread.
    #[test]
    fn translate_event_handles_all_store_changed_topics_and_async_resnapshot() {
        let mut out = Vec::new();
        let mut deltas = Vec::new();
        let mut acks = Vec::new();
        let mut refresh = false;

        translate_event(
            IpcEvent::StoreChanged {
                commit_revision: 5,
                topics: vec![
                    Topic::History,
                    Topic::Vocabulary,
                    Topic::Settings,
                    Topic::Bench,
                ],
            },
            &mut out,
            &mut deltas,
            &mut acks,
            &mut refresh,
        );
        assert!(out.contains(&LinkEvent::HistoryChanged { take: None }));
        assert!(out.contains(&LinkEvent::VocabularyChanged));
        assert!(out.contains(&LinkEvent::Setup(SetupEvent::SettingsChanged)));
        assert!(out.contains(&LinkEvent::BenchChanged));
        assert!(!refresh);

        out.clear();
        translate_event(
            IpcEvent::Resnapshot {
                status_revision: 9,
                commit_revision: 12,
            },
            &mut out,
            &mut deltas,
            &mut acks,
            &mut refresh,
        );
        assert!(refresh, "Resnapshot must schedule async status refresh");
        assert!(out.contains(&LinkEvent::HistoryChanged { take: None }));
        assert!(out.contains(&LinkEvent::VocabularyChanged));
        assert!(out.contains(&LinkEvent::Setup(SetupEvent::SettingsChanged)));
        assert!(out.contains(&LinkEvent::BenchChanged));
    }
}
