//! Studio's connection to the agent (02b §Studio IPC): one socket, the `Studio` client
//! kind. A reader thread routes replies to their waiting callers by request ID and queues
//! events for the UI, waking it; any thread may [`Client::call`]. Never used on the UI
//! thread for a blocking call: History reads run on the backend thread, mutations on the
//! link's worker thread.
//!
//! The agent passes its socket path with `--socket` (the path is the agent's, 08 · Private
//! roots), so Studio derives nothing platform-specific itself.

use parliq_core::RequestId;
use parliq_ipc::{
    ClientHello, ClientKind, IpcEvent, IpcRequest, IpcResponse, PROTOCOL_MAJOR, PROTOCOL_MINOR,
    RequestFrame, ServerFrame, ServerHello,
};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;

/// How long a call waits for its reply before the UI is told the agent didn't answer.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Client {
    #[cfg(unix)]
    writer: Mutex<Stream>,
    pending: Mutex<HashMap<String, SyncSender<IpcResponse>>>,
    events: Mutex<VecDeque<IpcEvent>>,
    waker: Mutex<Option<rune::Waker>>,
    alive: AtomicBool,
}

impl Client {
    /// Connects and handshakes, retrying until `wait` passes (the agent may be starting).
    #[cfg(unix)]
    pub fn connect(path: &Path, wait: Duration) -> Result<Arc<Client>, String> {
        let deadline = Instant::now() + wait;
        let mut stream = loop {
            match Stream::connect(path) {
                Ok(s) => break s,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => return Err(format!("agent socket: {e}")),
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let hello = ClientHello::Hello {
            major: PROTOCOL_MAJOR,
            minor: PROTOCOL_MINOR,
            client: ClientKind::Studio,
            nonce: RequestId::new().to_string(),
        };
        parliq_ipc::write_json(&mut stream, &hello).map_err(|e| e.to_string())?;
        let welcome = match parliq_ipc::read_json(&mut stream).map_err(|e| e.to_string())? {
            ServerHello::Welcome(w) => w,
            ServerHello::Error { code, message } => {
                return Err(format!("agent refused: {code:?}: {message}"));
            }
        };
        let _ = stream.set_read_timeout(None);
        let writer = stream.try_clone().map_err(|e| e.to_string())?;
        let client = Arc::new(Client {
            writer: Mutex::new(writer),
            pending: Mutex::default(),
            events: Mutex::default(),
            waker: Mutex::default(),
            alive: AtomicBool::new(true),
        });
        tracing::info!(instance = %welcome.instance_id, minor = welcome.minor, "agent welcome");
        let c = client.clone();
        std::thread::Builder::new()
            .name("studio-ipc".into())
            .spawn(move || c.read_loop(stream))
            .map_err(|e| e.to_string())?;
        Ok(client)
    }

    #[cfg(not(unix))]
    pub fn connect(_: &Path, _: Duration) -> Result<Arc<Client>, String> {
        Err("the agent's named pipe arrives with the Windows port (M7)".into())
    }

    #[cfg(unix)]
    fn read_loop(&self, mut stream: Stream) {
        loop {
            match parliq_ipc::read_json::<ServerFrame, _>(&mut stream) {
                Ok(ServerFrame::Reply {
                    request_id,
                    response,
                }) => {
                    let tx = self
                        .pending
                        .lock()
                        .ok()
                        .and_then(|mut p| p.remove(&request_id));
                    if let Some(tx) = tx {
                        let _ = tx.send(response);
                    }
                }
                Ok(ServerFrame::Event { event }) => {
                    if let Ok(mut q) = self.events.lock() {
                        q.push_back(event);
                    }
                    self.wake();
                }
                Err(e) => {
                    tracing::warn!(error = %e, "agent connection closed");
                    break;
                }
            }
        }
        self.alive.store(false, Ordering::Release);
        // Dropping the senders fails every waiting call at once.
        if let Ok(mut p) = self.pending.lock() {
            p.clear();
        }
        self.wake();
    }

    pub fn wake(&self) {
        if let Some(w) = self.waker.lock().ok().and_then(|g| g.clone()) {
            w();
        }
    }

    pub fn set_waker(&self, w: rune::Waker) {
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(w);
        }
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Sends `request` and waits for its reply. Blocks: never on the UI thread.
    pub fn call(&self, request: IpcRequest, timeout: Duration) -> Result<IpcResponse, String> {
        if !self.alive() {
            return Err("the agent isn't connected".into());
        }
        let id = RequestId::new().to_string();
        let (tx, rx) = mpsc::sync_channel(1);
        if let Ok(mut p) = self.pending.lock() {
            p.insert(id.clone(), tx);
        }
        let frame = RequestFrame {
            request_id: id.clone(),
            request,
        };
        let sent = self.send(&frame);
        if let Err(e) = sent {
            if let Ok(mut p) = self.pending.lock() {
                p.remove(&id);
            }
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(r) => Ok(r),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Ok(mut p) = self.pending.lock() {
                    p.remove(&id);
                }
                Err("the agent didn't answer".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("the agent disconnected".into()),
        }
    }

    #[cfg(unix)]
    fn send(&self, frame: &RequestFrame) -> Result<(), String> {
        let mut w = self
            .writer
            .lock()
            .map_err(|_| "writer poisoned".to_owned())?;
        parliq_ipc::write_json(&mut *w, frame).map_err(|e| e.to_string())
    }

    #[cfg(not(unix))]
    fn send(&self, _: &RequestFrame) -> Result<(), String> {
        Err("not connected".into())
    }

    /// Events that arrived since the last call, oldest first.
    pub fn drain_events(&self) -> Vec<IpcEvent> {
        self.events
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }
}

/// An `Error` reply as a message for the notice line; any other reply is `Ok`.
pub fn refused(r: &IpcResponse) -> Option<String> {
    match r {
        IpcResponse::Error { code, message, .. } => Some(format!("{code:?}: {message}")),
        _ => None,
    }
}
