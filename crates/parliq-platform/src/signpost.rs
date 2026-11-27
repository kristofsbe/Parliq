//! Latency signposts (10 §2.4): the portable names and emit calls; the platform crate
//! supplies the sink (`parliq_macos::signpost` → `os_signpost` under the profile's agent
//! subsystem, category `pipeline`).
//!
//! Every mark carries `t_ns`, the host time it stands for, in the key-event and audio
//! clock domain (Mach ns on macOS), plus one signed value. `xtask perf` computes every
//! interval from these payloads, never from when the mark happened to be emitted, so an
//! interval that starts at the physical key-down can begin a moment later on the
//! coordinator thread without skewing the numbers. Ids are the gesture generation
//! (`GestureId.0`), so the HUD, ingress and coordinator agree without sharing state.
//!
//! Until a sink is installed every call is one atomic load and a return. Sinks must not
//! block, allocate or lock: callers include the ingress thread and main.

use std::cell::Cell;
use std::sync::OnceLock;

/// What a mark does on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Begin = 0,
    End = 1,
    Event = 2,
}

/// Every signpost name. Intervals are 10 §2.4's table; events are the single stamps it
/// asks for (final ASR, native post, target observation) plus the gesture edges. The
/// discriminant is the index the native shim switches on, so append only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Name {
    // Intervals (begin/end).
    /// Key-down → delivery receipt recorded.
    TakeTotal = 0,
    /// Key-down → first HUD present of the gesture (`arming` or `listening`).
    HudFirstFrame = 1,
    /// Key-down → first valid sample covered by the ring; value = `sample_ready_us`.
    CaptureSampleReady = 2,
    /// Key-down → the HUD presents the first `listening` frame (`ready_cue_us`).
    CaptureReadyCue = 3,
    /// `I0`: key-up → `ReleaseFence` ready.
    TakeFenceWait = 4,
    EngineLoad = 5,
    EngineMel = 6,
    EngineAneChunk = 7,
    EngineAneTerminal = 8,
    EngineDecode = 9,
    EngineVocabRescore = 10,
    CleanPipeline = 11,
    /// Focus recheck + pasteboard stage → `CGEventPost` ⌘V complete.
    DeliverPaste = 12,
    /// `I3`: ⌘V posted → exact text observed (stamped by the observer, e.g. `xtask perf`).
    DeliverTargetObserved = 13,
    TakeSpoolSealAck = 14,
    // Events.
    /// The press, at its key-event host time.
    KeyDown = 15,
    /// The release, at its key-event host time.
    KeyUp = 16,
    /// Ingress cut the take at the fence.
    FenceReady = 17,
    /// The coordinator asked the engine for the final transcript.
    EngineFinalize = 18,
    /// The final transcript reached the coordinator; value = word count.
    Transcript = 19,
    /// The paste keystroke was posted to the target.
    DeliveryPost = 20,
    /// Exact text observed in the target.
    TextObserved = 21,
    // Disk work (intervals under [`DISK_ID`]), so `xtask perf` can prove none of it starts
    // between key-up and the paste (M1 exit: no disk wait on the paste path).
    /// One SQLite writer transaction (or WAL checkpoint), begin → commit.
    StoreCommit = 22,
    /// A spool checkpoint's `sync_data` calls.
    SpoolSync = 23,
    /// A spool seal: final syncs, digest and the seal sidecar.
    SpoolSeal = 24,
}

/// The signpost id disk intervals use. They belong to no gesture; gesture ids are small
/// counters, so this never collides.
pub const DISK_ID: u64 = 0xD15C_0000_0000;

impl Name {
    pub const ALL: [Name; 25] = [
        Name::TakeTotal,
        Name::HudFirstFrame,
        Name::CaptureSampleReady,
        Name::CaptureReadyCue,
        Name::TakeFenceWait,
        Name::EngineLoad,
        Name::EngineMel,
        Name::EngineAneChunk,
        Name::EngineAneTerminal,
        Name::EngineDecode,
        Name::EngineVocabRescore,
        Name::CleanPipeline,
        Name::DeliverPaste,
        Name::DeliverTargetObserved,
        Name::TakeSpoolSealAck,
        Name::KeyDown,
        Name::KeyUp,
        Name::FenceReady,
        Name::EngineFinalize,
        Name::Transcript,
        Name::DeliveryPost,
        Name::TextObserved,
        Name::StoreCommit,
        Name::SpoolSync,
        Name::SpoolSeal,
    ];

