//! The agent's coordinator (02 · Processes and threads): one thread that owns the gesture
//! lifecycle. Key edges, capture notices and engine results arrive as owned events on one
//! bounded queue; the hold/latch reducer turns edges into capture and engine commands; the
//! HUD follows. Portable: only `parliq-platform` traits and portable crates, so the
//! Windows and Linux ports reuse it.
//!
//! M1 slice: hold-to-talk → capture → engine → cleanup (07) → output sink. The store,
//! spool and the full delivery transaction plug in behind `OutputSink` and the capture output.

pub(crate) mod editor;

use crate::cleanup::{CleanSummary, Cleaner, TakeCleanup};
use crate::vocabulary::{Vocabulary, VocabularyCell};
use parliq_audio::capture::{CaptureCmd, CaptureHandle, CaptureOutput, StartReport};
use parliq_audio::spool::{SealKind, SpoolHandle, SpoolNotice, SpoolOutput};
use parliq_core::{
    AudioArtifactId, DraftId, DumpId, GestureId, OnsetEvidence, OnsetReport, PressureLevel,
    ReleaseFence, ResidencyState, SampleIndex, SettingsRevision, SettingsV1, TakeId, Transcript,
    TranscriptVersionId,
};
use parliq_deliver::{HoldAction, HoldConfig, HoldReducer, KeyInput};
use parliq_engine::{EngineError, EngineHandle, InferencePriority, StreamUpdate};
use parliq_platform::hud::outcome_hold;
use parliq_platform::signpost::{self, Name};
use parliq_platform::{
    Destination, Edge, EdgeMailbox, EdgeSource, EditorCommand, EditorEvent, EditorSurface,
    HudOutcome, HudPhase, HudSurface, KeyEdge, MeterLevel, Preview,
};
use parliq_store::{
    AudioEnd, ModelRef, NewDraftRevision, NewTake, NewTranscript, StoreCmd, StoreHandle,
    StoreReader, TakeEnd, TargetApp, TranscriptPurpose,
};

/// What the talk-key source should consume right now (06: Esc only during a gesture,
/// ⌃⌥V only with an eligible Paste Last payload).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TapFlags {
    pub gesture_active: bool,
    pub paste_last_eligible: bool,
    /// ⌃⌥Z only within 60 s of a recoverable cancel (13 §4.1).
    pub recover_eligible: bool,
}
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The HUD switches to `processing` only if finishing takes longer than this (13 §2.4).
const PROCESSING_AFTER_NS: u64 = 120_000_000;
/// A release window (key-up → outcome) older than this stops deferring disk work: a take
/// whose engine never answers must not hold History back forever.
const WINDOW_MAX_NS: u64 = 10_000_000_000;
const QUEUE: usize = 512;

/// Everything the coordinator reacts to.
pub enum Event {
    Edge(KeyEdge),
    Ready {
        gesture: GestureId,
        report: StartReport,
    },
    Fence {
        gesture: GestureId,
        fence: ReleaseFence,
    },
    /// Capture zero-filled a device gap inside this take (review 2026-11-28 A2).
    CaptureGap {
        gesture: GestureId,
    },
    CaptureFailed {
        gesture: Option<GestureId>,
        error: String,
    },
    /// 03's acoustic onset evidence, usually during the take.
    Onset {
        gesture: GestureId,
        evidence: OnsetEvidence,
    },
    Spool(SpoolNotice),
    Mic(bool),
    Transcript {
        gesture: GestureId,
        result: Result<Transcript, EngineError>,
    },
    /// Early post-observation notice from delivery before any deferred clipboard restore
    /// finishes (review 2026-11-28 B9: updates HUD immediately instead of lingering 500 ms).
    Observed {
        gesture: GestureId,
        outcome: Outcome,
        evidence: parliq_deliver::DeliveryEvidence,
    },
    Delivered {
        gesture: GestureId,
        delivered: Delivered,
    },
    PasteLastDone {
        outcome: Outcome,
        chars: usize,
        words: u32,
    },
    /// Paste Last from the menu (the recovered-take item).
    PasteLast,
    /// System sleep, screen lock or inactive console session (03, 08): invalidate any
    /// active gesture (no auto-paste) and close capture hardware immediately.
    SystemSuspend,
    /// OS audio route / device list changed or system woke (03): re-resolve input on demand.
    RouteChanged,
    /// Startup recovery saved these recovered takes' text as drafts (offered, never
    /// pasted; `recovery.rs`), with the takes they came from.
    Recovered {
        texts: Vec<String>,
        takes: Vec<TakeId>,
    },
    /// Quit (06): finish in-flight takes (deliver one already finalizing, keep one still
    /// held as a draft), flush deferred History writes, then call `done`. The coordinator
    /// keeps running so spool seal notices still reach History; `Exit` stops it.
    Quit {
        done: Box<dyn FnOnce() + Send>,
    },
    /// `cargo xtask update` (IPC `QuitWhenIdle`): call `quit` at the end of the first turn
    /// with no gesture held and no take in flight or being delivered. `quit` runs the
    /// ordinary Quit drain, so a take that starts in between is kept as a draft (06 Quit).
    QuitWhenIdle {
        quit: Box<dyn FnOnce() + Send>,
    },
    /// Stop: flush what is deferred, shut capture down, call `done`, return from `run`.
    Exit {
        done: Box<dyn FnOnce() + Send>,
    },
    /// The engine's residency changed (04 §7.1), stamped on the engine thread.
    Engine {
        state: ResidencyState,
        t_ns: u64,
    },
    /// System memory pressure (04 §7.2), from the platform monitor or the harness.
    Pressure(PressureLevel),
    /// A committed settings revision (02b), applied once no gesture is in flight.
    Settings {
        revision: SettingsRevision,
        settings: Arc<SettingsV1>,
    },
    /// The floating editor answered (Send, autosave, discard, visibility), 13 §2.8.
    Editor(EditorEvent),
    /// Runs one of the editor's own actions (the e2e harness; the keys need key focus).
    #[cfg_attr(not(feature = "dev-harness"), allow(dead_code))] // constructed by the harness
    EditorCommand(EditorCommand),
    /// Editor mode and realtime set to a value (the harness); `None` keeps it. The keys and
    /// the menu toggle through `Edge::ToggleEditor` / `Edge::ToggleRealtime`.
    #[cfg_attr(not(feature = "dev-harness"), allow(dead_code))] // constructed by the harness
    Output {
        editor_mode: Option<bool>,
        realtime: Option<bool>,
    },
    /// A live take's display-only preview (05 §6.2), from the engine thread.
    /// The engine placed a live take's first word (review 2026-11-28 A6).
    FirstWord {
        take: TakeId,
        at: SampleIndex,
    },
    Preview {
        take: TakeId,
        update: StreamUpdate,
    },
    /// Editor Send's activation settled within its bounded wait (06 · Editor Send).
    SendActivated {
        ok: bool,
        text: String,
        destination: Option<Destination>,
        revision: u64,
    },
    /// Editor Send's delivery settled.
    SendDone {
        delivered: Delivered,
        revision: u64,
        text: String,
    },
    /// A cancelled take re-transcribed for the editor (13 §2.5, ⌃⌥Z).
    CancelRecovered {
        take: TakeId,
        cleanup: Option<TakeCleanup>,
        vocab: Arc<Vocabulary>,
        result: Result<Transcript, String>,
    },
}

/// How a finished take leaves the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Inserted,
    Unconfirmed,
    Draft,
    Failed(String),
    Empty,
}

/// The settled result of one delivery (06 receipt, owned).
pub struct Delivered {
    pub outcome: Outcome,
    pub receipt: Option<parliq_deliver::DeliveryReceipt>,
    /// Platform facts for History's trace (target, layout, focus role…).
    pub facts: serde_json::Value,
}

/// Where final text goes: the delivery transaction on a real target, a log in tests.
pub trait OutputSink: Send {
    /// At the physical press: freeze the target (06 step 1).
    fn prepare(&mut self, _gesture: GestureId) {}
    /// The gesture was discarded: drop what `prepare` froze.
    fn forget(&mut self, _gesture: GestureId) {}
    /// The bundle id of the target `prepare` froze, for the per-app style (07 §6.7).
    fn target_bundle(&self, _gesture: GestureId) -> Option<String> {
        None
    }
    /// The frontmost app, as editor mode's Send destination (13 §2.8 step 1).
    fn frontmost(&self) -> Option<Destination> {
        None
    }
    /// An app by bundle id, as a Send destination (`→ <name>`).
    fn destination(&self, _bundle_id: &str) -> Option<Destination> {
        None
    }
    /// 06 Editor Send: the one explicit activation (bounded wait), then `done(ok)` on any
    /// thread. Never blocks the caller.
    fn activate(&mut self, _destination: &Destination, done: Box<dyn FnOnce(bool) + Send>) {
        done(false);
    }
    /// Never blocks. `draft_only`: interrupted or recovered takes are never auto-pasted (06).
    /// `done` runs once, on any thread.
    fn deliver(
        &mut self,
        gesture: GestureId,
        text: String,
        draft_only: bool,
        done: Box<dyn FnOnce(Delivered) + Send>,
    );

    /// Delivery with an optional explicit destination bundle constraint (Editor Send, review
    /// 2026-11-28 B1) and an early post-observation notice (review 2026-11-28 B9).
    fn deliver_with_notice(
        &mut self,
        gesture: GestureId,
        text: String,
        draft_only: bool,
        _expected_bundle: Option<String>,
        _on_observed: Box<dyn FnOnce(Outcome, parliq_deliver::DeliveryEvidence) + Send>,
        done: Box<dyn FnOnce(Delivered) + Send>,
    ) {
        self.deliver(gesture, text, draft_only, done);
    }
}

/// Observes the coordinator (the e2e control socket's event log, traces).
pub trait Observer: Send {
    fn hud(&mut self, _gesture: GestureId, _phase: HudPhase) {}
    fn take(&mut self, _gesture: GestureId, _report: &TakeReport) {}
    fn paste_last(&mut self, _outcome: &Outcome, _chars: usize) {}
    fn recovered(&mut self, _texts: &[String]) {}
    fn engine(&mut self, _state: ResidencyState, _t_ns: u64) {}
    fn pressure(&mut self, _level: PressureLevel) {}
    /// The input unit started or stopped (warm or capturing).
    fn mic(&mut self, _live: bool) {}
    /// A settings revision became the one new takes are admitted under.
    fn settings(&mut self, _revision: SettingsRevision) {}
    /// The editor answered (autosave, Send, copy, snapshot).
    fn editor(&mut self, _event: &EditorEvent) {}
    /// Editor mode or realtime changed.
    fn output(&mut self, _editor_mode: bool, _realtime: bool) {}
    /// A realtime preview reached the HUD and editor.
    fn preview(&mut self, _preview: &Preview) {}
    /// The bubble shows a take's final text for the 600 ms beat (13 §2.9 step 4).
    fn final_beat(&mut self, _gesture: GestureId, _text: &str) {}
    /// An editor Send settled.
    fn sent(&mut self, _outcome: &Outcome, _chars: usize) {}
}

/// What one finished take looked like.
#[derive(Clone, Debug, Default)]
pub struct TakeReport {
    /// The delivered (cleaned) text.
    pub text: String,
    /// The engine's text, before cleanup.
    pub raw_text: String,
    /// What cleanup did (07); `None` when cleanup didn't run.
    pub clean: Option<CleanSummary>,
    pub outcome: Option<Outcome>,
    pub start: Option<StartReport>,
    pub fence: Option<ReleaseFence>,
    pub press_ns: u64,
    /// Where the model was at the press (`Parked` = this take paid the reload).
    pub engine_at_press: Option<ResidencyState>,
    pub key_up_ns: Option<u64>,
    pub transcript_at_ns: Option<u64>,
    pub audio_samples: u64,
    pub onset: Option<OnsetEvidence>,
    /// Why delivery kept a draft or failed (06 reason), when it did.
    pub reason: Option<String>,
    pub error: Option<String>,
    /// Where the press and release edges came from: only physical edges count for budgets.
    pub press_source: Option<EdgeSource>,
    pub release_source: Option<EdgeSource>,
    /// Press → the renderer's first presented `listening` frame, µs (02b `ready_cue_us`).
    pub ready_cue_us: Option<i64>,
    /// When the release fence reached the coordinator, host ns.
    pub fence_at_ns: Option<u64>,
    pub delivery: Option<DeliveryTiming>,
    /// The settings revision the take was admitted under (02b), when History is open.
    #[cfg_attr(not(feature = "dev-harness"), allow(dead_code))] // read by the harness
    pub settings_revision: Option<u64>,
    /// The text went to the floating editor: `mode` (editor mode) or `draft` (not posted).
    #[cfg_attr(not(feature = "dev-harness"), allow(dead_code))] // read by the harness
    pub editor: Option<&'static str>,
    /// Realtime previews shown during the take (13 §2.9).
    #[cfg_attr(not(feature = "dev-harness"), allow(dead_code))] // read by the harness
    pub previews: u32,
}

