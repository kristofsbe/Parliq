//! 02b §Studio IPC messages: handshake, request/reply/event envelopes and the typed
//! enums. Tagged snake-case JSON (`{"type": …, "data": …}`).
//!
//! Only the requests the agent serves so far are defined (status, subscribe, settings).
//! The rest of 02b's `IpcRequest` arrives with its owner (History and drafts with
//! Studio, bench with Labs); until then a known-but-unserved or unknown request type gets
//! `Error { code: Unsupported }`, which keeps 1.x clients forward compatible.

use parliq_core::settings::{SettingsPatch, SettingsV1};
use parliq_core::{DraftId, DumpId, ResidencyState, SettingsRevision, TakeId};
use serde::{Deserialize, Serialize};

pub const PROTOCOL_MAJOR: u16 = 1;
pub const PROTOCOL_MINOR: u16 = 0;
/// 02b: nonce length limit in the client `Hello`.
pub const MAX_NONCE: usize = 64;
/// 02b: initial limit of outstanding requests per connection.
pub const MAX_OUTSTANDING: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Studio,
    Xtask,
    Ctl,
}

/// The first client frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientHello {
    Hello {
        major: u16,
        minor: u16,
        client: ClientKind,
        nonce: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub major: u16,
    pub minor: u16,
    pub nonce: String,
    pub instance_id: String,
    pub commit_revision: u64,
    pub status_revision: u64,
    pub capabilities: Vec<String>,
}

/// The server's answer to `Hello`; after an `Error` the server closes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ServerHello {
    Welcome(Welcome),
    Error { code: ErrorCode, message: String },
}

/// Highest common version: same major, `min` of the minors. `Err` names why not.
pub fn negotiate(hello: &ClientHello) -> Result<(u16, u16), (ErrorCode, String)> {
    let ClientHello::Hello {
        major,
        minor,
        nonce,
        ..
    } = hello;
    if nonce.len() > MAX_NONCE {
        return Err((ErrorCode::InvalidArgument, "nonce exceeds 64 bytes".into()));
    }
    if *major != PROTOCOL_MAJOR {
        return Err((
            ErrorCode::VersionMismatch,
            format!("server speaks {PROTOCOL_MAJOR}.x, client {major}.{minor}"),
        ));
    }
    // PROTOCOL_MINOR is 0 in 1.0; the `min` starts to matter with 1.1.
    #[allow(clippy::unnecessary_min_or_max)]
    let minor = (*minor).min(PROTOCOL_MINOR);
    Ok((PROTOCOL_MAJOR, minor))
}

/// `{ "request_id": ULID, "request": IpcRequest }`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestFrame {
    pub request_id: String,
    pub request: IpcRequest,
}