    /// The name as it appears in Instruments and `log show --signpost`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Name::TakeTotal => "take.total",
            Name::HudFirstFrame => "hud.first_frame",
            Name::CaptureSampleReady => "capture.sample_ready",
            Name::CaptureReadyCue => "capture.ready_cue",
            Name::TakeFenceWait => "take.fence_wait",
            Name::EngineLoad => "engine.load",
            Name::EngineMel => "engine.mel",
            Name::EngineAneChunk => "engine.ane_chunk",
            Name::EngineAneTerminal => "engine.ane_terminal",
            Name::EngineDecode => "engine.decode",
            Name::EngineVocabRescore => "engine.vocab_rescore",
            Name::CleanPipeline => "clean.pipeline",
            Name::DeliverPaste => "deliver.paste",
            Name::DeliverTargetObserved => "deliver.target_observed",
            Name::TakeSpoolSealAck => "take.spool_seal_ack",
            Name::KeyDown => "take.key_down",
            Name::KeyUp => "take.key_up",
            Name::FenceReady => "take.fence_ready",
            Name::EngineFinalize => "engine.finalize",
            Name::Transcript => "take.transcript",
            Name::DeliveryPost => "deliver.post",
            Name::TextObserved => "deliver.observed",
            Name::StoreCommit => "disk.store_commit",
            Name::SpoolSync => "disk.spool_sync",
            Name::SpoolSeal => "disk.spool_seal",
        }
    }
}

/// Where marks go. **Thread:** any; must not block, allocate or lock.
pub trait Signposter: Send + Sync + 'static {
    /// The sink's clock, in the key-event and audio host-time domain.
    fn now_ns(&self) -> u64;
    /// `id` is never 0 (the native "null" id); `t_ns` is already resolved.
    fn emit(&self, kind: Kind, name: Name, id: u64, t_ns: u64, value: i64);
}

static SINK: OnceLock<Box<dyn Signposter>> = OnceLock::new();

/// Installs the process-wide sink once, at the composition root. Returns false if one was
/// already installed.
pub fn install(sink: Box<dyn Signposter>) -> bool {
    SINK.set(sink).is_ok()
}

/// The core call. `t_ns = None` stamps the sink's clock now.
#[inline]
pub fn mark(kind: Kind, name: Name, id: u64, t_ns: Option<u64>, value: i64) {
    if let Some(s) = SINK.get() {
        let t = t_ns.unwrap_or_else(|| s.now_ns());
        s.emit(kind, name, id.max(1), t, value);
    }
}

#[inline]
pub fn begin(name: Name, id: u64) {
    mark(Kind::Begin, name, id, None, 0);
}

#[inline]
pub fn end(name: Name, id: u64) {
    mark(Kind::End, name, id, None, 0);
}

#[inline]
pub fn event(name: Name, id: u64) {
    mark(Kind::Event, name, id, None, 0);
}

/// Begins an interval at a known host time (e.g. the key-event timestamp).
#[inline]
pub fn begin_at(name: Name, id: u64, t_ns: u64) {
    mark(Kind::Begin, name, id, Some(t_ns), 0);
}

#[inline]
pub fn end_at(name: Name, id: u64, t_ns: u64, value: i64) {
    mark(Kind::End, name, id, Some(t_ns), value);
}

#[inline]
pub fn event_at(name: Name, id: u64, t_ns: u64, value: i64) {
    mark(Kind::Event, name, id, Some(t_ns), value);
}

thread_local! {
    /// The gesture id the calling thread is working for, for stages that don't know it
    /// (the engine backend's `engine.*` spans). 0 = none.
    static TRACE: Cell<u64> = const { Cell::new(0) };
}

/// Sets the gesture id this thread's [`SignpostSpan::traced`] spans carry (0 = none). The
/// engine thread sets it around each command of a traced take.
#[inline]
pub fn set_thread_trace(id: u64) {
    TRACE.with(|t| t.set(id));
}

/// The id set by [`set_thread_trace`] on this thread.
#[inline]
pub fn thread_trace() -> u64 {
    TRACE.with(Cell::get)
}

/// RAII interval for stages that begin and end on one thread (`engine.decode`,
/// `clean.pipeline`, `deliver.paste`): begins now, ends on drop.
#[must_use = "the interval ends when the guard drops"]
pub struct SignpostSpan {
    name: Name,
    id: u64,
    live: bool,
}

impl SignpostSpan {
    pub fn begin(name: Name, id: u64) -> Self {
        begin(name, id);
        Self {
            name,
            id,
            live: true,
        }
    }

    /// Begins `name` under this thread's trace id ([`set_thread_trace`]); a thread with no
    /// trace (prewarm, Labs, recovery) emits nothing.
    pub fn traced(name: Name) -> Self {
        let id = thread_trace();
        let live = id != 0;
        if live {
            begin(name, id);
        }
        Self { name, id, live }
    }
}

impl Drop for SignpostSpan {
    fn drop(&mut self) {
        if self.live {
            end(self.name, self.id);
        }
    }
}