/// The delivery facts the physical-take log keeps (no text, no app content).
#[derive(Clone, Debug, Default)]
pub struct DeliveryTiming {
    pub route: Option<String>,
    pub evidence: Option<String>,
    pub target_bundle: Option<String>,
    /// Host ns of the paste post and of the observation that settled the evidence.
    pub posted_ns: Option<u64>,
    pub observed_ns: Option<u64>,
}

/// The sending side, handed to the hotkey source, the capture owner and the control socket.
#[derive(Clone)]
pub struct Mailbox(SyncSender<Event>);

impl Mailbox {
    pub fn post(&self, e: Event) -> bool {
        match self.0.try_send(e) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                tracing::warn!("coordinator queue full");
                false
            }
            Err(TrySendError::Disconnected(_)) => false,
        }
    }
}

impl EdgeMailbox for Mailbox {
    fn offer(&self, edge: KeyEdge) -> bool {
        // `try_send` on a bounded std channel uses its preallocated slots: no allocation
        // and no blocking, so it is safe from the tap callback.
        self.post(Event::Edge(edge))
    }
}

/// The spool writer's notices go to the coordinator.
pub struct SpoolBridge(pub Mailbox);

impl SpoolOutput for SpoolBridge {
    fn notice(&mut self, notice: SpoolNotice) {
        self.0.post(Event::Spool(notice));
    }
}

/// Disk work held back while a take is between key-up and its post (AGENTS.md: no disk
/// sync, SQLite wait or spool seal between key-up and the paste; persistence happens
/// afterwards).
enum Deferred {
    Store(StoreCmd),
    Seal(TakeId),
}

/// gesture → take routing shared with the ingress thread, which forwards audio straight
/// to the engine.
type Routes = Arc<Mutex<HashMap<GestureId, TakeId>>>;

/// The capture owner's output: notices go to the coordinator, audio to the engine.
pub struct CaptureBridge {
    mailbox: Mailbox,
    engine: EngineHandle,
    routes: Routes,
    meter: Arc<MeterLevel>,
    samples: Arc<Mutex<HashMap<GestureId, u64>>>,
    /// Settings › Microphone's live meter (Studio's `StartMicTest`), if served.
    mic_test: Option<Arc<crate::setup::MicTest>>,
}

impl CaptureBridge {
    pub fn with_mic_test(mut self, m: Arc<crate::setup::MicTest>) -> Self {
        self.mic_test = Some(m);
        self
    }
}

impl CaptureOutput for CaptureBridge {
    fn ready(&mut self, gesture: GestureId, report: StartReport) {
        self.mailbox.post(Event::Ready { gesture, report });
    }

    fn audio(&mut self, gesture: GestureId, start: SampleIndex, samples: &[f32]) {
        // RMS of this block for the HUD meter.
        if !samples.is_empty() {
            let ms = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
            self.meter.publish(10.0 * ms.max(1e-12).log10());
        }
        let take = self
            .routes
            .lock()
            .ok()
            .and_then(|r| r.get(&gesture).copied());
        if let Some(take) = take {
            if let Err(e) = self.engine.push(take, start, samples.to_vec()) {
                tracing::error!(error = %e, "engine push failed");
            }
            if let Ok(mut n) = self.samples.lock() {
                *n.entry(gesture).or_default() = start.0 + samples.len() as u64;
            }
        }
    }

    fn fence(&mut self, gesture: GestureId, fence: ReleaseFence) {
        signpost::end(Name::TakeFenceWait, gesture.0);
        signpost::event(Name::FenceReady, gesture.0);
        self.mailbox.post(Event::Fence { gesture, fence });
    }

    fn failed(&mut self, gesture: Option<GestureId>, error: String) {
        self.mailbox.post(Event::CaptureFailed { gesture, error });
    }

    fn gap(&mut self, gesture: GestureId) {
        self.mailbox.post(Event::CaptureGap { gesture });
    }

    fn onset_suspected(&mut self, gesture: GestureId, evidence: OnsetEvidence) {
        self.mailbox.post(Event::Onset { gesture, evidence });
    }

    fn mic(&mut self, live: bool) {
        self.mailbox.post(Event::Mic(live));
    }

    fn meter(&mut self, peak: u16, rms: u16) {
        if let Some(m) = &self.mic_test {
            m.level(peak, rms);
        }
    }
}

struct Take {
    id: TakeId,
    dump: DumpId,
    transcript: Option<TranscriptVersionId>,
    /// `TakeAccepted` was posted to the store.
    stored: bool,
    report: TakeReport,
    accepted: bool,
    shown_listening: bool,
    draft_only: bool,
    /// Capture filled a device gap with silence: the text may miss words, so it's kept as
    /// a draft and marked partial (03 · partials never auto-paste).
    capture_gap: bool,
    released: bool,
    /// When `processing` should show if the transcript isn't back yet.
    processing_at: Option<u64>,
    /// Output style and lists, resolved from the frozen target at key-down (07 §6.7).
    cleanup: Option<TakeCleanup>,
    /// The vocabulary current at key-down: cleanup rules, engine biasing and the stored
    /// `rule_revision_id` all come from it.
    vocab: Arc<Vocabulary>,
    /// The daily model frozen at key-down so History attribution is consistent across a
    /// switch (review 2026-11-28 B15).
    model: Option<ModelRef>,
    /// The frozen target's bundle id, kept past delivery for the editor's `→ <name>`.
    target_bundle: Option<String>,
    /// The last realtime preview sent to the bubble (stable and tentative), for the
    /// final-text beat (13 §2.9 step 4).
    shown_preview: Option<String>,
    /// True once `Event::Observed` already presented the HUD outcome line (review B9).
    hud_shown: bool,
}

/// The outcome line a take ends on, held back during the final-text beat.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OutcomeLine {
    kind: HudOutcome,
    words: u32,
    partial: bool,
    onset: bool,
    held: u8,
}

pub struct Coordinator {
    rx: Receiver<Event>,
    mailbox: Mailbox,
    reducer: HoldReducer,
    capture: Option<CaptureHandle>,
    engine: EngineHandle,
    hud: Arc<dyn HudSurface>,
    tap_flags: Box<dyn Fn(TapFlags) + Send>,
    paste_last_eligible: bool,
    sink: Box<dyn OutputSink>,
    observer: Option<Box<dyn Observer>>,
    /// History writes, never waited on (AGENTS.md: no SQLite wait before the paste).
    store: Option<StoreHandle>,
    reader: Option<StoreReader>,
    spool: Option<SpoolHandle>,
    model: Option<ModelRef>,
    routes: Routes,
    samples: Arc<Mutex<HashMap<GestureId, u64>>>,
    takes: HashMap<GestureId, Take>,
    /// Takes whose text is out for delivery, keyed by gesture.
    delivering: HashMap<GestureId, Take>,
    /// Strict FIFO output order for released takes (06, review 2026-11-28 B5).
    output_order: VecDeque<GestureId>,
    /// Transcripts that arrived before an earlier released take finished.
    ready_transcripts: HashMap<GestureId, Result<Transcript, EngineError>>,
    /// The bubble's current gesture and when to hide it.
    hide_at: Option<(GestureId, u64)>,
    /// True while the engine is still loading its model: `processing` reads "warming model".
    model_loading: Box<dyn Fn() -> bool + Send>,
    /// Finished takes' timings, written after delivery (ADR-054).
    timings: Option<crate::timings::TimingLog>,
    /// The source of the edge being reduced (a press or release takes it).
    edge_source: Option<EdgeSource>,
    /// `parliq-clean` between the transcript and delivery.
    cleaner: Option<Cleaner>,
    vocabulary: VocabularyCell,
    /// Settings › Engine `vocabulary_bias` (02b), applied between gestures.
    vocabulary_bias: bool,
    /// Settings › Engine `language` (02b): the take's language hint, applied between gestures.
    language: Option<String>,
    clock: fn() -> u64,
    /// Gestures between key-up and their settled outcome, with the key-up time. While any
    /// is open, History writes and spool seals wait in `deferred`.
    window: HashMap<GestureId, u64>,
    deferred: RefCell<Vec<Deferred>>,
    /// A take is active or in flight; startup recovery yields the engine to it.
    busy: Arc<AtomicBool>,
    /// Called on every busy edge (09 §1 rule 3: the bench guard). Constant time.
    busy_hook: Option<Box<dyn FnMut(bool) + Send>>,
    was_busy: bool,
    /// Called with `true` at every key-up and `false` once no released take still waits
    /// for its transcript and cleanup (ADR-097: the release clock boost). Constant time,
    /// never blocks.
    release_hook: Option<Box<dyn FnMut(bool) + Send>>,
    /// Quit is draining; called once every in-flight take has settled.
    quitting: Option<Box<dyn FnOnce() + Send>>,
    /// Quit stops waiting for unanswered editor saves at this time (an insert that left the
    /// document unchanged never reports `Saved`), so the drain can't wedge `xtask update`.
    quit_saves_deadline: Option<u64>,
    /// The 600 ms final-text beat (13 §2.9 step 4): the gesture, when it ends, and the
    /// outcome line that follows it.
    beat: Option<(GestureId, u64, OutcomeLine)>,
    /// `QuitWhenIdle`: called at the end of the first idle turn.
    quit_when_idle: Option<Box<dyn FnOnce() + Send>>,
    /// Shows or hides the recovered-take indicator (count of recovered drafts).
    on_recovered: Option<Box<dyn Fn(usize) + Send>>,
    /// The settings record new takes are admitted under (02b).
    live: crate::live_settings::LiveSettings,
    /// The floating editor (M6b), when the platform has one.
    editor: Option<Arc<dyn EditorSurface>>,
    /// Editor mode, realtime, the editor's draft and the recoverable cancel.
    flow: editor::Flow,
}

impl Coordinator {
    pub fn new(
        engine: EngineHandle,
        hud: Arc<dyn HudSurface>,
        tap_flags: Box<dyn Fn(TapFlags) + Send>,
        sink: Box<dyn OutputSink>,
        clock: fn() -> u64,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        Self {
            rx,
            mailbox: Mailbox(tx),
            reducer: HoldReducer::new(HoldConfig::default()),
            capture: None,
            engine,
            hud,
            tap_flags,
            paste_last_eligible: false,
            sink,
            observer: None,
            store: None,
            reader: None,
            spool: None,
            model: None,
            routes: Arc::default(),
            samples: Arc::default(),
            takes: HashMap::new(),
            delivering: HashMap::new(),
            output_order: VecDeque::new(),
            ready_transcripts: HashMap::new(),
            hide_at: None,
            model_loading: Box::new(|| false),
            timings: None,
            edge_source: None,
            cleaner: Some(Cleaner::new(
                parliq_core::settings::CleanupSettings::default(),
            )),
            vocabulary: VocabularyCell::default(),
            vocabulary_bias: true,
            language: None,
            clock,
            window: HashMap::new(),
            deferred: RefCell::new(Vec::new()),
            busy: Arc::default(),
            busy_hook: None,
            was_busy: false,
            release_hook: None,
            quitting: None,
            quit_saves_deadline: None,
            beat: None,
            quit_when_idle: None,
            on_recovered: None,
            live: Default::default(),
            editor: None,
            flow: editor::Flow::default(),
        }
    }