/// A reply (`{ request_id, response }`) or an unsolicited event (`{ event }`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ServerFrame {
    Reply {
        request_id: String,
        response: IpcResponse,
    },
    Event {
        event: IpcEvent,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcRequest {
    GetStatus,
    Subscribe {
        after_status_revision: Option<u64>,
        topics: Vec<Topic>,
    },
    GetSettings,
    UpdateSettings {
        expected: SettingsRevision,
        patch: Box<SettingsPatch>,
    },
}

impl IpcRequest {
    /// Mutating requests carry a dedupe receipt (02b: ID + canonical request digest).
    pub fn is_mutation(&self) -> bool {
        matches!(self, IpcRequest::UpdateSettings { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcResponse {
    Status(StatusSnapshot),
    Subscribed {
        status_revision: u64,
        commit_revision: u64,
    },
    Ack {
        entity: Option<EntityRef>,
        revision: Option<u64>,
    },
    Settings {
        revision: SettingsRevision,
        rules_revision: u64,
        settings: Box<SettingsV1>,
    },
    Error {
        code: ErrorCode,
        current_revision: Option<u64>,
        message: String,
    },
}

impl IpcResponse {
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        IpcResponse::Error {
            code,
            current_revision: None,
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcEvent {
    StatusChanged {
        status_revision: u64,
        delta: StatusDelta,
    },
    /// A committed store change: re-query the named topics (02b invalidations).
    StoreChanged {
        commit_revision: u64,
        topics: Vec<Topic>,
    },
    /// Events were dropped (slow client): re-query everything from these revisions.
    Resnapshot {
        status_revision: u64,
        commit_revision: u64,
    },
}

/// The agent's live status (02b `StatusSnapshot`). Groups not yet served (permissions,
/// bench, navigation, latest delivery) are added as optional fields in a 1.x minor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub status_revision: u64,
    pub commit_revision: u64,
    pub instance_id: String,
    pub residency: ResidencyState,
    pub settings_revision: SettingsRevision,
    /// The input unit is running (warm or capturing): the orange mic dot.
    pub mic_live: bool,
}

/// Only the changed groups of a [`StatusSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusDelta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub residency: Option<ResidencyState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_revision: Option<SettingsRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_live: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Status,
    History,
    Drafts,
    Settings,
    Vocabulary,
    Models,
    Permissions,
    Bench,
    Jobs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum EntityRef {
    Take(TakeId),
    Dump(DumpId),
    Draft(DraftId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    VersionMismatch,
    Malformed,
    TooLarge,
    Unauthorized,
    Busy,
    Timeout,
    Unsupported,
    InvalidArgument,
    Missing,
    Gone,
    AudioExpired,
    Conflict,
    DuplicateId,
    ExpiredRequest,
    LeaseRevoked,
    PermissionDenied,
    ModelUnavailable,
    Precondition,
    ReadOnly,
    Io,
}

/// Why a request frame couldn't be decoded, so the server can answer before closing.
#[derive(Debug, PartialEq, Eq)]
pub enum RequestDecodeError {
    /// Not `{ request_id, request: { type, … } }` at all: close the connection.
    Malformed(String),
    /// A well-formed envelope with an unknown or unserved `type`, or bad fields.
    Rejected {
        request_id: String,
        code: ErrorCode,
        message: String,
    },
}

/// Decodes one request body, separating a bad envelope from a bad request.
pub fn decode_request(body: &[u8]) -> Result<RequestFrame, RequestDecodeError> {
    let v: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| RequestDecodeError::Malformed(e.to_string()))?;
    let Some(id) = v.get("request_id").and_then(|i| i.as_str()) else {
        return Err(RequestDecodeError::Malformed("missing request_id".into()));
    };
    let request_id = id.to_owned();
    let Some(kind) = v
        .get("request")
        .and_then(|r| r.get("type"))
        .and_then(|t| t.as_str())
    else {
        return Err(RequestDecodeError::Malformed("missing request.type".into()));
    };
    let known = ["get_status", "subscribe", "get_settings", "update_settings"];
    if !known.contains(&kind) {
        return Err(RequestDecodeError::Rejected {
            request_id,
            code: ErrorCode::Unsupported,
            message: format!("request {kind:?} is not served by this agent"),
        });
    }
    serde_json::from_value(v).map_err(|e| RequestDecodeError::Rejected {
        request_id,
        code: ErrorCode::InvalidArgument,
        message: e.to_string(),
    })
}

/// Milliseconds since the Unix epoch encoded in a ULID request ID, if it is one.
pub fn request_id_time_ms(id: &str) -> Option<u64> {
    ulid::Ulid::from_string(id).ok().map(|u| u.timestamp_ms())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Protects the 02b wire contract Studio and xtask code against: the exact envelope
    // JSON for a request, a reply and an event (tagged snake-case, `type`/`data`).
    #[test]
    fn wire_contract() {
        let req: RequestFrame = serde_json::from_value(json!({
            "request_id": "01JA0000000000000000000000",
            "request": { "type": "update_settings", "data": {
                "expected": 3,
                "patch": { "audio": {
                    "device": { "type": "system_default", "data": { "prefer_non_bluetooth": true } },
                    "channel": "auto", "warm_window": "off" } }
            } }
        }))
        .unwrap();
        assert!(
            matches!(req.request, IpcRequest::UpdateSettings { ref patch, .. }
            if patch.audio.as_ref().is_some_and(|a| a.warm_window == parliq_core::settings::WarmWindow::Off))
        );
        let get: RequestFrame = serde_json::from_value(json!({
            "request_id": "x", "request": { "type": "get_settings" }
        }))
        .unwrap();
        assert_eq!(get.request, IpcRequest::GetSettings);

        let reply = ServerFrame::Reply {
            request_id: "x".into(),
            response: IpcResponse::Ack {
                entity: None,
                revision: Some(4),
            },
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            json!({ "request_id": "x", "response": { "type": "ack", "data": { "entity": null, "revision": 4 } } })
        );
        let event = ServerFrame::Event {
            event: IpcEvent::StoreChanged {
                commit_revision: 9,
                topics: vec![Topic::Settings],
            },
        };
        let v = serde_json::to_value(&event).unwrap();
        assert_eq!(
            v,
            json!({ "event": { "type": "store_changed", "data": { "commit_revision": 9, "topics": ["settings"] } } })
        );
        // The client tells replies from events by shape.
        assert_eq!(serde_json::from_value::<ServerFrame>(v).unwrap(), event);
    }

    // Protects 02b version negotiation: same major → min minor; another major or an
    // oversized nonce is refused with its code.
    #[test]
    fn negotiation() {
        let hello = |major, minor, nonce: &str| ClientHello::Hello {
            major,
            minor,
            client: ClientKind::Xtask,
            nonce: nonce.into(),
        };
        assert_eq!(negotiate(&hello(1, 7, "n")), Ok((1, PROTOCOL_MINOR)));
        assert_eq!(
            negotiate(&hello(2, 0, "n")).unwrap_err().0,
            ErrorCode::VersionMismatch
        );
        assert_eq!(
            negotiate(&hello(1, 0, &"n".repeat(65))).unwrap_err().0,
            ErrorCode::InvalidArgument
        );
    }

    // Protects 02b forward compatibility: an unknown request type is `Unsupported` with its
    // request ID (the connection stays up); a broken envelope is malformed (close).
    #[test]
    fn request_decoding() {
        let unknown = br#"{"request_id":"r1","request":{"type":"list_history","data":{}}}"#;
        assert!(matches!(
            decode_request(unknown),
            Err(RequestDecodeError::Rejected { code: ErrorCode::Unsupported, ref request_id, .. }) if request_id == "r1"
        ));
        let bad_field = br#"{"request_id":"r2","request":{"type":"update_settings","data":{"expected":0,"patch":{}}}}"#;
        assert!(matches!(
            decode_request(bad_field),
            Err(RequestDecodeError::Rejected {
                code: ErrorCode::InvalidArgument,
                ..
            })
        ));
        assert!(matches!(
            decode_request(br#"{"request":{"type":"get_status"}}"#),
            Err(RequestDecodeError::Malformed(_))
        ));
    }
}
