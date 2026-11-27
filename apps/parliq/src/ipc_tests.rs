//! The IPC service through real crate boundaries: a real store on disk, the `parliq-ipc`
//! codec, and a socket pair standing in for the platform transport.
#![allow(clippy::unwrap_used, clippy::expect_used)] // test harness

use crate::ipc::{Context, Hub, StatusBoard};
use parliq_core::settings::{SettingsV1, WarmWindow};
use parliq_core::{RequestId, SettingsRevision};
use parliq_ipc::{
    ClientHello, ClientKind, ErrorCode, IpcEvent, IpcRequest, IpcResponse, RequestFrame,
    ServerFrame, ServerHello, Topic, read_json, write_json,
};
use parliq_platform::{IpcConn, IpcTransport, PeerCredentials};
use parliq_store::{Store, StoreEvent, StoreOptions, StoreReader};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Conn(UnixStream);

impl Read for Conn {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(b)
    }
}
impl Write for Conn {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.write(b)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}
impl IpcConn for Conn {
    fn try_clone_conn(&self) -> std::io::Result<Self> {
        self.0.try_clone().map(Conn)
    }
    fn shutdown(&self) {
        let _ = self.0.shutdown(std::net::Shutdown::Both);
    }
    fn set_read_timeout(&self, t: Option<Duration>) -> std::io::Result<()> {
        self.0.set_read_timeout(t)
    }
    fn set_write_timeout(&self, t: Option<Duration>) -> std::io::Result<()> {
        self.0.set_write_timeout(t)
    }
}

struct Pairs(mpsc::Receiver<UnixStream>);

impl IpcTransport for Pairs {
    type Conn = Conn;
    fn accept(&mut self) -> std::io::Result<(Conn, PeerCredentials)> {
        let s = self
            .0
            .recv()
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::BrokenPipe))?;
        Ok((Conn(s), PeerCredentials { uid: 0, pid: None }))
    }
}

struct Client(UnixStream);

impl Client {
    fn hello(&mut self, major: u16) -> ServerHello {
        let hello = ClientHello::Hello {
            major,
            minor: 0,
            client: ClientKind::Xtask,
            nonce: "n1".into(),
        };
        write_json(&mut self.0, &hello).unwrap();
        read_json(&mut self.0).unwrap()
    }

    fn send(&mut self, id: &str, request: IpcRequest) {
        let frame = RequestFrame {
            request_id: id.into(),
            request,
        };
        write_json(&mut self.0, &frame).unwrap();
    }

    /// The reply to `id`, collecting events that arrive before it.
    fn reply(&mut self, id: &str, events: &mut Vec<IpcEvent>) -> IpcResponse {
        loop {
            match read_json::<ServerFrame, _>(&mut self.0).unwrap() {
                ServerFrame::Reply {
                    request_id,
                    response,
                } if request_id == id => return response,
                ServerFrame::Reply { request_id, .. } => panic!("reply to {request_id}"),
                ServerFrame::Event { event } => events.push(event),
            }
        }
    }

    fn call(&mut self, request: IpcRequest, events: &mut Vec<IpcEvent>) -> IpcResponse {
        let id = RequestId::new().to_string();
        self.send(&id, request);
        self.reply(&id, events)
    }

    fn event(&mut self) -> IpcEvent {
        match read_json::<ServerFrame, _>(&mut self.0).unwrap() {
            ServerFrame::Event { event } => event,
            other => panic!("expected an event, got {other:?}"),
        }
    }
}

