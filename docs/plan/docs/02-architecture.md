# 02 · Architecture

Parliq is an Apple Silicon macOS accessory app in v1, structured so Windows (M7) and Linux (M8) ports add platform crates instead of rewriting the pipeline. The agent owns live dictation, the input and audio devices, TCC requests, History mutations and insertion. Studio is launched on demand and exits on close. The default recognition engine runs Core ML in the agent. A separately signed, separately linked executable runs Labs and optional backends. Every native call goes through `parliq-platform` traits ([Portability](#portability-rule)). [Platform and build](08-platform-build.md) · [Models and runtime](04-models-runtime.md)

## Process and thread ownership

| Owner | Responsibilities and lifetime |
| --- | --- |
| Agent main (Rune/winit loop) | Runs a **windowless Rune app**, as Hex does. It owns `NSApplication` on macOS. The HUD and editor overlay specs are registered with `App::overlay` before `try_run`: the HUD prewarmed, and the editor with `prewarm: false`, `release_gpu_when_hidden()` and `KeyPolicy::OnDemand`. State reaches them only as owned messages through their overlay handles. Hosts the objc2 main-thread work scheduled onto that loop: `NSStatusItem` and its retained targets, workspace notifications, Carbon TIS, pasteboard restoration and native posting. Never runs AX calls, and never does a blocking pasteboard read without a deadline. Presents nothing while the HUD is hidden. Reports the presented time of the first `listening` frame (`ready_cue_us`). |
| Agent input tap | Dedicated `CFRunLoop` thread, user-interactive QoS. Owns tap/source, per-side physical key state, reducer and generation-stamped control. The callback copies the original event timestamp and needed scalar fields, performs constant-time bookkeeping and offers intents to bounded mailboxes. |
| HAL callback | Renders into preallocated buffers and publishes timestamped raw Ring blocks under HAL scheduling. |
| Audio ingress | Owns the `MicDriver` lifecycle (AUHAL on macOS, WASAPI/PipeWire in the ports), which writes into a preallocated raw-block sink handed over at `open`. Also owns the warm-window state, epoch clocks, resampling, the causal speech gate and exact fence. Marks readable loss explicitly. Emits a generation-tagged `AudioNotice::Ready { sample_ready_us }` at the first trustworthy sample, plus the coverage and onset report. User-initiated capture work. |
| Spool writer | Appends canonical PCM and journals, checkpoints during speech and publishes an asynchronous seal. User-initiated for live writes, utility for maintenance. |
| Engine owner | Keeps the selected model and model-specific frontend, one mutable live session and one executing backend call. Native inference objects (for example `Retained<MLModel>`) are confined to this thread. Every other thread holds only the `Send` command handle `EngineHandle`. `SpeechEngine` is not required to be `Send + Sync`. Interactive QoS for dictation. [Engine contracts](04-models-runtime.md) |
| Release clock boost | `parliq_engine::ClockBoost`: parked at the engine's QoS; spins from key-up until every released take has handed its text to delivery (cap 400 ms), so the P-cluster is clocked up for the terminal chunk. Started and stopped by the coordinator with two atomics and an unpark. [ADR-097](15-decisions.md) |
| Coordinator | Reduces Take and output states, freezes configuration, owns admission, ordered output, cleanup and replay policy. Rechecks generation on asynchronous completions. |
| AX worker | Every AX call, never main: serialized bounded preparation and observation. Posts generation-stamped focus results. |
| Clipboard snapshot worker | Reads the original clipboard during speech, off the UI-critical turn, with a hard per-read deadline. The read is repeated whenever `changeCount` moves while the take is live, and once more, bounded, at release (ADR-092). A read that misses it is abandoned by generation, and a stuck thread is detached and replaced, never joined. If no safe snapshot exists when the take is ready, the outcome is Draft. Staging, posting and restore stay on main ([06](06-delivery.md#clipboard-transaction)). |
| Store and IPC | One agent SQLite writer, private read pool and bounded per-client transport. The agent publishes committed invalidations. [Data and IPC](02b-data-ipc.md) |
| `parliq-studio` | Rune window, onboarding, playback and views. Uses typed agent IPC. Exits on close. An accepted bench remains agent-owned. |
| `parliq-worker` | Labs and optional inference. Launched with inherited private pipes. Background QoS for normal Labs runs. Owns temporary backend state and zero agent TCC or store-write responsibilities. [Worker protocol](02b-data-ipc.md#worker-protocol) |

### D3 surface decisions (R2)

Rune draws every Parliq surface: Studio, the HUD and the floating editor. There is no Swift. The old AppKit HUD and editor were Rust via objc2 and didn't port, so R2 replaced them ([R2 brief](../_brief/02-revision-r2.md), ADR-026 in [15](15-decisions.md)).

- **Studio.** Separate on-demand Rune process that quits on close, so window memory returns to the system. The M1 Pro spike measured 233 ms median WindowServer ordering, 36.5 MiB and <0.01% CPU at 30 s, plus a 612 ms first trial and a 24 MiB binary with default features. GPUI is the fallback for every Rune surface. [UI spike](../_reviews/S-ui-spike.md) · [Build and signing](08-platform-build.md)
- **HUD.** A prewarmed Rune overlay in the agent: non-activating, click-through except its toggle chips. The fixture measured an 18.6 ms reveal, 14.8 MiB hidden, 18.5 MiB and 5.7% CPU while presenting continuously at 30 Hz. The agent presents only when the meter changes, at ≤ 20 Hz, targeting ≤ 2% CPU `[unverified, S-UI2]`. If Rune misses ≤ 3% CPU or a ≤ 24 ms reveal on macOS, an AppKit/CALayer HUD goes behind the same `HudSurface` trait. Windows and Linux always use Rune. **S-UI2 tripped it on the M1 Pro (6.6% metering CPU), so the macOS HUD is the Core Animation panel (ADR-040);** Windows and Linux keep the Rune overlay. The HUD logic (copy, timers, meter ticker) is shared in `parliq_platform::hud`; only drawing differs.
- **Floating editor.** A Rune overlay in the agent with `rune-kit` `TextArea`. Its spec is registered before `try_run` with `prewarm: false`, `release_gpu_when_hidden()` and `KeyPolicy::OnDemand`, so no GPU resources exist until first use. It becomes key on intent. IME and VoiceOver get a manual check.
- **Menu bar.** `NSStatusItem` through objc2 in `parliq-macos`, because Rune's `Tray` doesn't support macOS yet. The ports use Rune `Tray`.
- **Shared code.** `parliq-ui` holds tokens, widgets and Piq sprites for both the agent and Studio.

## Core types

These types live in `parliq-core`. Range endpoints are exclusive. `SampleIndex` is absolute within the canonical 16 kHz Take or Recording track. Instance/gesture revisions are scoped counters, independent of persistent IDs. IDs below are newtypes with validation at deserialization. Opaque persistent IDs use canonical 26-character ULIDs, except `ModelId` (validated registry slug, paired with a content digest), vocabulary IDs (positive u32), settings revisions (positive monotonic SQLite integers), and corpus keys (validated named slugs). Hashes are lowercase hex in JSON, with their SQLite encodings defined in 02b.

```rust
use std::ops::Range;
use smallvec::SmallVec;

pub struct SampleIndex(pub u64);
pub struct Sha256(pub [u8; 32]);

// Ulid denotes ulid::Ulid with canonical string serialization.
pub struct TakeId(pub Ulid);
pub struct DumpId(pub Ulid);
pub struct AudioArtifactId(pub Ulid);
pub struct TranscriptVersionId(pub Ulid);
pub struct DraftId(pub Ulid);
pub struct DeliveryAttemptId(pub Ulid);
pub struct SuggestionId(pub Ulid);
pub struct BenchCorpusId(pub String); // validated built-in or custom corpus key
pub struct BenchRunId(pub Ulid);
pub struct BenchAttemptId(pub Ulid);
pub struct JobId(pub Ulid);
pub struct RequestId(pub Ulid);
pub struct LeaseId(pub Ulid);
pub struct InstanceId(pub Ulid);
pub struct ModelId(pub String);
pub struct SettingsRevision(pub u64);
pub struct GestureId(pub u64);

pub enum TrackId { Mic, System, File(u16) }

pub struct AudioFrame<'a> {
    pub start: SampleIndex,
    pub samples: &'a [f32],
}

pub struct Alternate {
    pub text: String,
    pub log_prob: f32,
}

bitflags::bitflags! {
    pub struct WordFlags: u32 {
        const DURATION_ANOMALY = 1 << 0;
        const FRAME_DERIVED = 1 << 1;
    }
}

pub struct WordToken {
    pub text: String,
    pub byte_range: Option<Range<u32>>,
    pub samples: Option<Range<SampleIndex>>,
    pub confidence: Option<f32>,
    pub alternates: SmallVec<[Alternate; 2]>,
    pub flags: WordFlags,
    pub speaker: Option<u16>,
}

pub enum FallbackReason {
    FenceOvershoot, MissingTerminalOutput, StreamingMismatch, InvalidAlignment,
    InsufficientOnset, BackendRecovery,
}

pub struct InferenceStats {
    pub load_us: Option<u64>,
    pub frontend_us: Option<u64>,
    pub encode_us: Option<u64>,
    pub decode_us: Option<u64>,
    pub rescore_us: Option<u64>,
    pub replay_us: Option<u64>,
    pub encoder_frames: Option<u64>,
}

// Declared once here; 03 uses it and doesn't redeclare it.
pub enum CaptureStart { Warm, Cold }

pub enum StartCoverage { Full, Partial { cause: CoverageCause } }
pub enum CoverageCause { Cold, RingGap, StaleEpoch, DelayedArm, Unknown } // Unknown: recovery found no evidence
// Declared here (R2c) so core never depends on audio; 03 defines when each fires.
pub enum OnsetEvidence { EarlyGate, EarlyFirstWord }
// RawBlockSink / RawBlockSinkHandle are declared in parliq-platform (see the crate table);
// 05 owns FirstWordTiming; 04 owns EngineCmd.

// All times are signed i64 µs from the physical press, one width everywhere.
pub struct OnsetReport {
    pub start: CaptureStart,
    pub coverage: StartCoverage,      // Partial: cold start, warm ring gap, stale epoch or delayed Arm
    pub start_uncovered_us: i64,      // press → first trustworthy sample; 0 when pre-roll covers the press
    pub sample_ready_us: i64,         // ingress saw the first trustworthy sample (generation-tagged)
    pub ready_cue_us: Option<i64>,    // renderer presented the first `listening` frame; None if never shown
    pub clip_suspected: Option<OnsetEvidence>, // acoustic evidence per 03's onset detector (cold only)
}

pub struct Transcript {
    pub text: String,
    pub words: Vec<WordToken>,
    pub language: Option<String>,
    pub audio_end: SampleIndex,
    pub fallback_reason: Option<FallbackReason>,
    pub stats: InferenceStats,
}
```

`byte_range` indexes UTF-8 byte boundaries in exact raw `Transcript.text`. S0 maps it through its offset map, using forward string search only when a backend provides no usable range. Sample ranges lie within `[0, audio_end)`. Frame-derived intervals carry `FRAME_DERIVED` and S1 uses only sufficiently precise timing. Missing timing, confidence, metrics and language remain absent. Confidence must be finite, adapter-qualified and within [0, 1]. Alternate log probabilities must be finite and use the adapter's recorded score domain. V1 emits `speaker = None`. V2 diarization stores independent versioned assignments. 03 specifies the core `ReleaseFence` type and policy. 06 specifies `DeliveryOutcome`, `DeliveryPlan` and `parliq_core::CaretContext`. 03 owns the coverage test and the onset detector that fill `OnsetReport`. Ingress fills `sample_ready_us`, and the coordinator fills `ready_cue_us` from the renderer's presented-frame report. 02b stores all of it on `takes`. Budgets and gates in 10 use `ready_cue_us`.

Cleanup owns these `parliq-core::text` types: `Patch`, `HeldBack`, `HeldBy`, `CleanRecord`, `CleanPath`, `GuardReport`, `Suggestion`, `Stage`, `PatchClass`, `Authority`, `RuleId(Cow<'static, str>)`, `Reason`, `Evidence`, `GuardId`, `ProtectedKind`, `TermId(u32)`, `UserRuleId(u32)` and `PatchId(u16)`. `parliq-clean` exposes the borrowed `CleanResult` and converts it to the owned `CleanRecord` for persistence. [Audio](03-audio.md) · [Delivery](06-delivery.md) · [Cleanup](07-cleanup-guards.md) · [V2 extensions](11-v2-extensions.md)

## Take lifecycle and ownership

```text
Physical press ─┬→ freeze settings + prepare target/clipboard + reserve output slot + HUD arming
                ├→ audio ingress → first trustworthy sample → AudioNotice::Ready{sample_ready_us}
                │               → coordinator → HUD listening → presented frame → ready_cue_us
                │               → canonical PCM → asynchronous checkpoints
                └→ load selected model → EngineSession → incremental recognition
Physical release → exclusive ReleaseFence → ASR final → CleanResult → plan validation
                                                                      ↓
                   async spool seal → History    dispatch or draft → evidence/receipt
```

Capture and output are independent state axes. Inference can finish against the canonical in-memory/readable extent before the writer's durable seal acknowledgment. One press allocates one Take and one ordered slot, with a provisional phase for hold/latch recognition.

```rust
pub enum TakeState {
    Arming, Capturing, Closing, FenceReady(ReleaseFence), Sealed(SealedAudio),
    Partial(Interruption), Cancelled, Discarded,
}
pub enum OutputState {
    Waiting, Finalizing, Ready(TranscriptVersionId),
    Dispatching(DeliveryAttemptId), Settled(DeliveryOutcome),
    Deferred(DeferReason), Empty,
}
pub enum CoordinatorMsg {
    Input(InputIntent),          // 06, physical ordinal and gesture
    Audio(AudioNotice),         // 03, gesture and Take ID
    Engine { work: WorkToken, result: EngineCompletion },
    Prep { gesture: GestureId, result: PrepResult },
    Delivery { gesture: GestureId, receipt: DeliveryReceipt },
    Store(StoreAck),            // stable IDs and revision
    Pressure(PressureLevel),
    SessionInterrupted(Interruption),
    Deadline { take: TakeId, output_seq: u64 },
}
pub enum CoordinatorCmd {
    Audio(AudioControl),        // 03
    Engine(EngineJob),         // 04
    Prepare(PrepareDelivery),
    Dispatch(DispatchDelivery),
    Store(StoreTxn),            // 02b
    Publish(StatusDelta),
    Worker(WorkerCmd),          // 02b
}
```

`WorkToken` carries Take ID, gesture, output sequence and engine attempt ordinal. `EngineCompletion` is a preview, final Transcript or typed error. `PrepResult` returns a plan generation and bounded context or the reason it is unavailable. `DispatchDelivery` identifies the validated plan and exact payload revision. Owners retain native objects. Asynchronous replies update their addressed Take; only matching active generations drive HUD and auto-delivery.

| Boundary | Work on the normal path |
| --- | --- |
| Physical key-down | Assign an input ordinal and a Take, freeze the current settings, rules and exact model, start audio and load independently, request bench pause, show the HUD in its arming state and prepare the target and clipboard during speech. |
| First trustworthy sample | Ingress emits generation-tagged `AudioNotice::Ready { sample_ready_us }` with the coverage and onset report. Inside the warm window, with the press covered by pre-roll, this happens on the HUD's first frame. On a cold start it follows the driver's first valid sample. The coordinator flips the HUD to listening only for the active generation. The renderer reports the presented time, stored as `ready_cue_us`. Any partial coverage is recorded and marked (`◆ cold start`). Onset evidence sets `clip_suspected` (`◆ start may be cut`). Nothing is padded into the transcript. [Onset policy](03-audio.md) |
| Arming → accepted | Accept a physical hold or latch per the input reducer. Start acquisition at press and preserve permitted same-epoch pre-roll. Abandoned short presses discard provisional audio. If `listening` was already shown, the HUD says `too short · discarded`, so the discard is visible. The first-word promise covers accepted gestures only. An abandoned press never starts the warm window, and it cancels any model warm-up it began. The writer records acceptance asynchronously. |
| Speech and key-up | Continue the frozen engine path with or without visible realtime text. Audio ingress uses the original physical timestamp and emits the exact compensated fence. Engine cadence policy comes from 04/05 and is independent of RT. [Fence](03-audio.md#clocks-release-and-resampling) · [Streaming](05-streaming.md) |
| Fence ready | Submit one finalization. If the live stream missed or overshot the fence, the scheduler may submit one replay from exactly the fenced canonical extent with the frozen inputs. Drop late replies by work token. Record the logical extent for recovery. After the native post or decision to close without posting, enqueue the durable spool seal and History updates off the latency path. |
| Text ready | Clean immutable raw text with the current plan context. Main validates the plan and grant at its final pre-post boundary. Focus drift saves a draft. A stale but still eligible opaque target can use context-independent cleanup within the delivery rules. |
| Dispatch | Main atomically consumes one process-local generation/attempt slot before staging/dispatching. It knows if either post call might have started. After the post or a settled no-post decision, the store and spool progress asynchronously. An in-memory slot blocks duplicate delivery and orders overlapping attempts in this process. |
| Completion | Publish evidence-aware feedback, save exact resulting revisions and outcomes and release the daily lease. Keep dispatch, observation and restoration timestamps independent. Studio sees committed revisions through the store's invalidations. |

Audio is checkpointed while the user speaks. There is no paste-path wait for SQLite, a file flush or `SpoolSealed`. The one-shot slot is intentionally volatile because restart grants no automatic dispatch eligibility. After crash, a saved unfinished intent or an accepted Take with no evidence of a definite pre-post disposition has a possible-post recovery state. Preserve available audio/text for review, label incomplete evidence honestly and require an explicit action for a new post. Accepted audio can survive with no reconstructible posted bytes or receipt. A known no-post capture can recover to a draft. [Data and recovery](02b-data-ipc.md#recovery-and-retention) · [Outcome rules](06-delivery.md#verification-and-outcome)

A second press immediately caps the old tail and starts the next capture. A single invocation may still occupy the engine. The new capture continues into the Spool, and the scheduler fails or defers jobs whose automatic slot expired. The coordinator starts an ordered-output deadline from logical fence readiness, independent of seal. When the deadline expires, close eligibility synchronously with the dispatch owner, resolve the ordered slot and save late text as a draft if no post started. Cancellation of an in-flight native prediction is cooperative at call boundaries. A confirmed post retains its lease until clipboard ownership is released.

Bound all producer queues. Reserve the active gesture's release/cancel slots and pass physical ordinals with take generation. If the tap cannot publish a down, invalidate speculative admission and signal overload. If ordered state is unreliable, interrupt the gesture and require a fresh press. Meter and preview coalesce. A busy engine/output queue can defer a Take. Exhausted recoverable audio capacity surfaces an explicit partial or rejected admission. Audio and the tap never wait for disk, the UI loop or native inference.

### Worked trace · six seconds into Ghostty

Illustrative timestamps relative to physical key-up. During the six-second hold, the dedicated tap recorded the edge, ingress supplied canonical PCM, the writer checkpointed it and the engine ran incrementally. Main prepared Ghostty's target, Command-V and clipboard baseline. At +4 ms ingress emits the quiet fence, at +34 ms the engine returns final text, and at +35 ms cleanup and coordinator resolve the current plan. At +43 ms main posts. An instrumented fixture sees the bytes at +53 ms. The writer independently seals and commits History, and the AX worker and main classify and restore according to 06. A normal Ghostty run can have opaque target evidence and remain Unconfirmed even with identical dispatch timing.

## Storage, settings and recovery

The agent enforces the schema, immutable settings and text revisions, artifact leases and revision-stamped purge rules in [Data and IPC](02b-data-ipc.md). Capture/replay use the same private indexed PCM format. Studio reads and mutates through the agent. The worker gets narrowly scoped immutable inputs and returns results keyed to its work lease. [Spool](03-audio.md#spool-layout-and-durability) · [Platform paths](08-platform-build.md)

## IPC

Studio uses the agent's authenticated owner-only Unix socket. Workers use only inherited pipes. Both share bounded, versioned frame encoding. [Studio request/response/event schema](02b-data-ipc.md#studio-ipc) · [Worker protocol](02b-data-ipc.md#worker-protocol)

## Residency and failure policy

`Unloaded → Loading → Warm → Active → Parked`. Unloaded has no usable selected artifact. Parked has selected/verified metadata with no loaded application model handle. Warm retains model handles. Active leases mutable session scratch. Drop scratch at daily lease release and start the configured dwell from that release. The initial 3 min default preserves warm reuse between short prompt bursts and bounds unattended Warm time. S5 may move it based on measured short-take reload latency versus time spent Warm. On Warn park idle models and park active models at lease release. On Critical stop Labs first, free caches and defer daily work if the active model cannot proceed safely. Normal permits future loads. A separate daily worker is an S5 fallback, with its own lease and PID, distinct from Labs. Bench admission resumes after the dictation lease releases and the configured idle quiet period passes with no newer press pending. [Settings](02b-data-ipc.md#settings-and-precedence) · [Platform](08-platform-build.md) · [S5](12-spikes.md)

| Failure | Recovery |
| --- | --- |
| Tap loss, sleep, lock, route loss or render error | Interrupt the gesture, close at the last trustworthy sample and keep a partial for review. Require a reconciled physical key-up and healthy readiness before rearming. |
| Model load, backend failure or streaming mismatch | Retry once from the exact indexed range when the adapter supports it and the scheduler admits it. Preserve audio and pending/review after expiry or unsupported load. |
| Disk/clock/capacity failure | Mark gaps and the verified prefix explicitly. Keep available text and describe what remained in RAM when persistence failed. |
| Clipboard, target or observation fault | Follow [Delivery](06-delivery.md#verification-and-outcome). |
| Studio quit or IPC disconnect | Agent continues. Studio reconnects and resnapshots. Requests with durable IDs reattach when applicable. |
| Worker stall/crash | Halt admission, suspend or terminate as needed, and reattach from committed work units. Measure shared device residue as well as worker resource release. [Worker protocol](02b-data-ipc.md#worker-protocol) |

### Initial tunables

| Setting or bounded resource | Initial value or owner | Validation |
| --- | --- | --- |
| Ordered automatic output slots and deadline | Eight, 2 s from logical fence readiness | S4 late-control, serial-paste and overlap traces |
| Raw Ring, Spool send queue and checkpoint interval | Formats and initial capacities in 03 | S8 route/callback stalls, S4 overlap, 03 crash/ENOSPC |
| Tail and onset policy | 03 | S4 exact replay and endings, S8 cold/linger onset |
| Clipboard, AX and observation bounds | 06 | Target-app and promised-provider fixtures |
| Settings defaults, wire frame and page bounds | 02b | S5 reload/pressure, IPC oversize/slow client, deletion race fixtures |
| Latency, footprint and energy gates | 10 | Physical key-up → observed exact text on real target traces. Report ANE daemon memory separately. |

## Workspace and public API

Core exports transport-neutral types. Platform adapters own native handles. The build uses separate executable dependency graphs. Engine, cleanup and Labs APIs are specified by their owner docs. [Models](04-models-runtime.md) · [Cleanup](07-cleanup-guards.md) · [Labs](09-labs.md)

| Package | Public boundary and dependency choices |
| --- | --- |
| `parliq-core` | `TakeId`, `DumpId`, `SampleIndex`, `ReleaseFence`, `AudioFrame`, `Transcript`, `OnsetReport`, `CaptureStart`, `StartCoverage`, `CoverageCause`, `OnsetEvidence`, `Patch`/guard metadata, settings/attempt IDs and design tokens. `serde` for persistent/value types. No native framework imports. |
| `parliq-platform` | Traits only, no native code: `HotkeySource`, `MicDriver` (whose `open` takes a preallocated `RawBlockSinkHandle`), `RawBlockSink` and `RawBlockSinkHandle` themselves (both declared here and implemented by `parliq-audio`, so neither core nor platform depends on audio and there's no cycle), `ClipboardTxn`, `PasteSender`, `FocusProbe`/`TargetObserver`, `IpcTransport` (listener, connection and peer authentication), `Permissions`, `PressureMonitor`, `Wakeup` (native wakeup primitive), `StatusItem`, `Autostart`, `Paths`, `HudSurface`. Each trait names its thread constraint. Depends on Core only. |
| `parliq-audio` | Portable, pure Rust: the STFT/mel front end (an Accelerate `vDSP` `MelKernel`, if measured faster, lives in `parliq-coreml`), `AudioSource`, `MicSource::open` over a `MicDriver`, the `RawBlockSink` implementation, warm-window and pre-roll ring, coverage test, `AudioTimeline::fence`, onset gate, DTX, `SpoolWriter::append/seal`, `SpoolReader::open/range`. Engine owns model-keyed mel instances. `rubato`, or a platform-provided resampler injected by the driver, depending on spike. `hound` for fixture/export. The optional `cpal` comparator lives in `parliq-macos` behind a feature, not here. |
| `parliq-engine` | `SpeechEngine` (owned by the engine thread, not `Send + Sync`), `EngineSession`, `PcmReader`, the `Send` command handle `EngineHandle::submit/cancel`, `Residency::on_event`, scheduling and capability definitions. Depends on Core and consumes normalized frames. Backend selection injected by executable. |
| `parliq-coreml` | `CoreMlEngine::open(verified_artifacts, compute_policy)`, `inspect_compute_plan`. Uses `objc2-core-ml`, Foundation, Audio mel and Decode. |
| `parliq-decode` | `Tokenizer::load/encode/decode`, `Decoder::step/finish`, optional `VocabularyBias::compile`. Rust tokenizer, TDT/RNN-T and future CTC, `serde_json` for artifact imports. Pure Rust. Accelerate kernels, if measured faster, live in `parliq-coreml` behind a kernel trait, not here. |
| `parliq-clean` | `Rules::compile`, `clean(input, rules, context) -> CleanResult<'_>`, owned result conversion at persistence boundary. `aho-corasick`, Unicode case folding/normalization/segmentation and bounded scratch. Uses pure Rust dependencies. |
| `parliq-deliver` | Portable transaction state machine: `prepare`, `validate`, `dispatch`, `observe`, `restore`. `DeliveryPlan` is process-local. The receipt is serializable. Native clipboard, posting and observation go through `ClipboardTxn`, `PasteSender` and `TargetObserver`. |
| `parliq-store` | `StoreWriter::commit`, `StoreRead::open/query`, `lease_audio`, `recover`, `models::Registry::open/verify/resolve/import/install` (+ `fetch` with the `download` feature, 04 §6). `rusqlite` bundled, `sha2`, `serde_json`, optional small `ureq` weight downloader (feature `download`, enabled only by xtask until the in-app download; ADR-049). |
| `parliq-labs` | `BenchSpec`, `Corpus`, `BenchRun`, `Scorecard`, `score`, `WorkerControl`. Reuses Engine, Cleanup and Store read leases. CPU, energy and `phys_footprint` probes come from the platform crate behind a probe trait. |
| `parliq-ipc` | Portable codec only: frame format, typed requests, status and errors, version negotiation and the worker codec, over any byte stream. `serde`, `serde_json`. No sockets and no `libc`. Transport and peer authentication come from `IpcTransport`: a Unix socket plus `getpeereid` in `parliq-macos`, named pipes plus client process token checks in `parliq-windows` (M7), and a Unix socket plus `SO_PEERCRED` in `parliq-linux` (M8). Inherited worker pipes are also created by the platform crate. |
| `parliq-macos` | Implements the platform traits: event-tap `HotkeySource`, AUHAL `MicDriver` (`objc2-core-audio`/`objc2-audio-toolbox`, Accelerate resampler if measured), NSPasteboard `ClipboardTxn`, CGEvent `PasteSender` with Carbon TIS layout lookup, AX `TargetObserver`, Unix-socket `IpcTransport` with `getpeereid`, TCC `Permissions`, dispatch-source `PressureMonitor`, the optional `cpal` comparator (feature), `NSStatusItem`, `SMAppService` autostart, scoped QoS/activity, and the AppKit fallback `HudSurface` if S-UI2 needs it. `objc2` with narrow features, `block2` for callbacks. Main-thread-only objects name that constraint in their API and run on the agent's Rune loop. |
| `parliq-windows`, `parliq-linux` | M7/M8. Same traits over `windows-sys` and over `wayland-client`/`x11rb`/`zbus`. Mechanisms in [06 Ports](06-delivery.md#ports-m7m8) and [08](08-platform-build.md). |
| `parliq-ui` | Rune surfaces shared by agent and Studio: design tokens from 13, widgets, Piq sprites, the HUD overlay view behind `HudSurface` and the editor view. Rune with `default-features = false` plus `metal-backend` (macOS), `accessibility` and `dbus` (Linux only). |
| `parliq-ort` | ONNX Runtime engine backend that reuses Decode and the mel front end; ORT executes only the encoder/decoder/joint graphs. Daily engine in the agent on Windows/Linux. On macOS it links into the worker only, for Labs. |
| `parliq-backends` | Optional backend factories behind `backend-transcribe-cpp`, `backend-whisper-cpp`, `backend-ort` (wraps `parliq-ort`). Use `transcribe-cpp` or measured `transcribe-rs`, `whisper-rs` and `ort` as configured. On macOS only the worker opts into these at link time. On Windows/Linux the agent links `parliq-ort` as its daily engine, and `transcribe-cpp` is the fallback and comparator. |
| Executables and tools | `parliq`, `parliq-studio`, `parliq-worker`, and `xtask`. v2 adds `parliq-cli`. `tracing` at owner boundaries. `cc` only for a needed native shim. Platform build tools and Python converters stay outside daily execution. |

Default workspace uses tagged settings and explicit dependency features, with no Tokio, embedded HTTP service or language model cleanup. Rune is linked by the agent (HUD, editor) and Studio, through `parliq-ui`, with trimmed features. On macOS the agent links no optional inference runtime. Keep optional package resolution reproducible in the lockfile. Check the default agent's linked inputs and runtime footprint separately from the lockfile graph.

### Portability rule

- No `cfg(target_os)` and no native bindings in first-party source outside `parliq-macos`, `parliq-windows`, `parliq-linux` and the engine backend crates (`parliq-coreml`, `parliq-ort`, `parliq-backends`). Executables choose implementations at their composition root.
- `xtask lint` checks first-party source and **direct** dependencies of the portable crates. Third-party subtrees that legitimately carry native bindings (Rune's winit/objc2/wayland/x11/windows graph, `rusqlite`'s bundled SQLite) are audited by an explicit named allow-list, not by a recursive ban.
- `cargo xtask check-portable` runs `cargo check --target x86_64-pc-windows-msvc` and `--target x86_64-unknown-linux-gnu` on `parliq-core`, `parliq-platform`, `parliq-clean`, `parliq-decode`, `parliq-audio`, `parliq-engine`, `parliq-deliver` and `parliq-ipc` from M0. These crates are pure Rust with no C build scripts, so no cross toolchain is needed.
- `parliq-ui` is **excluded from `check-portable` until M7**. Rune's graph runs native build scripts (BLAKE3 assembly, wayland/x11/fontconfig `pkg-config` probes) that need target sysroots. At M7/M8 it's checked and built natively on the target machines.
- macOS budgets in [10](10-performance.md) are authoritative. Port budgets are set from M7/M8 measurements, and no macOS decision waits on port parity.

## Acceptance tests

1. Simulate physical clocks and generation ordering across early release, tail clipping by second press, out-of-order completion, tap loss and a full queue. Check that a stale result cannot alter a newer HUD or consume a new dispatch slot, and that a stale `AudioNotice::Ready` never flips a newer gesture's HUD to listening. Stall the Rune loop for 200 ms after `sample_ready_us`. `ready_cue_us` must reflect the late presented frame, not the sample time.
2. Kill the agent before and after block/checkpoint, fence, staging, first native post call, receipt persistence and seal reconciliation. Restart without any automatic post. Race edit, pin, deletion and retention against playback and bench leases.
3. Close and reopen Studio during capture and a running bench. Verify full resnapshot and idempotent command retry with malformed, oversize and version-mismatched frame coverage.
4. Press talk during a blocked worker invocation and apply memory pressure. Capture starts independently. Check suspend/kill and retry behavior against committed work units and measure device contention and residue.
5. Trace physical key-up, fence ready, ASR final, clean ready, slot consumed, post, exact target observation, checkpoint/seal, History commit and restore with the same monotonic clock. Compare warm, Parked reload, overlap, slow store and visible Studio cohorts. [Performance](10-performance.md)
6. Run the engine thread with a backend holding a non-`Send` native model. The coordinator, Studio IPC and worker paths reach it only through `EngineHandle`. Stall a pasteboard provider during a new press: the tap, HUD and capture are unaffected, and the take whose snapshot missed its deadline ends as Draft.

## Review responses

| Review item | Disposition |
| --- | --- |
| Sol #1, Gemini B7, Opus B3/B6 | Fixed in 03. One canonical PCM fence, continuing-speech cap, original clock, late-control replay and separate readiness/seal. Optional stop and cancel sounds default off and wait for capture closure. |
| Sol #2/#4 | Fixed at this boundary in 02/03/06. RT is display-only. Audio owns fence/gate, engine owns frontend and timeline mapping, scheduler owns one fenced replay and deadline, and unavailable timing/confidence stay optional. Adapter algorithm work belongs to 04/05. |
| Sol #7, Gemini B1, Opus N3 | Fixed in 02, 02b, 03 and 06. Asynchronous spool/store, WAL NORMAL, process-local one-shot dispatch, separately traced intervals and 10-owned budgets. |
| Sol #8, Gemini worker contradiction, Opus B5/N7 | Fixed in 02/02b/08/11. One separately linked worker executable, inherited pipe protocol, background admission, measurable cooperative pause and hard-stop fallback. Pipes are the selected transport. |
| Sol #9/#14, Gemini B6, Opus B10 | Fixed in 02/02b/03/06. Added typed coordinator and audio controls, full store/migrations/settings/IPC, a concrete delivery plan and one worked trace across 02/03/06. Labs ownership and purge use stable take references. |
| Sol #12, Gemini shortcut/receipt contradictions and suggestion 3, Opus B8/N4–N6 | Fixed in 06. Dedicated tap with generation handoff, full shortcuts, explicit Send activation, qualified paste routes, timed steno (removed in R2) and editor revision rules. Round D item 9 supersedes either review’s suggestion of a success checkmark for Unconfirmed. |
| Sol #13, Gemini B4/B5/B8, Opus B8/B9 | Fixed in 02/06/08. Measured Rune/AppKit split (superseded by R2: Rune everywhere), dedicated input run loop, stable app IDs, separate TCC probes and repair, inside-out signing, font staging and complete xtask list. |
| Gemini B2, Opus B4/N12 | Fixed in Core types and 11. Round D item 1 adds optional speaker and embedded inference stats. `TrackId` is defined here. 07 defined the shared half-open `DropFence` (removed in R2 with steno). Descriptor passing stays a v2 extension. |
| Gemini non-blocking 1–2, Opus N13 | Fixed in 03 and Initial tunables. Coalesced precreated semaphore, explicit causal gate and validation owners for initial bounds. |
| Residency, retention, critical pressure, activity and CLI contradictions | Fixed in 02/02b/08/11. Three-minute initial dwell, pressure override, separately measured daemon memory, text forever/audio 30 days, private v1 tool surface and v2 CLI. |
| Sol non-blocking review/retry, long take and UI activity | Fixed in 02b/03/06/08. Overrides record explicit action, editor application checks revision, Paste Last discloses uncertainty where actionable, long fixture separates the 15 min bound, and UI ordering and presentation remain independently measured. |
| Round F requests from 01 and 04 | Listed 06/07-owned types under Core types. Verified the verbatim Labs DDL, Pause/Paused, frozen raw coordinates, retention, and dwell. Aligned 02b to typed patch IDs and stop/cancel settings, 03 to a capture-closed cue, and 06 to evidence-specific HUD copy and shortcut admission. 08 lists developer model import and the idle-only timing override. 11 links to the shared pause and hard-stop policy. |

### Requests to other docs

- 01 and 13 should link to 06 for draft, unconfirmed, continuation, shortcuts and focus/activation copy. Use 02b for settings defaults, revisioned History, editor mutations and TakeCommitted. 13 remains the owner of shared design tokens.
- 04 and 05 should cite Core types, 03 as the ReleaseFence contract owner and 02b for worker protocol/settings. Keep RT out of decode settings and use 08 for signed identities. 07 should import shared types, map UTF-8 spans through S0 and use 02b for persistence and override evidence.
- 09 should link to the canonical DDL and leases in 02b after the verbatim handoff. Use conflict-safe result insert and acknowledge existing committed units. On source purge remove its derived run and managed exports. 04 and 09 should use background QoS for normal Labs and link to the inherited pipe, leased range and sample transfer contract in 02b. 10 should own the trace endpoints and budgets including the late store and separately reported `aned` data.
- 12 should exercise the 03/06 exact fence, route, TCC, Spool fault and long-take fixtures, and link the completed S-UI spike. V1 examples use Studio or the 08 xtask list.

## R2 changes

- Steno removed: no `DropFence`/`StenoOutcome` in core, no steno intervals in the Take lifecycle.
- Rune draws Studio, the HUD (prewarmed overlay) and the floating editor; the agent's main thread is the Rune/winit loop and hosts objc2 main-thread work. `NSStatusItem` stays native on macOS.
- New crates: `parliq-platform` (traits), `parliq-ui` (shared Rune), `parliq-ort` (daily engine on Windows/Linux, Labs-only on macOS); M7/M8 add `parliq-windows`/`parliq-linux`.
- AUHAL moved from `parliq-audio` into `parliq-macos`; `parliq-deliver` is a portable state machine over platform traits.
- Portability rule and `xtask check-portable` crate list.
- Ready-cue path: `AudioNotice::Ready` at the first valid sample flips HUD arming → listening; `OnsetReport` (warm/cold, cue latency, clip suspected) added to core types.

## R2b changes

- `OnsetReport` gains `StartCoverage`, `start_uncovered_us`, `sample_ready_us` and nullable presented-frame `ready_cue_us`, all i64 µs. `CaptureStart` is declared once, here. A short gesture after `listening` shows `too short · discarded`.
- Windowless Rune app with HUD and editor overlays registered before `try_run`. AX runs only on the AX worker. Clipboard snapshot reads run on a separate snapshot worker with a hard deadline, falling back to Draft. Native inference objects are confined to the engine thread behind `EngineHandle`.
- `parliq-ipc` is codec-only, and transport plus peer authentication move behind `IpcTransport`. `MicDriver::open` takes a `RawBlockSink`. `check-portable` excludes `parliq-ui` until M7. Lint uses direct dependencies plus a named allow-list.

## R2c changes

- `OnsetEvidence` is declared in `parliq-core` and `RawBlockSink`/`RawBlockSinkHandle` in `parliq-platform`, removing the reverse dependencies on `parliq-audio`. `CoverageCause` gains `Unknown` for recovery.
- The portable mel is pure Rust in `parliq-audio`; a `vDSP` kernel sits behind `MelKernel` in `parliq-coreml`.
