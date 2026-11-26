# 03 · Audio capture, clocks and Spool

V1 captures one explicitly selected microphone with a raw input-only HAL Output Audio Unit on macOS. It yields indexed 16 kHz mono PCM16 to both the Spool and the model frontend. The Ring and device lifecycle are private to the capture owner. File and system tap adapters later reuse the same source clock and frame contracts.

**Portable split (R2).** `parliq-audio` keeps everything platform-free: the source timeline, release fence, pre-roll ring, speech gate, DTX intervals, resampler and spool. The native capture driver sits behind the `MicDriver` trait from `parliq-platform`. On macOS it lives in `parliq-macos` (AUHAL below). Windows and Linux drivers arrive at M7/M8 ([Other platforms](#other-platforms-m7m8)).

**First-word rule (hard rule, owned here for the signal side).** Parliq never silently loses the start of speech. The HUD may show **listening** only after real samples from the selected mic are flowing and the pre-roll ring covers them. Every sample from that moment is in the Take. Every Take records its **start coverage** (below): a Take whose microphone data doesn't reach back to the physical press is always marked, never silently trimmed. When there's also acoustic evidence that speech was already under way, it's flagged `onset_clip_suspected` as well. [Product](01-product.md) · [UI states](13-ui-design.md) [Architecture](02-architecture.md) · [Streaming](05-streaming.md) · [v2 extensions](11-v2-extensions.md)

All time and capacity values called **initial** or **target** are unverified on the target M1 Pro. The 16 kHz timeline and on-disk field widths are format contracts.

## Device selection and AUHAL (macOS `MicDriver`)

- Enumerate with `AudioObjectGetPropertyData[Size]` on `kAudioObjectSystemObject`, `kAudioHardwarePropertyDevices`, global scope, main element. Require input streams from `kAudioDevicePropertyStreamConfiguration` in input scope. Query `kAudioDevicePropertyDeviceUID`, `kAudioObjectPropertyName`, `kAudioDevicePropertyTransportType` and `kAudioDevicePropertyDeviceIsAlive`. Use UID for persistence. Resolve it with `kAudioHardwarePropertyTranslateUIDToDevice` (CFString qualifier), then confirm the device is live and has a viable format.
- `Explicit(uid)` means that device or a visible unavailable-device error. `SystemDefault { prefer_non_bluetooth }` resolves `kAudioHardwarePropertyDefaultInputDevice` for each next capture epoch. With the preference on (**default**), choose the built-in input when the default input is Bluetooth or Bluetooth LE and the built-in is usable. Otherwise use the system device and expose its transport. Never write global input/output device, sample-rate or volume properties.
- Register `AudioObjectAddPropertyListenerBlock` on the device list, default input and relevant device alive/rate/stream properties. Listener blocks signal the capture owner on its control queue. Re-resolve on next take for a default-route change. Physical loss or incompatible stream geometry interrupts the current epoch. Remove listeners before destroying their owner. Sleep, lock and inactive console session close hardware, and wake/unlock refresh the device list on demand.
- Instantiate `kAudioUnitType_Output / kAudioUnitSubType_HALOutput / kAudioUnitManufacturer_Apple` with `AudioComponentFindNext` and `AudioComponentInstanceNew`. Set `kAudioOutputUnitProperty_EnableIO` to 0 on output scope element 0 and to 1 on input scope element 1, then `kAudioOutputUnitProperty_CurrentDevice` on global element 0. Query hardware `kAudioUnitProperty_StreamFormat` on input scope element 1 and set client noninterleaved Float32 PCM at the hardware rate/channel count on output scope element 1. Set `kAudioUnitProperty_ShouldAllocateBuffer` on output scope element 1 to 0.
- Register `kAudioOutputUnitProperty_SetInputCallback` on global element 0 with caller-owned context. Initialize, query `kAudioUnitProperty_MaximumFramesPerSlice` and allocate a suitable planar `AudioBufferList` plus Ring slots before `AudioOutputUnitStart`. Validate the negotiated client format, selected device ID and running state. Reject unsupported geometry explicitly. In the callback call `AudioUnitRender` on element 1 using the provided timestamp/frame count. If the driver supplies bigger blocks than allocated, signal a discontinuity. Close admission before stop, then stop, uninitialize and dispose on the capture owner. Release the callback context only after callbacks are quiescent. If a defective driver cannot dispose, retain the closed context and report a restart-required device error.

The input-only configuration and conservative refcon lifetime follow Inlay. Bluetooth route classification follows Hex. Using a headset explicitly can still change its playback profile. Using built-in or USB input while AirPods are the output avoids Parliq requesting the headset mic. Measure profile behavior on the actual hardware. [Inlay AUHAL preparation and teardown](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/InputOnlyAudioUnit.swift#L62) · [Hex route policy](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/audio/open.rs#L114) · [Hex transport detection](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/audio/transport.rs#L90)

## Capture states and buffers

```text
Closed → Opening → Capturing → Tail → Drain → WarmIdle ⇄ Capturing
                     │                            └→ Closed (window expired, lock, sleep,
                     │                                       route change, warm_window = off)
                     └→ Interrupted → Drain partial → Closed

Spool: Provisional → OpenAccepted → Sealed(Complete | Partial | Cancelled)
          └→ Discarded
```

`Closed` keeps the mic inactive. **Warm window (R2 default).** After a Take has received the frames needed for the fence and resampler lookahead, the driver stays running in `WarmIdle` for **initial** 120 s. Setting `audio.warm_window` ([02b](02b-data-ipc.md)) is `off` / `120s` (default) / `always`. `always` keeps the epoch while the session is unlocked; 13 owns how onboarding offers it. In `WarmIdle` samples go only to the in-memory pre-roll ring: no spool, no engine, no checkpoint. Lock, sleep, console-session loss, permission loss, mute transition and route or format change close immediately. The macOS orange mic indicator is visible while warm, and 13 explains it. A press inside the window is ready on the HUD's first frame. **Exceptions (R2b):** while the active input transport is Bluetooth or Bluetooth LE, `audio.warm_window` is treated as `off`, because a warm headset mic would hold the headset in call mode; Settings says so ([13](13-ui-design.md)). An abandoned press (below the intent threshold, or a chord such as Right ⌥ used for typing) never starts or extends the warm window, and it cancels any model warm-up that the press began ([04 §7](04-models-runtime.md)). Warm-window idle CPU, wakeups and energy are reported separately from model residency ([10](10-performance.md)) `[unverified, S8]`. **Prepared unit (ADR-036, proposed).** Outside the warm window, `Closed` keeps the selected device's AUHAL instantiated, configured and initialized but stopped, so a cold press only starts it (S8 on mini-m4: press → first sample 7 ms instead of 37 ms). A prepared unit doesn't run the device or show the mic indicator; it's rebuilt on a route or format change, wake and unlock, and dropped while the input is Bluetooth until S8 shows it doesn't trigger HFP.

The callback publishes `RawBlock { epoch, first_device_sample, first_host_tick, timestamp_flags, frames, slot }` (in code: `RawBlockMeta` in `parliq-platform` carries the first frame's host ns and device sample, the callback's arrival ns, frames, channels, host/sample-time validity and a discontinuity flag; the ring owns the epoch and slot). Write samples and metadata first, then publish the producer index with Release. The consumer reads with Acquire and returns the slot after use. Pre-size from maximum frames and measured worst-case ingress stall, initially at least **500 ms** of raw device frames plus two maximum slices. Use a semaphore and an atomic coalescer for readiness. `parliq-audio` uses std's thread parker (`Thread::unpark` / `park_timeout`): on Darwin it is a dispatch semaphore over a Mach semaphore, so the signal side is lock-free and allocation-free, and it stays portable (futex on Linux, `WakeByAddressSingle` on Windows). After release-publishing a block, signal only when `notification_pending.swap(true, AcqRel)` was false. Ingress waits on the semaphore, clears the flag before draining, then rechecks the Ring before waiting. Idle loop wakeups are event-driven while capturing. In `WarmIdle` the producer's wakes are switched off and ingress drains on a ≤ 100 ms timer; `Arm` switches them back on and wakes ingress (ADR-036). Verify callback cost under S8, including signal failure and teardown. Owner-only consumption prevents torn slots. A full Ring records the missing device range or a sequence discontinuity and a sticky overflow before dropping the incoming block. Never overwrite unread slots.

Maintain a separate capture-thread circular pre-roll of the latest canonical, timestamped samples while the mic is already running. Retain **initial** 450 ms and include at most **initial** 300 ms before physical press from the same epoch. The 150 ms margin absorbs a delayed `Arm`; the ring never supplies encoder lead-in (R2b, below), so 450 ms is enough. Cap it at the last previously owned sample range. Flush on lock, permission loss, mute transition or route change. Cold open starts at the first valid sample and records onset availability and delay. Speech before cold open is absent from the microphone data and cannot be reconstructed, so the rules below make that loss visible instead of silent.

### Ready cue, start coverage and onset check

- **Capture start.** Each Take records `capture_start` (`CaptureStart::{Warm, Cold}`, the core type declared in [02](02-architecture.md)) in 02b.
- **Sample-ready time.** Ingress publishes `AudioNotice::Ready { generation, sample_ready_us, coverage }` when the Take's first trustworthy sample is in the ring. `sample_ready_us` is signed i64 µs from the physical press (≤ 0 when warm pre-roll already covers the press). The notice carries the gesture generation, so a late notice for an older gesture is ignored. **The visible cue time is not owned here:** `ready_cue_us` is the time the renderer presented the first **listening** frame, read back from the renderer and validated in S-UI2 ([02](02-architecture.md), [13](13-ui-design.md)). Budgets use `ready_cue_us` ([10](10-performance.md)).
- **Warm.** The epoch is running and the pre-roll covers the press. Ingress publishes `Ready` at `Arm`, and the HUD can show **listening** on its first frame, with up to **initial** 300 ms of same-epoch pre-roll before the physical press.
- **Cold.** On `Arm` the HUD is in **arming** ([13](13-ui-design.md)). Ingress publishes `Ready` only when the first valid canonical frame of the new epoch has been written to the ring with a trustworthy clock anchor. Budget for key-down → visible listening p95 ≤ 150 ms `[unverified, S8]`. Owner of the number: [10](10-performance.md).
- **Start coverage (R2b).** One coverage test applies to every start: coverage is `full` when the Take's canonical samples are contiguous from at or before the physical press; otherwise it's `partial`, with `start_uncovered_us` = physical press → first trustworthy sample. The same test catches a **cold start**, a **warm ring gap** (overflow or discontinuity inside the kept pre-roll window), a **stale epoch** (route, format or clock reset since the ring was filled, so pre-roll is dropped) and a **delayed `Arm`** (the press is older than the ring). The values go to 02b (`start_coverage`, `start_uncovered_us`, `start_coverage_cause`), and they're mandatory once the Take is sealed or finished. Recovery that finds no coverage evidence writes `partial` + `unknown`, never `full`. A `partial` Take always shows the small ash `✂?` glyph on the HUD outcome line and the `✂?` badge in History ([13](13-ui-design.md)); it's never unmarked. It isn't a separate `◆` item. Short gestures: once listening has been shown, a press that turns out too short is discarded visibly (`too short · discarded`). The first-word promise covers accepted gestures.
- **Onset-clip detector (acoustic evidence).** On a Take with `capture_start = cold`, set `onset_clip_suspected` when **either** holds:
  1. the speech gate is active in **either of the first two** valid 20 ms frames, using a noise-relative threshold: `max(0.00050, 4 × N_ref)`, where `N_ref` is the last `N10` from the previous epoch on the same device if it's under 10 min old, otherwise the absolute floor `0.00050` alone (frames 1–2 can't estimate their own noise);
  2. the engine reports that the first decoded word starts within **initial** 160 ms (two encoder frames) of the first valid sample. Nobody reacting to a visual cue speaks that soon. The engine supplies this as `FirstWordTiming` through the coordinator ([05](05-streaming.md)); 03 owns the rule.
  Ingress publishes `OnsetClipSuspected` as soon as either is known, which is usually during the take. The HUD shows `start may be cut` **during** the take (ember `◆` in place of the ready dot, for 2 s), so Esc-and-redo is cheap, and again on the outcome line. Marker priority and copy belong to 13. The evidence kind is persisted as `onset_evidence` (02b). **Nudge (R2c):** only `onset_clip_suspected` takes count (partial coverage alone never does). After two in one day the agent suggests a longer warm window with 13's state-specific copy. There's no nudge while the active input is Bluetooth (the window is forced off) or when `audio.warm_window = always`. The detector only flags. It never pads, synthesizes or reorders speech.
- **Encoder lead-in (signal side, R2b).** The lead-in is **deterministic**: `lead_in_ms` of digital zeros (PCM16 0), taken from the frozen model manifest ([04](04-models-runtime.md)), **initial** 160 ms. Live streaming, batch, crash recovery, History re-run, the worker and Labs all build exactly the same lead-in, so every path feeds the encoder identical input for the same Take. Real pre-roll appears **once**, as part of the Take from `SampleIndex(0)`, and is never reused as lead-in. The lead-in isn't part of the Take's persisted extent, fence or spool, and it never shifts `SampleIndex`. [04](04-models-runtime.md) and [05](05-streaming.md) own feeding it and offset-correcting timestamps.
- **Provisional admission.** During Arming, start capture and feed the model immediately. Write provisional audio, then accept at the intent threshold or toggle. Persist the accepted transition before making it recoverable. Abandoned short presses discard provisional audio with no History entry. A crash during provisional admission only recovers takes whose acceptance was durably recorded. [Hex timestamped pre-roll](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/dictation.rs#L1143) · [Inlay open/close lifecycle](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/AudioCaptureSession.swift#L62)

## Clocks, release and resampling

1. A route epoch tracks the native rate, callback sample sequence and valid `AudioTimeStamp` host/sample time flags. Bind the timestamp to the first rendered sample, verifying with SDK/device trace and impulse fixtures. Use the original `CGEventGetTimestamp` from 06. Convert HAL ticks with `AudioConvertHostTimeToNanos` or the same mach timebase. Calibrate CG event timestamp as monotonic nanoseconds against the HAL time domain on the target OS. Measure offset/jitter and never mix wall clock with capture. A missing host flag on a later block may interpolate from a validated anchor and contiguous device sample positions. Without a trustworthy epoch, keep recoverable source audio, mark the clock uncertain and draft. Reset on discontinuity, sleep or rate change. Use rational/integer sample projections and wide intermediates throughout.
2. Origin is the first canonical frame included in a Take. `SampleIndex(n)` is the coordinate from that origin, including any kept pre-roll. Downmix on ingress. Mono passes through. Use explicitly selected channel on multichannel interfaces, with an **initial** default of channel 0 for discrete input. Average only when the device/settings mark the channels as a stereo pair. Treat an invalid selection as a source error. Normalize non-finite input to silence with a fault counter, clamp and quantize once (multiply by 32768, deterministic rounding, saturate to signed 16-bit).
3. Resample with reusable, stateful, anti-aliased polyphase conversion. Evaluate `rubato` versus a native conversion kernel. Maintain exact phase across callback splits and variable input sizes. At capture stop, consume lookahead for the last output block when available, compensate filter group delay and pad the kernel only as required to reconstruct the exact output range. Record any invented suffix/gap in artifact metadata when source is interrupted. Filter delay influences wait time and does not change the sample coordinate. Capture endpoint and exact output count are based on timestamps and conversion phase, never accumulated floating-point duration or callback arrival time.
4. Project the original physical key-up into signed samples with `ceil((t_up - origin) * 16000)` in seconds. Treat boundaries as exclusive. Reliable inactive evidence covering the 120 ms immediately before release allows zero acoustic tail. Evaluate the six 20 ms windows ending at exact release-relative boundaries from retained filtered energy and the prior noise estimate. This avoids rounding the acoustic cutoff or requiring post-release speech evidence. Otherwise add the initial 120 ms base tail (1,920 samples) to the signed coordinate before clamping at zero. Extension is earned only by the same speech run with at least one active frame overlapping the last 80 ms before key-up and reaching the base-tail edge with gaps ≤40 ms. With this eligibility, inspect the available frame history through successive 20 ms endpoints. Extend one step while the run remains open, then stop at the first confirmed break or at 200 ms total (3,200 samples). The windows are release-relative (`[K + 20(q−1) ms, K + 20q ms)`), so no extension edge is fractional; a break is confirmed by the third consecutive non-active window, and the fence ends at that window's end. For decisions at boundaries use frames ending at or before the boundary, with any fractional extension-edge coverage treated conservatively as unknown and its wait traced separately. Evaluate contiguous active evidence in `[key_up - 80 ms, key_up)` independently from post-up evidence. A run starting after release cannot qualify. Disable the quiet shortcut for missing frames, insufficient pre-release audio or unreliable clocks. S4 may compare a 400 ms cap without changing the v1 default.
5. A fresh press during tail bounds the older fence at the newer press's sample edge and starts next Take audio at or after that boundary. Keep per-Take session/resampler state coherent with the source epoch. Cut spanning blocks at the exact fence. If control delivery arrived late and the online session consumed beyond the final fence, reject that session output and replay the exact fenced extent. On interruption use the last trustworthy exclusive sample and mark Partial. If a queued control arrives after an earlier logical fence was published but has a physical edge before that fence, revise the fence, retire the earlier engine work and replay once if still eligible. The coordinator must drain ordered inputs before granting dispatch. At dispatch compare the latest tap input watermark against the one used to validate the fence and grant. A watchdog, active only while opening/capturing, detects a stalled source. Starting thresholds are **initial** 750 ms to first block and 250 ms or three callback periods (whichever is larger) without advancing audio. Tune per route. Do not wait indefinitely to finalize.
6. Emit `FenceReady` after producing the exact canonical extent and send the fence to EngineSession; spool seal is a separate later event. Mel window, hop, centering, padding, dither, log floor, normalization and feature dimensions follow the selected manifest. Golden-check against export/reference. Compute rolling feature windows using the same `i16 / 32768.0` conversion live and on replay. Track real sample validity. Synthetic trailing model silence or shape padding never extends the persisted fence. Pause skipping affects engine scheduling only, with an explicit time mapping if used. Persist complete accounted audio. Publish RMS and pause intervals on ingress.

### Speech gate and sounds

Ingress aligns 20 ms (320-sample) causal frames to the epoch, takes DC-removed 300–3,400 Hz band RMS and keeps a rolling 10th percentile `N10` of valid band RMS in the previous 2 s. Initial active threshold is `max(0.00050, 4 * N10)` in normalized amplitude. Require at least 10 valid prior frames before relying on quiet evidence. Consecutive inactive or unknown frames can bridge a run for at most 40 ms. Unknown frames cannot earn overlap or prove quiet. Reset filter, estimator and runs at each epoch boundary/gap. This inexpensive release and onset gate has its own fixtures, independent of an engine DTX detector. S4 validates conservative handling of weak consonants, music, clicks and noise.

**As built (M1, ADR-043, `parliq_audio::gate`).** The gate runs only while a Take's canonical stream exists, on the quantized samples the engine and spool receive, so the Take is its epoch: frames align to `SampleIndex(0)`, and filter, estimator and runs reset at the Take's start and at any device gap inside it. The band is a DC blocker, a 4th-order Butterworth high-pass at 300 Hz (mains hum stays out) and a 2nd-order low-pass at 3,400 Hz. Filtered squares are retained for ~0.5 s so release decisions read windows at exact release-relative boundaries. `N10` is capped at 0.003 (about −50 dBFS band RMS) inside the threshold: without quiet frames in the 2 s span, `N10` rises to speech level and `4 × N10` would call uninterrupted speech inactive (and could take the quiet shortcut mid-word). `N_ref` for the onset check is the last reliable `N10` of the previous Take on the same device. Fixtures: G1–G4 (gate), F1–F10 (fence), O1–O4 (onset).

Sounds default off. The optional stop sound or cancel click can play after `CaptureClosed`. That notice follows the fence and filter lookahead on release, or capture teardown on explicit cancel. Emit it only once the mic route is closed. When the warm window or a replacement capture keeps the mic open, suppress that gesture's cue. There's no start sound in any mode: the mic would record it, and the visual ready cue replaces it. Serialize playback with mic acquisition and cancel a pending or playing cue on fresh Arm. Suppress cues on routes where a rapid restart can capture playback. Quiet acoustic tail, callback/lookahead wait, logical `fence_ready` and `spool_sealed` are separate trace points. [Performance](10-performance.md)

A user release with a 120 ms captured tail sets a roughly 120 ms lower bound on full release-to-text under ordinary timing. Score clipped onsets, weak/fricative endings and timestamp alignment before shortening the tail. [Hex tail and tone handling](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/dictation.rs#L713) · [Hex resample flush](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/dictation.rs#L1008) · [Inlay converter finish](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/AudioRecorder.swift#L418)

## Spool layout and durability

Each `takes/<TakeId>/` is private. `audio.pcm` holds headerless contiguous little-endian s16. `blocks.idx` is a versioned append-only journal. `capture.json` records format version, Take and Dump identity, accepted marker, immutable settings and model/rules references, route epoch and origin, original physical down/up times, key-up sample when known, logical fence, capture phase and optional seal. Save the exact resolved capture configuration in the sidecar for recovery before a Take row commits. Paced Labs replay uses the persisted key-up sample or a labeled synthetic offset; it feeds the recorded tail once. Format v1 index header is bytes `PQIX`, u16 LE version 1 and u16 reserved zero. Each block record stores `start:u64, frames:u32, crc32:u32` in little-endian order. CRC-32/ISO-HDLC covers the PCM bytes in that block and the offset is `start * 2`. Reject zero lengths or arithmetic overflow. Initial writer block target is **100 ms**. Final records can be shorter. The same append format supports more than one input callback per persisted block.

1. Write PCM with `write_all`, then the index entry. Publish a logical readable end only after complete writes. Batch checkpoint audio first and index second, with `fdatasync` or the verified Darwin equivalent. Schedule the first checkpoint when both acceptance and the first readable block are available. Checkpoint accepted active audio at least once per **initial** 1 s when the device and disk are healthy, and again in the asynchronous seal. An active checkpoint and its acceptance marker are separate from logical audio readiness. Acceptance and seal sidecars use temp-write, sync, atomic rename and directory sync where supported. For hard-power-loss guarantees, test Darwin flush semantics including `F_FULLFSYNC` before claiming stronger durability.
2. Live engine reads pooled frames as available. On backlog, resume from Spool at the readable watermark and avoid duplicate feed with an exclusive consumed cursor. The queue between ingress and writer starts at **initial** 2 s of canonical PCM. If it fills, record a hard partial boundary and signal interruption. Do not skip a block and continue as if the take were complete.
3. On completion seal to exactly `[0, fence)`. On final correction prepare a same-directory replacement index with corrected final record and checksum, sync it and atomically switch indices before truncating excess PCM. Before the switch the old journal still validates its readable prefix. After the switch an extra PCM suffix is ignored even if truncation was interrupted. Publish the separate seal only after PCM and index validate through the claimed extent. Include phase, end index, terminal reason and SHA-256 of canonical PCM. For interruptions record the verified prefix and known missing range. Compute hashes incrementally where possible. After post or a settled no-post decision, enqueue sealing, any correction and DB publication off the paste path. Logical PCM readiness and the in-speech checkpoint sequence are available before that.
4. On startup recover the maximal prefix with contiguous indices, complete audio bytes and matching checksums. Ignore torn journal/PCM suffixes and validate a sealed digest before treating a Take as complete. Use the same TakeId when reconciling SQL. Offer recovered audio for review. A take itself becomes a draft only in a known no-post case. Every other unfinished accepted take keeps its possible-post uncertainty (`Unconfirmed / CrashUncertain`). Its recovered text is offered as a separate new draft, which Paste Last marks `may_duplicate` (ADR-050). Recovery cannot issue an automatic post. [Recovery and retention](02b-data-ipc.md#recovery-and-retention) A process crash can preserve a readable, unsynced prefix that a power failure loses. RAM buffers and device data before first trustworthy audio are never promised durable.
5. Keep indexed PCM as the v1 canonical artifact (32,000 bytes/s, 1.92 MB/min from format). Present a bounded seekable RIFF/WAV export for consumers, with refusal or a suitable later container when WAV size limits are exceeded. Optional FLAC archival requires a bit-exact roundtrip and lease-safe promotion before deleting PCM.

**As built (M1, ADR-043, `parliq_audio::spool`).** The capture owner drives the lifecycle through a `SpoolFeed` that only enqueues: open (Provisional, unsynced sidecar) at `Arm`, the recorded start, PCM16 blocks, acceptance (durable sidecar, then the first checkpoint), `hold` at key-up, the fence, discard on abandon, `Cancelled` on Esc and `Partial` on interruption. After `hold` the writer starts no sync for that Take until the coordinator calls `SpoolHandle::seal` after the post or a settled no-post decision (a fenced Take that is never sealed is sealed after 15 s as a safety net). A write, checkpoint or acceptance-marker failure (`ENOSPC` included) records a hard partial boundary at the last complete block or last checkpoint, stops writing that Take and emits `Partial`; live capture and delivery continue, and the seal records `Partial` with the missing range. Recovery deletes Takes without a durable acceptance marker. `EndReason` (`released`, `cancelled`, `superseded`, `device`, `disk_full`, `writer_stalled`, `io`, `shutdown`, `recovered`) lives in `parliq-audio`. The `SpoolSink` trait above is split into `SpoolFeed` (append, owned by ingress) and `SpoolHandle::seal` (coordinator). S11 results: `bench/spikes/s10-s11.json`.

**As built (M1, ADR-050, startup recovery).** After dictation starts, `apps/parliq/src/recovery.rs` runs on its own thread:
1. It scans the spool and matches each take to SQL by `TakeId`.
2. `spool::seal_recovered` cuts an open Take back to its validated prefix and seals it `Partial(recovered)`; `AudioClosed` follows.
3. It replays the sealed prefix through the engine thread with the manifest's zero lead-in and the shared `capture::pcm16_to_f32`, yielding to live takes between chunks.
4. It stores the text as a `rerun` version and saves a new draft (above).
Recovery never posts. The lead-in parity test (`apps/parliq/src/lifecycle_tests.rs`) runs one fixture through the live capture → coordinator → engine path and replays the same sealed Take, then asserts bit-identical engine input. On mini-m4 (`nemotron_tokens_match`) it also asserts the same Core ML tokens and timestamp map. E2E: `cargo xtask e2e recover-after-kill`.

This adapts Inlay's checkpoint/seal/recovery sequence to a local indexed format. [Inlay recording spool](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/RecordingSpool.swift#L66) · [Inlay recorder checkpoints](https://github.com/davis7dotsh/inlay/blob/738312067838b723ae89dfcceca4528ba7406e76/Sources/Inlay/System/AudioRecorder.swift#L387)

## Public boundary

```rust
// GestureId, TakeId, TrackId and SampleIndex are from parliq-core.
pub struct ReleaseFence {
    pub key_up_sample: SampleIndex, // clamped coordinate; retain original host ns
    pub fence_sample: SampleIndex,  // exclusive, delay-compensated
    pub key_up_host_ns: u64,
    pub extended_for_speech: bool,
}

pub enum AudioControl {
    Arm { gesture: GestureId, take: TakeId, down_host_ns: u64, capture: FrozenCapture },
    Accept { gesture: GestureId },
    Release { gesture: GestureId, up_host_ns: u64 },
    Cancel { gesture: GestureId, host_ns: u64 },
    Interrupt { gesture: GestureId, reason: EndReason },
}

pub enum AudioNotice {
    Opened { gesture: GestureId, take: TakeId, format: SourceFormat },
    Ready { gesture: GestureId, take: TakeId, generation: u64, start: CaptureStart,
            sample_ready_us: i64, coverage: StartCoverage }, // drives arming → listening
    OnsetClipSuspected { gesture: GestureId, take: TakeId, evidence: OnsetEvidence }, // EarlyGate | EarlyFirstWord
    AcceptedCheckpoint { gesture: GestureId, take: TakeId, through: SampleIndex },
    FenceReady { gesture: GestureId, take: TakeId, fence: ReleaseFence },
    CaptureClosed { gesture: GestureId, take: TakeId, reason: EndReason },
    SpoolSealed { gesture: GestureId, take: TakeId, audio: SealedAudio },
    Partial { gesture: GestureId, take: TakeId, through: SampleIndex, reason: EndReason },
    Discarded { gesture: GestureId, take: TakeId },
}

// CaptureStart { Warm, Cold }, StartCoverage { Full, Partial { cause: CoverageCause } } and
// CoverageCause { Cold, RingGap, StaleEpoch, DelayedArm, Unknown } and OnsetEvidence
// { EarlyGate, EarlyFirstWord } are core types owned by 02; RawBlockSinkHandle is declared in
// parliq-platform (02) and implemented here;
// the uncovered duration travels as OnsetReport.start_uncovered_us.
// The lead-in is not a type here: it is `lead_in_ms` zeros from the frozen manifest (04).

// Native capture behind parliq-platform; AUHAL in parliq-macos, WASAPI/PipeWire at M7/M8.
// RawBlockSink is defined in parliq-platform and implemented by parliq-audio's ring producer,
// so the trait crate never depends on parliq-audio. The sink is preallocated before open and
// its push is wait-free and allocation-free (it runs on the real-time callback).
pub trait MicDriver {
    fn open(&mut self, capture: &FrozenCapture, sink: RawBlockSinkHandle)
        -> Result<SourceEpoch, SourceError>;
    fn close(&mut self) -> Result<(), SourceError>; // returns after callbacks are quiescent
}

pub struct SealedAudio {
    pub id: AudioArtifactId,
    pub through: SampleIndex,
    pub digest: Sha256,
    pub end_reason: EndReason,
}

pub enum SourceEvent {
    Format(SourceFormat),
    Frame(PcmBlock),
    Gap { from: SampleIndex, to: Option<SampleIndex>, reason: GapReason },
    End { through: SampleIndex, reason: EndReason },
}

pub struct SourceFormat {
    pub epoch: SourceEpoch,
    pub track: TrackId,
    pub native_rate_hz: f64,
    pub native_channels: u32,
    pub anchor: Option<ClockAnchor>,
}

pub trait AudioSource {
    // Called on the owning ingress/reader thread. None means pending readiness.
    fn poll(&mut self) -> Result<Option<SourceEvent>, SourceError>;
    fn request_stop(&mut self) -> Result<(), SourceError>;
}

pub struct PcmBlock {
    pub start: SampleIndex,
    pub pcm: std::sync::Arc<[i16]>,
}

pub trait SpoolSink {
    fn append(&mut self, block: &PcmBlock) -> Result<SampleIndex, SpoolError>;
    fn seal(self, end: SampleIndex, reason: EndReason) -> Result<SealedAudio, SpoolError>;
}
```

`PcmBlock` carries canonical PCM16. The frontend makes a borrowed f32 `AudioFrame` in reusable scratch on the engine thread. `Format` announces clock/track metadata and native geometry. The driver-specific callback adapter publishes raw blocks internally, exposing only the normalized interface to the coordinator. `TrackId::Mic` is the v1 input, and a source never interleaves two independent track clocks on one SPSC Ring. [Architecture types](02-architecture.md) · [Recording clocks](11-v2-extensions.md)

The ordered coordinator sends a new `Arm` with its physical timestamp even while the preceding Take closes. It doubles as the old-tail cap. A gesture has one terminal capture outcome. Before dispatch a late validated physical edge can revise the pending logical fence. Duplicates are idempotent and stale controls apply only to the matching Take. `FrozenCapture` carries the settings revision and resolved input geometry/policy. `FenceReady` describes logical audio even if the writer is stalled. The agent uses a matching `CaptureClosed` notice only to schedule an optional sound for release or explicit cancel. On main, recheck that no newer gesture is armed and that the route is still closed before playing. This notice does not gate inference or dispatch. `SpoolSealed` is only the durable artifact acknowledgment; the order observed by the coordinator can differ. Ingress publishes pause intervals for DTX and the explicit-list item boundary hint ([07](07-cleanup-guards.md)).

`SpoolReader::open(lease, artifact_id, expected_digest)` validates seal/metadata and the canonical PCM digest. `range(Range<SampleIndex>)` bounds every read to the sealed extent and validates covered blocks. Live replay before seal uses the writer's readable prefix plus retained pooled blocks under the same coordinate rules. If the exact extent is unavailable or has a gap, defer and surface partial rather than substitute samples. Playback and Labs use artifact IDs, never paths. WAV is an export view. [Data leases](02b-data-ipc.md#recovery-and-retention)

## Other platforms (M7/M8)

The ring, timeline, fence, gate and spool above are unchanged. Only `MicDriver` changes. Details are settled by port spikes P1 and P2 ([12](12-spikes.md)).
- **Windows (M7):** WASAPI shared-mode capture on the selected endpoint, event-driven, on its own MMCSS "Pro Audio" thread. Device position plus QPC timestamps from `IAudioCaptureClient::GetBuffer` anchor the epoch, and `AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY` maps to a gap. `AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR` is checked **independently**: a buffer whose timestamp is flagged is never used as a clock anchor (the epoch keeps its last good anchor or, at a start, waits for a good one before `Ready`), even when no discontinuity is reported. The warm window works the same, and Windows shows its own mic-in-use indicator.
- **Linux (M8):** PipeWire. Use a native stream (`pipewire` crate) or ALSA compatibility through `cpal`, whichever passes S8-style timestamp and cold-start checks on the user's Omarchy desk. `CLOCK_MONOTONIC` anchors the stream like Hex does. Bluetooth headset-profile avoidance becomes "prefer a non-Bluetooth source" on the PipeWire node list.
- No permission prompt exists on either OS. Mic privacy toggles surface as `SourceError::Denied`.

## Optional processing and recovery

Raw capture is the default. A later opt-in noise experiment may compare local processing off ingress or AVAudioEngine voice processing. If enabling `AVAudioInputNode.setVoiceProcessingEnabled(_:)` (which can use duplex I/O), set/verify the selected device and both routes before and after enabling, start on a fresh epoch and keep the raw path selectable. Wrap any known throwing Objective-C selector in a narrow `@try/@catch` shim that returns an owned error to Rust. Fall back to raw on setup failure before acceptance. During capture seal a partial take and require a fresh gesture. Never swap raw and processed geometry mid-Take. Use the same partial-draft recovery if watchdog, device deletion, sleep, render failure or repeated timestamp discontinuity interrupts capture. [Hex voice isolation setup](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/src/voice_processing.swift#L148) · [Hex Objective-C exception guard](https://github.com/anomalyco/hex/blob/4c07a743dabbf999fad02ff882b428378067753e/native/voice_processing_guard.m#L1)

### Worked trace · six seconds into Ghostty

Illustrative: assume the first canonical sample aligns with physical down and inactive evidence covers the final 120 ms. At physical up, ingress projects to exclusive index 96,000. The last callback and filter lookahead arrive at +4 ms. `FenceReady` then admits final engine work for `[0, 96000)`. The spool continues to preserve its readable/checkpointed prefixes. Main posts at +43 ms and the deferred writer independently seals exactly 96,000 samples with its digest. [Coordinator trace](02-architecture.md#worked-trace--six-seconds-into-ghostty)

## Acceptance tests

1. Compare AUHAL and cpal using built-in, USB, external discrete channels and AirPods output, with built-in input then explicitly selected headset input. Measure the **cold T0 → first valid sample distribution** (p50/p95/p99 over at least 50 cold opens per route), actual route/profile, timestamp coverage, callback overrun and energy when closed, warm and active. Report **warm-window idle cost** (CPU, wakeups/s, energy with the input unit running and no engine) over 120 s. Confirm no global device changes, that a Bluetooth input forces the warm window off, and that an abandoned press neither starts the window nor leaves a model warm-up running.
2. Inject native-rate impulses/ramp, varied callback sizes and precise key timestamps at 44.1/48 kHz. Assert indexing, compensated alignment, CRCs and equality of canonical live and replay audio. Exact chunk boundaries, lost timestamp flags, backward timestamp, resampler drain and second press inside tail get separate fixtures.
3. Real speech near press/release, including quiet consonants and rapid restart, tests cold and warm onset, no next-take bleed, no speech fabricated by buffer padding, and retained last words. Report cut syllables and key-up → text from the same traces. Test VAD against silence, clicks, playback and quiet speech.
4. Pull the input device, change the default, change format, lock/sleep, stall writer and force Ring overflow. Ensure completed prefixes contain no hidden gaps, partials never auto-paste, and callback context is never freed while runnable. Use a fresh physical press to recover.
5. Inject abrupt kill and ENOSPC at PCM append, partial index append, checkpoint, fence trim and seal publication. Recover the longest valid accepted prefix exactly once. Verify startup removal of unaccepted provisional takes and disagreement between crash and hard-power durability claims.
6. **Rapid-start proof on live presses (R2b).** Replays of Parliq's own PCM can't show what the mic missed, so this runs on live presses with ground truth from a **synchronized continuous reference recording** (a second recorder or mic running throughout, aligned by a clap or click) or timed external playback. Sample: at least **50 cold and 50 warm** presses on the built-in mic, with scripted first words that include weak onsets ("so", "first", "hey", "three", "no"), a whole first word followed by silence ("no … ship it"), and **20 waited-for controls**. Report separately: cold first-word recall as a number, `start_coverage` correctness, onset-flag precision and recall, and known missing onsets. Gates: warm first-word recall 100%; every Take whose reference shows lost speech is `partial` or flagged, with zero unmarked losses; **detector recall ≥ 90% (initial)**: of cold presses with a reference-confirmed missing onset, at least 90% show `start may be cut`; the presented listening frame (`ready_cue_us`) never precedes `Ready`. **Decision rule:** if more than **initial** 10% of cold rapid-start presses on the built-in mic lose or flag the first word, the warm-window default goes back to the user with that number ([15](15-decisions.md)).
6b. **Coverage fixtures.** Inject a warm ring gap, a stale epoch after a route change, a delayed `Arm` older than the ring, and a cold open; each must produce `partial` with the right cause and `start_uncovered_us`.
6c. **Lead-in parity.** For the same Take, the live session, crash recovery, History re-run and the worker must produce identical front-end frames, the same retained first token and the same timestamp map.
7. Replay a 15 min latched take under bounded buffers, checkpoint pressure and late controls, then test first and last editor insert. Report long-take and replay cost separately from the short-take speed gate. Exercise opt-in sounds and ensure a second press cannot record the first take’s stop sound.

## R2 changes
- Warm window (`audio.warm_window`, 120 s default) replaces the opt-in 10 s linger. `WarmIdle` feeds only the pre-roll ring.
- First-word hard rule, `AudioNotice::Ready` (arming → listening), `capture_start` and `ready_cue_us`.
- Onset-clip detector sets `onset_clip_suspected`. It flags and never fabricates.
- Encoder lead-in (160 ms initial) is defined here and consumed by 04/05. It's outside the Take extent.
- Steno interval handling removed. AUHAL moved behind `MicDriver` in `parliq-macos`. Windows (WASAPI) and Linux (PipeWire) driver notes added.
- S8 tests gain the cold first-valid-sample distribution, warm-window idle cost and rapid-start clips.
- R2b: start coverage (`start_coverage`, `start_uncovered_us`) for cold, ring-gap, stale-epoch and delayed-Arm starts; `Ready` carries `sample_ready_us`, and the visible `ready_cue_us` belongs to the renderer.
- R2b: stronger onset detector (two frames, noise-relative, or an early first word), shown during the take; deterministic zero lead-in on every path; Bluetooth forces the warm window off; live-press proof with a reference recording and a 10% decision rule.

## R2c changes

- Partial coverage shows the ash `✂?` glyph (not a separate `◆ cold start` item); coverage plus cause are mandatory once sealed, and recovery without evidence writes `partial` + `unknown`.
- The nudge counts only `onset_clip_suspected` takes, never on Bluetooth or with `always`; detector recall floor ≥ 90%.
- `OnsetEvidence` and `CoverageCause::Unknown` are core types, `RawBlockSinkHandle` is a platform type. WASAPI `TIMESTAMP_ERROR` is rejected independently of discontinuity.
