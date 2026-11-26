# 11 · V2 extensions

V1 defines the source and job boundaries used by meetings and file transcription. V2 adds new input adapters, a Recording aggregate and explicit file interfaces. A Recording never acquires automatic paste eligibility. Dictation keeps the highest scheduler priority and its original delivery behavior. [Architecture](02-architecture.md) · [Audio](03-audio.md) · [Models](04-models-runtime.md)

**Order (R2).** v2 starts after the macOS milestones M0–M6 *and* the Windows (M7) and Linux (M8) ports ([14](14-milestones.md)). The user may reorder this. Meetings and file transcription target macOS first. The contracts below are platform-free, so a later port only adds per-OS source adapters.

Timing, queue and accuracy thresholds marked **initial** or **target** await validation. Platform API and capture-scope choices are implementation contracts subject to the process-tap spike on the target OS.

## Contracts to establish in v1

- AudioSource exposes normalized ordered PCM blocks, track/epoch metadata, explicit gaps and terminal events. The frontend views those blocks as AudioFrames at the engine boundary. A track has a 64-bit sample coordinate at 16 kHz. Native route and clock metadata survive separately from canonical PCM. Spool reads are ranged and incremental. [AudioSource and Spool](03-audio.md)
- EngineSession is owned by the engine thread. Priority order is `Dictation > LiveMeetingDraft > BatchFile > LabsBench`. A scheduler lease bounds mutable state and a backend invocation. New dictation closes background admission immediately. The shared v1 worker contract governs cooperative pause, measured preemption and hard stop. [Worker protocol](02b-data-ipc.md#worker-protocol) Engine capabilities include streaming support and admitted concurrent session count. Cancellation is cooperative at safe chunk boundaries, with killable worker fallback for optional backend stalls.
- Store Take/Dump and artifact IDs separate from paths. Add Recording in v2 through a schema migration, keeping the membership relation for Dumps and the artifact contract stable. Preserve model ID, digest, settings and transcript versions per track/segment. Query/IPC response envelopes can add optional fields and expose explicit capabilities. V1 uses Studio and the developer harness defined in 08. The user CLI, meeting UI, system-audio permission path, file import codecs and MCP runtime enter in v2 or later.
- Cleanup processes immutable raw transcript segments with typed patches. Segment/time provenance remains usable by the UI and later exports. Target-specific S9 context is absent for Recording output. Use at most document-internal joins with source provenance. Capture commands, the ready cue and onset flags belong only to interactive Takes.

```rust
// TrackId, SampleIndex and Transcript are imported from parliq-core (02).
pub enum RecordingSource { Meeting, LocalFile { display_name: String } }
pub struct Recording {
    pub id: RecordingId,
    pub source: RecordingSource,
    pub tracks: Vec<TrackDescriptor>,
    pub state: RecordingState,
}
pub struct TranscriptSegment {
    pub track: TrackId,
    pub span: std::ops::Range<SampleIndex>,
    pub transcript: Transcript,
    pub speaker: Option<SpeakerId>,
}
pub enum RecordingState {
    Opening, Capturing, Closing, Importing, Sealed, Transcribing, Ready, Partial, Cancelled, Failed,
}
```

`span` is Recording-relative. Map backend chunk-relative token indices into the Recording track timeline before publication. Future speaker IDs come from separately versioned results and can be absent. A sequence of segments and track notes is a view over raw evidence.

## Meetings

```text
Explicit Start + chosen scope
    ├→ raw mic source ──→ mic Ring ────→ mic track Spool
    └→ system tap      → system Ring ─→ system track Spool
                                          ↓
                 shared timebase and committed endpoints → bounded jobs
                                          ↓
               timestamped per-track text + anchored authored notes
                                          ↓
                        view / export / later diarization

Opening → Capturing → Closing → Sealed → Transcribing → Ready
                └→ Degraded track → Closing/Partial → review and replay
```

### Capture and authorization

1. The user selects global system mix or explicit processes, and confirms capture in Studio/agent with persistent recording indicators and stop control. V2 asks for Microphone and system-audio access only in the agent. Add `NSAudioCaptureUsageDescription` to the agent Info.plist. Use the public Core Audio create/start path and validate authorization on this bundle and OS. Surface unavailable or denied as a track failure. User can explicitly continue mic-only. No default ScreenCaptureKit fallback or silent scope widening. [Platform permissions](08-platform-build.md)
2. For per-process scope translate PIDs to Core Audio process objects using `kAudioHardwarePropertyTranslatePIDToProcessObject`. Resolve fresh process objects and check the expected running-app identity for the user-selected process. Use `CATapDescription.initMonoMixdownOfProcesses:` for explicit processes. For whole-system scope use `initMonoGlobalTapButExcludeProcesses:` excluding the agent and known Parliq audio playback processes. Set private, use a fresh UUID and `CATapUnmuted` mute behavior (Rust binding `CATapMuteBehavior::Unmuted`). Create with `AudioHardwareCreateProcessTap` and query `kAudioTapPropertyFormat`.
3. Build a private aggregate via `AudioHardwareCreateAggregateDevice`, with fresh UID, name, `kAudioAggregateDeviceIsPrivateKey` and `kAudioAggregateDeviceTapListKey` containing a sub-tap dictionary (`kAudioSubTapUIDKey`, `kAudioSubTapDriftCompensationKey`). Verify clock and drift-compensation behavior for each chosen aggregate topology. Attach `AudioDeviceCreateIOProcIDWithBlock`, use the input buffer and its valid input timestamp, then `AudioDeviceStart`. The IOProc copies bounded blocks to a preallocated SPSC Ring and records drops. Validate negotiated data geometry and timestamp semantics on device. On stop/failure unwind started IOProc, IOProc ID, aggregate device and tap in reverse order using `AudioDeviceStop`, `AudioDeviceDestroyIOProcID`, `AudioHardwareDestroyAggregateDevice`, `AudioHardwareDestroyProcessTap`. Keep all callback contexts valid through teardown.
4. Reuse one physical raw mic route per device when meeting and dictation select the same source. Fan out canonical frames off the callback into separate track/take consumers, then fence dictation independently. A dictation release leaves meeting capture live. For incompatible explicit mic choices, measure concurrent opener support and expose a per-track gap if meeting has to yield. Suspend on lock/sleep and record explicit gap/interruption. Resumption requires the user's action. If the selected tap scope dies or a rebuilt tap cannot match it, keep recoverable tracks and request the same or a newly selected scope before continuing.

Core Audio tap and aggregate patterns are adapted from Hex. Independent streams retain full evidence even if future echo suppression affects the view. [Hex aggregate assembly](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/meeting/macos.rs#L52) · [Hex tap lifecycle and scope](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/meeting/macos/system_audio.rs#L147) · [Hex separate tracks](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/meeting/capture.rs#L40)

### Other platforms (v2 concern only)

The macOS process-tap path above doesn't port. On Windows and Linux, meeting capture would need per-OS system-audio taps behind the same `AudioSource` / `TrackId` contract:
- **Windows:** WASAPI loopback capture on the render endpoint (`AUDCLNT_STREAMFLAGS_LOOPBACK`). Per-process scope uses the process-loopback activation (`AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK`) `[unverified on target]`.
- **Linux:** a PipeWire monitor stream of the default sink, or of a selected application node for per-process scope.
- Both keep the v1 rules: separate tracks per source, explicit gaps, no silent scope widening, and no automatic paste.

None of this is built in v1 or the M7/M8 ports. Those ports deliver dictation only.

### Alignment, lifecycle and scheduling

- Establish a Recording host-time origin independent of either device. Align epoch anchors into `SampleIndex` at 16 kHz via measured native sample/host relationships. Fit drift slowly from reliable timestamps and use bounded rate correction or an explicit epoch reset when anchors jump. Never use callback arrival order for synchronization. Advance a missing track as a declared gap (render zeros to align export and retain a gap event). Keep route metadata and channel identity. Never infer speech or speaker from a declared gap.
- Write per-track checkpoints and bounded chunks. Initial chunk sizing is **3–12 s** with pause cuts and configured model overlap. Maintain one union timebase and track-specific committed/stable cursors. Track gaps cut decode continuity. Seal/recover each track independently before publishing a final Recording state. Accept partial transcript replay after crash with a gap/partial annotation. Use a bounded lag budget chosen by the scheduler spike. Under long dictation/file contention, omit live meeting drafts when necessary and process from the Spool later.
- Yield background work before the next backend call whenever a dictation intent is pending. Backend calls that cannot meet the preemption target (**initial** ≤30 ms safe-point delay measured under load) use smaller work units, or the same separately linked worker executable with independent meeting/file leases. A blocked worker can be suspended or terminated per the v1 protocol. Shared device work may outlive process suspension and must be measured. If it misses the gate, restrict that backend to explicit offline execution. Do not claim arbitrary interruption of Core ML prediction. With a multi-state Core ML backend, interleave separate mic/system sessions only at chunk boundaries and only within verified active session capacity. With one-session backends, checkpoint at pause-cut segments and release the lease. Restore/rescore bounded overlap using deterministic join and publish segment IDs idempotently.
- Keep authored notes in their own revision with optional timestamp or selected segment anchors. A transcript view orders points in time, shows known source track and links notes by anchor. Text or Markdown export can include both sections with links. Edits change the note overlay or create a new text revision. Later diarization adds versioned `SpeakerAssignment { track, span, speaker_id, confidence }` data. Keep the original track IDs for playback and inspection. [Hex bounded meeting workload](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/docs/features/meetings.md#L2081) · [Hex transcript metadata](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/meeting/transcript.rs#L785)

## Local file transcription

First v2 surfaces are CLI and Studio History drop target. Both call the same import API and present the same timed result. CLI writes text or timestamped JSON by explicit format. Subtitle output can be added against the timestamped result. Avoid a second transport until an integration actually needs it.

```text
parliq-cli transcribe <path> [--format text|json] [--model <id>] [--standalone]
parliq-cli transcribe status <job-id>
parliq-cli transcribe cancel <job-id>
```

1. Open the user's input locally as a regular file. Determine content with a bounded codec/container probe. Start with WAV PCM via `hound`, then add supported formats with narrowly featured `symphonia` or `AVAssetReader` after fixture parity. Reject unsupported formats, devices/pipes, malformed frame counts, configured duration/size limits and insufficient disk space with typed errors. Normalize through AudioSource and the canonical Spool. Decode incrementally. Record invalid timestamp spans/gaps and clear resampler state on source discontinuity.
2. Default client connects to the agent's versioned Unix socket. Pass an already-open read-only descriptor over the authenticated same-UID connection with `sendmsg`/`recvmsg` and `SCM_RIGHTS`. Introduce descriptor intake as a negotiated v2 capability. Pair it with one typed import request on a dedicated connection after handshake. V1 keeps the framing and bounded byte reads in 02b. Verify exactly one ancillary descriptor, bounds and framing, reject truncated/extra control data, and close every rejected descriptor. Receiver checks `fcntl(F_GETFL)`, `fstat` regular-file status and uses close-on-exec. The name is display-only. Stage a private bounded copy and checksum before reporting durable job acceptance, using clone only where equivalently validated. Detect source changes on copy, reject inconsistent imports and remove partial artifacts on cancellation. Dedupe mutating requests by durable request ID.
3. Statuses are `Importing → Queued → Running ↔ Paused → Ready | Partial | Cancelled | Failed`. Every job has a stable ID, input/artifact digest and immutable execution config. Checkpoint bounded chunks with explicit sample ranges. Retries re-use staged bytes and write a new execution attempt if configuration changes. Detach or disconnect leaves accepted jobs queryable by ID. Client cancellation sends an explicit cancel request. The agent persists it before deleting work, and Completed results stay immutable. CLI may wait for completion or reattach. Report errors/progress on stderr and data on stdout.
4. `--standalone` explicitly opens the same audio/model adapter stack in the CLI process using read-only model inputs, private scratch and output files/stdout. It takes no resident store write lock, requests no dictation permissions and performs no paste. An unavailable agent produces an actionable error that mentions this flag. Parallel standalone processes cannot claim the agent scheduler's preemption or performance guarantees.

```rust
pub struct ImportSpec {
    pub request_id: RequestId,
    pub display_name: String,
    pub model: ModelSelection,
    pub output: FileResultFormat,
}
pub trait RecordingJobs {
    fn submit_file(&self, source: std::os::fd::OwnedFd, spec: ImportSpec)
        -> Result<JobId, JobError>;
    fn status(&self, id: JobId) -> Result<JobStatus, JobError>;
    fn cancel(&self, id: JobId) -> Result<(), JobError>;
}
```

Adapt Hex's bounded media reader and unified CLI/drop orchestration. Read-side store views use typed artifact IDs, cursors and page sizes. [Hex CLI](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/control/cli/transcribe.rs#L36) · [Hex media pieces](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/transcription/pieces/media.rs#L322) · [IPC framing and worker protocol](02b-data-ipc.md)

## Later read-only MCP

Use explicit local stdio launch and an owner-private read-only store/query adapter. Allow listing, search, and paged transcript/note retrieval for Recording IDs and selected exported artifacts. A resource URI such as `parliq-recording://<id>` returns a Markdown view, with raw track text available by cursor. Include stable version IDs and deterministic limits. Tools cannot start capture, amend data, paste, or return arbitrary paths. Reuse retention checks and leased reads. Offer MCP only after CLI/Studio and the local query schema are stable. [Hex read-only meeting adapter](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/meeting/mcp.rs#L182)

## iOS (later, unscheduled)

Not in v1, the ports or v2 ([01](01-product.md), ADR-001). Recorded so nothing built now blocks it:

- **Keyboard capture route:** a custom keyboard extension (Full Access on, mic permission held by the containing app) that records **inside the keyboard** through a tiny, nearly invisible `WKWebView` calling `getUserMedia`. Raycast shipped this in late November 2026, and Superwhisper, Wispr Flow, Aqua Voice and others followed within days. Open-source reference: [barronlroth/localwhisper](https://github.com/barronlroth/localwhisper) (1×1 pt, alpha 0.01, mounted web view; `requestMediaCapturePermissionFor` granted only for its local origin; heartbeat plus dead-man's switch so the mic always shuts off when iOS suspends the extension).
- **Risk:** this relies on undocumented WebKit behaviour that Apple has not commented on. A later iOS or WebKit update or App Review may block it, so keep the older fallback in reserve: hand off to the containing app for a time-boxed background recording session, then return to the host app.
- **What carries over:** the portable crates (`parliq-core`, `-clean`, `-decode`, `-audio` framing, `-engine`, `-ipc` codec) and the Core ML engine. Audio from the web view arrives as PCM blocks behind the same `RawBlockSink` contract, so onset coverage, the first-word rule and the cleanup guards apply unchanged. iOS adds a `parliq-ios` platform crate and a small Swift/ObjC host, the only place Swift would ever appear.
- **Identity:** the iOS app ships under the FetchMint BV Apple Developer team, not a personal team. Never register a final Parliq bundle ID on the free Personal Team (bundle IDs are claimed per team); keep the team ID and bundle prefix in one `xtask` setting ([08](08-platform-build.md)) so the macOS switch to FetchMint is one change plus a one-time TCC re-grant.

## Acceptance tests for v2

1. Authorized test sources play distinct click/truth patterns into system audio and mic. Verify chosen process exclusion, drift and cross-track sync after a long run, exact timestamp exports and no OS-global device mutation. Denial, device disconnect, app restart and stop release every HAL resource without widening scope. Verify shared mic remains active across a dictation release and locks/sleep produce visible gaps or a partial Recording.
2. Record meeting, queue file, start bench and make repeated warm and cold dictations. Measure preemption boundaries and key-up → actual text on the same fixtures as v1. Meeting/file results catch up from bounded persisted inputs. Include one-session backend and worker kill. No file/meeting output is auto-inserted.
3. Crash during each track's checkpoint and seal, then replay the recovered prefix exactly once. Notes survive independent text rerun. Later speaker labels cannot overwrite raw tokens or original track IDs.
4. Submit the same media through CLI, GUI and standalone with the same model/configuration. Assert equivalent PCM digest, samples, ordered text and Recording-relative timings. Include long input, misplaced format signatures, corrupted frames, oversized input, text and JSON formats, changed source, duplicate request, disconnect, cancel and missing agent. Verify bounded RAM, monotonic progress and no unauthorized write to an input file.
5. Exercise MCP in a read-only store snapshot with expired/missing IDs, page boundaries and malformed/oversize requests. Results contain only the allowed scoped fields and cannot open arbitrary files.

## R2 changes
- v2 now comes after the M7 (Windows) and M8 (Linux) ports. Meetings and file transcription still target macOS first.
- Added a note on Windows (WASAPI loopback / process loopback) and Linux (PipeWire monitor) system-audio taps, as a v2-only concern.
- Removed the steno reference. Interactive-only now covers the capture commands, ready cue and onset flags.
