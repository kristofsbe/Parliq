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
        self.hello_as(major, ClientKind::Xtask)
    }

    fn hello_as(&mut self, major: u16, client: ClientKind) -> ServerHello {
        let hello = ClientHello::Hello {
            major,
            minor: 0,
            client,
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
    ctx: Arc<Context>,
    store: Store,
}

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Agent {
    fn start() -> Agent {
        Self::start_with(None, Vec::new())
    }

    fn start_with(
        engine: Option<parliq_engine::EngineHandle>,
        user_rules: Vec<parliq_clean::UserRuleSpec>,
    ) -> Agent {
        Self::start_setup(engine, user_rules, crate::setup::SetupIpc::default())
    }

    fn start_setup(
        engine: Option<parliq_engine::EngineHandle>,
        user_rules: Vec<parliq_clean::UserRuleSpec>,
        setup: crate::setup::SetupIpc,
    ) -> Agent {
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
                        ids,
                    } = e
                    {
                        h.committed(&st, commit_revision, kind, &ids);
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
            ops: crate::history_ops::HistoryOps {
                engine,
                model: crate::daily_engine::DailyCell::new(Some(test_model())),
                others: None,
                busy: Arc::default(),
                vocabulary: crate::vocabulary::VocabularyCell::from_revision(None, user_rules),
                spool_root: dir.join("takes"),
                leases: store.leases(),
            },
            retention: None,
            studio_state: Mutex::new(None),
            nav_ticket: Default::default(),
            reruns: Mutex::default(),
            setup,
            rerun_gate: Arc::default(),
        });
        ctx.setup.connect(ctx.status.clone());
        let (tx, rx) = mpsc::channel();
        crate::ipc::spawn(Pairs(rx), ctx.clone()).unwrap();
        Agent {
            dir,
            connect: tx,
            applied,
            ctx,
            store,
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
        &serde_json::json!({ "request_id": "r9", "request": { "type": "list_drafts", "data": {} } }),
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

fn test_model() -> parliq_store::ModelRef {
    parliq_store::ModelRef {
        id: parliq_core::ModelId::new("hash").unwrap(),
        sha256: parliq_core::Sha256([3; 32]),
    }
}

struct SpoolSeal(mpsc::Sender<parliq_audio::spool::SpoolNotice>);
impl parliq_audio::spool::SpoolOutput for SpoolSeal {
    fn notice(&mut self, n: parliq_audio::spool::SpoolNotice) {
        let _ = self.0.send(n);
    }
}

/// One finished take written as the coordinator writes it: row, onset, fence, its sealed
/// spool audio, and an original version cleaned with the take's frozen settings.
fn seed_take(
    agent: &Agent,
    bundle: &str,
    text: &str,
    pcm: &[i16],
    rules: &parliq_clean::Rules,
) -> (parliq_core::TakeId, parliq_core::TranscriptVersionId) {
    use parliq_audio::spool::{SealKind, SpoolConfig, SpoolNotice, SpoolWriter, StartRecord};
    use parliq_core::*;
    use parliq_store::*;
    let h = agent.store.handle();
    let post = |c: StoreCmd| h.try_post(c).map_err(|e| e.to_string()).unwrap();
    post(StoreCmd::RegisterModel {
        model: test_model(),
        manifest: serde_json::json!({}),
        at_ms: 1,
    });
    let take = TakeId::new();
    let cleanup = crate::cleanup::resolve(&settings::CleanupSettings::default(), Some(bundle));
    let at = now_ms();
    post(StoreCmd::TakeAccepted(Box::new(NewTake {
        take,
        dump: DumpId::new(),
        audio_artifact: AudioArtifactId::new(),
        accepted_at_ms: at,
        key_down_host_ns: 1,
        settings_revision: None,
        rules_revision: None,
        resolved_settings: cleanup.to_json(Some(rules.revision())),
        model: Some(test_model()),
        target: TargetApp {
            bundle_id: Some(bundle.into()),
            display_name: Some("TextEdit".into()),
        },
    })));
    let onset = OnsetReport {
        start: CaptureStart::Warm,
        coverage: StartCoverage::Full,
        start_uncovered_us: 0,
        sample_ready_us: -100_000,
        ready_cue_us: None,
        clip_suspected: None,
    };
    post(StoreCmd::OnsetReported { take, onset });
    let n = pcm.len() as u64;
    let fence = ReleaseFence {
        key_up_sample: SampleIndex(n),
        fence_sample: SampleIndex(n),
        key_up_host_ns: 2,
        extended_for_speech: false,
    };
    post(StoreCmd::TakeClosed {
        take,
        end: TakeEnd::Fenced,
        fence: Some(fence),
        at_ms: at + 1,
    });
    let tr = Transcript {
        text: text.into(),
        words: vec![],
        language: Some("en".into()),
        audio_end: SampleIndex(n),
        fallback_reason: None,
        stats: Default::default(),
    };
    let version = TranscriptVersionId::new();
    let record = crate::history_ops::clean_record(rules, &tr, &cleanup);
    post(StoreCmd::TranscriptStored(Box::new(NewTranscript {
        id: version,
        take,
        purpose: TranscriptPurpose::Original,
        parent: None,
        created_at_ms: at + 2,
        model: test_model(),
        transcript: tr,
        clean: Some(record),
        timing: serde_json::json!({}),
    })));
    let (tx, rx) = mpsc::channel();
    let (spool, seal, mut feed) = SpoolWriter::spawn(
        SpoolConfig::new(agent.dir.join("takes")),
        Box::new(SpoolSeal(tx)),
    )
    .unwrap();
    feed.open(take, GestureId(1), 1, "test");
    feed.start(
        take,
        StartRecord {
            capture_start: onset.start,
            coverage: onset.coverage,
            start_uncovered_us: 0,
            sample_ready_us: onset.sample_ready_us,
            origin_host_ns: 1,
        },
    );
    for (k, chunk) in pcm.chunks(160).enumerate() {
        feed.pcm(take, k as u64 * 160, chunk);
    }
    feed.accept(take);
    feed.hold(take, 2);
    feed.fence(take, fence);
    seal.seal(take);
    let digest = loop {
        match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            SpoolNotice::Sealed {
                take: t,
                kind: SealKind::Complete,
                audio,
            } if t == take => break audio.digest,
            SpoolNotice::Failed { error, .. } => panic!("spool failed: {error}"),
            _ => {}
        }
    };
    spool.shutdown();
    post(StoreCmd::AudioClosed {
        take,
        audio: AudioEnd::Sealed {
            samples: n,
            sha256: digest,
        },
        at_ms: at + 3,
    });
    h.flush_blocking().unwrap();
    (take, version)
}

impl Client {
    /// Reads until an event matches, keeping earlier ones in `events`.
    fn until(&mut self, events: &mut Vec<IpcEvent>, f: impl Fn(&IpcEvent) -> bool) -> IpcEvent {
        if let Some(i) = events.iter().position(&f) {
            return events.remove(i);
        }
        loop {
            let e = self.event();
            if f(&e) {
                return e;
            }
            events.push(e);
        }
    }

    fn take(
        &mut self,
        take: parliq_core::TakeId,
        events: &mut Vec<IpcEvent>,
    ) -> parliq_core::history::TakeDetail {
        match self.call(
            IpcRequest::GetTake {
                take,
                page: parliq_ipc::Page::default(),
            },
            events,
        ) {
            IpcResponse::Take { view } => *view,
            other => panic!("no take: {other:?}"),
        }
    }
}

// Protects 02b §Studio IPC as Studio uses it (ADR "Studio over IPC"): History pages and
// details; a playback lease that reads the exact sealed PCM and is revoked by a delete;
// pin with `TakeCommitted`; apply of the cleanup-fillers fixture's held `friday → 5`
// as a `held_override` version (07 §6.6); a re-run through the engine thread whose text
// matches recovery's lead-in replay of the same audio (AC lead-in parity) and is never
// delivered; delete after `PreviewDelete` with `Tombstoned`; and `Navigate` to the running
// Studio, kept in status until acknowledged.
#[test]
fn history_requests_over_ipc() {
    use parliq_core::history::*;
    use parliq_ipc::*;
    let engine = parliq_engine::EngineHandle::spawn(
        || {
            Ok(std::rc::Rc::new(crate::lifecycle_tests::HashEngine(
                crate::lifecycle_tests::caps(160),
            ))
                as std::rc::Rc<dyn parliq_engine::SpeechEngine>)
        },
        8192,
    )
    .unwrap();
    let rule = parliq_clean::UserRuleSpec {
        id: parliq_core::UserRuleId(1),
        from: "friday".into(),
        to: "5".into(),
    };
    let agent = Agent::start_with(Some(engine.clone()), vec![rule.clone()]);
    let rules = crate::cleanup::compile(&[rule]).unwrap();
    let pcm: Vec<i16> = (0..16_000)
        .map(|i| ((i * 37) % 2000 - 1000) as i16)
        .collect();
    let fillers = "um so I think we should uh ship it on Friday";
    let (a, a_v1) = seed_take(&agent, "com.apple.TextEdit", fillers, &pcm, &rules);
    let (b, _) = seed_take(&agent, "com.apple.TextEdit", "hello world", &pcm, &rules);

    let mut c = agent.client();
    assert!(matches!(
        c.hello_as(1, ClientKind::Studio),
        ServerHello::Welcome(_)
    ));
    let mut ev = Vec::new();
    assert!(matches!(
        c.call(
            IpcRequest::Subscribe {
                after_status_revision: None,
                topics: vec![Topic::History, Topic::Status],
            },
            &mut ev
        ),
        IpcResponse::Subscribed { .. }
    ));

    // History: newest first, one page, then the detail with its held edit.
    let IpcResponse::History(page) = c.call(
        IpcRequest::ListHistory {
            query: HistoryFilter::default(),
            page: Page {
                cursor: None,
                limit: 1,
            },
        },
        &mut ev,
    ) else {
        panic!("no history")
    };
    assert_eq!(page.items.iter().map(|r| r.take).collect::<Vec<_>>(), [b]);
    let IpcResponse::History(rest) = c.call(
        IpcRequest::ListHistory {
            query: HistoryFilter::default(),
            page: Page {
                cursor: page.next_cursor,
                limit: 50,
            },
        },
        &mut ev,
    ) else {
        panic!("no second page")
    };
    assert_eq!(rest.items.iter().map(|r| r.take).collect::<Vec<_>>(), [a]);
    assert_eq!(rest.items[0].held, 1, "friday → 5 held by G1");
    let d = c.take(a, &mut ev);
    let CleanData::Record(rec) = &d.latest().unwrap().clean else {
        panic!("no record")
    };
    let patch = rec.held_back[0].patch.id;

    // Playback: the lease reads back exactly the sealed PCM.
    let IpcResponse::AudioLease { lease, end, .. } =
        c.call(IpcRequest::AcquireAudio { take: a }, &mut ev)
    else {
        panic!("no lease")
    };
    assert_eq!(end.0, 16_000);
    let IpcResponse::AudioChunk {
        frames,
        pcm_s16le_base64,
        end: last,
        ..
    } = c.call(
        IpcRequest::ReadAudio {
            lease,
            start: parliq_core::SampleIndex(0),
            frames: 40_000,
        },
        &mut ev,
    )
    else {
        panic!("no chunk")
    };
    assert!(last && frames == 16_000);
    assert_eq!(
        parliq_ipc::worker::decode_pcm(&pcm_s16le_base64, frames).unwrap(),
        pcm
    );
    c.call(IpcRequest::ReleaseLease { lease }, &mut ev);

    // Pin: compare-and-set on the take revision, then `TakeCommitted` at the new one.
    let rev = d.summary.revision;
    let IpcResponse::Ack {
        revision: Some(pinned),
        ..
    } = c.call(
        IpcRequest::SetPin {
            entity: HistoryEntity::Take(a),
            expected: rev,
            pinned: true,
        },
        &mut ev,
    )
    else {
        panic!("pin refused")
    };
    assert_eq!(pinned, rev + 1);
    c.until(&mut ev, |e| {
        matches!(e, IpcEvent::TakeCommitted { take, take_revision, .. }
        if *take == a && *take_revision == rev + 1)
    });
    assert!(matches!(
        c.call(
            IpcRequest::SetPin {
                entity: HistoryEntity::Take(a),
                expected: rev,
                pinned: false
            },
            &mut ev
        ),
        IpcResponse::Error {
            code: ErrorCode::Conflict,
            ..
        }
    ));

    // Apply the held edit: a new held_override version with "5", nothing held any more.
    let applied = c.call(
        IpcRequest::ResolveHeld {
            version: a_v1,
            expected: pinned,
            patch,
            action: HeldAction::Copy,
        },
        &mut ev,
    );
    assert!(
        matches!(
            applied,
            IpcResponse::Ack {
                entity: Some(EntityRef::Transcript(_)),
                ..
            }
        ),
        "{applied:?}"
    );
    let d = c.take(a, &mut ev);
    let v = d.latest().unwrap();
    assert_eq!(v.purpose, TranscriptPurpose::HeldOverride);
    assert!(
        v.final_text().contains('5') && !v.final_text().to_lowercase().contains("friday"),
        "{}",
        v.final_text()
    );
    let CleanData::Record(rec) = &v.clean else {
        panic!("no record")
    };
    assert!(rec.held_back.is_empty());

    // Re-run: admitted at once, stored later, never delivered; its text is the engine's
    // view of the lead-in plus the sealed audio, exactly as recovery replays it.
    let IpcResponse::Ack { .. } = c.call(
        IpcRequest::Rerun {
            take: a,
            expected: d.summary.revision,
            spec: RerunSpec {
                kind: RerunKind::Speech,
                basis: SettingsBasis::Current,
                source_version: None,
                model: None,
                style: None,
            },
        },
        &mut ev,
    ) else {
        panic!("rerun refused")
    };
    let after = d.summary.revision + 1;
    c.until(&mut ev, |e| {
        matches!(e, IpcEvent::TakeCommitted { take, take_revision, .. }
        if *take == a && *take_revision == after)
    });
    let d = c.take(a, &mut ev);
    let v = d.latest().unwrap();
    assert_eq!((v.purpose, d.versions.len()), (TranscriptPurpose::Rerun, 3));
    let replayed = crate::recovery::replay(
        &engine,
        parliq_core::TakeId::new(),
        &agent.dir.join("takes").join(a.to_string()),
        parliq_core::SampleIndex(16_000),
        None,
        None,
    )
    .unwrap();
    assert_eq!(v.raw_text, replayed.text);
    assert!(d.attempts.is_empty(), "a re-run is never delivered");

    // Delete: a lease on the take is revoked; a stale preview is refused; then it's gone.
    let IpcResponse::AudioLease { lease, .. } =
        c.call(IpcRequest::AcquireAudio { take: b }, &mut ev)
    else {
        panic!("no lease on b")
    };
    let IpcResponse::DeletePreview(impact) = c.call(
        IpcRequest::PreviewDelete {
            entity: HistoryEntity::Take(b),
        },
        &mut ev,
    ) else {
        panic!("no preview")
    };
    assert_eq!((impact.takes, impact.drafts), (1, 0));
    let mut stale = impact.digest;
    stale.0[0] ^= 1;
    assert!(matches!(
        c.call(
            IpcRequest::DeleteHistory {
                entity: HistoryEntity::Take(b),
                expected: impact.revision,
                impact: stale
            },
            &mut ev
        ),
        IpcResponse::Error {
            code: ErrorCode::Conflict,
            ..
        }
    ));
    assert!(matches!(
        c.call(
            IpcRequest::DeleteHistory {
                entity: HistoryEntity::Take(b),
                expected: impact.revision,
                impact: impact.digest
            },
            &mut ev
        ),
        IpcResponse::Ack { .. }
    ));
    c.until(
        &mut ev,
        |e| matches!(e, IpcEvent::Tombstoned { entity: EntityRef::Take(t), .. } if *t == b),
    );
    assert!(matches!(
        c.call(
            IpcRequest::GetTake {
                take: b,
                page: Page::default()
            },
            &mut ev
        ),
        IpcResponse::Error {
            code: ErrorCode::Gone,
            ..
        }
    ));
    assert!(matches!(
        c.call(
            IpcRequest::ReadAudio {
                lease,
                start: parliq_core::SampleIndex(0),
                frames: 10
            },
            &mut ev
        ),
        IpcResponse::Error {
            code: ErrorCode::LeaseRevoked,
            ..
        }
    ));

    // Navigate reaches the running Studio and stays in status until acknowledged.
    assert!(agent.ctx.navigate(StudioTab::History));
    let IpcEvent::Navigate { ticket, tab } =
        c.until(&mut ev, |e| matches!(e, IpcEvent::Navigate { .. }))
    else {
        unreachable!()
    };
    assert_eq!(tab, StudioTab::History);
    let IpcResponse::Status(s) = c.call(IpcRequest::GetStatus, &mut ev) else {
        panic!()
    };
    assert_eq!(s.navigation.map(|n| n.ticket), Some(ticket));
    c.call(IpcRequest::AckNavigation { ticket }, &mut ev);
    let IpcResponse::Status(s) = c.call(IpcRequest::GetStatus, &mut ev) else {
        panic!()
    };
    assert_eq!(s.navigation, None);
}

// Protects AC-14.1 and the M4 exit row ("teaching a term fixes it in the preview before
// saving") through the agent's real IPC service and store: `TeachPreview` replays stored
// takes with the candidate library and counts the ones it changes (the near-miss control
// stays), shows the taught take whole, writes nothing; a stale library is `Conflict`; the
// same edit saved with `EditVocabulary` invalidates `Topic::Vocabulary` and reaches the
// cleanup History's re-runs use, and a second preview of it changes nothing.
#[test]
fn teach_preview_over_ipc() {
    use parliq_ipc::*;
    let agent = Agent::start();
    let rules = parliq_clean::Rules::default();
    let pcm = vec![0i16; 1600];
    let (a, _) = seed_take(
        &agent,
        "com.apple.TextEdit",
        "Open a new tab in Ghosty and run the tests.",
        &pcm,
        &rules,
    );
    let (_, _) = seed_take(
        &agent,
        "com.apple.TextEdit",
        "Our ghost story kept the kids awake.",
        &pcm,
        &rules,
    );
    let (c3, _) = seed_take(
        &agent,
        "com.apple.TextEdit",
        "I restarted ghosty twice.",
        &pcm,
        &rules,
    );
    let mut c = agent.client();
    assert!(matches!(
        c.hello_as(1, ClientKind::Studio),
        ServerHello::Welcome(_)
    ));
    let mut ev = Vec::new();
    assert!(matches!(
        c.call(
            IpcRequest::Subscribe {
                after_status_revision: None,
                topics: vec![Topic::Vocabulary],
            },
            &mut ev
        ),
        IpcResponse::Subscribed { .. }
    ));
    let edit = parliq_clean::teach::teach_edit(&[], "Ghosty", "Ghostty", None, false);
    let preview = |c: &mut Client, ev: &mut Vec<IpcEvent>, expected| {
        c.call(
            IpcRequest::TeachPreview {
                edit: edit.clone(),
                expected_rules: expected,
                page: Page {
                    cursor: None,
                    limit: 50,
                },
                focus: Some(a),
            },
            ev,
        )
    };
    let IpcResponse::TeachPreview {
        matches,
        changes,
        scanned,
        focus,
        ..
    } = preview(&mut c, &mut ev, 1)
    else {
        panic!("no preview: {:?}", preview(&mut c, &mut ev, 1))
    };
    assert_eq!((matches, scanned), (2, 3));
    // Newest first: the "restarted" take, then the taught one.
    assert_eq!(
        changes.items.iter().map(|x| x.take).collect::<Vec<_>>(),
        [c3, a]
    );
    assert_eq!(changes.items[0].after, "I restarted Ghostty twice.");
    let f = focus.expect("focus take");
    assert_eq!(
        (f.before.as_str(), f.after.as_str()),
        (
            "Open a new tab in Ghosty and run the tests.",
            "Open a new tab in Ghostty and run the tests."
        )
    );
    assert!(matches!(
        preview(&mut c, &mut ev, 7),
        IpcResponse::Error {
            code: ErrorCode::Conflict,
            current_revision: Some(1),
            ..
        }
    ));
    let reader = StoreReader::open(agent.store.db_path()).unwrap();
    assert_eq!(
        reader.current_rules().unwrap().id,
        1,
        "a preview writes nothing"
    );

    let IpcResponse::VocabularySaved { rules_revision, .. } = c.call(
        IpcRequest::EditVocabulary {
            expected_rules: 1,
            edit: edit.clone(),
        },
        &mut ev,
    ) else {
        panic!("not saved")
    };
    assert_eq!(rules_revision, 2);
    c.until(&mut ev, |e| {
        matches!(e, IpcEvent::StoreChanged { topics, .. } if topics.contains(&Topic::Vocabulary))
    });
    let now = agent.ctx.ops.vocabulary.current();
    assert_eq!(
        (now.revision, now.terms[0].canonical.as_str()),
        (Some(2), "Ghostty")
    );
    // Teaching the saved term again changes nothing more.
    let again = parliq_clean::teach::teach_edit(&now.terms, "Ghosty", "Ghostty", None, false);
    let IpcResponse::TeachPreview { matches, focus, .. } = c.call(
        IpcRequest::TeachPreview {
            edit: again,
            expected_rules: 2,
            page: Page::default(),
            focus: Some(a),
        },
        &mut ev,
    ) else {
        panic!("no second preview")
    };
    let f = focus.expect("focus take");
    assert_eq!(matches, 0);
    assert_eq!(f.before, f.after);
    assert!(f.after.contains("Ghostty"));
}

// Protects 13 §3.3.4's live meter and "zero cost when Studio is closed": the capture meter
// turns on with the first lease, levels reach the client tagged with its lease, a stop
// from another connection is refused, and the meter turns off when the holder's
// connection closes without a stop.
#[test]
fn mic_meter_lease_lives_with_its_connection() {
    use parliq_ipc::*;
    let mic = Arc::new(crate::setup::MicTest::default());
    let switched: Arc<Mutex<Vec<bool>>> = Arc::default();
    let sw = switched.clone();
    mic.set_switch(Box::new(move |on| sw.lock().unwrap().push(on)));
    let agent = Agent::start_setup(
        None,
        Vec::new(),
        crate::setup::SetupIpc {
            mic: Some(mic.clone()),
            ..Default::default()
        },
    );
    let mut c = agent.client();
    assert!(matches!(
        c.hello_as(1, ClientKind::Studio),
        ServerHello::Welcome(_)
    ));
    let mut ev = Vec::new();
    c.call(
        IpcRequest::Subscribe {
            after_status_revision: None,
            topics: vec![Topic::Status],
        },
        &mut ev,
    );
    let IpcResponse::MicTest { lease } = c.call(
        IpcRequest::StartMicTest {
            device: parliq_core::settings::DeviceSelection::SystemDefault {
                prefer_non_bluetooth: true,
            },
        },
        &mut ev,
    ) else {
        panic!("no lease")
    };
    assert_eq!(*switched.lock().unwrap(), [true]);
    mic.level(1200, 800);
    c.until(
        &mut ev,
        |e| matches!(e, IpcEvent::MicMeter { lease: l, peak: 1200, rms: 800 } if *l == lease),
    );
    let mut other = agent.client();
    assert!(matches!(other.hello(1), ServerHello::Welcome(_)));
    assert!(matches!(
        other.call(IpcRequest::StopMicTest { lease }, &mut Vec::new()),
        IpcResponse::Error {
            code: ErrorCode::LeaseRevoked,
            ..
        }
    ));
    assert_eq!(*switched.lock().unwrap(), [true], "still metering");
    drop(c);
    let t0 = std::time::Instant::now();
    while switched.lock().unwrap().len() < 2 && t0.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        *switched.lock().unwrap(),
        [true, false],
        "off with the connection"
    );
}

