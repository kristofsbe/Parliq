//! The agent's Studio/CLI IPC service (02b §Studio IPC) over any `IpcTransport`.
//!
//! Threads: one accept thread, and per connection a reader thread (handshake, then one
//! request at a time; replies are written from it) plus, once it subscribes, an event
//! thread fed by a bounded queue. A re-run runs on its own thread after admission. Nothing here runs on the coordinator, the HAL thread or
//! the release path: the store writer's commit sink and the status board only `try_send`
//! into per-client queues, and a client that stops reading loses events (then gets
//! `Resnapshot`) or is disconnected by its write timeout.

use crate::coordinator::Observer;
use crate::history_ops::{self, HistoryOps, OpError};
use parliq_core::settings::SettingsV1;
use parliq_core::{GestureId, LeaseId, PressureLevel, ResidencyState, SettingsRevision, TakeId};
use parliq_ipc::{
    ClientHello, ClientKind, EntityRef, ErrorCode, FrameError, HeldAction, HistoryEntity, IpcEvent,
    IpcRequest, IpcResponse, Navigation, Page, PageOf, PurgeScope, RequestDecodeError, ServerFrame,
    ServerHello, StatusDelta, StatusSnapshot, StudioTab, StudioUiState, Topic, Welcome,
};
use parliq_platform::{HudPhase, IpcConn, IpcTransport};
use parliq_store::{
    AudioLease, CommitIds, HeldEdit, HeldEditAction, HistoryEdit, RequestReceipt, RetentionWake,
    StoreError, StoreHandle, StoreReader,
};
use std::collections::HashMap;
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
/// A playback lease lives this long between reads (02b: renewable, expires on a stall).
const PLAYBACK_TTL: Duration = Duration::from_secs(60);
/// History rows carry a preview line, not the whole text (02b `HistoryRow`), so a page of
/// 50 always fits a frame; the detail (`GetTake`) has the full text.
const PREVIEW_BYTES: usize = 600;

// ---------------------------------------------------------------- invalidations