    /// True while a take is active or in flight (startup recovery waits on it).
    pub fn busy_flag(&self) -> Arc<AtomicBool> {
        self.busy.clone()
    }

    /// The applied `engine.language` (startup recovery's hint for takes without their own).
    pub fn language(&self) -> Option<String> {
        self.language.clone()
    }

    /// `hook(true)` when a gesture starts (the key-down turn) and `hook(false)` once no
    /// gesture, take or delivery is in flight. It runs on the coordinator thread at the end
    /// of the turn, so it must be constant-time and non-blocking (the bench guard's
    /// atomics and an unpark).
    /// `hook(true)` at each key-up, before anything else of the release runs, and
    /// `hook(false)` at the end of every turn in which no released take is still waiting
    /// for its transcript (it was handed to delivery, the editor, or failed). Runs on the
    /// coordinator thread: constant time, non-blocking (ADR-097).
    pub fn set_release_hook(&mut self, hook: Box<dyn FnMut(bool) + Send>) {
        self.release_hook = Some(hook);
    }

    pub fn set_busy_hook(&mut self, hook: Box<dyn FnMut(bool) + Send>) {
        self.busy_hook = Some(hook);
    }

    /// Called with the number of recovered drafts on offer (0 hides the indicator).
    pub fn set_recovered_indicator(&mut self, f: Box<dyn Fn(usize) + Send>) {
        self.on_recovered = Some(f);
    }

    /// The engine handle, shared with startup recovery (same lead-in, same thread).
    pub fn engine(&self) -> EngineHandle {
        self.engine.clone()
    }

    /// How the coordinator learns that the engine is still loading (13 edge states:
    /// "warming model"). The model registry's residency state replaces this probe in M2.
    pub fn set_model_loading(&mut self, probe: Box<dyn Fn() -> bool + Send>) {
        self.model_loading = probe;
    }

    /// Records every finished take's timings to the physical-take log (10 §1.2).
    pub fn set_timings(&mut self, log: crate::timings::TimingLog) {
        self.timings = Some(log);
    }

    /// The shared compiled vocabulary (07 §6.2.3, 04 §8.1). Each press freezes its current
    /// value for the take; edits published into it apply from the next press.
    pub fn set_vocabulary(&mut self, cell: VocabularyCell) {
        self.vocabulary = cell;
    }

    /// Called with each revision as it is applied, for settings owned outside the
    /// coordinator (talk key, engine dwell).
    pub fn set_settings_hook(&mut self, hook: crate::live_settings::SettingsHook) {
        self.live.set_hook(hook);
    }

    /// The settings revision current at startup; applied before the loop runs.
    pub fn set_settings(&mut self, revision: SettingsRevision, settings: Arc<SettingsV1>) {
        self.live.offer(revision, settings);
        self.apply_pending_settings();
    }

    /// Applies a pending settings revision once no gesture is active or in flight.
    fn apply_pending_settings(&mut self) {
        if self.reducer.active().is_some() || !self.takes.is_empty() || !self.delivering.is_empty()
        {
            return;
        }
        let Some((revision, settings, switched_model)) = self.live.take_pending() else {
            return;
        };
        // Review 2026-11-28 B15: apply a daily-model switch synchronously before the next
        // press can be admitted, so History attributes the take to the actual model.
        if let Some((model, manifest)) = switched_model {
            if self.store.is_some() {
                self.post(StoreCmd::RegisterModel {
                    model: model.clone(),
                    manifest,
                    at_ms: parliq_store::now_ms(),
                });
            }
            self.model = Some(model);
        }
        self.reducer.set_config(self.live.hold_config());
        if let Some(c) = self.cleaner.as_mut() {
            c.set_settings(&settings.cleanup);
        }
        if let Some(e) = &self.editor {
            e.set_style(
                self.flow
                    .editor_style
                    .unwrap_or(settings.cleanup.default_style),
            );
        }
        self.vocabulary_bias = settings.engine.vocabulary_bias;
        self.language.clone_from(&settings.engine.language);
        self.apply_output_settings(&settings.output);
        self.send(CaptureCmd::SetWarmWindow(self.live.warm_window()));
        self.send(self.live.input());
        tracing::info!(revision = revision.get(), "settings applied");
        if let Some(o) = self.observer.as_mut() {
            o.settings(revision);
        }
    }

    pub fn mailbox(&self) -> Mailbox {
        self.mailbox.clone()
    }

    pub fn set_observer(&mut self, observer: Box<dyn Observer>) {
        self.observer = Some(observer);
    }

    /// Writes History through `store`; `model` is registered first, so takes can name it.
    pub fn set_store(
        &mut self,
        store: StoreHandle,
        reader: Option<StoreReader>,
        model: ModelRef,
        manifest: serde_json::Value,
    ) {
        // A payload from an earlier session is eligible too (06 Paste Last).
        self.paste_last_eligible = reader
            .as_ref()
            .and_then(|r| r.paste_last().ok().flatten())
            .is_some();
        self.reader = reader;
        let cmd = StoreCmd::RegisterModel {
            model: model.clone(),
            manifest,
            at_ms: parliq_store::now_ms(),
        };
        self.store = Some(store);
        self.model = Some(model);
        self.post(cmd);
    }

    /// Posts a History write, or defers it while a release window is open.
    fn post(&self, cmd: StoreCmd) {
        if self.store.is_none() {
            return;
        }
        if self.window.is_empty() {
            self.flush_deferred();
            self.post_now(cmd);
        } else {
            self.deferred.borrow_mut().push(Deferred::Store(cmd));
        }
    }

    fn post_now(&self, cmd: StoreCmd) {
        if let Some(st) = &self.store
            && let Err(e) = st.try_post(cmd)
        {
            tracing::warn!(error = ?e, "history write dropped");
        }
    }

    /// Releases deferred disk work in its original order once no window is open.
    fn flush_deferred(&self) {
        if !self.window.is_empty() {
            return;
        }
        let work = std::mem::take(&mut *self.deferred.borrow_mut());
        for d in work {
            match d {
                Deferred::Store(cmd) => self.post_now(cmd),
                Deferred::Seal(take) => {
                    if let Some(sp) = &self.spool {
                        sp.seal(take);
                    }
                }
            }
        }
    }

    /// End of every coordinator turn: drop stale windows, release deferred work, publish
    /// the quiet/busy flags, and finish a Quit drain.
    fn after_turn(&mut self, now: u64) {
        self.window.retain(|g, at| {
            let open = now.saturating_sub(*at) < WINDOW_MAX_NS;
            if !open {
                tracing::warn!(
                    gesture = g.0,
                    "release window expired; History no longer waits"
                );
            }
            open
        });
        self.flush_deferred();
        // The boost ends once every released take has handed its text to delivery (or
        // ended otherwise): the paste follows within a few ms on clocks still high.
        if !self.takes.values().any(|t| t.released)
            && let Some(hook) = self.release_hook.as_mut()
        {
            hook(false);
        }
        self.apply_pending_settings();
        if let Some(st) = &self.store {
            st.set_quiet(!self.window.is_empty());
        }
        let busy = self.reducer.active().is_some()
            || !self.takes.is_empty()
            || !self.delivering.is_empty();
        self.busy.store(busy, Ordering::Release);
        if busy != self.was_busy {
            self.was_busy = busy;
            if let Some(hook) = self.busy_hook.as_mut() {
                hook(busy);
            }
        }
        if !busy
            && self.quitting.is_none()
            && let Some(quit) = self.quit_when_idle.take()
        {
            tracing::info!("quit when idle: idle now");
            quit();
        }
        let editor_saves_settled = self.flow.pending_editor_saves == 0
            || self.flow.sending_revision.is_some()
            || self
                .quit_saves_deadline
                .is_some_and(|at| (self.clock)() >= at);
        if self.quitting.is_some()
            && self.takes.is_empty()
            && self.delivering.is_empty()
            && editor_saves_settled
        {
            self.window.clear();
            self.flush_deferred();
            if let Some(done) = self.quitting.take() {
                tracing::info!("quit: in-flight takes settled");
                done();
            }
        }
    }

    /// `TakeAccepted` once the gesture is accepted, then the onset report when known.
    fn store_accept(&mut self, gesture: GestureId) {
        let Some(t) = self.takes.get_mut(&gesture) else {
            return;
        };
        if t.stored || self.store.is_none() {
            return;
        }
        t.stored = true;
        let cmd = StoreCmd::TakeAccepted(Box::new(NewTake {
            take: t.id,
            dump: t.dump,
            audio_artifact: AudioArtifactId::new(),
            accepted_at_ms: parliq_store::now_ms(),
            key_down_host_ns: t.report.press_ns,
            settings_revision: self.live.revision(),
            // The `rule_revisions` row the take compiled and biased with (02b), frozen at
            // key-down; the compiled rules hash goes into the resolved settings.
            rules_revision: t.vocab.revision,
            resolved_settings: {
                let mut v = self.live.resolved_json();
                if let (Some(c), Some(obj)) = (t.cleanup.as_ref(), v.as_object_mut()) {
                    // The take's own style (frozen at key-down) replaces the app-less default.
                    obj.remove("style");
                    obj.remove("lists");
                    let rules = Some(t.vocab.compiled.revision());
                    if let Some(cl) = c.to_json(rules).get("cleanup") {
                        obj.insert("cleanup".into(), cl.clone());
                    }
                }
                v
            },
            model: t.model.clone().or_else(|| self.model.clone()),
            target: TargetApp {
                bundle_id: t.cleanup.as_ref().and_then(|c| c.bundle.clone()),
                display_name: None,
            },
        }));
        let onset = t
            .report
            .start
            .map(|s| (t.id, onset(&s, None, t.report.onset)));
        self.post(cmd);
        if let Some((take, onset)) = onset {
            self.post(StoreCmd::OnsetReported { take, onset });
        }
    }

    /// The output the capture owner should be spawned with.
    pub fn capture_bridge(&self) -> CaptureBridge {
        CaptureBridge {
            mailbox: self.mailbox.clone(),
            engine: self.engine.clone(),
            routes: self.routes.clone(),
            meter: self.hud.meter(),
            samples: self.samples.clone(),
            mic_test: None,
        }
    }

    pub fn set_spool(&mut self, spool: SpoolHandle) {
        self.spool = Some(spool);
    }

    /// Seals the take's audio, deferred while another take's release window is open.
    fn seal(&self, take: TakeId) {
        if self.spool.is_none() {
            return;
        }
        self.deferred.borrow_mut().push(Deferred::Seal(take));
        self.flush_deferred();
    }

    /// Records onset evidence once: History, the spool sidecar and (during the take) the HUD.
    fn note_onset(&mut self, gesture: GestureId, evidence: OnsetEvidence) {
        let Some(t) = self.takes.get_mut(&gesture) else {
            return;
        };
        if t.report.onset.is_some() {
            return;
        }
        t.report.onset = Some(evidence);
        let (id, stored, released, start) = (t.id, t.stored, t.released, t.report.start);
        if let Some(sp) = &self.spool {
            sp.onset(id, evidence);
        }
        if stored && let Some(start) = start {
            let o = onset(&start, None, Some(evidence));
            self.post(StoreCmd::OnsetReported { take: id, onset: o });
        }
        if !released {
            self.hud.onset_warning(gesture.0);
        }
    }

    pub fn set_capture(&mut self, capture: CaptureHandle) {
        capture.send(CaptureCmd::SetWarmWindow(self.live.warm_window()));
        capture.send(self.live.input());
        self.capture = Some(capture);
    }

    fn send(&self, cmd: CaptureCmd) {
        if let Some(c) = &self.capture {
            c.send(cmd);
        }
    }

    fn set_phase(&mut self, gesture: GestureId, phase: HudPhase) {
        // A newer take owns the bubble: an older take's final-text beat ends unseen.
        if self.beat.as_ref().is_some_and(|(g, _, _)| *g != gesture) {
            self.beat = None;
        }
        self.hud.set_phase(phase, gesture.0);
        if let Some(o) = self.observer.as_mut() {
            o.hud(gesture, phase);
        }
    }