/// Open at login (13 §3.3.4 General) and `cargo xtask update`'s quit reach the agent's
/// services; both were once rejected as "not served by this agent" (bug, ADR-106, ADR-107).
#[test]
fn login_item_and_quit_when_idle_are_served() {
    use parliq_ipc::*;
    use parliq_platform::{Autostart, AutostartState};
    #[derive(Default)]
    struct FakeLogin(Mutex<bool>);
    impl Autostart for FakeLogin {
        fn state(&self) -> AutostartState {
            if *self.0.lock().unwrap() {
                AutostartState::Enabled
            } else {
                AutostartState::Off
            }
        }
        fn set_enabled(&self, on: bool) -> Result<AutostartState, String> {
            *self.0.lock().unwrap() = on;
            Ok(self.state())
        }
    }
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let a = asked.clone();
    let agent = Agent::start_setup(
        None,
        Vec::new(),
        crate::setup::SetupIpc {
            autostart: Some(Arc::new(FakeLogin::default())),
            quit_when_idle: Some(Box::new(move || {
                a.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                true
            })),
            ..Default::default()
        },
    );
    let mut c = agent.client();
    assert!(matches!(
        c.hello_as(1, ClientKind::Studio),
        ServerHello::Welcome(_)
    ));
    let mut ev = Vec::new();
    let state = |r| match r {
        IpcResponse::LoginItem { state } => state,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        state(c.call(IpcRequest::LoginItem { enable: None }, &mut ev)),
        LoginItemState::Off
    );
    assert_eq!(
        state(c.call(IpcRequest::LoginItem { enable: Some(true) }, &mut ev)),
        LoginItemState::Enabled
    );
    assert_eq!(
        state(c.call(IpcRequest::LoginItem { enable: None }, &mut ev)),
        LoginItemState::Enabled
    );
    assert_eq!(
        c.call(IpcRequest::QuitWhenIdle, &mut ev),
        IpcResponse::Quitting { busy: true }
    );
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
}

