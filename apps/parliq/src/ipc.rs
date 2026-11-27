//! The agent's Studio/CLI IPC service (02b §Studio IPC) over any `IpcTransport`.
//!
//! Threads: one accept thread, and per connection a reader thread (handshake, then one
//! request at a time; replies are written from it) plus, once it subscribes, an event
//! thread fed by a bounded queue. Nothing here runs on the coordinator, the HAL thread or
//! the release path: the store writer's commit sink and the status board only `try_send`
//! into per-client queues, and a client that stops reading loses events (then gets
//! `Resnapshot`) or is disconnected by its write timeout.

use crate::coordinator::Observer;
use parliq_core::settings::SettingsV1;
use parliq_core::{GestureId, PressureLevel, ResidencyState, SettingsRevision};
use parliq_ipc::{
    ClientHello, ErrorCode, FrameError, IpcEvent, IpcRequest, IpcResponse, RequestDecodeError,
    ServerFrame, ServerHello, StatusDelta, StatusSnapshot, Topic, Welcome,
};
use parliq_platform::{HudPhase, IpcConn, IpcTransport};
use parliq_store::{RequestReceipt, StoreError, StoreHandle, StoreReader};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 02b handshake timeout.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// A client that doesn't read a frame for this long is disconnected.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// Coalescible notifications queued per client before it gets `Resnapshot` instead.
const EVENT_QUEUE: usize = 64;
/// Concurrent connections; more are refused with `Busy`.
const MAX_CONNECTIONS: usize = 8;
/// 02b bounded clock skew for request IDs from the future.
const MAX_SKEW_MS: u64 = 5 * 60 * 1000;

// ---------------------------------------------------------------- invalidations

struct Subscriber {
    id: u64,
    /// Empty = every topic.
    topics: Vec<Topic>,
    tx: SyncSender<IpcEvent>,
    gap: Arc<AtomicBool>,
}

/// Fan-out of committed-change invalidations and status deltas to subscribed clients.
#[derive(Default)]
pub struct Hub {
    subs: Mutex<Vec<Subscriber>>,
    next: AtomicU64,
}

impl Hub {
    fn subscribe(&self, topics: Vec<Topic>) -> (u64, mpsc::Receiver<IpcEvent>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::sync_channel(EVENT_QUEUE);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let gap = Arc::new(AtomicBool::new(false));
        if let Ok(mut subs) = self.subs.lock() {
            subs.push(Subscriber {
                id,
                topics,
                tx,
                gap: gap.clone(),
            });
        }
        (id, rx, gap)
    }

    fn unsubscribe(&self, id: u64) {
        if let Ok(mut subs) = self.subs.lock() {
            subs.retain(|s| s.id != id);
        }
    }