    /// Runs until `Event::Quit`.
    pub fn run(mut self) {
        loop {
            let now = (self.clock)();
            let wait = self
                .next_deadline()
                .map(|d| Duration::from_nanos(d.saturating_sub(now)));
            let event = match wait {
                Some(w) => match self.rx.recv_timeout(w) {
                    Ok(e) => Some(e),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                },
                None => match self.rx.recv() {
                    Ok(e) => Some(e),
                    Err(_) => return,
                },
            };
            match event {
                Some(Event::Exit { done }) => {
                    self.window.clear();
                    self.flush_deferred();
                    self.send(CaptureCmd::Shutdown);
                    done();
                    return;
                }
                Some(e) => self.handle(e),
                None => {}
            }
            let now = (self.clock)();
            self.tick(now);
            self.after_turn(now);
        }
    }

    /// Quit (06): a held take is interrupted (kept as a draft, never pasted); a released
    /// one finishes and is delivered; no new press starts.
    fn begin_quit(&mut self, done: Box<dyn FnOnce() + Send>) {
        tracing::info!(
            held = self.reducer.active().is_some(),
            in_flight = self.takes.len() + self.delivering.len(),
            "quit: draining"
        );
        self.quitting = Some(done);
        self.quit_saves_deadline = Some((self.clock)().saturating_add(QUIT_SAVES_WAIT_NS));
        self.reduce(KeyInput::Invalidated((self.clock)()));
    }