// review 2026-11-28 B20: connection cap refuses excess clients before spawning a thread,
// frees slots on disconnect, and ConnSlot releases on panic without leaking.
#[test]
fn connection_cap_refuses_excess_and_slot_releases_on_panic() {
    let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let slot = crate::ipc::ConnSlot::try_acquire(&live, 1).expect("slot 1");
    assert!(crate::ipc::ConnSlot::try_acquire(&live, 1).is_none());
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _s = slot;
        panic!("simulated ipc handler panic");
    }));
    assert!(panicked.is_err());
    assert_eq!(
        live.load(std::sync::atomic::Ordering::Acquire),
        0,
        "ConnSlot must release on panic"
    );
    assert!(crate::ipc::ConnSlot::try_acquire(&live, 1).is_some());

    // Live server: 8 connections succeed; 9th gets Busy immediately; dropping one lets a new one in.
    let agent = Agent::start();
    let mut clients: Vec<Client> = (0..8)
        .map(|_| {
            let mut c = agent.client();
            assert!(matches!(c.hello(1), ServerHello::Welcome(_)));
            c
        })
        .collect();
    let mut excess = agent.client();
    let reply: ServerHello = read_json(&mut excess.0).unwrap();
    assert!(matches!(
        reply,
        ServerHello::Error {
            code: ErrorCode::Busy,
            ..
        }
    ));
    drop(clients.pop());
    // Wait briefly for the closed reader thread to drop its ConnSlot.
    let mut accepted = false;
    for _ in 0..40 {
        let mut c = agent.client();
        if matches!(c.hello(1), ServerHello::Welcome(_)) {
            accepted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(accepted, "slot freed after client disconnected");
}
