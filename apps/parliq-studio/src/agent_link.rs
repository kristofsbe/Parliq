//! Studio → agent requests (02b Studio IPC). Studio never mutates History itself: re-run,
//! pin, delete and held-edit actions are agent requests, and live status comes from the
//! agent. Until the IPC client lands, [`Disconnected`] answers every request with
//! [`LinkError::NotConnected`], and the view says so instead of pretending.
//!
//! The IPC client implements [`AgentLink`] over `parliq-ipc` (`IpcRequest::Rerun`,
//! `SetPin`, `DeleteHistory` after `PreviewDelete`, `ResolveHeld`, `GetStatus` /
//! `Subscribe`) and is passed to `Studio::new` in place of `Disconnected`.

use parliq_core::{PatchId, TakeId};

/// A History mutation, mirroring the 02b request it becomes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentRequest {
    /// `IpcRequest::Rerun { take, expected, spec }`: `RerunKind::Speech` with
    /// `SettingsBasis::Current` (re-transcribe with the current model, then clean up; v1
    /// replaces the preview, ADR-032).
    Rerun { take: TakeId, expected: u64 },
    /// `IpcRequest::SetPin { entity: Take, expected, pinned }`.
    SetPin {
        take: TakeId,
        expected: u64,
        pinned: bool,
    },
    /// `PreviewDelete` then `DeleteHistory` with the previewed impact digest.
    Delete { take: TakeId, expected: u64 },
    /// `IpcRequest::ResolveHeld { version, expected, patch, action: Copy | NewDraft }`.
    ApplyHeld {
        take: TakeId,
        expected: u64,
        patch: PatchId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("needs the agent: Studio ↔ agent IPC isn't connected in this build")]
    NotConnected,
}

/// The agent's live status for the header (02b `StatusSnapshot`), as Studio shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentStatus {
    /// e.g. `idle · 18 MB · nemotron-0.6b`.
    pub line: String,
}

pub trait AgentLink {
    /// Sends a mutation. `Ok` means the agent accepted it; the result arrives later as a
    /// store change (`TakeCommitted` / `StoreChanged`), and History re-reads.
    fn request(&mut self, req: AgentRequest) -> Result<(), LinkError>;
    /// The latest status, if connected.
    fn status(&self) -> Option<AgentStatus>;
}

/// No agent connection (pre-IPC builds and dev runs against a seeded database).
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