struct Subscriber {
    id: u64,
    client: ClientKind,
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
    fn subscribe(
        &self,
        client: ClientKind,
        topics: Vec<Topic>,
    ) -> (u64, mpsc::Receiver<IpcEvent>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::sync_channel(EVENT_QUEUE);
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let gap = Arc::new(AtomicBool::new(false));
        if let Ok(mut subs) = self.subs.lock() {
            subs.push(Subscriber {
                id,
                client,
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
    pub(crate) fn publish(&self, topics: &[Topic], event: &IpcEvent) {
        self.publish_to(None, topics, event);
    }

    /// `only`: deliver to subscribers of that client kind alone (navigation is Studio's).
    /// Returns how many subscribers got the event.
    fn publish_to(&self, only: Option<ClientKind>, topics: &[Topic], event: &IpcEvent) -> usize {
        let Ok(mut subs) = self.subs.lock() else {
            return 0;
        };
        let mut sent = 0;
        subs.retain(|s| {
            if only.is_some_and(|k| k != s.client) {
                return true;
            }
            if !s.topics.is_empty() && !topics.iter().any(|t| s.topics.contains(t)) {
                return true;
            }
            sent += 1;
            match s.tx.try_send(event.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    s.gap.store(true, Ordering::Release);
                    true
                }
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
        sent
    }

    /// A store commit (called on the writer thread via its event sink). A take whose row
    /// still exists gets `TakeCommitted` (13 §2 step 6: Studio adds the row); a deleted
    /// take gets `Tombstoned` (drop cached text and audio); anything else `StoreChanged`
    /// with the topics whose views changed.
    pub fn committed(
        &self,
        status: &StatusBoard,
        commit_revision: u64,
        kind: &str,
        ids: &CommitIds,
    ) {
        status.set_commit(commit_revision);
        if let (Some(take), Some(dump), Some(take_revision)) =
            (ids.take, ids.dump, ids.take_revision)
        {
            let event = IpcEvent::TakeCommitted {
                commit_revision,
                dump,
                take,
                take_revision,
            };
            self.publish(&[Topic::History], &event);
            if kind != "draft_saved" {
                return;
            }
        }
        if matches!(kind, "take_deleted" | "delete_take")
            && let Some(take) = ids.take
        {
            let event = IpcEvent::Tombstoned {
                commit_revision,
                entity: EntityRef::Take(take),
                scope: PurgeScope::Entity,
            };
            self.publish(&[Topic::History], &event);
            return;
        }
        let topics: &[Topic] = match kind {
            "settings_saved" => &[Topic::Settings],
            "vocabulary_saved" => &[Topic::Vocabulary],
            "register_model" => &[Topic::Models],
            "draft_saved" => &[Topic::Drafts, Topic::History],
            "bench" => &[Topic::Bench],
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
                navigation: None,
            }),
            hub,
        }
    }

    pub fn snapshot(&self) -> Option<StatusSnapshot> {
        self.snap.lock().ok().map(|s| s.clone())
    }

    /// Holds a Studio tab switch in the snapshot until the running Studio acknowledges it.
    fn set_navigation(&self, nav: Option<Navigation>) {
        if let Ok(mut s) = self.snap.lock() {
            s.navigation = nav;
        }
    }

    fn ack_navigation(&self, ticket: u64) {
        if let Ok(mut s) = self.snap.lock()
            && s.navigation.is_some_and(|n| n.ticket == ticket)
        {
            s.navigation = None;
        }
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

impl crate::setup::Notify for StatusBoard {
    /// A status-only transition (02b): bumps the status revision and publishes.
    fn notify(&self, topic: Topic, make: &dyn Fn(u64) -> IpcEvent) {
        let rev = match self.snap.lock() {
            Ok(mut s) => {
                s.status_revision += 1;
                s.status_revision
            }
            Err(_) => return,
        };
        self.hub.publish(&[topic], &make(rev));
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
    fn editor(&mut self, e: &parliq_platform::EditorEvent) {
        self.0.editor(e);
        self.1.editor(e);
    }
    fn output(&mut self, editor_mode: bool, realtime: bool) {
        self.0.output(editor_mode, realtime);
        self.1.output(editor_mode, realtime);
    }
    fn preview(&mut self, p: &parliq_platform::Preview) {
        self.0.preview(p);
        self.1.preview(p);
    }
    fn final_beat(&mut self, g: GestureId, text: &str) {
        self.0.final_beat(g, text);
        self.1.final_beat(g, text);
    }
    fn sent(&mut self, o: &crate::coordinator::Outcome, chars: usize) {
        self.0.sent(o, chars);
        self.1.sent(o, chars);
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
    /// Engine, leases and rules for History requests (re-run, held edits, audio).
    pub ops: HistoryOps,
    /// Starts a retention pass now, so a delete's queued unlink doesn't wait an hour.
    pub retention: Option<RetentionWake>,
    /// Studio's UI state from its last close (13 §3.3.1), for this agent instance.
    pub studio_state: Mutex<Option<StudioUiState>>,
    pub nav_ticket: AtomicU64,
    /// Onboarding and Settings: permissions, input devices, models (13 §2.10).
    pub setup: crate::setup::SetupIpc,
    /// Re-run request IDs admitted in this instance and their digests (02b dedupe for
    /// work that isn't a durable job yet).
    pub reruns: Mutex<HashMap<String, [u8; 32]>>,
    /// One re-run at a time: they share the engine with live dictation.
    pub rerun_gate: Arc<Mutex<()>>,
}

impl Context {
    /// Menu › Open Studio while Studio runs (13 §3.3.1, 02b `Navigate`): publish the tab
    /// switch to connected Studio clients and keep it in status until acknowledged.
    /// Returns false when no Studio is subscribed (the caller launches one with `--tab`).
    pub fn navigate(&self, tab: StudioTab) -> bool {
        let ticket = self.nav_ticket.fetch_add(1, Ordering::Relaxed) + 1;
        let event = IpcEvent::Navigate { ticket, tab };
        let sent = self
            .hub
            .publish_to(Some(ClientKind::Studio), &[Topic::Status], &event);
        if sent > 0 {
            self.status.set_navigation(Some(Navigation { ticket, tab }));
        }
        sent > 0
    }
}

/// RAII slot for one active IPC connection; guarantees the counter is released on normal
/// exit, spawn failure, or panic (review 2026-11-28 B20).
pub(crate) struct ConnSlot(Arc<AtomicUsize>);

impl ConnSlot {
    pub(crate) fn try_acquire(live: &Arc<AtomicUsize>, cap: usize) -> Option<Self> {
        let mut n = live.load(Ordering::Acquire);
        loop {
            if n >= cap {
                return None;
            }
            match live.compare_exchange_weak(n, n + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self(live.clone())),
                Err(seen) => n = seen,
            }
        }
    }
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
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
                let (mut conn, peer) = match transport.accept() {
                    Ok(c) => c,
                    Err(error) => {
                        tracing::warn!(%error, "ipc accept failed");
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    }
                };
                // Review 2026-11-28 B20: enforce MAX_CONNECTIONS before spawning a thread.
                let Some(slot) = ConnSlot::try_acquire(&live, MAX_CONNECTIONS) else {
                    let _ = conn.set_write_timeout(Some(Duration::from_millis(100)));
                    let _ = parliq_ipc::write_json(
                        &mut conn,
                        &ServerHello::Error {
                            code: ErrorCode::Busy,
                            message: "too many clients".into(),
                        },
                    );
                    conn.shutdown();
                    continue;
                };
                let ctx = ctx.clone();
                let spawned = std::thread::Builder::new()
                    .name("parliq-ipc-conn".into())
                    .spawn(move || {
                        let _slot = slot;
                        tracing::debug!(uid = peer.uid, pid = ?peer.pid, "ipc client");
                        serve(conn, &ctx);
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
fn serve<C: IpcConn>(mut conn: C, ctx: &Arc<Context>) {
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
        capabilities: [
            "status",
            "subscribe",
            "settings",
            "history",
            "audio",
            "rerun",
            "held",
            "navigate",
            "bench",
        ]
        .map(String::from)
        .to_vec(),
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
        client,
        reader: None,
        subscription: None,
        audio: HashMap::new(),
        mic: Vec::new(),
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
            // The device list asks CoreAudio, which can stall for minutes when the audio
            // system is wedged: answered on its own thread, so the connection's other
            // requests (settings, models, the meter) never queue behind it.
            Ok(frame) if matches!(frame.request, IpcRequest::ListInputDevices) => {
                let req_id = frame.request_id.clone();
                let (c, w, id) = (ctx.clone(), writer.clone(), frame.request_id);
                let spawned = std::thread::Builder::new()
                    .name("parliq-ipc-devices".into())
                    .spawn(move || {
                        let response = list_devices(&c);
                        let _ = send(
                            &w,
                            &ServerFrame::Reply {
                                request_id: id,
                                response,
                            },
                        );
                    });
                if spawned.is_ok() {
                    continue;
                }
                // Review 2026-11-28 B20: preserve the caller's request_id on spawn failure.
                (
                    req_id,
                    IpcResponse::error(ErrorCode::Busy, "no thread for the device list"),
                )
            }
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
    // 02b rule 2: playback leases end with their connection; so does the live meter.
    for (lease, _) in session.audio.drain() {
        ctx.ops.leases.release(lease);
    }
    if let Some(m) = &ctx.setup.mic {
        for lease in session.mic.drain(..) {
            m.stop(lease);
        }
    }
    conn.shutdown();
}

struct Session<'a> {
    ctx: &'a Arc<Context>,
    client: ClientKind,
    reader: Option<StoreReader>,
    /// Hub subscriber ID and its event thread.
    subscription: Option<(u64, std::thread::JoinHandle<()>)>,
    /// This connection's playback leases and their open, digest-checked spool readers.
    audio: HashMap<LeaseId, (AudioLease, parliq_audio::spool::SpoolReader)>,
    /// This connection's live-meter leases (Settings › Microphone).
    mic: Vec<LeaseId>,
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
                let receipt = match receipt(request_id, req) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                self.update_settings(expected, patch, receipt)
            }
            IpcRequest::AckNavigation { ticket } => {
                self.ctx.status.ack_navigation(ticket);
                IpcResponse::Ack {
                    entity: None,
                    revision: None,
                }
            }
            IpcRequest::ListHistory { query, page } => self.list_history(&query, &page),
            IpcRequest::GetTake { take, .. } => self.get_take(take),
            IpcRequest::PreviewDelete { entity } => self.preview_delete(entity),
            IpcRequest::AcquireAudio { take } => self.acquire_audio(take),
            IpcRequest::ReadAudio {
                lease,
                start,
                frames,
            } => self.read_audio(lease, start, frames),
            IpcRequest::ReleaseLease { lease } => {
                self.audio.remove(&lease);
                self.ctx.ops.leases.release(lease);
                IpcResponse::Ack {
                    entity: None,
                    revision: None,
                }
            }
            IpcRequest::SaveStudioState { state } => {
                tracing::info!(
                    tab = ?state.tab,
                    selected = state.selected.is_some(),
                    "studio state saved"
                );
                if let Ok(mut s) = self.ctx.studio_state.lock() {
                    *s = Some(state);
                }
                IpcResponse::Ack {
                    entity: None,
                    revision: None,
                }
            }
            IpcRequest::GetStudioState => {
                IpcResponse::StudioState(self.ctx.studio_state.lock().ok().and_then(|s| s.clone()))
            }
            IpcRequest::ListVocabulary { page } => self.list_vocabulary(&page),
            ref req @ IpcRequest::EditVocabulary {
                expected_rules,
                ref edit,
            } => {
                let receipt = match receipt(request_id, req) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                self.edit_vocabulary(expected_rules, vec![edit.clone()], receipt)
            }
            ref req @ IpcRequest::ImportVocabulary {
                expected_rules,
                ref edits,
            } => {
                if edits.is_empty() || edits.len() > parliq_ipc::MAX_IMPORT_EDITS {
                    return IpcResponse::error(
                        ErrorCode::InvalidArgument,
                        format!(
                            "an import carries 1–{} edits, not {}",
                            parliq_ipc::MAX_IMPORT_EDITS,
                            edits.len()
                        ),
                    );
                }
                let receipt = match receipt(request_id, req) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                tracing::info!(edits = edits.len(), "vocabulary import");
                self.edit_vocabulary(expected_rules, edits.clone(), receipt)
            }
            IpcRequest::TermUsage => match self.reader() {
                Ok(r) => match r.term_usage() {
                    Ok(m) => {
                        let mut counts: Vec<parliq_ipc::TermUse> = m
                            .into_iter()
                            .map(|(term, takes)| parliq_ipc::TermUse { term, takes })
                            .collect();
                        counts.sort_by_key(|c| c.term);
                        IpcResponse::TermUsage { counts }
                    }
                    Err(e) => {
                        let e = history_ops::store_error(e);
                        IpcResponse::error(e.0, e.1)
                    }
                },
                Err(e) => e,
            },
            req @ (IpcRequest::ListBenchCorpora { .. }
            | IpcRequest::ListBenchRuns { .. }
            | IpcRequest::StartBench { .. }
            | IpcRequest::GetBenchRun { .. }
            | IpcRequest::GetBenchResults { .. }
            | IpcRequest::ControlBench { .. }
            | IpcRequest::ExportBench { .. }
            | IpcRequest::ReadExport { .. }
            | IpcRequest::RunCleanupAb { .. }) => match self.reader() {
                Ok(r) => crate::labs::handle(req, r),
                Err(e) => e,
            },
            IpcRequest::TeachPreview {
                ref edit,
                expected_rules,
                ref page,
                focus,
            } => self.teach_preview(edit, expected_rules, page, focus),
            IpcRequest::PermissionAction { capability, action } => {
                match &self.ctx.setup.permissions {
                    Some(p) => match p.act(capability, action) {
                        Ok(s) => IpcResponse::Permissions(s),
                        Err((code, m)) => IpcResponse::error(code, m),
                    },
                    None => IpcResponse::error(ErrorCode::Unsupported, "no permission probes"),
                }
            }
            IpcRequest::ListInputDevices => list_devices(self.ctx),
            IpcRequest::ListModels { .. } => match &self.ctx.setup.models {
                Some(m) => IpcResponse::Models(PageOf {
                    items: m.list(),
                    next_cursor: None,
                    commit_revision: self.ctx.status.snapshot().map_or(0, |s| s.commit_revision),
                }),
                None => IpcResponse::error(ErrorCode::Unsupported, "no model registry"),
            },
            IpcRequest::ModelAction {
                model,
                expected,
                action,
            } => match &self.ctx.setup.models {
                Some(m) => match m.act(&model, expected, action) {
                    Ok(crate::setup::ModelDone::Deleted { freed_bytes }) => {
                        IpcResponse::ModelDeleted { model, freed_bytes }
                    }
                    Ok(_) => IpcResponse::Ack {
                        entity: None,
                        revision: None,
                    },
                    Err((code, msg)) => IpcResponse::error(code, msg),
                },
                None => IpcResponse::error(ErrorCode::Unsupported, "no model registry"),
            },
            ref req @ IpcRequest::SelectDailyModel {
                ref model,
                expected,
            } => {
                let receipt = match receipt(request_id, req) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                self.select_daily(model, expected, receipt)
            }
            IpcRequest::ResolveHfLink { ref link } => match &self.ctx.setup.models {
                Some(m) => match m.resolve_hf(link) {
                    Ok(l) => IpcResponse::HfListing(l),
                    Err((code, msg)) => IpcResponse::error(code, msg),
                },
                None => IpcResponse::error(ErrorCode::Unsupported, "no model registry"),
            },
            IpcRequest::AddHfModel { repo, commit, path } => match &self.ctx.setup.models {
                Some(m) => match m.add_hf(repo, commit, path) {
                    Ok(()) => IpcResponse::Ack {
                        entity: None,
                        revision: None,
                    },
                    Err((code, msg)) => IpcResponse::error(code, msg),
                },
                None => IpcResponse::error(ErrorCode::Unsupported, "no model registry"),
            },
            IpcRequest::ImportModelFile { path } => match &self.ctx.setup.models {
                Some(m) => match m.import_file(path) {
                    Ok(()) => IpcResponse::Ack {
                        entity: None,
                        revision: None,
                    },
                    Err((code, msg)) => IpcResponse::error(code, msg),
                },
                None => IpcResponse::error(ErrorCode::Unsupported, "no model registry"),
            },
            IpcRequest::FrontmostApp => match &self.ctx.setup.app_behind {
                Some(f) => match f() {
                    Some((bundle_id, name)) => {
                        tracing::info!(bundle = %bundle_id, "frontmost app for Studio");
                        IpcResponse::FrontmostApp { bundle_id, name }
                    }
                    None => IpcResponse::error(
                        ErrorCode::Missing,
                        "no app window behind Studio: click into the app, then back here",
                    ),
                },
                None => IpcResponse::error(ErrorCode::Unsupported, "not on this platform yet"),
            },
            IpcRequest::LoginItem { enable } => match &self.ctx.setup.autostart {
                Some(a) => {
                    let state = match enable {
                        None => Ok(a.state()),
                        Some(on) => a.set_enabled(on),
                    };
                    match state {
                        Ok(state) => {
                            tracing::info!(?enable, ?state, "login item");
                            IpcResponse::LoginItem {
                                state: crate::setup::login_item_state(state),
                            }
                        }
                        Err(e) => {
                            tracing::warn!(?enable, error = %e, "login item change failed");
                            IpcResponse::error(ErrorCode::Precondition, e)
                        }
                    }
                }
                None => IpcResponse::error(ErrorCode::Unsupported, "not on this platform yet"),
            },
            IpcRequest::QuitWhenIdle => match &self.ctx.setup.quit_when_idle {
                Some(q) => {
                    let busy = q();
                    tracing::info!(busy, "quit when idle requested");
                    IpcResponse::Quitting { busy }
                }
                None => IpcResponse::error(ErrorCode::Unsupported, "no quit hook"),
            },
            IpcRequest::StartMicTest { .. } => match &self.ctx.setup.mic {
                Some(m) => {
                    let lease = m.start();
                    self.mic.push(lease);
                    IpcResponse::MicTest { lease }
                }
                None => IpcResponse::error(ErrorCode::Unsupported, "no live meter here"),
            },
            IpcRequest::StopMicTest { lease } => match &self.ctx.setup.mic {
                Some(m) if self.mic.contains(&lease) => {
                    self.mic.retain(|l| *l != lease);
                    m.stop(lease);
                    IpcResponse::Ack {
                        entity: None,
                        revision: None,
                    }
                }
                _ => IpcResponse::error(ErrorCode::LeaseRevoked, "no such meter lease"),
            },
            ref req @ (IpcRequest::SetPin { .. }
            | IpcRequest::DeleteHistory { .. }
            | IpcRequest::Rerun { .. }
            | IpcRequest::ResolveHeld { .. }) => {
                let receipt = match receipt(request_id, req) {
                    Ok(r) => r,
                    Err(e) => return e,
                };
                match self.mutate(request, receipt) {
                    Ok(r) => r,
                    Err(OpError(code, message)) => IpcResponse::Error {
                        code,
                        current_revision: None,
                        message,
                    },
                }
            }
        }
    }

    fn list_history(
        &mut self,
        query: &parliq_core::history::HistoryFilter,
        page: &Page,
    ) -> IpcResponse {
        let limit = page.limit.clamp(1, parliq_ipc::MAX_PAGE);
        let after = match page
            .cursor
            .as_deref()
            .map(parliq_ipc::decode_history_cursor)
        {
            Some(None) => {
                return IpcResponse::error(ErrorCode::InvalidArgument, "stale or foreign cursor");
            }
            Some(Some(c)) => Some(c),
            None => None,
        };
        let commit_revision = self.ctx.status.snapshot().map_or(0, |s| s.commit_revision);
        let reader = match self.reader() {
            Ok(r) => r,
            Err(e) => return e,
        };
        match reader.history(query, after, u32::from(limit)) {
            Ok(mut rows) => {
                for r in &mut rows {
                    preview(&mut r.final_text);
                }
                let next_cursor = (rows.len() == usize::from(limit))
                    .then(|| {
                        rows.last()
                            .map(|r| parliq_ipc::encode_history_cursor(&r.cursor()))
                    })
                    .flatten();
                IpcResponse::History(PageOf {
                    items: rows,
                    next_cursor,
                    commit_revision,
                })
            }
            Err(e) => op_response(history_ops::store_error(e)),
        }
    }

    fn get_take(&mut self, take: TakeId) -> IpcResponse {
        let reader = match self.reader() {
            Ok(r) => r,
            Err(e) => return e,
        };
        match reader.take_detail(take) {
            Ok(Some(d)) => IpcResponse::Take { view: Box::new(d) },
            Ok(None) => gone_or_missing(reader, take),
            Err(e) => op_response(history_ops::store_error(e)),
        }
    }

    fn preview_delete(&mut self, entity: HistoryEntity) -> IpcResponse {
        let take = match take_scope(entity) {
            Ok(t) => t,
            Err(e) => return op_response(e),
        };
        let reader = match self.reader() {
            Ok(r) => r,
            Err(e) => return e,
        };
        match reader.delete_impact(take) {
            Ok(Some(i)) => IpcResponse::DeletePreview(parliq_ipc::DeleteImpact {
                entity,
                revision: i.take_revision,
                drafts: i.drafts,
                takes: i.takes,
                benches: i.bench_runs,
                digest: i.digest,
            }),
            Ok(None) => gone_or_missing(reader, take),
            Err(e) => op_response(history_ops::store_error(e)),
        }
    }

    /// 02b `AcquireAudio`: a playback lease under a live metadata check, and the take's
    /// spool opened against the digest the store recorded.
    fn acquire_audio(&mut self, take: TakeId) -> IpcResponse {
        let ops = &self.ctx.ops;
        let lease = {
            let reader = match self.reader() {
                Ok(r) => r,
                Err(e) => return e,
            };
            match ops.leases.lease_audio(
                reader,
                take,
                parliq_store::LeaseHolder::Playback,
                PLAYBACK_TTL,
            ) {
                Ok(l) => l,
                Err(e) => return op_response(history_ops::store_error(e)),
            }
        };
        let dir = ops.spool_root.join(take.to_string());
        match parliq_audio::spool::SpoolReader::open(&dir, lease.digest) {
            Ok(r) => {
                self.audio.insert(lease.id, (lease, r));
                IpcResponse::AudioLease {
                    lease: lease.id,
                    artifact: lease.artifact,
                    end: lease.end,
                    digest: lease.digest,
                }
            }
            Err(e) => {
                ops.leases.release(lease.id);
                IpcResponse::error(ErrorCode::Io, format!("audio unavailable: {e}"))
            }
        }
    }

    /// 02b `ReadAudio`: at most 32 768 samples, capped by the lease's extent; every read
    /// checks the lease (a delete revokes it) and renews it while renewal is allowed.
    fn read_audio(
        &mut self,
        lease: LeaseId,
        start: parliq_core::SampleIndex,
        frames: u32,
    ) -> IpcResponse {
        let leases = &self.ctx.ops.leases;
        if let Err(e) = leases.check(lease) {
            self.audio.remove(&lease);
            return op_response(history_ops::store_error(e));
        }
        let _ = leases.renew(lease, PLAYBACK_TTL);
        let Some((l, reader)) = self.audio.get_mut(&lease) else {
            return IpcResponse::error(ErrorCode::LeaseRevoked, "not this connection's lease");
        };
        let end = l.end.0.min(reader.end().0);
        if start.0 > end {
            return IpcResponse::error(ErrorCode::InvalidArgument, "start is past the audio");
        }
        let n = u64::from(frames.min(parliq_ipc::MAX_AUDIO_FRAMES)).min(end - start.0);
        let to = parliq_core::SampleIndex(start.0 + n);
        match reader.range(start..to) {
            Ok(pcm) => match parliq_ipc::worker::encode_pcm(&pcm) {
                Ok(b64) => IpcResponse::AudioChunk {
                    start,
                    frames: pcm.len() as u32,
                    pcm_s16le_base64: b64,
                    end: to.0 >= end,
                },
                Err(e) => IpcResponse::error(ErrorCode::Io, e.to_string()),
            },
            Err(e) => IpcResponse::error(ErrorCode::Io, e.to_string()),
        }
    }

    /// Pin, delete, re-run and held edits (02b): each checked against the take's revision
    /// in the store writer, with the request receipt in the same transaction.
    fn mutate(
        &mut self,
        request: IpcRequest,
        receipt: RequestReceipt,
    ) -> Result<IpcResponse, OpError> {
        let ctx = self.ctx;
        let edit = |e: HistoryEdit, r: RequestReceipt| {
            ctx.store
                .edit_blocking(e, Some(r))
                .map_err(history_ops::store_error)
        };
        match request {
            IpcRequest::SetPin {
                entity,
                expected,
                pinned,
            } => {
                let take = take_scope(entity)?;
                let e = edit(
                    HistoryEdit::SetPin {
                        take,
                        expected,
                        pinned,
                    },
                    receipt,
                )?;
                tracing::info!(%take, pinned, replayed = e.replayed, "history: pin");
                Ok(IpcResponse::Ack {
                    entity: Some(EntityRef::Take(take)),
                    revision: e.take_revision,
                })
            }
            IpcRequest::DeleteHistory {
                entity,
                expected,
                impact,
            } => {
                let take = take_scope(entity)?;
                let e = edit(
                    HistoryEdit::Delete {
                        take,
                        expected,
                        impact,
                    },
                    receipt,
                )?;
                tracing::info!(%take, replayed = e.replayed, "history: deleted");
                if let Ok(reader) = self.reader() {
                    crate::labs::revoke_stale_exports(reader);
                }
                if let Some(w) = &ctx.retention {
                    w.wake();
                }
                Ok(IpcResponse::Ack {
                    entity: Some(EntityRef::Take(take)),
                    revision: None,
                })
            }
            IpcRequest::Rerun {
                take,
                expected,
                spec,
            } => self.rerun(take, expected, spec, receipt),
            IpcRequest::ResolveHeld {
                version,
                expected,
                patch,
                action,
            } => {
                let action = match action {
                    HeldAction::Copy => HeldEditAction::Copy,
                    HeldAction::NewDraft => HeldEditAction::NewDraft,
                    HeldAction::Dismiss => HeldEditAction::Dismiss,
                    HeldAction::Editor { .. } => {
                        return Err(OpError(
                            ErrorCode::Unsupported,
                            "editor overrides arrive with the floating editor".into(),
                        ));
                    }
                };
                let reader = self.reader().map_err(err_of)?;
                let inputs = reader
                    .version_inputs(None, Some(version))
                    .map_err(history_ops::store_error)?
                    .ok_or_else(|| OpError(ErrorCode::Gone, "that version is gone".into()))?;
                let take = inputs.take;
                if inputs.take_revision != expected {
                    return Err(OpError(
                        ErrorCode::Conflict,
                        format!("take revision {} is current", inputs.take_revision),
                    ));
                }
                let vocab = ctx.ops.vocabulary.current();
                let rules = &vocab.compiled;
                let (result, held) = match action {
                    HeldEditAction::Dismiss => {
                        let held = inputs
                            .record
                            .as_ref()
                            .and_then(|r| r.held_back.iter().find(|h| h.patch.id == patch))
                            .cloned()
                            .ok_or_else(|| {
                                OpError(ErrorCode::Missing, "that edit isn't held".into())
                            })?;
                        (None, held)
                    }
                    _ => {
                        let (v, h) = history_ops::held_override(&inputs, patch, rules)?;
                        (Some(v), h)
                    }
                };
                let draft = match (action, &result) {
                    (HeldEditAction::NewDraft, Some(v)) => Some(parliq_store::NewDraftRevision {
                        draft: parliq_core::DraftId::new(),
                        at_ms: parliq_store::now_ms(),
                        reason: "held_override".into(),
                        dump: None,
                        target: parliq_store::TargetApp::default(),
                        text: v.clean.as_ref().map(|c| c.text.clone()).unwrap_or_default(),
                        selection_utf16: None,
                        sources: vec![take],
                    }),
                    _ => None,
                };
                let e = edit(
                    HistoryEdit::Held(Box::new(HeldEdit {
                        take,
                        expected,
                        source: version,
                        patch,
                        rule_id: held.patch.rule.0.to_string(),
                        held_by: serde_json::to_value(&held.by).unwrap_or_default(),
                        action,
                        result,
                        draft,
                        at_ms: parliq_store::now_ms(),
                    })),
                    receipt,
                )?;
                tracing::info!(%take, patch = patch.0, ?action, replayed = e.replayed, "history: held edit resolved");
                Ok(IpcResponse::Ack {
                    entity: e.version.map(EntityRef::Transcript),
                    revision: e.take_revision,
                })
            }
            _ => Err(OpError(
                ErrorCode::Unsupported,
                "not a History mutation".into(),
            )),
        }
    }

    /// 02b `Rerun`: admitted here (revision, model, audio lease), then run on the re-run
    /// thread; the reply is the admission. The new version arrives as `TakeCommitted`.
    /// Re-runs are never delivered (02b rule 1: recovery and rerun never grant output).
    fn rerun(
        &mut self,
        take: TakeId,
        expected: u64,
        spec: parliq_ipc::RerunSpec,
        receipt: RequestReceipt,
    ) -> Result<IpcResponse, OpError> {
        let ctx = self.ctx.clone();
        {
            let mut seen = ctx
                .reruns
                .lock()
                .map_err(|_| OpError(ErrorCode::Io, "rerun table poisoned".into()))?;
            match seen.get(&receipt.request_id) {
                Some(d) if *d == receipt.digest => {
                    return Ok(IpcResponse::Ack {
                        entity: Some(EntityRef::Take(take)),
                        revision: None,
                    });
                }
                Some(_) => {
                    return Err(OpError(
                        ErrorCode::DuplicateId,
                        "request_id was used for a different request".into(),
                    ));
                }
                None => {}
            }
            let reader = self.reader().map_err(err_of)?;
            let settings = reader
                .current_settings()
                .map_err(history_ops::store_error)?
                .settings;
            let inputs = reader
                .version_inputs(Some(take), spec.source_version)
                .map_err(history_ops::store_error)?
                .ok_or_else(|| OpError(ErrorCode::Gone, "this take has no stored text".into()))?;
            let job = ctx
                .ops
                .admit_rerun(inputs, expected, spec, &settings, reader)?;
            seen.insert(receipt.request_id.clone(), receipt.digest);
            let c = ctx.clone();
            let spawned = std::thread::Builder::new()
                .name("parliq-rerun".into())
                .spawn(move || {
                    let _one = c.rerun_gate.lock();
                    let t0 = std::time::Instant::now();
                    let result = c.ops.run_rerun(&job).and_then(|(version, resolved, register)| {
                        // A chosen model is registered before a version names it.
                        if let Some((model, manifest)) = register
                            && let Err(e) = c.store.try_post(parliq_store::StoreCmd::RegisterModel {
                                model,
                                manifest,
                                at_ms: parliq_store::now_ms(),
                            })
                        {
                            tracing::warn!(error = ?e, "history: model registration dropped");
                        }
                        c.store
                            .edit_blocking(HistoryEdit::Rerun {
                                version: Box::new(version),
                                resolved,
                            }, None)
                            .map_err(history_ops::store_error)
                    });
                    match result {
                        Ok(e) => tracing::info!(%take, ms = t0.elapsed().as_millis() as u64, version = ?e.version, "history: re-run stored"),
                        Err(OpError(code, m)) => tracing::warn!(%take, ?code, error = %m, "history: re-run failed"),
                    }
                });
            if let Err(e) = spawned {
                seen.remove(&receipt.request_id);
                return Err(OpError(ErrorCode::Busy, e.to_string()));
            }
        }
        Ok(IpcResponse::Ack {
            entity: Some(EntityRef::Take(take)),
            revision: None,
        })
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
        let (id, rx, gap) = self.ctx.hub.subscribe(self.client, topics);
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

    /// 02b `ListVocabulary`: terms then rules by id; the cursor is an offset into that
    /// order, bound to nothing else (the library is small: ≤ 2,000 terms).
    fn list_vocabulary(&mut self, page: &parliq_ipc::Page) -> IpcResponse {
        let (entries, _, commit) = match self.reader().map(|r| r.vocabulary()) {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return IpcResponse::error(ErrorCode::Io, e.to_string()),
            Err(e) => return e,
        };
        let from = match page.cursor.as_deref().map(str::parse::<usize>) {
            None => 0,
            Some(Ok(n)) => n,
            Some(Err(_)) => return IpcResponse::error(ErrorCode::InvalidArgument, "bad cursor"),
        };
        let limit = usize::from(page.limit.clamp(1, parliq_ipc::MAX_PAGE));
        let to = (from + limit).min(entries.len());
        IpcResponse::Vocabulary(parliq_ipc::PageOf {
            items: entries.get(from..to).map(<[_]>::to_vec).unwrap_or_default(),
            next_cursor: (to < entries.len()).then(|| to.to_string()),
            commit_revision: commit,
        })
    }

    /// 02b `EditVocabulary`: one edit as the next rule revision (compare-and-set), then
    /// published for the next press and for History's cleanup.
    fn edit_vocabulary(
        &mut self,
        expected: u64,
        edits: Vec<parliq_core::text::VocabularyEdit>,
        receipt: RequestReceipt,
    ) -> IpcResponse {
        let ctx = self.ctx;
        let reader = match self.reader() {
            Ok(r) => r,
            Err(e) => return e,
        };
        match crate::vocabulary::save_and_publish(
            &ctx.store,
            reader,
            &ctx.ops.vocabulary,
            expected,
            edits,
            Some(receipt),
        ) {
            Ok(rules_revision) => {
                tracing::info!(rules_revision, "vocabulary saved over IPC");
                let v = ctx.ops.vocabulary.current();
                let warnings = parliq_clean::Rules::compile(&v.terms, &v.rules)
                    .map(|(_, w)| w)
                    .unwrap_or_default();
                IpcResponse::VocabularySaved {
                    rules_revision,
                    warnings,
                }
            }
            Err(StoreError::Conflict { current }) => IpcResponse::Error {
                code: ErrorCode::Conflict,
                current_revision: Some(current),
                message: format!("rule revision {current} is current"),
            },
            Err(e) => {
                let e = history_ops::store_error(e);
                IpcResponse::error(e.0, e.1)
            }
        }
    }

    /// 02b `TeachPreview` (13 §2.12): the takes `edit` would change, paged by offset into
    /// that list (newest first). Nothing is stored.
    fn teach_preview(
        &mut self,
        edit: &parliq_core::text::VocabularyEdit,
        expected: u64,
        page: &Page,
        focus: Option<TakeId>,
    ) -> IpcResponse {
        let from = match page.cursor.as_deref().map(str::parse::<usize>) {
            None => 0,
            Some(Ok(n)) => n,
            Some(Err(_)) => return IpcResponse::error(ErrorCode::InvalidArgument, "bad cursor"),
        };
        let ctx = self.ctx;
        let reader = match self.reader() {
            Ok(r) => r,
            Err(e) => return e,
        };
        let t0 = std::time::Instant::now();
        match crate::vocabulary::teach_preview(
            reader,
            &ctx.ops.vocabulary,
            expected,
            edit,
            focus,
            &ctx.ops.busy,
        ) {
            Ok(o) => {
                let matches = o.changes.len();
                tracing::info!(
                    matches,
                    scanned = o.scanned,
                    focus_changes = o.focus.as_ref().map(|f| f.before != f.after),
                    ms = t0.elapsed().as_millis() as u64,
                    "teach preview"
                );
                let limit = usize::from(page.limit.clamp(1, parliq_ipc::MAX_PAGE));
                let to = (from + limit).min(matches);
                let commit_revision = ctx.status.snapshot().map_or(0, |s| s.commit_revision);
                let next_cursor = (to < matches).then(|| to.to_string());
                let items = o
                    .changes
                    .into_iter()
                    .skip(from)
                    .take(to.saturating_sub(from));
                IpcResponse::TeachPreview {
                    matches: matches as u64,
                    changes: PageOf {
                        items: items.collect(),
                        next_cursor,
                        commit_revision,
                    },
                    warnings: o.warnings,
                    scanned: o.scanned,
                    focus: o.focus.map(Box::new),
                }
            }
            Err(crate::vocabulary::TeachError::Conflict { current }) => IpcResponse::Error {
                code: ErrorCode::Conflict,
                current_revision: Some(current),
                message: format!("rule revision {current} is current"),
            },
            Err(crate::vocabulary::TeachError::Invalid(m)) => {
                IpcResponse::error(ErrorCode::InvalidArgument, m)
            }
            Err(crate::vocabulary::TeachError::Store(e)) => {
                op_response(history_ops::store_error(e))
            }
        }
    }

    /// 02b `SelectDailyModel` (13 §2.11 `[use]`, Labs `Make active`): an engine-group
    /// revision naming the model, with `engine.language` reset when the model can't take
    /// it. The coordinator switches the engine when it applies the revision (between takes).
    fn select_daily(
        &mut self,
        model: &parliq_ipc::ModelKey,
        expected: SettingsRevision,
        receipt: RequestReceipt,
    ) -> IpcResponse {
        let Some(models) = self.ctx.setup.models.clone() else {
            return IpcResponse::error(ErrorCode::Unsupported, "no model registry");
        };
        let manifest = match models.check_daily(model) {
            Ok(m) => m,
            Err((code, msg)) => return IpcResponse::error(code, msg),
        };
        let current = match self.reader().map(|r| r.current_settings()) {
            Ok(Ok(c)) => c,
            Ok(Err(e)) => return IpcResponse::error(ErrorCode::Io, e.to_string()),
            Err(e) => return e,
        };
        let mut engine = current.settings.engine.clone();
        engine.daily_model = Some(parliq_core::settings::ModelChoice {
            id: model.id.clone(),
            sha256: model.sha256,
        });
        engine.language = manifest.caps().language_for(engine.language.as_deref());
        let patch = parliq_core::settings::SettingsPatch {
            engine: Some(engine),
            ..Default::default()
        };
        let r = self.update_settings(expected, &patch, receipt);
        if matches!(r, IpcResponse::Ack { .. }) {
            tracing::info!(model = %model.id, "daily model chosen in Settings");
            models.touch();
        }
        r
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

impl Context {
    /// Menu bar `Style ▸` (13 §3.4): persists a new default cleanup style off the main thread.
    #[cfg(target_os = "macos")]
    pub fn set_default_style(self: &Arc<Self>, style: parliq_core::settings::OutputStyle) {
        let ctx = self.clone();
        let _ = std::thread::Builder::new()
            .name("parliq-menu-style".into())
            .spawn(move || {
                let Ok(_guard) = ctx.settings_lock.lock() else {
                    return;
                };
                let Ok(reader) = (ctx.open_reader)() else {
                    return;
                };
                let Ok(cur) = reader.current_settings() else {
                    return;
                };
                let mut next = cur.settings;
                next.cleanup.default_style = style;
                if let Ok(saved) =
                    ctx.store
                        .save_settings_blocking(cur.revision, next.clone(), None)
                {
                    tracing::info!(
                        ?style,
                        revision = saved.revision.get(),
                        "style set from menu"
                    );
                    (ctx.apply_settings)(saved.revision, Arc::new(next));
                    ctx.status.apply(StatusDelta {
                        settings_revision: Some(saved.revision),
                        ..StatusDelta::default()
                    });
                }
            });
    }

    /// Menu bar `Model ▸` (13 §3.4): persists a new daily model off the main thread.
    #[cfg(target_os = "macos")]
    pub fn select_daily_by_id(self: &Arc<Self>, id: String) {
        let ctx = self.clone();
        let _ = std::thread::Builder::new()
            .name("parliq-menu-model".into())
            .spawn(move || {
                let Some(models) = ctx.setup.models.clone() else {
                    return;
                };
                let Some(view) = models.list().into_iter().find(|m| m.model.id.as_str() == id)
                else {
                    return;
                };
                let Ok(manifest) = models.check_daily(&view.model) else {
                    return;
                };
                let Ok(_guard) = ctx.settings_lock.lock() else {
                    return;
                };
                let Ok(reader) = (ctx.open_reader)() else {
                    return;
                };
                let Ok(cur) = reader.current_settings() else {
                    return;
                };
                let mut next = cur.settings;
                next.engine.daily_model = Some(parliq_core::settings::ModelChoice {
                    id: view.model.id.clone(),
                    sha256: view.model.sha256,
                });
                next.engine.language = manifest
                    .caps()
                    .language_for(next.engine.language.as_deref());
                if let Ok(saved) = ctx
                    .store
                    .save_settings_blocking(cur.revision, next.clone(), None)
                {
                    tracing::info!(model = %view.model.id, revision = saved.revision.get(), "daily model set from menu");
                    models.touch();
                    (ctx.apply_settings)(saved.revision, Arc::new(next));
                    ctx.status.apply(StatusDelta {
                        settings_revision: Some(saved.revision),
                        ..StatusDelta::default()
                    });
                }
            });
    }

    /// Menu bar `Model ▸` entries: installed runnable models, read when the menu opens.
    #[cfg(target_os = "macos")]
    pub fn menu_models(&self) -> Vec<(String, String, bool)> {
        let Some(models) = self.setup.models.as_ref() else {
            return Vec::new();
        };
        models
            .list()
            .into_iter()
            .filter(|m| {
                matches!(m.availability, parliq_ipc::ModelAvailability::Ready { .. })
                    && m.needs.is_none()
            })
            .map(|m| {
                let name = if m.display_name.trim().is_empty() {
                    m.model.id.to_string()
                } else {
                    m.display_name
                };
                (m.model.id.to_string(), name, m.daily)
            })
            .collect()
    }
}

/// 02b `ListInputDevices`, with `selected` from the current `audio.device`. Runs on its
/// own thread (see `serve`), with a reader of its own.
fn list_devices(ctx: &Arc<Context>) -> IpcResponse {
    let Some(list) = &ctx.setup.devices else {
        return IpcResponse::error(ErrorCode::Unsupported, "no device enumeration");
    };
    let mut devices = match list() {
        Ok(d) => d,
        Err(e) => return IpcResponse::error(ErrorCode::Io, e),
    };
    let chosen = (ctx.open_reader)()
        .ok()
        .and_then(|r| r.current_settings().ok())
        .and_then(|c| match c.settings.audio.device {
            parliq_core::settings::DeviceSelection::Explicit { uid } => Some(uid),
            parliq_core::settings::DeviceSelection::SystemDefault { .. } => None,
        });
    for d in &mut devices {
        d.selected = match &chosen {
            Some(uid) => *uid == d.uid,
            None => d.default,
        };
    }
    IpcResponse::Devices(devices)
}

/// The receipt for a mutating request: its ID (checked) and the digest of the typed
/// request re-serialized, which is canonical (fixed field order).
fn receipt(request_id: &str, req: &IpcRequest) -> Result<RequestReceipt, IpcResponse> {
    check_request_id(request_id)?;
    let canonical = serde_json::to_vec(req).unwrap_or_default();
    Ok(RequestReceipt::new(request_id, &canonical))
}

fn op_response(OpError(code, message): OpError) -> IpcResponse {
    IpcResponse::error(code, message)
}

fn err_of(r: IpcResponse) -> OpError {
    match r {
        IpcResponse::Error { code, message, .. } => OpError(code, message),
        _ => OpError(ErrorCode::Io, "unexpected".into()),
    }
}

/// Delete and pin act on takes until append-to-dump ships (every Dump has one Take).
fn take_scope(entity: HistoryEntity) -> Result<TakeId, OpError> {
    match entity {
        HistoryEntity::Take(t) => Ok(t),
        HistoryEntity::Dump(_) => Err(OpError(
            ErrorCode::Unsupported,
            "Dump scope arrives with append-to-dump (M6b); act on the take".into(),
        )),
    }
}

/// A missing take: `Gone` if it was deleted (tombstoned), else `Missing`.
fn gone_or_missing(reader: &StoreReader, take: TakeId) -> IpcResponse {
    if reader.tombstoned(take).unwrap_or(false) {
        IpcResponse::error(ErrorCode::Gone, "this take was deleted")
    } else {
        IpcResponse::error(ErrorCode::Missing, "no such take")
    }
}

/// Cuts a row's text to its preview line, at a character boundary.
fn preview(text: &mut String) {
    if text.len() > PREVIEW_BYTES {
        let mut at = PREVIEW_BYTES;
        while !text.is_char_boundary(at) {
            at -= 1;
        }
        text.truncate(at);
        text.push('…');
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