    fn next_deadline(&self) -> Option<u64> {
        let processing = self.takes.values().filter_map(|t| t.processing_at).min();
        [
            self.reducer.deadline(),
            processing,
            self.hide_at.map(|(_, t)| t),
            self.beat.as_ref().map(|(_, t, _)| *t),
            self.flow.recover_deadline(),
            self.quit_saves_deadline
                .filter(|_| self.quitting.is_some() && self.flow.pending_editor_saves > 0),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn tick(&mut self, now: u64) {
        // Retire expired ⌃⌥Z recovery windows before reducing/publishing tap flags so
        // `next_deadline()` stops returning the elapsed deadline (review #3).
        self.flow.expire_cancelled(now);
        self.reduce(KeyInput::Tick(now));
        let due: Vec<GestureId> = self
            .takes
            .iter()
            .filter(|(_, t)| t.processing_at.is_some_and(|at| now >= at))
            .map(|(g, _)| *g)
            .collect();
        for g in due {
            if let Some(t) = self.takes.get_mut(&g) {
                t.processing_at = None;
            }
            let phase = if (self.model_loading)() {
                HudPhase::Warming
            } else {
                HudPhase::Processing
            };
            self.set_phase(g, phase);
        }
        if self.beat.as_ref().is_some_and(|(_, at, _)| now >= *at) {
            self.finish_beat();
        }
        if let Some((g, at)) = self.hide_at
            && now >= at
        {
            self.hide_at = None;
            self.set_phase(g, HudPhase::Hidden);
        }
    }

    fn handle(&mut self, e: Event) {
        match e {
            // Quitting: no new gesture or Paste Last.
            Event::Edge(_) if self.quitting.is_some() => {}
            Event::Engine { state, t_ns } => {
                if let Some(o) = self.observer.as_mut() {
                    o.engine(state, t_ns);
                }
            }
            Event::Pressure(level) => {
                self.engine.memory_pressure(level);
                if let Some(o) = self.observer.as_mut() {
                    o.pressure(level);
                }
            }
            Event::Edge(edge) => {
                self.edge_source = Some(edge.source);
                let input = match edge.edge {
                    Edge::TalkDown => KeyInput::TalkDown(edge.host_ns),
                    Edge::TalkUp => KeyInput::TalkUp(edge.host_ns),
                    Edge::Chord => KeyInput::Chord(edge.host_ns),
                    Edge::Esc => {
                        if self.reducer.active().is_none() && !self.takes.is_empty() {
                            // 06: Esc cancels a Closing (released) take until dispatch
                            // eligibility is consumed (review 2026-11-28 B5).
                            self.cancel_released();
                            return;
                        }
                        KeyInput::Esc(edge.host_ns)
                    }
                    Edge::Invalidated => KeyInput::Invalidated(edge.host_ns),
                    Edge::PasteLast => {
                        self.paste_last();
                        return;
                    }
                    Edge::ToggleEditor => {
                        self.set_output(Some(!self.flow.editor_mode), None);
                        return;
                    }
                    Edge::ToggleRealtime => {
                        self.set_output(None, Some(!self.flow.realtime));
                        return;
                    }
                    Edge::RecoverCancelled => {
                        self.recover_cancelled();
                        return;
                    }
                };
                self.reduce(input);
            }
            Event::Ready { gesture, report } => {
                let mut post = None;
                if let Some(t) = self.takes.get_mut(&gesture) {
                    t.report.start = Some(report);
                    if t.stored {
                        post = Some(StoreCmd::OnsetReported {
                            take: t.id,
                            onset: onset(&report, None, t.report.onset),
                        });
                    }
                    let ready_ns = t
                        .report
                        .press_ns
                        .saturating_add_signed(report.sample_ready_us * 1000);
                    signpost::end_at(
                        Name::CaptureSampleReady,
                        gesture.0,
                        ready_ns,
                        report.sample_ready_us,
                    );
                    if !t.released {
                        t.shown_listening = true;
                        self.set_phase(gesture, HudPhase::Listening);
                    }
                }
                if let Some(cmd) = post {
                    self.post(cmd);
                }
            }
            Event::Fence { gesture, fence } => {
                let Some(t) = self.takes.get_mut(&gesture) else {
                    return;
                };
                t.report.fence = Some(fence);
                t.report.fence_at_ns = Some((self.clock)());
                let end = if t.draft_only {
                    TakeEnd::Partial {
                        reason: if t.capture_gap {
                            "capture_gap"
                        } else {
                            "interrupted"
                        }
                        .into(),
                    }
                } else {
                    TakeEnd::Fenced
                };
                let close = t.stored.then(|| StoreCmd::TakeClosed {
                    take: t.id,
                    end,
                    fence: Some(fence),
                    at_ms: parliq_store::now_ms(),
                });
                if let Some(cmd) = close {
                    self.post(cmd);
                }
                let Some(t) = self.takes.get_mut(&gesture) else {
                    return;
                };
                signpost::event(Name::EngineFinalize, gesture.0);
                match self.engine.finalize(t.id, fence) {
                    Ok(reply) => {
                        let mailbox = self.mailbox.clone();
                        // The wait happens off the coordinator; the result comes back as an
                        // event. Engine work is FIFO, so takes finish in order.
                        std::thread::spawn(move || {
                            let result = reply.wait();
                            mailbox.post(Event::Transcript { gesture, result });
                        });
                    }
                    Err(e) => self.on_transcript(gesture, Err(e)),
                }
            }
            Event::CaptureFailed { gesture, error } => {
                tracing::error!(%error, "capture failed");
                if let Some(g) = gesture
                    && let Some(t) = self.takes.get_mut(&g)
                {
                    t.report.error = Some(error.clone());
                    let id = t.id;
                    let _ = self.engine.cancel(id);
                    self.remove_from_output_order(g);
                    self.finish(g, Err(EngineError::Inference(error)));
                    self.flush_ready_transcripts();
                    if self.reducer.active() == Some(g) {
                        self.reduce(KeyInput::Invalidated((self.clock)()));
                    }
                    self.publish_tap_flags();
                }
            }
            Event::Mic(live) => {
                tracing::debug!(live, "mic");
                if let Some(o) = self.observer.as_mut() {
                    o.mic(live);
                }
            }
            Event::Settings { revision, settings } => self.live.offer(revision, settings),
            Event::Onset { gesture, evidence } => self.note_onset(gesture, evidence),
            Event::CaptureGap { gesture } => {
                if let Some(t) = self.takes.get_mut(&gesture) {
                    tracing::warn!(
                        gesture = gesture.0,
                        "capture gap inside the take; kept as a draft"
                    );
                    t.capture_gap = true;
                    t.draft_only = true;
                }
            }
            Event::Spool(n) => self.spool_notice(n),
            Event::Transcript { gesture, result } => self.on_transcript(gesture, result),
            Event::Observed {
                gesture,
                outcome,
                evidence,
            } => self.observed(gesture, outcome, evidence),
            Event::Delivered { gesture, delivered } => self.delivered(gesture, delivered),
            Event::PasteLastDone {
                outcome,
                chars,
                words,
            } => {
                tracing::info!(?outcome, chars, "paste last");
                if matches!(outcome, Outcome::Inserted | Outcome::Unconfirmed)
                    && let Some(f) = &self.on_recovered
                {
                    f(0);
                }
                // When Paste Last didn't post (e.g. Draft on secure field / modifiers_held,
                // or delivery error), surface it on the HUD so ⌃⌥V never fails silently.
                if self.reducer.active().is_none()
                    && let Some(kind) = paste_last_notice(&outcome, words)
                {
                    self.show_outcome(GestureId(0), kind, words, false, false, 0);
                }
                if let Some(o) = self.observer.as_mut() {
                    o.paste_last(&outcome, chars);
                }
            }
            Event::PasteLast => self.paste_last(),
            Event::SystemSuspend => {
                tracing::info!("system suspend/lock: invalidating gesture and closing audio");
                self.reduce(KeyInput::Invalidated((self.clock)()));
                self.send(CaptureCmd::Suspend);
            }
            Event::RouteChanged => self.send(CaptureCmd::RouteChanged),
            Event::Editor(e) => self.editor_event(e),
            Event::EditorCommand(c) => {
                if let Some(ed) = &self.editor {
                    ed.command(c);
                }
            }
            Event::Output {
                editor_mode,
                realtime,
            } => self.set_output(editor_mode, realtime),
            Event::Preview { take, update } => self.preview(take, update),
            Event::FirstWord { take, at } => {
                // 03's engine-side onset rule, applied as soon as the engine knows, so the
                // warning can still prompt a redo during the hold.
                let hit = self.takes.iter().find_map(|(g, t)| {
                    let start = t
                        .report
                        .start
                        .filter(|_| t.id == take && t.report.onset.is_none())?;
                    parliq_audio::onset::early_first_word(start.start, SampleIndex(0), at)
                        .map(|ev| (*g, ev))
                });
                if let Some((g, ev)) = hit {
                    self.note_onset(g, ev);
                }
            }
            Event::SendActivated {
                ok,
                text,
                destination,
                revision,
            } => self.send_activated(ok, text, destination, revision),
            Event::SendDone {
                delivered,
                revision,
                text,
            } => self.send_done(delivered, revision, text),
            Event::CancelRecovered {
                take,
                cleanup,
                vocab,
                result,
            } => self.cancel_recovered(take, cleanup, vocab, result),
            Event::Recovered { texts, takes } => {
                tracing::info!(drafts = texts.len(), "recovered takes offered as drafts");
                // AC-21.2: offered in the editor, never auto-pasted.
                self.offer_recovered(&texts, &takes);
                if !texts.is_empty() && self.store.is_some() {
                    self.paste_last_eligible = true;
                    self.publish_tap_flags();
                }
                if let Some(f) = &self.on_recovered {
                    f(texts.len());
                }
                if let Some(o) = self.observer.as_mut() {
                    o.recovered(&texts);
                }
            }
            Event::Quit { done } => self.begin_quit(done),
            Event::QuitWhenIdle { quit } => self.quit_when_idle = Some(quit),
            // Handled in `run`.
            Event::Exit { done } => done(),
        }
    }

    fn reduce(&mut self, input: KeyInput) {
        let mut actions = Vec::new();
        self.reducer.on(input, &mut actions);
        self.publish_tap_flags();
        for a in actions {
            self.act(a);
        }
    }

    fn publish_tap_flags(&self) {
        (self.tap_flags)(TapFlags {
            // 06: Esc stays active through Closing (released takes not yet dispatched; B5).
            gesture_active: self.reducer.active().is_some() || !self.takes.is_empty(),
            paste_last_eligible: self.paste_last_eligible && self.reader.is_some(),
            recover_eligible: self.flow.recoverable((self.clock)()),
        });
    }

    fn remove_from_output_order(&mut self, gesture: GestureId) {
        self.output_order.retain(|g| *g != gesture);
        self.ready_transcripts.remove(&gesture);
    }

    /// Cancels the newest Closing (released, pre-dispatch) take on Esc (06, review B5).
    fn cancel_released(&mut self) {
        let Some(gesture) = self
            .output_order
            .back()
            .copied()
            .or_else(|| self.takes.keys().max_by_key(|g| g.0).copied())
        else {
            return;
        };
        let Some(t) = self.takes.remove(&gesture) else {
            return;
        };
        self.remove_from_output_order(gesture);
        self.window.remove(&gesture);
        self.send(CaptureCmd::Cancel { gesture });
        let _ = self.engine.cancel(t.id);
        signpost::end(Name::TakeTotal, gesture.0);
        if t.stored && t.accepted {
            self.flow
                .cancelled(t.id, (self.clock)(), t.cleanup.clone(), t.vocab.clone());
            self.post(StoreCmd::TakeClosed {
                take: t.id,
                end: TakeEnd::Cancelled {
                    reason: "esc".into(),
                },
                fence: t.report.fence,
                at_ms: parliq_store::now_ms(),
            });
            // If capture already fenced this take, CaptureCmd::Cancel no longer owns it;
            // seal the spool so ⌃⌥Z recovery can read it.
            if t.report.fence.is_some() {
                self.seal(t.id);
            }
        }
        self.forget(gesture);
        self.sink.forget(gesture);
        self.flush_ready_transcripts();
        let kind = if self.flow.recoverable((self.clock)()) && self.editor.is_some() {
            HudOutcome::CancelledRecoverable
        } else {
            HudOutcome::Cancelled
        };
        self.publish_tap_flags();
        self.show_outcome(gesture, kind, 0, false, false, 0);
    }

    /// Enforces strict FIFO gesture order when transcripts return (06, review B5).
    fn on_transcript(&mut self, gesture: GestureId, result: Result<Transcript, EngineError>) {
        if !self.takes.contains_key(&gesture) {
            return;
        }
        if self.output_order.front() == Some(&gesture) {
            self.output_order.pop_front();
            self.finish(gesture, result);
            self.flush_ready_transcripts();
            return;
        }
        if self.output_order.contains(&gesture) {
            self.ready_transcripts.insert(gesture, result);
        } else {
            self.finish(gesture, result);
        }
    }

    fn flush_ready_transcripts(&mut self) {
        while let Some(&front) = self.output_order.front() {
            if !self.takes.contains_key(&front) {
                self.output_order.pop_front();
                self.ready_transcripts.remove(&front);
                continue;
            }
            let Some(res) = self.ready_transcripts.remove(&front) else {
                break;
            };
            self.output_order.pop_front();
            self.finish(front, res);
        }
    }

    /// ⌃⌥V: re-deliver the latest eligible payload (06 Paste Last). Never during a take.
    fn paste_last(&mut self) {
        if self.reducer.active().is_some() {
            return;
        }
        let payload = self.reader.as_ref().and_then(|r| match r.paste_last() {
            Ok(p) => p,
            Err(e) => {
                tracing::error!(error = %e, "paste last read failed");
                None
            }
        });
        match payload {
            Some(p) => {
                if p.may_duplicate {
                    tracing::info!("paste last: the original may already be in the target");
                }
                let chars = p.text.chars().count();
                let words = p.text.split_whitespace().count() as u32;
                self.sink.deliver(GestureId(0), p.text, false, {
                    let mailbox = self.mailbox.clone();
                    Box::new(move |d| {
                        mailbox.post(Event::PasteLastDone {
                            outcome: d.outcome,
                            chars,
                            words,
                        });
                    })
                });
            }
            None => tracing::info!("paste last: nothing eligible"),
        }
    }

    fn act(&mut self, action: HoldAction) {
        match action {
            HoldAction::Arm { gesture, press_ns } => {
                signpost::event_at(Name::KeyDown, gesture.0, press_ns, 0);
                for n in [
                    Name::TakeTotal,
                    Name::HudFirstFrame,
                    Name::CaptureSampleReady,
                    Name::CaptureReadyCue,
                ] {
                    signpost::begin_at(n, gesture.0, press_ns);
                }
                let id = TakeId::new();
                if let Ok(mut r) = self.routes.lock() {
                    r.insert(gesture, id);
                }
                let engine_at_press = Some(self.engine.residency());
                let vocab = self.vocabulary.current();
                // The take's language (02b `engine.language`): a hint for models that take one.
                let mut bias = vocab.bias_context(self.vocabulary_bias);
                bias.language.clone_from(&self.language);
                if let Err(e) =
                    self.engine
                        .begin_traced(id, bias, InferencePriority::Dictation, gesture.0)
                {
                    tracing::error!(error = %e, "engine begin failed");
                }
                self.takes.insert(
                    gesture,
                    Take {
                        id,
                        dump: DumpId::new(),
                        transcript: None,
                        stored: false,
                        report: TakeReport {
                            press_ns,
                            press_source: self.edge_source,
                            engine_at_press,
                            settings_revision: self.live.revision().map(SettingsRevision::get),
                            ..TakeReport::default()
                        },
                        accepted: false,
                        shown_listening: false,
                        draft_only: false,
                        capture_gap: false,
                        released: false,
                        processing_at: None,
                        cleanup: None,
                        vocab,
                        model: self.model.clone(),
                        target_bundle: None,
                        shown_preview: None,
                        hud_shown: false,
                    },
                );
                self.hide_at = None;
                self.sink.prepare(gesture);
                // The per-app style is read at key-down, from the target frozen just now
                // (or the editor footer's style override when editor mode is on, 13 §3.2).
                let mut cleanup = self
                    .cleaner
                    .as_ref()
                    .map(|c| c.resolve(self.sink.target_bundle(gesture).as_deref()));
                if self.flow.editor_mode
                    && let Some(style) = self.flow.editor_style
                    && let Some(c) = cleanup.as_mut()
                {
                    c.style = style;
                    c.lists = parliq_core::settings::ListsSetting::default_for(style);
                }
                if let Some(t) = self.takes.get_mut(&gesture) {
                    t.cleanup = cleanup;
                }
                self.send(CaptureCmd::Arm {
                    gesture,
                    take: id,
                    press_ns,
                });
                self.set_phase(gesture, HudPhase::Arming);
            }
            HoldAction::Accept { gesture } => {
                if let Some(t) = self.takes.get_mut(&gesture) {
                    t.accepted = true;
                }
                self.store_accept(gesture);
                self.send(CaptureCmd::Accept { gesture });
            }
            HoldAction::Release { gesture, key_up_ns } => self.release(gesture, key_up_ns, false),
            HoldAction::Interrupt { gesture, at_ns } => self.release(gesture, at_ns, true),
            HoldAction::Abandon { gesture } | HoldAction::Cancel { gesture } => {
                let cmd = match action {
                    HoldAction::Abandon { .. } => CaptureCmd::Abandon { gesture },
                    _ => CaptureCmd::Cancel { gesture },
                };
                self.send(cmd);
                signpost::end(Name::TakeTotal, gesture.0);
                self.window.remove(&gesture);
                self.remove_from_output_order(gesture);
                let Some(t) = self.takes.remove(&gesture) else {
                    // Review 2026-11-28 B21: already finished (e.g. CaptureFailed already
                    // showed the Error notice on the HUD); do not hide the bubble.
                    self.forget(gesture);
                    self.sink.forget(gesture);
                    self.flush_ready_transcripts();
                    self.publish_tap_flags();
                    return;
                };
                // 13 §2.5: an accepted, spooled take stays recoverable (⌃⌥Z, 60 s).
                if t.stored && t.accepted && matches!(action, HoldAction::Cancel { .. }) {
                    self.flow
                        .cancelled(t.id, (self.clock)(), t.cleanup.clone(), t.vocab.clone());
                }
                // An unaccepted press never starts or extends the dwell (04 §7.1).
                let _ = if t.accepted {
                    self.engine.cancel(t.id)
                } else {
                    self.engine.abandon(t.id)
                };
                if t.stored {
                    self.post(StoreCmd::TakeClosed {
                        take: t.id,
                        end: TakeEnd::Cancelled {
                            reason: "esc".into(),
                        },
                        fence: None,
                        at_ms: parliq_store::now_ms(),
                    });
                }
                let shown = t.shown_listening;
                self.forget(gesture);
                self.sink.forget(gesture);
                self.flush_ready_transcripts();
                self.publish_tap_flags();
                // 13: once `listening` was visible, a short press is discarded visibly; Esc
                // on an accepted take says `cancelled` for 2 s (13 §2.5).
                if shown && matches!(action, HoldAction::Abandon { .. }) {
                    self.show_outcome(gesture, HudOutcome::TooShort, 0, false, false, 0);
                } else if matches!(action, HoldAction::Cancel { .. }) {
                    let kind = if self.flow.recoverable((self.clock)()) && self.editor.is_some() {
                        HudOutcome::CancelledRecoverable
                    } else {
                        HudOutcome::Cancelled
                    };
                    self.publish_tap_flags();
                    self.show_outcome(gesture, kind, 0, false, false, 0);
                } else {
                    self.hide_at = None;
                    self.set_phase(gesture, HudPhase::Hidden);
                }
            }
        }
    }

    fn release(&mut self, gesture: GestureId, key_up_ns: u64, draft_only: bool) {
        let Some(t) = self.takes.get_mut(&gesture) else {
            return;
        };
        if let Some(hook) = self.release_hook.as_mut() {
            hook(true);
        }
        let now = (self.clock)();
        signpost::event_at(Name::KeyUp, gesture.0, key_up_ns, 0);
        signpost::begin_at(Name::TakeFenceWait, gesture.0, key_up_ns);
        self.window.insert(gesture, now);
        t.released = true;
        t.draft_only |= draft_only;
        t.report.key_up_ns = Some(key_up_ns);
        t.report.release_source = self.edge_source;
        t.processing_at = Some(now + PROCESSING_AFTER_NS);
        if !self.output_order.contains(&gesture) {
            self.output_order.push_back(gesture);
        }
        self.send(CaptureCmd::Release { gesture, key_up_ns });
        self.publish_tap_flags();
    }

    fn forget(&mut self, gesture: GestureId) {
        if let Ok(mut r) = self.routes.lock() {
            r.remove(&gesture);
        }
        if let Ok(mut s) = self.samples.lock() {
            s.remove(&gesture);
        }
    }

    fn finish(&mut self, gesture: GestureId, result: Result<Transcript, EngineError>) {
        let Some(mut t) = self.takes.remove(&gesture) else {
            return;
        };
        let now = (self.clock)();
        signpost::event_at(Name::Transcript, gesture.0, now, 0);
        t.report.transcript_at_ns = Some(now);
        t.report.audio_samples = self
            .samples
            .lock()
            .ok()
            .and_then(|s| s.get(&gesture).copied())
            .unwrap_or(0);
        self.forget(gesture);
        // The renderer's presented `listening` frame is the ready cue (02, S-UI2).
        if let Some(at) = self.hud.listening_presented(gesture.0) {
            let presented_ns = (self.clock)().saturating_sub(at.elapsed().as_nanos() as u64);
            t.report.ready_cue_us = Some((presented_ns as i64 - t.report.press_ns as i64) / 1000);
        }
        if t.stored
            && let Some(start) = t.report.start
            && let Some(cue_us) = t.report.ready_cue_us
        {
            self.post(StoreCmd::OnsetReported {
                take: t.id,
                onset: onset(&start, Some(cue_us), t.report.onset),
            });
        }
        // 03's engine-side onset rule: a first word within 160 ms of a cold take's start.
        if let (Ok(tr), Some(start)) = (&result, t.report.start)
            && t.report.onset.is_none()
            && let Some(first) = tr.words.first().and_then(|w| w.samples.as_ref())
            && let Some(ev) =
                parliq_audio::onset::early_first_word(start.start, SampleIndex(0), first.start)
        {
            self.takes.insert(gesture, t);
            self.note_onset(gesture, ev);
            let Some(back) = self.takes.remove(&gesture) else {
                return;
            };
            t = back;
        }
        match result {
            Ok(tr) => {
                t.report.raw_text = tr.text.trim().to_owned();
                // Editor mode: cleanup joins against the editor's own text (13 §2.8 step 3).
                let to_editor =
                    !t.draft_only && self.editor_route() == parliq_deliver::TextRoute::Editor;
                let context = to_editor
                    .then(|| self.editor.as_ref().and_then(|e| e.context()))
                    .flatten();
                // 07: only a verified candidate comes back; held patches stay as said.
                let cleaned = match (self.cleaner.as_mut(), t.cleanup.as_ref()) {
                    (Some(c), Some(style)) => Some(c.run(
                        &tr,
                        style,
                        &t.vocab.compiled,
                        gesture.0,
                        context.as_ref().map(|c| c.before.as_str()),
                    )),
                    _ => None,
                };
                let (text, clean) = match cleaned {
                    Some(c) => {
                        t.report.clean = Some(c.summary);
                        (c.text, Some(c.record))
                    }
                    None => (t.report.raw_text.clone(), None),
                };
                t.report.text = text.clone();
                if t.stored
                    && let Some(model) = t.model.clone().or_else(|| self.model.clone())
                {
                    let id = TranscriptVersionId::new();
                    t.transcript = Some(id);
                    self.post(StoreCmd::TranscriptStored(Box::new(NewTranscript {
                        id,
                        take: t.id,
                        purpose: TranscriptPurpose::Original,
                        parent: None,
                        created_at_ms: parliq_store::now_ms(),
                        model,
                        transcript: tr.clone(),
                        timing: serde_json::json!({
                            "key_up_to_transcript_ns": t.report.key_up_ns.map(|k| now.saturating_sub(k)),
                            "clean_us": t.report.clean.as_ref().map(|c| c.micros),
                        }),
                        clean,
                    })));
                }
                self.publish_tap_flags();
                if text.is_empty() {
                    if t.stored {
                        self.post(StoreCmd::OutputEmpty {
                            take: t.id,
                            at_ms: parliq_store::now_ms(),
                        });
                    }
                    self.sink.forget(gesture);
                    self.complete(gesture, t, Outcome::Empty, None);
                } else if to_editor {
                    self.sink.forget(gesture);
                    if self.quitting.is_some() {
                        // Review 2026-11-28 B10: persist synchronously during Quit instead of
                        // waiting on an async UI autosave that may not run before exit.
                        if t.stored {
                            self.post(StoreCmd::DraftSaved(Box::new(NewDraftRevision {
                                draft: DraftId::new(),
                                at_ms: parliq_store::now_ms(),
                                reason: "editor".into(),
                                dump: Some(t.dump),
                                target: TargetApp::default(),
                                text: t.report.text.clone(),
                                selection_utf16: None,
                                sources: vec![t.id],
                            })));
                        }
                        self.complete(gesture, t, Outcome::Draft, None);
                    } else {
                        self.take_to_editor(gesture, t, context.map(|c| c.epoch));
                    }
                } else {
                    t.target_bundle = self.sink.target_bundle(gesture);
                    let mailbox = self.mailbox.clone();
                    let obs_mailbox = self.mailbox.clone();
                    let draft_only = t.draft_only;
                    self.delivering.insert(gesture, t);
                    self.sink.deliver_with_notice(
                        gesture,
                        text,
                        draft_only,
                        None,
                        Box::new(move |outcome, evidence| {
                            obs_mailbox.post(Event::Observed {
                                gesture,
                                outcome,
                                evidence,
                            });
                        }),
                        Box::new(move |delivered| {
                            mailbox.post(Event::Delivered { gesture, delivered });
                        }),
                    );
                }
            }
            Err(e) => {
                t.report.error = Some(e.to_string());
                self.sink.forget(gesture);
                self.publish_tap_flags();
                self.complete(gesture, t, Outcome::Failed(e.to_string()), None);
            }
        }
    }

    /// Early post-observation HUD update before a deferred 500 ms clipboard restore finishes
    /// (review 2026-11-28 B9).
    fn observed(
        &mut self,
        gesture: GestureId,
        outcome: Outcome,
        evidence: parliq_deliver::DeliveryEvidence,
    ) {
        let Some(t) = self.delivering.get_mut(&gesture) else {
            return;
        };
        if t.hud_shown {
            return;
        }
        t.hud_shown = true;
        let snapshot_text = t.report.text.clone();
        let snapshot_partial = t.capture_gap
            || t.report
                .start
                .is_some_and(|s| matches!(s.coverage, parliq_core::StartCoverage::Partial { .. }));
        let snapshot_onset = t.report.onset.is_some();
        let snapshot_held = match (&t.report.clean, &t.cleanup) {
            (Some(c), Some(s)) if s.show_held_badge => c.held.len().min(99) as u8,
            _ => 0,
        };
        let words = snapshot_text.split_whitespace().count() as u32;
        let kind = hud_outcome_for(Some(&outcome), Some(evidence), None, t.report.editor, words);
        if self.reducer.active().is_none() || self.reducer.active() == Some(gesture) {
            let line = OutcomeLine {
                kind,
                words,
                partial: snapshot_partial,
                onset: snapshot_onset,
                held: snapshot_held,
            };
            let beat_started = self
                .delivering
                .get(&gesture)
                .is_some_and(|t| t.shown_preview.is_some());
            if beat_started {
                if let Some(t_ref) = self.delivering.remove(&gesture) {
                    let started = self.begin_beat(gesture, &t_ref, line);
                    self.delivering.insert(gesture, t_ref);
                    if !started {
                        if self.flow.realtime {
                            self.clear_preview();
                        }
                        self.show_outcome(
                            gesture,
                            kind,
                            words,
                            snapshot_partial,
                            snapshot_onset,
                            snapshot_held,
                        );
                    }
                }
            } else {
                if self.flow.realtime {
                    self.clear_preview();
                }
                self.show_outcome(
                    gesture,
                    kind,
                    words,
                    snapshot_partial,
                    snapshot_onset,
                    snapshot_held,
                );
            }
        }
    }

    fn delivered(&mut self, gesture: GestureId, d: Delivered) {
        let Some(mut t) = self.delivering.remove(&gesture) else {
            return;
        };
        t.report.reason = d
            .receipt
            .as_ref()
            .and_then(|r| r.reason)
            .and_then(|x| serde_json::to_value(x).ok())
            .and_then(|v| v.as_str().map(str::to_owned));
        t.report.delivery = Some(delivery_timing(d.receipt.as_ref(), &d.facts));
        // 06 / AC-7.1: unposted text goes to the editor; Unconfirmed never does.
        // Review 2026-11-28 B10: during Quit, persist directly to History rather than
        // relying on an async UI autosave that could miss the exit deadline.
        let route = match self.route_after(&d, &t) {
            parliq_deliver::TextRoute::Editor if self.quitting.is_some() => {
                parliq_deliver::TextRoute::DraftOnly
            }
            r => r,
        };
        if t.stored {
            let draft = d.outcome == Outcome::Draft || d.receipt.as_ref().is_some_and(|r| r.draft);
            if let Some(r) = &d.receipt {
                self.post(StoreCmd::DeliveryRecorded(Box::new(
                    parliq_store::NewAttempt {
                        id: r.attempt,
                        source: parliq_store::AttemptSource::Automatic,
                        take: Some(t.id),
                        transcript_version: t.transcript,
                        draft: None,
                        created_at_ms: parliq_store::now_ms(),
                        result: Some(parliq_store::AttemptResult {
                            outcome: r.outcome,
                            evidence: r.evidence,
                            clipboard: Some(r.clipboard),
                        }),
                        route: r.route,
                        target: TargetApp {
                            bundle_id: d.facts["target_bundle"].as_str().map(str::to_owned),
                            display_name: None,
                        },
                        input_source_id: d.facts["layout"].as_str().map(str::to_owned),
                        payload: t.report.text.clone(),
                        reason: r
                            .reason
                            .and_then(|x| serde_json::to_value(x).ok())
                            .and_then(|v| v.as_str().map(str::to_owned)),
                        trace: serde_json::json!({ "times": r.times, "facts": d.facts }),
                    },
                )));
            }
            if draft && route != parliq_deliver::TextRoute::Editor {
                let reason = d
                    .receipt
                    .as_ref()
                    .and_then(|r| r.reason)
                    .and_then(|x| serde_json::to_value(x).ok())
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| {
                        if t.draft_only {
                            "interrupted"
                        } else {
                            "not_dispatched"
                        }
                        .into()
                    });
                self.post(StoreCmd::DraftSaved(Box::new(NewDraftRevision {
                    draft: DraftId::new(),
                    at_ms: parliq_store::now_ms(),
                    reason,
                    dump: Some(t.dump),
                    target: TargetApp::default(),
                    text: t.report.text.clone(),
                    selection_utf16: None,
                    sources: vec![t.id],
                })));
            }
        }
        let outcome = d.outcome;
        if route == parliq_deliver::TextRoute::Editor {
            self.draft_into_editor(&mut t, d.receipt.as_ref());
        }
        self.complete(gesture, t, outcome, d.receipt);
    }

    /// The take's outcome is settled: seal its audio, tell observers, show the outcome line.
    fn complete(
        &mut self,
        gesture: GestureId,
        mut t: Take,
        outcome: Outcome,
        receipt: Option<parliq_deliver::DeliveryReceipt>,
    ) {
        // Review 2026-11-28 B14: log only counts, never dictated text (which would survive
        // History delete in agent.log).
        tracing::info!(
            gesture = gesture.0,
            ?outcome,
            engine_at_press = t.report.engine_at_press.map(ResidencyState::name),
            chars = t.report.text.chars().count(),
            words = t.report.text.split_whitespace().count(),
            "take finished"
        );
        // The post (or the settled no-post decision) is done: the audio may be sealed now,
        // never before (03: no disk sync between key-up and the paste). History writes
        // this take deferred are released with it, unless another take is mid-release.
        self.window.remove(&gesture);
        self.seal(t.id);
        if !t.hud_shown {
            // A newer take's beat... or this one's: whichever was showing is over.
            self.finish_beat();
            let owns_bubble =
                self.reducer.active().is_none() || self.reducer.active() == Some(gesture);
            if self.flow.realtime && !(owns_bubble && t.shown_preview.is_some()) {
                self.clear_preview();
            }
        }
        if !t.report.text.is_empty() && self.store.is_some() {
            self.paste_last_eligible = true;
            self.publish_tap_flags();
        }
        t.report.outcome = Some(outcome);
        signpost::end(Name::TakeTotal, gesture.0);
        if let Some(o) = self.observer.as_mut() {
            o.take(gesture, &t.report);
        }
        if let Some(log) = &self.timings {
            log.record(&t.report);
        }
        // Only the newest gesture owns the bubble. Skip if `Event::Observed` already showed
        // the outcome line before deferred clipboard restore completed (review B9).
        if !t.hud_shown
            && (self.reducer.active().is_none() || self.reducer.active() == Some(gesture))
        {
            let words = t.report.text.split_whitespace().count() as u32;
            let partial = t.capture_gap
                || t.report.start.is_some_and(|s| {
                    matches!(s.coverage, parliq_core::StartCoverage::Partial { .. })
                });
            let onset = t.report.onset.is_some();
            // 13 §2.6 `done_held`; the record keeps held edits even with the badge off.
            let held = match (&t.report.clean, &t.cleanup) {
                (Some(c), Some(s)) if s.show_held_badge => c.held.len().min(99) as u8,
                _ => 0,
            };
            let kind = hud_outcome_for(
                t.report.outcome.as_ref(),
                receipt.as_ref().map(|r| r.evidence),
                receipt.as_ref().and_then(|r| r.reason),
                t.report.editor,
                words,
            );
            let line = OutcomeLine {
                kind,
                words,
                partial,
                onset,
                held,
            };
            if !self.begin_beat(gesture, &t, line) {
                if self.flow.realtime {
                    self.clear_preview();
                }
                self.show_outcome(gesture, kind, words, partial, onset, held);
            }
        }
    }

    fn spool_notice(&mut self, n: SpoolNotice) {
        let at_ms = parliq_store::now_ms();
        let cmd = match n {
            SpoolNotice::Sealed { take, kind, audio } => {
                let audio = match kind {
                    SealKind::Complete => AudioEnd::Sealed {
                        samples: audio.through.0,
                        sha256: audio.digest,
                    },
                    SealKind::Partial | SealKind::Cancelled => AudioEnd::Partial {
                        samples: audio.through.0,
                    },
                };
                Some(StoreCmd::AudioClosed { take, audio, at_ms })
            }
            SpoolNotice::Partial {
                through, reason, ..
            } => {
                tracing::warn!(?reason, through = through.0, "spool partial");
                None
            }
            SpoolNotice::Failed { take, error } => {
                tracing::error!(%error, %take, "spool failed");
                None
            }
            SpoolNotice::AcceptedCheckpoint { .. } | SpoolNotice::Discarded { .. } => None,
        };
        if let Some(cmd) = cmd {
            self.post(cmd);
        }
    }

    fn show_outcome(
        &mut self,
        gesture: GestureId,
        kind: HudOutcome,
        words: u32,
        partial: bool,
        onset: bool,
        held: u8,
    ) {
        let now = (self.clock)();
        let phase = HudPhase::Outcome {
            kind,
            words,
            partial,
            onset,
            held,
        };
        self.set_phase(gesture, phase);
        self.hide_at = Some((gesture, now + outcome_hold(phase).as_nanos() as u64));
    }
}

/// Route, evidence, target and post/observe host times from a receipt and the platform's
/// facts (`started_ns` + the attempt's µs milestones).
fn delivery_timing(
    r: Option<&parliq_deliver::DeliveryReceipt>,
    facts: &serde_json::Value,
) -> DeliveryTiming {
    let name = |v: Option<serde_json::Value>| v.and_then(|v| v.as_str().map(str::to_owned));
    let started = facts["started_ns"].as_u64();
    let at = |us: Option<u64>| Some(started? + us? * 1000);
    DeliveryTiming {
        route: name(
            r.and_then(|r| r.route)
                .and_then(|x| serde_json::to_value(x).ok()),
        ),
        evidence: name(r.and_then(|r| serde_json::to_value(r.evidence).ok())),
        target_bundle: facts["target_bundle"].as_str().map(str::to_owned),
        posted_ns: at(r.and_then(|r| r.times.posted_us)),
        observed_ns: at(r.and_then(|r| r.times.observed_us)),
    }
}

/// Maps delivery outcome + receipt evidence + reason to the HUD outcome line (13 §3.1.2,
/// §2.1 edge states, §2.7 step 2; review 2026-11-28 B8 & screen #4).
fn hud_outcome_for(
    outcome: Option<&Outcome>,
    evidence: Option<parliq_deliver::DeliveryEvidence>,
    reason: Option<parliq_deliver::DeliveryReason>,
    editor: Option<&'static str>,
    words: u32,
) -> HudOutcome {
    use parliq_deliver::{DeliveryEvidence as E, DeliveryReason as R};
    use parliq_platform::DraftWhy;
    let why = match reason {
        Some(R::SecureField | R::SecureInput) => DraftWhy::SecureField,
        Some(R::FocusChanged | R::TargetChanged) => DraftWhy::FocusMoved,
        Some(R::TargetGone) => DraftWhy::AppClosed,
        _ => DraftWhy::Generic,
    };
    if editor == Some("mode") {
        return HudOutcome::InEditor;
    }
    if editor == Some("draft") {
        return HudOutcome::DraftInEditor(why);
    }
    match outcome {
        Some(Outcome::Inserted) => HudOutcome::Pasted,
        Some(Outcome::Unconfirmed) => match evidence {
            Some(E::ObservedMismatch | E::CrashUncertain) => HudOutcome::SentUnverified,
            _ => HudOutcome::Sent,
        },
        Some(Outcome::Draft) => HudOutcome::Draft(why),
        Some(Outcome::Empty) => HudOutcome::HeardNothing,
        // 06: a failure with text kept recovers to a draft.
        Some(Outcome::Failed(_)) if words > 0 => HudOutcome::Draft(why),
        Some(Outcome::Failed(_)) | None => HudOutcome::Error,
    }
}

/// How long Quit waits for the editor to confirm saves of takes it was just given.
const QUIT_SAVES_WAIT_NS: u64 = 2_000_000_000;

/// HUD notice for a Paste Last attempt that did not post (review #8).
fn paste_last_notice(outcome: &Outcome, words: u32) -> Option<HudOutcome> {
    use parliq_platform::DraftWhy;
    match outcome {
        Outcome::Inserted | Outcome::Unconfirmed => None,
        Outcome::Draft => Some(HudOutcome::Draft(DraftWhy::Generic)),
        Outcome::Empty => Some(HudOutcome::HeardNothing),
        Outcome::Failed(_) if words > 0 => Some(HudOutcome::Draft(DraftWhy::Generic)),
        Outcome::Failed(_) => Some(HudOutcome::Error),
    }
}

/// 03's onset report from the capture start (and the presented cue and clip evidence, once known).
fn onset(
    s: &StartReport,
    ready_cue_us: Option<i64>,
    clip_suspected: Option<OnsetEvidence>,
) -> OnsetReport {
    OnsetReport {
        start: s.start,
        coverage: s.coverage,
        start_uncovered_us: s.start_uncovered_us,
        sample_ready_us: s.sample_ready_us,
        ready_cue_us,
        clip_suspected,
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use parliq_core::{CaptureStart, CoverageCause, StartCoverage};

    // review 2026-11-28 #5: building the final OnsetReport with ready_cue_us must preserve
    // any OnsetEvidence recorded during the take.
    #[test]
    fn onset_helper_preserves_clip_suspected() {
        let start = StartReport {
            start: CaptureStart::Cold,
            coverage: StartCoverage::Partial {
                cause: CoverageCause::Cold,
            },
            start_uncovered_us: 35_000,
            sample_ready_us: 35_000,
            origin_host_ns: 1_000_000,
        };
        let o = onset(&start, Some(42_000), Some(OnsetEvidence::EarlyGate));
        assert_eq!(o.ready_cue_us, Some(42_000));
        assert_eq!(o.clip_suspected, Some(OnsetEvidence::EarlyGate));
    }

    // review 2026-11-28 #8: Paste Last surfaces a HUD notice whenever it does not post.
    #[test]
    fn paste_last_notice_shows_on_non_posted_outcomes() {
        use parliq_platform::DraftWhy;
        assert_eq!(paste_last_notice(&Outcome::Inserted, 2), None);
        assert_eq!(paste_last_notice(&Outcome::Unconfirmed, 2), None);
        assert_eq!(
            paste_last_notice(&Outcome::Draft, 2),
            Some(HudOutcome::Draft(DraftWhy::Generic))
        );
        assert_eq!(
            paste_last_notice(&Outcome::Failed("err".into()), 2),
            Some(HudOutcome::Draft(DraftWhy::Generic))
        );
        assert_eq!(
            paste_last_notice(&Outcome::Failed("err".into()), 0),
            Some(HudOutcome::Error)
        );
    }

    // review 2026-11-28 B8 & screen #4: Unconfirmed + ObservedMismatch/CrashUncertain maps to
    // SentUnverified ("couldn't verify"), and Draft carries its known reason to the HUD.
    #[test]
    fn hud_outcome_maps_unverified_evidence() {
        use parliq_deliver::{DeliveryEvidence as E, DeliveryReason as R};
        use parliq_platform::DraftWhy;
        assert_eq!(
            hud_outcome_for(
                Some(&Outcome::Unconfirmed),
                Some(E::ObservedMismatch),
                None,
                None,
                3
            ),
            HudOutcome::SentUnverified
        );
        assert_eq!(
            hud_outcome_for(
                Some(&Outcome::Unconfirmed),
                Some(E::CrashUncertain),
                None,
                None,
                3
            ),
            HudOutcome::SentUnverified
        );
        assert_eq!(
            hud_outcome_for(
                Some(&Outcome::Unconfirmed),
                Some(E::DispatchOnly),
                None,
                None,
                3
            ),
            HudOutcome::Sent
        );
        assert_eq!(
            hud_outcome_for(Some(&Outcome::Inserted), Some(E::ExactText), None, None, 3),
            HudOutcome::Pasted
        );
        assert_eq!(
            hud_outcome_for(
                Some(&Outcome::Draft),
                None,
                Some(R::SecureField),
                Some("draft"),
                3
            ),
            HudOutcome::DraftInEditor(DraftWhy::SecureField)
        );
        assert_eq!(
            hud_outcome_for(Some(&Outcome::Draft), None, Some(R::FocusChanged), None, 3),
            HudOutcome::Draft(DraftWhy::FocusMoved)
        );
        assert_eq!(
            hud_outcome_for(Some(&Outcome::Draft), None, Some(R::TargetGone), None, 3),
            HudOutcome::Draft(DraftWhy::AppClosed)
        );
    }

    // Shared test helpers for coordinator unit tests (B1, B5, B9, B11, B14, B15, B21).
    mod harness {
        use super::*;
        use parliq_core::{ModelId, Sha256};
        use parliq_engine::SpeechEngine;
        use parliq_platform::{EditorAvailability, EditorContext, EditorSink, EditorTake};
        use std::rc::Rc;

        pub type RecordedPhases = Arc<Mutex<Vec<(u64, HudPhase)>>>;
        pub type RecordedFlags = Arc<Mutex<Vec<TapFlags>>>;
        pub type RecordedDeliveries = Arc<Mutex<Vec<(GestureId, String, Option<String>)>>>;
        pub type TestCoord = (
            Coordinator,
            RecordedPhases,
            RecordedFlags,
            RecordedDeliveries,
        );

        pub struct RecordingHud {
            pub phases: RecordedPhases,
            meter: Arc<MeterLevel>,
        }
        impl RecordingHud {
            pub fn new() -> (Self, RecordedPhases) {
                let phases = Arc::new(Mutex::new(Vec::new()));
                (
                    Self {
                        phases: phases.clone(),
                        meter: Arc::default(),
                    },
                    phases,
                )
            }
        }
        impl HudSurface for RecordingHud {
            fn set_phase(&self, phase: HudPhase, generation: u64) {
                self.phases.lock().unwrap().push((generation, phase));
            }
            fn meter(&self) -> Arc<MeterLevel> {
                self.meter.clone()
            }
            fn listening_presented(&self, _: u64) -> Option<std::time::Instant> {
                None
            }
        }

        pub struct RecordingSink {
            pub deliveries: RecordedDeliveries,
            pub defer_done: bool,
        }
        impl OutputSink for RecordingSink {
            fn deliver(
                &mut self,
                gesture: GestureId,
                text: String,
                _draft_only: bool,
                done: Box<dyn FnOnce(Delivered) + Send>,
            ) {
                self.deliveries.lock().unwrap().push((gesture, text, None));
                if !self.defer_done {
                    done(Delivered {
                        outcome: Outcome::Inserted,
                        receipt: None,
                        facts: serde_json::Value::Null,
                    });
                }
            }
            fn deliver_with_notice(
                &mut self,
                gesture: GestureId,
                text: String,
                _draft_only: bool,
                expected_bundle: Option<String>,
                on_observed: Box<dyn FnOnce(Outcome, parliq_deliver::DeliveryEvidence) + Send>,
                done: Box<dyn FnOnce(Delivered) + Send>,
            ) {
                self.deliveries
                    .lock()
                    .unwrap()
                    .push((gesture, text, expected_bundle));
                on_observed(
                    Outcome::Unconfirmed,
                    parliq_deliver::DeliveryEvidence::DispatchOnly,
                );
                if !self.defer_done {
                    done(Delivered {
                        outcome: Outcome::Unconfirmed,
                        receipt: None,
                        facts: serde_json::Value::Null,
                    });
                }
            }
        }

        #[derive(Default)]
        pub struct FakeEditor {
            pub inserted: Arc<Mutex<Vec<EditorTake>>>,
        }
        impl EditorSurface for FakeEditor {
            fn set_sink(&self, _: EditorSink) {}
            fn insert_take(&self, take: EditorTake) {
                self.inserted.lock().unwrap().push(take);
            }
            fn set_visible(&self, _: bool, _: Option<Destination>) {}
            fn restore(&self, _: String, _: u64) {}
            fn preview(&self, _: Option<Preview>) {}
            fn command(&self, _: EditorCommand) {}
            fn send_result(&self, _: bool) {}
            fn context(&self) -> Option<EditorContext> {
                Some(EditorContext::default())
            }
            fn availability(&self) -> EditorAvailability {
                EditorAvailability::Available
            }
        }

        pub fn dummy_engine() -> EngineHandle {
            EngineHandle::spawn(
                || {
                    Ok(Rc::new(crate::lifecycle_tests::HashEngine(
                        crate::lifecycle_tests::caps(0),
                    )) as Rc<dyn SpeechEngine>)
                },
                64,
            )
            .unwrap()
        }

        pub fn test_coord(defer_done: bool) -> TestCoord {
            let (hud, phases) = RecordingHud::new();
            let flags = Arc::new(Mutex::new(Vec::new()));
            let f2 = flags.clone();
            let deliveries = Arc::new(Mutex::new(Vec::new()));
            let sink = RecordingSink {
                deliveries: deliveries.clone(),
                defer_done,
            };
            let coord = Coordinator::new(
                dummy_engine(),
                Arc::new(hud),
                Box::new(move |tf| f2.lock().unwrap().push(tf)),
                Box::new(sink),
                || 1_000_000_000,
            );
            (coord, phases, flags, deliveries)
        }

        pub fn model(name: &str, byte: u8) -> ModelRef {
            ModelRef {
                id: ModelId::new(name).unwrap(),
                sha256: Sha256([byte; 32]),
            }
        }

        pub fn transcript(text: &str) -> Transcript {
            Transcript {
                text: text.into(),
                words: Vec::new(),
                language: None,
                audio_end: SampleIndex(1600),
                fallback_reason: None,
                stats: Default::default(),
            }
        }
    }

    // review 2026-11-28 B1: Editor Send forwards the activated destination bundle through
    // SendActivated to OutputSink::deliver_with_notice so delivery rejects another front app.
    #[test]
    fn editor_send_forwards_destination_bundle_to_delivery() {
        let (mut coord, _, _, deliveries) = harness::test_coord(false);
        let dest = Destination {
            bundle_id: "com.apple.TextEdit".into(),
            name: "TextEdit".into(),
        };
        coord.handle(Event::SendActivated {
            ok: true,
            text: "draft body".into(),
            destination: Some(dest),
            revision: 1,
        });
        let got = deliveries.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].2.as_deref(), Some("com.apple.TextEdit"));
    }

