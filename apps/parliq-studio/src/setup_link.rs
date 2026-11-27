//! Studio → agent calls for Settings and onboarding (02b `GetSettings`,
//! `UpdateSettings`, `PermissionAction`, `ListInputDevices`, `ListModels`, `ModelAction`,
//! `GetTake`). Like [`crate::agent_link`], every call runs on a worker thread (the UI
//! thread never waits) and its reply is queued for the next frame. Settings writes are
//! compare-and-set on the revision Studio last read; a conflict or a validation error
//! comes back as [`SetupReply::Refused`] and is shown, never swallowed.

use crate::ipc_client::{CALL_TIMEOUT, Client};
use parliq_core::settings::{DeviceSelection, SettingsPatch, SettingsV1};
use parliq_core::{LeaseId, SettingsRevision, TakeId};
use parliq_ipc::{
    ErrorCode, InputDeviceView, IpcRequest, IpcResponse, LoginItemState, ModelAction, ModelKey,
    ModelProgressView, ModelView, Page, PermissionAction, PermissionCapability, PermissionSnapshot,
};
use parliq_store::TakeDetail;
use std::collections::VecDeque;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq)]
pub enum SetupCall {
    GetSettings,
    /// `what` names the change for the notice line (`warm mic`, `style for TextEdit`).
    UpdateSettings {
        expected: SettingsRevision,
        patch: Box<SettingsPatch>,
        what: String,
    },
    Permission {
        capability: PermissionCapability,
        action: PermissionAction,
    },
    Devices,
    Models,
    Model {
        model: ModelKey,
        expected: u64,
        action: ModelAction,
    },
    /// Onboarding's "try it" row shows the first take's raw and final text.
    Take(TakeId),
    /// Settings › Microphone's live meter while the pane is shown (13 §3.3.4).
    StartMeter(DeviceSelection),
    StopMeter(LeaseId),
    /// Settings › per-app style: the app the user was in before Studio.
    Frontmost,
    /// Settings › General "open at login": read (`None`) or set the agent's login item.
    LoginItem(Option<bool>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum SetupReply {
    Settings {
        revision: SettingsRevision,
        settings: Box<SettingsV1>,
    },
    Saved {
        revision: u64,
        what: String,
    },
    /// The agent refused: a CAS conflict (`current_revision` set) or a validation error.
    Refused {
        what: String,
        code: ErrorCode,
        current_revision: Option<u64>,
        message: String,
    },
    Permissions(PermissionSnapshot),
    Devices(Vec<InputDeviceView>),
    Models(Vec<ModelView>),
    ModelStarted(ModelKey),
    /// A delete went through: the bytes freed (13 §2.11).
    ModelDeleted {
        model: ModelKey,
        freed_bytes: u64,
    },
    Take(Box<TakeDetail>),
    MeterLease(LeaseId),
    MeterStopped,
    Frontmost {
        bundle_id: String,
        name: String,
    },
    /// The OS's login-item state after a `LoginItem` call; `changed` when it set one.
    LoginItem {
        state: LoginItemState,
        changed: bool,
    },
    /// The call didn't reach the agent or got an unexpected reply.
    Failed {
        what: String,
        message: String,
    },
}

/// Pushed by the agent (02b events) for Settings and onboarding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupEvent {
    /// A settings revision committed (from Studio or anyone else): re-read.
    SettingsChanged,
    Permissions(PermissionSnapshot),
    ModelProgress {
        model: ModelKey,
        state: ModelProgressView,
    },
    /// A live-meter level (02b `MicMeter`).
    Meter {
        lease: LeaseId,
        peak: u16,
        rms: u16,
    },
}

/// The worker thread and its reply queue.
pub struct SetupClient {
    work: Sender<SetupCall>,
    replies: Arc<Mutex<VecDeque<SetupReply>>>,
}

impl SetupClient {
    pub fn start(client: Arc<Client>) -> Result<Self, String> {
        let (work, rx) = mpsc::channel::<SetupCall>();
        let replies: Arc<Mutex<VecDeque<SetupReply>>> = Arc::default();
        let q = replies.clone();
        std::thread::Builder::new()
            .name("studio-setup".into())
            .spawn(move || {
                for call in rx {
                    let reply = perform(&client, call);
                    if let Ok(mut q) = q.lock() {
                        q.push_back(reply);
                    }
                    client.wake();
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { work, replies })
    }

    pub fn send(&self, call: SetupCall) -> bool {
        self.work.send(call).is_ok()
    }

    pub fn drain(&self) -> Vec<SetupReply> {
        self.replies
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }
}

fn what(call: &SetupCall) -> String {
    match call {
        SetupCall::GetSettings => "settings".into(),
        SetupCall::UpdateSettings { what, .. } => what.clone(),
        SetupCall::Permission { capability, .. } => format!("{capability:?}").to_lowercase(),
        SetupCall::Devices => "input devices".into(),
        SetupCall::Models => "models".into(),
        SetupCall::Model { model, .. } => model.id.to_string(),
        SetupCall::Take(_) => "take".into(),
        SetupCall::StartMeter(_) | SetupCall::StopMeter(_) => "mic meter".into(),
        SetupCall::Frontmost => "frontmost app".into(),
        SetupCall::LoginItem(_) => "open at login".into(),
    }
}

/// One call, blocking on the worker thread.
fn perform(c: &Client, call: SetupCall) -> SetupReply {
    let w = what(&call);
    let request = match call {
        SetupCall::GetSettings => IpcRequest::GetSettings,
        SetupCall::UpdateSettings {
            expected, patch, ..
        } => IpcRequest::UpdateSettings { expected, patch },
        SetupCall::Permission { capability, action } => {
            IpcRequest::PermissionAction { capability, action }
        }
        SetupCall::Devices => IpcRequest::ListInputDevices,
        SetupCall::Models => IpcRequest::ListModels {
            page: Page {
                cursor: None,
                limit: parliq_ipc::MAX_PAGE,
            },
        },
        SetupCall::Model {
            ref model,
            expected,
            action,
        } => IpcRequest::ModelAction {
            model: model.clone(),
            expected,
            action,
        },
        SetupCall::Take(take) => IpcRequest::GetTake {
            take,
            page: Page::default(),
        },
        SetupCall::StartMeter(device) => IpcRequest::StartMicTest { device },
        SetupCall::StopMeter(lease) => IpcRequest::StopMicTest { lease },
        SetupCall::Frontmost => IpcRequest::FrontmostApp,
        SetupCall::LoginItem(enable) => IpcRequest::LoginItem { enable },
    };
    let changed = matches!(request, IpcRequest::LoginItem { enable: Some(_) });
    let stopping = matches!(request, IpcRequest::StopMicTest { .. });
    let model = match &request {
        IpcRequest::ModelAction { model, .. } => Some(model.clone()),
        _ => None,
    };
    let saving = matches!(request, IpcRequest::UpdateSettings { .. });
    match c.call(request, CALL_TIMEOUT) {
        Err(message) => SetupReply::Failed { what: w, message },
        Ok(IpcResponse::Error {
            code,
            current_revision,
            message,
        }) => SetupReply::Refused {
            what: w,
            code,
            current_revision,
            message,
        },
        Ok(IpcResponse::Settings {
            revision, settings, ..
        }) => SetupReply::Settings { revision, settings },
        Ok(IpcResponse::MicTest { lease }) => SetupReply::MeterLease(lease),
        Ok(IpcResponse::FrontmostApp { bundle_id, name }) => {
            SetupReply::Frontmost { bundle_id, name }
        }
        Ok(IpcResponse::Ack { .. }) if stopping => SetupReply::MeterStopped,
        Ok(IpcResponse::Ack { revision, .. }) if saving => SetupReply::Saved {
            revision: revision.unwrap_or(0),
            what: w,
        },
        Ok(IpcResponse::Ack { .. }) => match model {
            Some(m) => SetupReply::ModelStarted(m),
            None => SetupReply::Failed {
                what: w,
                message: "unexpected reply".into(),
            },
        },
        Ok(IpcResponse::Permissions(s)) => SetupReply::Permissions(s),
        Ok(IpcResponse::Devices(d)) => SetupReply::Devices(d),
        Ok(IpcResponse::Models(m)) => SetupReply::Models(m.items),
        Ok(IpcResponse::ModelDeleted { model, freed_bytes }) => {
            SetupReply::ModelDeleted { model, freed_bytes }
        }
        Ok(IpcResponse::Take { view }) => SetupReply::Take(view),
        Ok(IpcResponse::LoginItem { state }) => SetupReply::LoginItem { state, changed },
        Ok(_) => SetupReply::Failed {
            what: w,
            message: "unexpected reply".into(),
        },
    }
}