struct Agent {
    dir: PathBuf,
    connect: mpsc::Sender<UnixStream>,
    applied: Arc<Mutex<Vec<(u64, WarmWindow)>>>,
    _store: Store,
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Agent {
    fn start() -> Agent {
        let dir = std::env::temp_dir().join(format!("parliq-ipc-test-{}", RequestId::new()));
        let hub = Arc::new(Hub::default());
        let status = Arc::new(StatusBoard::new(
            hub.clone(),
            "instance-1".into(),
            SettingsRevision::new(1).unwrap(),
        ));
        let (h, st) = (hub.clone(), status.clone());
        let (store, _) = Store::open(
            &dir,
            StoreOptions {
                events: Some(Box::new(move |e| {
                    if let StoreEvent::Committed {
                        commit_revision,
                        kind,
                        ..
                    } = e
                    {
                        h.committed(&st, commit_revision, kind);
                    }
                })),
                ..StoreOptions::default()
            },
        )
        .unwrap();
        let applied: Arc<Mutex<Vec<(u64, WarmWindow)>>> = Arc::default();
        let a = applied.clone();
        let db = store.db_path().to_owned();
        let ctx = Arc::new(Context {
            instance_id: "instance-1".into(),
            store: store.handle(),
            open_reader: Box::new(move || StoreReader::open(&db)),
            status,
            hub,
            apply_settings: Box::new(move |rev, s: Arc<SettingsV1>| {
                a.lock().unwrap().push((rev.get(), s.audio.warm_window));
            }),
            settings_lock: Mutex::new(()),
        });
        let (tx, rx) = mpsc::channel();
        crate::ipc::spawn(Pairs(rx), ctx).unwrap();
        Agent {
            dir,
            connect: tx,
            applied,
            _store: store,
        }
    }

    fn client(&self) -> Client {
        let (a, b) = UnixStream::pair().unwrap();
        a.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        self.connect.send(b).unwrap();
        Client(a)
    }
}

fn warm_off_patch(base: &SettingsV1) -> Box<parliq_core::settings::SettingsPatch> {
    let mut audio = base.audio.clone();
    audio.warm_window = WarmWindow::Off;
    Box::new(parliq_core::settings::SettingsPatch {
        audio: Some(audio),
        ..Default::default()
    })
}

// Protects the 14 M4 IPC row ("live settings changes without a restart") and 02b §Studio
// IPC: a saved patch is applied live once, subscribers get the committed `settings`
// invalidation and the status delta, a replayed request ID returns the same result
// without re-applying, a stale revision is a `Conflict` naming the current one, and an
// unknown request type is `Unsupported` without dropping the connection.
#[test]
fn settings_update_applies_live_and_invalidates() {
    let agent = Agent::start();
    let mut c = agent.client();
    let ServerHello::Welcome(w) = c.hello(1) else {
        panic!("no welcome")
    };
    assert_eq!((w.major, w.nonce.as_str()), (1, "n1"));
    let mut events = Vec::new();

    let IpcResponse::Settings {
        revision, settings, ..
    } = c.call(IpcRequest::GetSettings, &mut events)
    else {
        panic!("no settings")
    };
    assert_eq!((revision.get(), &*settings), (1, &SettingsV1::default()));
    assert!(matches!(
        c.call(
            IpcRequest::Subscribe {
                after_status_revision: None,
                topics: vec![Topic::Settings, Topic::Status],
            },
            &mut events
        ),
        IpcResponse::Subscribed { .. }
    ));

    let update = IpcRequest::UpdateSettings {
        expected: revision,
        patch: warm_off_patch(&settings),
    };
    let id = RequestId::new().to_string();
    c.send(&id, update.clone());
    assert_eq!(
        c.reply(&id, &mut events),
        IpcResponse::Ack {
            entity: None,
            revision: Some(2)
        }
    );
    assert_eq!(*agent.applied.lock().unwrap(), [(2, WarmWindow::Off)]);
    while events.len() < 2 {
        events.push(c.event());
    }
    assert!(events.iter().any(|e| matches!(e,
        IpcEvent::StoreChanged { topics, .. } if topics == &[Topic::Settings])));
    assert!(events.iter().any(|e| matches!(e,
        IpcEvent::StatusChanged { delta, .. } if delta.settings_revision.map(|r| r.get()) == Some(2))));

    // The same request ID again: the same Ack, applied once.
    c.send(&id, update);
    assert!(matches!(
        c.reply(&id, &mut events),
        IpcResponse::Ack {
            revision: Some(2),
            ..
        }
    ));
    assert_eq!(agent.applied.lock().unwrap().len(), 1);
    let stale = c.call(
        IpcRequest::UpdateSettings {
            expected: revision,
            patch: warm_off_patch(&settings),
        },
        &mut events,
    );
    assert!(matches!(
        stale,
        IpcResponse::Error {
            code: ErrorCode::Conflict,
            current_revision: Some(2),
            ..
        }
    ));
    let not_ulid = {
        c.send(
            "req-1",
            IpcRequest::UpdateSettings {
                expected: SettingsRevision::new(2).unwrap(),
                patch: warm_off_patch(&settings),
            },
        );
        c.reply("req-1", &mut events)
    };
    assert!(matches!(
        not_ulid,
        IpcResponse::Error {
            code: ErrorCode::InvalidArgument,
            ..
        }
    ));

    // Unknown request type: typed refusal, connection stays usable.
    write_json(
        &mut c.0,
        &serde_json::json!({ "request_id": "r9", "request": { "type": "list_history", "data": {} } }),
    )
    .unwrap();
    assert!(matches!(
        c.reply("r9", &mut events),
        IpcResponse::Error {
            code: ErrorCode::Unsupported,
            ..
        }
    ));
    let IpcResponse::Status(s) = c.call(IpcRequest::GetStatus, &mut events) else {
        panic!("no status")
    };
    assert_eq!(s.settings_revision.get(), 2);
}

// Protects 02b version negotiation on the live service: another major is refused with
// `VersionMismatch` and the connection closes.
#[test]
fn other_major_is_refused() {
    let agent = Agent::start();
    let mut c = agent.client();
    assert!(matches!(
        c.hello(2),
        ServerHello::Error {
            code: ErrorCode::VersionMismatch,
            ..
        }
    ));
    let mut buf = [0u8; 1];
    assert_eq!(c.0.read(&mut buf).unwrap_or(0), 0, "closed after refusal");
}