    // review 2026-11-28 B5: Esc cancels a released (Closing) take before dispatch, and
    // out-of-order transcripts still deliver in strict FIFO gesture order.
    #[test]
    fn released_take_is_cancellable_and_transcripts_deliver_in_order() {
        let (mut coord, _, flags, deliveries) = harness::test_coord(false);
        let key = |e, t| {
            Event::Edge(KeyEdge {
                edge: e,
                source: EdgeSource::Harness,
                host_ns: t,
                ordinal: 0,
            })
        };
        // Take 1: press, hold past 300 ms, release → Closing.
        coord.handle(key(Edge::TalkDown, 0));
        coord.tick(400_000_000);
        coord.handle(key(Edge::TalkUp, 500_000_000));
        // gesture_active stays true while the released take is awaiting transcript.
        assert!(
            flags
                .lock()
                .unwrap()
                .last()
                .is_some_and(|f| f.gesture_active),
            "Esc must remain active during Closing"
        );
        // Esc cancels the released take; a late transcript must not deliver.
        coord.handle(key(Edge::Esc, 550_000_000));
        coord.handle(Event::Transcript {
            gesture: GestureId(1),
            result: Ok(harness::transcript("cancelled text")),
        });
        assert!(deliveries.lock().unwrap().is_empty());

        // Now release two takes back-to-back and deliver Transcript(g3) before Transcript(g2).
        coord.handle(key(Edge::TalkDown, 1_000_000_000));
        coord.tick(1_400_000_000);
        coord.handle(key(Edge::TalkUp, 1_500_000_000));
        coord.handle(key(Edge::TalkDown, 1_600_000_000));
        coord.tick(2_000_000_000);
        coord.handle(key(Edge::TalkUp, 2_100_000_000));
        coord.handle(Event::Transcript {
            gesture: GestureId(3),
            result: Ok(harness::transcript("second")),
        });
        assert!(
            deliveries.lock().unwrap().is_empty(),
            "gesture 3 must wait for gesture 2"
        );
        coord.handle(Event::Transcript {
            gesture: GestureId(2),
            result: Ok(harness::transcript("first")),
        });
        let got: Vec<GestureId> = deliveries.lock().unwrap().iter().map(|d| d.0).collect();
        assert_eq!(got, vec![GestureId(2), GestureId(3)]);
    }