    /// Never blocks: a full queue marks a gap (the client resnapshots).
    fn publish(&self, topics: &[Topic], event: &IpcEvent) {
        let Ok(mut subs) = self.subs.lock() else {
            return;
        };
        subs.retain(|s| {
            if !s.topics.is_empty() && !topics.iter().any(|t| s.topics.contains(t)) {
                return true;
            }
            match s.tx.try_send(event.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    s.gap.store(true, Ordering::Release);
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
    }

    /// A store commit (called on the writer thread via its event sink): the topics whose
    /// views changed, from the command kind.
    pub fn committed(&self, status: &StatusBoard, commit_revision: u64, kind: &str) {
        status.set_commit(commit_revision);
        let topics: &[Topic] = match kind {
            "settings_saved" => &[Topic::Settings],
            "register_model" => &[Topic::Models],
            "draft_saved" => &[Topic::Drafts, Topic::History],
            _ => &[Topic::History],
        };
        self.publish(
            topics,
            &IpcEvent::StoreChanged {
                commit_revision,
                topics: topics.to_vec(),
            },
        );
    }
}

// ---------------------------------------------------------------- status

/// The agent's live status, revisioned per agent instance (02b: status-only transitions
/// advance a separate counter from `commit_revision`).
pub struct StatusBoard {
    snap: Mutex<StatusSnapshot>,
    hub: Arc<Hub>,
}

impl StatusBoard {
    pub fn new(hub: Arc<Hub>, instance_id: String, settings_revision: SettingsRevision) -> Self {
        Self {
            snap: Mutex::new(StatusSnapshot {
                status_revision: 1,
                commit_revision: 0,
                instance_id,
                residency: ResidencyState::Parked,
                settings_revision,
                mic_live: false,
            }),
            hub,
        }
    }

    pub fn snapshot(&self) -> Option<StatusSnapshot> {
        self.snap.lock().ok().map(|s| s.clone())
    }

    fn set_commit(&self, rev: u64) {
        if let Ok(mut s) = self.snap.lock() {
            s.commit_revision = s.commit_revision.max(rev);
        }
    }

    /// Applies the fields of `delta` that differ, bumps the status revision and publishes
    /// only what changed. A no-op delta publishes nothing.
    pub fn apply(&self, delta: StatusDelta) {
        let Ok(mut s) = self.snap.lock() else {
            return;
        };
        let mut changed = StatusDelta::default();
        if let Some(r) = delta.residency.filter(|r| *r != s.residency) {
            s.residency = r;
            changed.residency = Some(r);
        }
        if let Some(r) = delta
            .settings_revision
            .filter(|r| *r != s.settings_revision)
        {
            s.settings_revision = r;
            changed.settings_revision = Some(r);
        }
        if let Some(m) = delta.mic_live.filter(|m| *m != s.mic_live) {
            s.mic_live = m;
            changed.mic_live = Some(m);
        }
        if changed == StatusDelta::default() {
            return;
        }
        s.status_revision += 1;
        let event = IpcEvent::StatusChanged {
            status_revision: s.status_revision,
            delta: changed,
        };
        drop(s);
        self.hub.publish(&[Topic::Status], &event);
    }
}

/// Feeds the status board from the coordinator's observer hooks.
pub struct StatusObserver(pub Arc<StatusBoard>);

impl Observer for StatusObserver {
    fn engine(&mut self, state: ResidencyState, _t_ns: u64) {
        self.0.apply(StatusDelta {
            residency: Some(state),
            ..StatusDelta::default()
        });
    }
    fn mic(&mut self, live: bool) {
        self.0.apply(StatusDelta {
            mic_live: Some(live),
            ..StatusDelta::default()
        });
    }
}

/// Two observers as one (the coordinator holds a single observer).
#[cfg_attr(not(feature = "dev-harness"), allow(dead_code))] // tees the harness observer
pub struct Tee(pub Box<dyn Observer>, pub Box<dyn Observer>);

impl Observer for Tee {
    fn hud(&mut self, g: GestureId, p: HudPhase) {
        self.0.hud(g, p);
        self.1.hud(g, p);
    }
    fn take(&mut self, g: GestureId, r: &crate::coordinator::TakeReport) {
        self.0.take(g, r);
        self.1.take(g, r);
    }
    fn paste_last(&mut self, o: &crate::coordinator::Outcome, chars: usize) {
        self.0.paste_last(o, chars);
        self.1.paste_last(o, chars);
    }
    fn recovered(&mut self, texts: &[String]) {
        self.0.recovered(texts);
        self.1.recovered(texts);
    }
    fn engine(&mut self, s: ResidencyState, t: u64) {
        self.0.engine(s, t);
        self.1.engine(s, t);
    }
    fn pressure(&mut self, l: PressureLevel) {
        self.0.pressure(l);
        self.1.pressure(l);
    }
    fn mic(&mut self, live: bool) {
        self.0.mic(live);
        self.1.mic(live);
    }
    fn settings(&mut self, rev: SettingsRevision) {
        self.0.settings(rev);
        self.1.settings(rev);
    }
}

// ---------------------------------------------------------------- server

/// Applies a committed settings revision live (tap, engine dwell, coordinator).
pub type ApplySettings = Box<dyn Fn(SettingsRevision, Arc<SettingsV1>) + Send + Sync>;
pub type OpenReader = Box<dyn Fn() -> Result<StoreReader, StoreError> + Send + Sync>;

/// What the IPC service needs from the agent.
pub struct Context {
    pub instance_id: String,
    pub store: StoreHandle,
    /// A read-only connection for each client thread.
    pub open_reader: OpenReader,
    pub status: Arc<StatusBoard>,
    pub hub: Arc<Hub>,
    pub apply_settings: ApplySettings,
    /// Serializes settings saves, so the read-patch-save sequence is atomic per agent.
    pub settings_lock: Mutex<()>,
}

/// Starts the accept thread.
pub fn spawn<T: IpcTransport + 'static>(
    mut transport: T,
    ctx: Arc<Context>,
) -> std::io::Result<()> {
    let live = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new()
        .name("parliq-ipc-accept".into())
        .spawn(move || {
            loop {
                let (conn, peer) = match transport.accept() {
                    Ok(c) => c,
                    Err(error) => {
                        tracing::warn!(%error, "ipc accept failed");
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                };
                let (ctx, live) = (ctx.clone(), live.clone());
                let spawned = std::thread::Builder::new()
                    .name("parliq-ipc-conn".into())
                    .spawn(move || {
                        let n = live.fetch_add(1, Ordering::AcqRel) + 1;
                        tracing::debug!(uid = peer.uid, pid = ?peer.pid, "ipc client");
                        serve(conn, &ctx, n > MAX_CONNECTIONS);
                        live.fetch_sub(1, Ordering::AcqRel);
                    });
                if let Err(error) = spawned {
                    tracing::warn!(%error, "ipc connection thread failed to start");
                }
            }
        })?;
    Ok(())
}

type Writer<C> = Arc<Mutex<C>>;

fn send<C: IpcConn>(w: &Writer<C>, frame: &ServerFrame) -> Result<(), FrameError> {
    let mut c = w
        .lock()
        .map_err(|_| FrameError::Io(std::io::ErrorKind::BrokenPipe.into()))?;
    match parliq_ipc::write_json(&mut *c, frame) {
        // 02b: a reply that doesn't fit is replaced by a typed error.
        Err(FrameError::TooLarge(n)) => {
            if let ServerFrame::Reply { request_id, .. } = frame {
                let err = ServerFrame::Reply {
                    request_id: request_id.clone(),
                    response: IpcResponse::error(
                        ErrorCode::TooLarge,
                        format!("reply of {n} bytes"),
                    ),
                };
                parliq_ipc::write_json(&mut *c, &err)?;
            }
            Ok(())
        }
        other => other,
    }
}

/// One client, from handshake to close.
fn serve<C: IpcConn>(mut conn: C, ctx: &Context, busy: bool) {
    let _ = conn.set_write_timeout(Some(WRITE_TIMEOUT));
    let _ = conn.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
    let refuse = |conn: &mut C, code, message: String| {
        let _ = parliq_ipc::write_json(conn, &ServerHello::Error { code, message });
        conn.shutdown();
    };
    let hello: ClientHello = match parliq_ipc::read_json(&mut conn) {
        Ok(h) => h,
        Err(FrameError::Io(e)) if e.kind() != std::io::ErrorKind::UnexpectedEof => {
            return refuse(&mut conn, ErrorCode::Timeout, e.to_string());
        }
        Err(e) => return refuse(&mut conn, ErrorCode::Malformed, e.to_string()),
    };
    if busy {
        return refuse(&mut conn, ErrorCode::Busy, "too many clients".into());
    }
    let (major, minor) = match parliq_ipc::negotiate(&hello) {
        Ok(v) => v,
        Err((code, message)) => return refuse(&mut conn, code, message),
    };
    let ClientHello::Hello { nonce, client, .. } = hello;
    let snap = ctx.status.snapshot();
    let welcome = ServerHello::Welcome(Welcome {
        major,
        minor,
        nonce,
        instance_id: ctx.instance_id.clone(),
        commit_revision: snap.as_ref().map_or(0, |s| s.commit_revision),
        status_revision: snap.as_ref().map_or(0, |s| s.status_revision),
        capabilities: vec!["status".into(), "subscribe".into(), "settings".into()],
    });
    if parliq_ipc::write_json(&mut conn, &welcome).is_err() {
        return conn.shutdown();
    }
    let _ = conn.set_read_timeout(None);
    tracing::info!(?client, "ipc client connected");
    let Ok(w) = conn.try_clone_conn() else {
        return conn.shutdown();
    };
    let writer: Writer<C> = Arc::new(Mutex::new(w));
    let mut session = Session {
        ctx,
        reader: None,
        subscription: None,
    };
    loop {
        let body = match parliq_ipc::read_frame(&mut conn) {
            Ok(b) => b,
            Err(FrameError::Eof) => break,
            Err(e) => {
                tracing::debug!(error = %e, "ipc client dropped");
                break;
            }
        };
        let (request_id, response) = match parliq_ipc::decode_request(&body) {
            Ok(frame) => {
                let response = session.handle(&frame.request_id, frame.request, &writer);
                (frame.request_id, response)
            }
            Err(RequestDecodeError::Rejected {
                request_id,
                code,
                message,
            }) => (request_id, IpcResponse::error(code, message)),
            Err(RequestDecodeError::Malformed(m)) => {
                tracing::debug!(error = %m, "ipc: malformed request; closing");
                break;
            }
        };
        let reply = ServerFrame::Reply {
            request_id,
            response,
        };
        if send(&writer, &reply).is_err() {
            break;
        }
    }
    if let Some((id, _)) = session.subscription.take() {
        ctx.hub.unsubscribe(id);
    }
    conn.shutdown();
}

struct Session<'a> {
    ctx: &'a Context,
    reader: Option<StoreReader>,
    /// Hub subscriber ID and its event thread.
    subscription: Option<(u64, std::thread::JoinHandle<()>)>,
}

impl Session<'_> {
    fn reader(&mut self) -> Result<&StoreReader, IpcResponse> {
        if self.reader.is_none() {
            let r = (self.ctx.open_reader)()
                .map_err(|e| IpcResponse::error(ErrorCode::Io, e.to_string()))?;
            self.reader = Some(r);
        }
        self.reader
            .as_ref()
            .ok_or_else(|| IpcResponse::error(ErrorCode::Io, "no reader"))
    }

    fn handle<C: IpcConn>(
        &mut self,
        request_id: &str,
        request: IpcRequest,
        writer: &Writer<C>,
    ) -> IpcResponse {
        match request {
            IpcRequest::GetStatus => match self.ctx.status.snapshot() {
                Some(s) => IpcResponse::Status(s),
                None => IpcResponse::error(ErrorCode::Io, "status unavailable"),
            },
            IpcRequest::Subscribe {
                after_status_revision,
                topics,
            } => self.subscribe(after_status_revision, topics, writer),
            IpcRequest::GetSettings => match self.reader() {
                Ok(r) => match r.current_settings() {
                    Ok(c) => IpcResponse::Settings {
                        revision: c.revision,
                        rules_revision: c.rules_revision,
                        settings: Box::new(c.settings),
                    },
                    Err(e) => IpcResponse::error(ErrorCode::Io, e.to_string()),
                },
                Err(e) => e,
            },
            ref req @ IpcRequest::UpdateSettings {
                expected,
                ref patch,
            } => {
                if let Err(e) = check_request_id(request_id) {
                    return e;
                }
                // The typed request re-serialized is canonical (fixed field order).
                let canonical = serde_json::to_vec(req).unwrap_or_default();
                let receipt = RequestReceipt::new(request_id, &canonical);
                self.update_settings(expected, patch, receipt)
            }
        }
    }

    fn subscribe<C: IpcConn>(
        &mut self,
        after: Option<u64>,
        topics: Vec<Topic>,
        writer: &Writer<C>,
    ) -> IpcResponse {
        if let Some((id, _)) = self.subscription.take() {
            self.ctx.hub.unsubscribe(id); // the old event thread ends with its queue
        }
        let (id, rx, gap) = self.ctx.hub.subscribe(topics);
        let snap = self.ctx.status.snapshot();
        let (status_revision, commit_revision) = snap
            .as_ref()
            .map_or((0, 0), |s| (s.status_revision, s.commit_revision));
        // A reconnect from an older status revision starts with a resnapshot.
        if after.is_some_and(|a| a < status_revision) {
            gap.store(true, Ordering::Release);
        }
        let w = writer.clone();
        let status = self.ctx.status.clone();
        let thread = std::thread::Builder::new()
            .name("parliq-ipc-events".into())
            .spawn(move || {
                let resnapshot = |w: &Writer<C>| {
                    let s = status.snapshot();
                    let event = IpcEvent::Resnapshot {
                        status_revision: s.as_ref().map_or(0, |s| s.status_revision),
                        commit_revision: s.as_ref().map_or(0, |s| s.commit_revision),
                    };
                    send(w, &ServerFrame::Event { event })
                };
                if gap.swap(false, Ordering::AcqRel) && resnapshot(&w).is_err() {
                    return;
                }
                for event in rx {
                    if send(&w, &ServerFrame::Event { event }).is_err() {
                        break;
                    }
                    if gap.swap(false, Ordering::AcqRel) && resnapshot(&w).is_err() {
                        break;
                    }
                }
                // A write failure (slow or gone client) closes the connection.
                if let Ok(c) = w.lock() {
                    c.shutdown();
                }
            });
        match thread {
            Ok(t) => {
                self.subscription = Some((id, t));
                IpcResponse::Subscribed {
                    status_revision,
                    commit_revision,
                }
            }
            Err(e) => {
                self.ctx.hub.unsubscribe(id);
                IpcResponse::error(ErrorCode::Busy, e.to_string())
            }
        }
    }

    fn update_settings(
        &mut self,
        expected: SettingsRevision,
        patch: &parliq_core::settings::SettingsPatch,
        receipt: RequestReceipt,
    ) -> IpcResponse {
        let ctx = self.ctx;
        let Ok(_guard) = ctx.settings_lock.lock() else {
            return IpcResponse::error(ErrorCode::Io, "settings lock poisoned");
        };
        let current = match self.reader().map(|r| r.current_settings()) {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => return IpcResponse::error(ErrorCode::Io, e.to_string()),
            Err(e) => return e,
        };
        // A stale `expected` is decided by the store's compare-and-set (after a receipt
        // replay check); patching the current record is only for validation here.
        let next = match current.settings.patched(patch) {
            Ok(n) => n,
            Err(e) => return IpcResponse::error(ErrorCode::InvalidArgument, e.to_string()),
        };
        match ctx
            .store
            .save_settings_blocking(expected, next.clone(), Some(receipt))
        {
            Ok(saved) => {
                if !saved.replayed {
                    tracing::info!(revision = saved.revision.get(), "settings saved");
                    (ctx.apply_settings)(saved.revision, Arc::new(next));
                    ctx.status.apply(StatusDelta {
                        settings_revision: Some(saved.revision),
                        ..StatusDelta::default()
                    });
                }
                IpcResponse::Ack {
                    entity: None,
                    revision: Some(saved.revision.get()),
                }
            }
            Err(StoreError::Conflict { current }) => IpcResponse::Error {
                code: ErrorCode::Conflict,
                current_revision: Some(current),
                message: format!("settings revision {current} is current"),
            },
            Err(StoreError::DuplicateId) => IpcResponse::error(
                ErrorCode::DuplicateId,
                "request_id was used for a different request",
            ),
            Err(StoreError::Invalid(m)) => IpcResponse::error(ErrorCode::InvalidArgument, m),
            Err(StoreError::Closed) => IpcResponse::error(ErrorCode::Busy, "store is closing"),
            Err(e) => IpcResponse::error(ErrorCode::Io, e.to_string()),
        }
    }
}

/// 02b: mutating request IDs are ULIDs inside the 7-day retry window and the skew bound.
fn check_request_id(id: &str) -> Result<(), IpcResponse> {
    let Some(at) = parliq_ipc::request_id_time_ms(id) else {
        return Err(IpcResponse::error(
            ErrorCode::InvalidArgument,
            "request_id must be a ULID",
        ));
    };
    let now = parliq_store::now_ms().max(0) as u64;
    if at + parliq_store::RECEIPT_WINDOW_MS as u64 <= now {
        return Err(IpcResponse::error(
            ErrorCode::ExpiredRequest,
            "request_id is older than the 7-day retry window",
        ));
    }
    if at > now + MAX_SKEW_MS {
        return Err(IpcResponse::error(
            ErrorCode::InvalidArgument,
            "request_id is from the future",
        ));
    }
    Ok(())
}