    // review 2026-11-28 B9: Event::Observed updates the HUD immediately before Event::Delivered,
    // and Event::Delivered does not show a duplicate outcome line.
    #[test]
    fn observed_event_updates_hud_before_delivered() {
        let (mut coord, phases, _, _) = harness::test_coord(true);
        let key = |e, t| {
            Event::Edge(KeyEdge {
                edge: e,
                source: EdgeSource::Harness,
                host_ns: t,
                ordinal: 0,
            })
        };
        coord.handle(key(Edge::TalkDown, 0));
        coord.tick(400_000_000);
        coord.handle(key(Edge::TalkUp, 500_000_000));
        coord.handle(Event::Transcript {
            gesture: GestureId(1),
            result: Ok(harness::transcript("hello")),
        });
        // Observed fires synchronously from RecordingSink::deliver_with_notice; drain it.
        while let Ok(ev) = coord.rx.try_recv() {
            coord.handle(ev);
        }
        let outcome_count = phases
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p)| {
                matches!(
                    p,
                    HudPhase::Outcome {
                        kind: HudOutcome::Sent,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(
            outcome_count, 1,
            "HUD must show Sent immediately on Observed"
        );
        // Now Delivered arrives 500 ms later after clipboard restore: no second Outcome emit.
        coord.handle(Event::Delivered {
            gesture: GestureId(1),
            delivered: Delivered {
                outcome: Outcome::Unconfirmed,
                receipt: None,
                facts: serde_json::Value::Null,
            },
        });
        let outcome_count_after = phases
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, p)| {
                matches!(
                    p,
                    HudPhase::Outcome {
                        kind: HudOutcome::Sent,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(outcome_count_after, 1);
    }

    // review 2026-11-28 B11: ⌃⌥Z recovered transcripts run through Cleaner before inserting
    // into the floating editor.
    #[test]
    fn cancel_recovered_runs_cleanup_before_inserting() {
        let (mut coord, _, _, _) = harness::test_coord(false);
        let ed = Arc::new(harness::FakeEditor::default());
        coord.set_editor(ed.clone());
        coord.handle(Event::CancelRecovered {
            take: TakeId::new(),
            cleanup: None,
            vocab: Arc::new(Vocabulary::empty()),
            result: Ok(harness::transcript("um hello world")),
        });
        let inserted = ed.inserted.lock().unwrap();
        assert_eq!(inserted.len(), 1);
        assert_eq!(inserted[0].text, "Hello world");
    }

    // review 2026-11-28 B14: `take finished` info logs must record counts, never the
    // dictated text itself.
    #[test]
    fn take_finished_log_never_records_dictated_text() {
        use std::io::Write;
        #[derive(Clone)]
        struct BufWriter(Arc<Mutex<Vec<u8>>>);
        impl Write for BufWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        // Keep `tracing`'s global callsite cache at `Sometimes` so parallel tests without a
        // subscriber cannot race `with_default` into caching `Interest::never()`.
        struct AlwaysCheck;
        impl tracing::Subscriber for AlwaysCheck {
            fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
                false
            }
            fn register_callsite(
                &self,
                _: &'static tracing::Metadata<'static>,
            ) -> tracing::subscriber::Interest {
                tracing::subscriber::Interest::sometimes()
            }
            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn event(&self, _: &tracing::Event<'_>) {}
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
        }
        let _ = tracing::subscriber::set_global_default(AlwaysCheck);
        let buf = Arc::new(Mutex::new(Vec::new()));
        let w = BufWriter(buf.clone());
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || w.clone())
            .finish();
        let secret = "super-secret-dictation-token-94821";
        tracing::subscriber::with_default(sub, || {
            tracing::callsite::rebuild_interest_cache();
            let (mut coord, _, _, _) = harness::test_coord(false);
            let key = |e, t| {
                Event::Edge(KeyEdge {
                    edge: e,
                    source: EdgeSource::Harness,
                    host_ns: t,
                    ordinal: 0,
                })
            };
            coord.handle(key(Edge::TalkDown, 0));
            coord.tick(400_000_000);
            coord.handle(key(Edge::TalkUp, 500_000_000));
            coord.handle(Event::Transcript {
                gesture: GestureId(1),
                result: Ok(harness::transcript(secret)),
            });
            while let Ok(ev) = coord.rx.try_recv() {
                coord.handle(ev);
            }
        });
        let logged = String::from_utf8_lossy(&buf.lock().unwrap()).into_owned();
        assert!(
            logged.contains("take finished"),
            "expected take finished log line, got: {logged:?}"
        );
        assert!(
            !logged.contains(secret),
            "dictated text leaked into info log: {logged}"
        );
    }

    // review 2026-11-28 B15: a daily model switch via SettingsHook updates self.model
    // synchronously before the next press, and each Take freezes its model at Arm.
    #[test]
    fn model_switch_attributes_takes_synchronously_and_freezes_per_take() {
        let (mut coord, _, _, _) = harness::test_coord(false);
        let m1 = harness::model("model-a", 1);
        let m2 = harness::model("model-b", 2);
        coord.model = Some(m1.clone());
        let m2_hook = m2.clone();
        coord.set_settings_hook(Box::new(move |_| {
            Some((m2_hook.clone(), serde_json::json!({})))
        }));
        coord.set_settings(
            SettingsRevision::new(2).unwrap(),
            Arc::new(SettingsV1::default()),
        );
        // Immediately updated synchronously (no async Event::DailyModel race).
        assert_eq!(coord.model.as_ref(), Some(&m2));
        // Arm a take: its model is frozen to m2 even if self.model later changes.
        coord.handle(Event::Edge(KeyEdge {
            edge: Edge::TalkDown,
            source: EdgeSource::Harness,
            host_ns: 0,
            ordinal: 0,
        }));
        coord.model = Some(m1);
        assert_eq!(
            coord
                .takes
                .get(&GestureId(1))
                .and_then(|t| t.model.as_ref()),
            Some(&m2)
        );
    }

    // review 2026-11-28 B21: CaptureFailed during Arming shows HudOutcome::Error and must
    // not be immediately hidden by the subsequent Invalidated → Abandon transition.
    #[test]
    fn capture_failed_notice_survives_abandon() {
        let (mut coord, phases, _, _) = harness::test_coord(false);
        coord.handle(Event::Edge(KeyEdge {
            edge: Edge::TalkDown,
            source: EdgeSource::Harness,
            host_ns: 0,
            ordinal: 0,
        }));
        coord.handle(Event::CaptureFailed {
            gesture: Some(GestureId(1)),
            error: "mic disconnected".into(),
        });
        let last = phases.lock().unwrap().last().copied();
        assert!(
            matches!(
                last,
                Some((
                    1,
                    HudPhase::Outcome {
                        kind: HudOutcome::Error,
                        ..
                    }
                ))
            ),
            "expected Error notice to stay visible, got {last:?}"
        );
        // Subsequent key-up clears WaitUp and next press arms cleanly.
        coord.handle(Event::Edge(KeyEdge {
            edge: Edge::TalkUp,
            source: EdgeSource::Harness,
            host_ns: 100_000_000,
            ordinal: 1,
        }));
        coord.handle(Event::Edge(KeyEdge {
            edge: Edge::TalkDown,
            source: EdgeSource::Harness,
            host_ns: 200_000_000,
            ordinal: 2,
        }));
        assert_eq!(coord.reducer.active(), Some(GestureId(2)));
    }
}
