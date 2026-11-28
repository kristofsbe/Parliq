# 05 · Incremental Streaming, Cadence, DTX & Release Fence (Engine Side)

**Scope:** Hidden incremental decoding during speech (with display-only realtime preview), stateful Mel alignment, trained Nemotron cadence rules & S3 fallback ladder, sample-timeline-preserving encoder DTX, engine-side terminal graph & synthetic silence (linking [03-audio.md](03-audio.md) for `ReleaseFence` ownership), streaming session loop, scheduler-owned fallback replay, and calibrated token confidence/alternates propagation.

**Related docs:** [02-architecture.md](02-architecture.md) · [03-audio.md](03-audio.md) · [04-models-runtime.md](04-models-runtime.md) · [06-delivery.md](06-delivery.md) · [07-cleanup-guards.md](07-cleanup-guards.md) · [10-performance.md](10-performance.md) · [12-spikes.md](12-spikes.md) · [13-ui-design.md](13-ui-design.md)

> **Contract Ownership:**
> - Core types (`SampleIndex`, `ReleaseFence`, `AudioFrame`, `WordToken`, `Alternate`, `WordFlags`, `Transcript`, `FallbackReason`, `InferenceStats`) are owned by [02-architecture.md](02-architecture.md) §"Core types". (`DropFence` was removed with steno-tap in R2.)
> - Settings defaults (`realtime_visible = false`, display-only) and worker protocol are owned by [02b-data-ipc.md](02b-data-ipc.md).
> - The encoder lead-in signal and the first-word rule are owned by [03-audio.md](03-audio.md) §"Ready cue, start coverage and onset check". Lead-in consumption by the engine is owned by [04-models-runtime.md](04-models-runtime.md) §2.2. This doc specifies how the session loop feeds it (§6.1).
> - `ReleaseFence` policy (tail cap, active-speech extension rule, compensated coordinates, resampler group-delay wait, and no capture tones) is owned by [03-audio.md](03-audio.md) §"Clocks, release and resampling". This document specifies only the **engine side** after the fence is delivered.

---

## 1. Core Principle: Hidden Streaming & Display-Only Realtime

Priority #1 is **physical key-up → text observed in the target app** ([10-performance.md](10-performance.md)). Waiting until key-up to encode a 90-second brain dump adds 600–2,800 ms of avoidable work. Parliq therefore runs **hidden incremental decoding during speech by default**, independent of whether the visible realtime HUD toggle (`RT`) is on or off:

- **Realtime toggle (`RT`) is display-only:** Turning `RT` on or off **never changes decoding geometry, chunk size, cadence transitions, or DTX behavior**. Both modes execute the exact same `EngineSession` and produce **byte-identical** final `Transcript` output (`01-product.md` AC-9.2).
- When `RT = off` (default): `StreamUpdate` previews are discarded; zero text renders to the HUD until finalization.
- When `RT = on`: The HUD subscribes to lossy `StreamUpdate { stable_preview, tentative_preview, stable_through }` updates throttled to `≤ 160 ms` ([13-ui-design.md](13-ui-design.md)). **Final delivered text always comes from `finalize()` + `parliq-clean`**, never scraped from the HUD preview. *(If a faster-preview cadence is ever explored, it lives as an explicit Labs experiment clearly marked exempt from AC-9.2.)*

```text
Key-Down   Cold Open (or warm-     Cruise (1120 ms)       Thinking Pause (DTX,     Sprint*    Key-Up  03 ReleaseFence
  │        window pre-roll ≤300ms)                        S4-gated, timeline map)  (S3-gated)   │     (0 ms quiet /
  ▼        ┌───────────┴──────────┬──────────────┬───────┬───────────┬───────────┬───────────┬──┴──┬──120-200ms active)
Audio ─────┤ arming + first valid │ 1120ms chunk │ 320ms │ 0 ANE ops │ 160ms     │ 160ms     │tail │ term + dec +
           │ samples              │              │ flush │ (tagged   │ resume    │ drain     │wait │ clean → Paste
           └──────────────────────┴──────────────┴───────┴───────────┴───────────┴───────────┴─────┴───────────────────▶
           ◀────────────────── 100% hidden inside user speech ──────────────────────────────▶       ◀─ I1 + I2 + I3 ─▶
```
*(Per [03-audio.md](03-audio.md) (R2), the mic stays in `WarmIdle` for 120 s after a take by default (`audio.warm_window`). A warm press is ready at once and carries up to 300 ms of pre-`T0` pre-roll. A cold open captures from the first valid sample, and the HUD stays in **arming** until then. Either way the session first consumes the deterministic zero lead-in (§6.1) before the first Take sample. A start whose audio doesn't reach the press is recorded as `partial` coverage by 03.)*

---

## 2. Sample-Clock Timeline & Stateful Mel Front End

### 2.1 Ownership & Mel Kernels

The portable STFT/Mel front end is pure Rust in `parliq-audio` (it passes `check-portable`). An Accelerate/`vDSP` kernel, if S4 measures it faster, lives behind a `MelKernel` backend trait implemented in `parliq-coreml` (macOS only), never in the portable crate (R2c). **Each per-take `StatefulMelFrontend` instance is owned by `parliq-engine` on the engine thread** ([02-architecture.md](02-architecture.md)), consuming canonical PCM blocks (`i16 / 32768.0`) identically for live capture and Labs replay ([03-audio.md](03-audio.md)):
1. **Exact sample-to-frame alignment:** Every Mel frame `m` within a contiguous speech segment maps deterministically to `segment_origin + SampleIndex(m * 160)` (10 ms hop at 16 kHz) with zero implicit padding drift across chunk boundaries.
2. **Exact group-delay separation:** Resampler filter group delay is accounted for as input wait time in `parliq-audio` ([03-audio.md](03-audio.md)); `fence.fence_sample` is already in compensated canonical PCM coordinates.
3. **Zero extra Core ML dispatch:** Computing 112 Mel frames (Rust kernel, or the `vDSP` kernel on macOS) runs in **< 0.4 ms** on one M1 Pro P-core `[unverified on M1 Pro]` without allocating a `Preprocessor.mlmodelc` wrapper per hop (FluidInference's `Preprocessor.mlmodelc` is used only as the Day-1 parity reference in Spike S1).
4. **As built (M2):** `parliq_audio::mel::StatefulMel` is the front end on every Nemotron path (live, batch, replay, Labs). It computes in `f64` (real FFT through a half-length complex FFT, sparse Slaney filters) and rounds once to `f32`; its frames are bit-identical whatever the push sizes. Measured: 2.2–2.5 µs a frame on desk-1 (~0.25 ms per 112 frames); 0.21–0.43 ms per 1120 ms chunk inside the engine on a loaded mini-m4 (`bench/spikes/s4.md`). The M1 Pro run decides 0.4 ms. The `vDSP` `MelKernel` isn't built: it would only matter if the M1 Pro misses 0.4 ms (ADR on the M2 front end). The FP16 preprocessor differs from it by 0.005 mean / 0.22 max in log-mel on interior frames, and S1 ran it per chunk with zero padding at every chunk edge.

### 2.2 Exact Framing & Subsampling Math (FastConformer)

| Quantity | Value (Nemotron / Parakeet) | Formula |
|---|---|---|
| Audio sample rate | `16,000 Hz` | `1 ms = 16 samples` |
| STFT FFT / window / hop | `n_fft = 512`, `win = 400` (25 ms), `hop = 160` (10 ms) | `dither = 0.0`, Hann window, `128` Slaney log-Mel bins, `preemph = 0.97`, `log_guard = 2^-24` |
| Encoder subsampling factor | `8` (depthwise striding convs) | `1 encoder frame = 8 Mel frames = 80 ms = 1,280 samples` |
| Nemotron `pre_encode_cache` | `9` Mel frames (`90 ms`) | Prepended from previous chunk's tail (`zeros` at `SampleIndex(0)` or computed from resume ring on DTX exit) |
| Trained Nemotron EN Mel inputs (`+9` cache) | `{1, 2, 7, 14}` encoder frames (`R ∈ {0,1,6,13}`) | `8→17`, `16→25`, `56→65`, `112→121` Mel frames (**trained operating points only**) |
| Sample span of encoded frame `e` | `[frame_time_map[e], frame_time_map[e] + 1280)` | Clamped to `fence.fence_sample` on public `WordToken.samples` |

**Numerical parity rule:** `tools/convert/` exports a golden `mel_ref.npy` fixture per model family. Unit tests assert `max_abs_diff(rust_vdsp_mel, ref_mel) < 1e-4` (explicitly respecting each manifest's `feature_norm`: `none` for streaming Nemotron vs per-utterance norm for offline Parakeet Ultra).

---

## 3. Streaming Cadence Rules & S3 Fallback Ladder

### 3.1 Cache-Aware Streaming (Nemotron EN & Nemotron 3.5 Multilingual)

Nemotron's chunk size is **not** an arbitrary tensor length — it is the trained attention right-context parameter `att_context_size`:
- **Nemotron EN (`nvidia/nemotron-speech-streaming-en-0.6b`):** trained exclusively on `att_context_size = [70, R]` with **`R ∈ {0, 1, 6, 13}`** → **`{1, 2, 7, 14}` encoder frames (`80 / 160 / 560 / 1120 ms`)**.
- **Nemotron 3.5 Multilingual (`nvidia/nemotron-3.5-asr-streaming-0.6b`):** trained on `att_context_size = [56, R]` with **`R ∈ {0, 1, 3, 6, 13}`** → **`{1, 2, 4, 7, 14}` encoder frames (`80 / 160 / 320 / 560 / 1120 ms`)** (FluidInference Core ML ships `560 / 1120 / 2240 / 4480 ms` LAYERPOS bundles).

**Day-1 Bootstrap (`FluidInference` `encoder-v2`):** Because FluidInference's v1 `encoder_int8` ran on CPU on M2 and its repo ships only `560 / 1120 / 2240 ms`, Day-1 runs **`encoder-v2/{560,1120}ms/encoder_int8_v2.mlmodelc`** at a fixed trained cadence (`560 ms` or `1120 ms`, selected by S1/S2 speed measurements) with `EncoderState::ExplicitPingPong` and contiguous streaming (no mid-take switching yet).

**Target S3-Gated Multi-Cadence Schedule (identical for `RT = off` and `RT = on`):**

| Cadence State | Trained `att_context` | Chunk Size | Mel Input (`+9` cache) | Encoder Frames | When Active | Gate |
|---|---|---|---|---|---|---|
| **`Cruise`** | `[70, 13]` (or `[70, 6]` if S3 fallback c) | **1120 ms** | `112 + 9 = 121` | `14` | Sustained speech (regardless of `RT`) | Day-1 (`encoder-v2`) / S3 |
| **`Sprint`** | `[70, 1]` | **160 ms** | `16 + 9 = 25` | `2` | Trailing silence `≥ 200 ms` (approaching pause or release) or post-DTX resume | **S3-gated** |
| **`PausedDtx`** | Frozen state | **0 ms** | — | `0` | Silence after `320–400 ms` trailing flush | **S4-gated** (exact time-map tests) |

#### Mid-Take Cadence & `MLState` Fallback Ladder (Enforced by Spike S3)

NVIDIA documents selecting `att_context_size` per stream, not switching it mid-take, and Core ML's `MLState` cross-function handoff + M1 1st-gen ANE placement are unverified until S3. If any S3 gate fails ([12-spikes.md](12-spikes.md) S3), Parliq drops deterministically down this ladder:

1. **Primary (S3 target):** Multi-function `.mlmodelc` with shared `MLState`, switching across trained points `Cruise [70, 13]` ↔ `Sprint [70, 1]` + trained terminal buckets `{1, 2, 7, 14}`.
2. **Fallback (a) — `ExplicitPingPong` caches:** If cross-function `MLState` fails, leaks RSS `> 1.1×`, or falls back to CPU on M1 ANE, keep the same trained functions using plain explicit `MLMultiArray` cache I/O (100% portable across functions).
3. **Fallback (b) — Single function with `EnumeratedShapes`:** If multi-function loading duplicates weights in RAM, export one encoder function with Core ML `EnumeratedShapes` restricted strictly to `{1, 2, 7, 14}` encoder frames.
4. **Fallback (c) — Fixed 560 ms + DTX only:** If mid-take mixed-cadence switching degrades WER/CWER by `> 0.2 pt` vs fixed `[70, 13]`, disable `Sprint` switching and run a single fixed **`560 ms` (`[70, 6]`)** cadence (or `1120 ms`) with `PausedDtx` and trained terminal flush only — or select **Parakeet Unified** if it wins the S2/S4 speed + footprint matrix.

#### Transition Rules & Hysteresis (When S3 Cadence Switching Is Enabled)

```mermaid
stateDiagram-v2
    [*] --> Cruise : Speech onset detected (gate active >= 60 ms)
    Cruise --> Sprint : Trailing quiet >= 200 ms
    Sprint --> Cruise : Sustained speech >= 320 ms AND time_in_sprint >= 480 ms
    Sprint --> PausedDtx : Quiet persists >= 360 ms total (after 320-400 ms trailing flush)
    PausedDtx --> Sprint : Speech onset >= 40 ms (tagged resume ring, 0 duplicate samples)
    Cruise --> Terminal : ReleaseFence delivered
    Sprint --> Terminal : ReleaseFence delivered
    PausedDtx --> Terminal : ReleaseFence delivered (0 ms synthetic silence needed)
```

### 3.2 Buffered Streaming Alternative (Parakeet Unified EN 0.6B)

If Spikes S2/S4 select **Parakeet Unified EN 0.6B**, streaming uses one fixed `[L, C, R]` tier (unchanged by `RT`):
- S2 benchmarks **`70_2_2`** (320 ms lookahead, 10× RTFx), **`70_7_1`** (640 ms, 27×), **`70_7_7`** (1120 ms, 33×), and **`70_13_13`** (2080 ms, 65.9×) on paced short & long takes so the lowest-lookahead tier that satisfies latency + footprint + accuracy floors is chosen.
- **Exact chunk-boundary flush rule (Hex `transcribe.cpp`):** On `finalize()`, fold any pending PCM plus retained right-context audio into one final buffered window even when total samples land on an exact chunk boundary; append `400 ms` synthetic trailing silence (`6,400` zero samples) separately from lookahead padding, and clamp public `WordToken.samples` to `fence.fence_sample`.

---

## 4. Encoder DTX on the Original Sample Timeline

Rambly brain dumps spend 15–40% of hold duration in silent pauses. **Contiguous streaming is the Day-1 baseline**; encoder DTX is enabled only after passing exact splice, onset/fricative, multi-pause timestamp, and zero-duplicate-sample tests in Spike S4.

### 4.1 Speech Activity Ownership (`parliq-audio` vs. `parliq-engine`)

- **`parliq-audio` ingress (`SpeechActivity`):** Owns the fast 20 ms causal speech-band energy gate (DC-removed 300–3,400 Hz RMS vs. running 10th-percentile noise floor $N_{10}$, with weak speech `≥ +12 dB` above $N_{10}$ down to `−66 dBFS`). This single ingress signal drives the HUD level meter, **`ReleaseFence`**, the cold-start onset-clip check and pause intervals ([03-audio.md](03-audio.md)).
- **`parliq-engine` (`DtxGate`):** Consumes the same ingress speech-activity flags for v1 pause skipping (zero extra model loaded at startup). **Silero VAD v6.2** (`~1.2 MB`) is optional and staged behind Spike S4 — enabled *only* if S4 shows the energy/noise-floor gate causes DTX splice or onset errors on noisy clips (and never overrides `parliq-audio`'s `ReleaseFence` gate until validated).

### 4.2 Exact Sample-Timeline & Zero-Duplicate DTX Specification

Every sample in a Take has a unique monotonic `SampleIndex` on `[0, fence_sample)` identical to canonical `Spool` (`03-audio.md`). DTX must **never** drift word timestamps or re-encode samples that were already encoded before a pause:

1. **Explicit frame-to-sample map (`frame_time_map: Vec<i64>`, signed internal timeline; R2c):**
   - Instead of computing `frame_index * 1280` (which breaks as soon as any silence is skipped), every encoded chunk of $T_{\text{enc}}$ encoder frames pushes $T_{\text{enc}}$ exact `SampleIndex` entries into `frame_time_map`:
     $$\text{frame\_time\_map}[e_0 + k] = \text{chunk\_start\_sample} + 1280 \cdot k \quad (0 \le k < T_{\text{enc}})$$
   - `WordToken.samples` always resolves a piece at `(start_frame, frame_span)` to:
     $$\big[\text{frame\_time\_map}[\text{start\_frame}],\; \min(\text{frame\_time\_map}[\text{end\_frame} - 1] + 1280,\; \text{fence\_sample})\big)$$
   - The map and every internal origin are **signed `i64` sample offsets** relative to `SampleIndex(0)`, because lead-in frames sit at negative offsets (§6.1). They are converted to the unsigned `SampleIndex` exactly once, on output, by dropping pieces that end at or before 0 and clamping a straddling start to 0.
   - Timestamps stay exact on the original take timeline across arbitrarily many thinking pauses, preserving cleanup S8 paragraph pause detection and explicit-list item boundaries ([07](07-cleanup-guards.md)).
2. **Pause entry (`dtx_last_encoded_sample`):**
   - After quiet offset is detected, continue feeding **320–400 ms** of real post-speech audio (so FastConformer + RNN-T emits the final word and punctuation), flushing any partial chunk up to an exact encoder-frame boundary `dtx_last_encoded_sample: SampleIndex` (exact end-exclusive coordinate of the last sample fed into the encoder).
   - Transition to `PausedDtx`: freeze `EncoderState` and `DecoderState` untouched, issue **0 ANE dispatches**, and keep a circular **resume ring** of the latest `250 ms` (`4,000` samples: `160 ms` speech pre-roll + `90 ms` pre-encode cache context) tagged with exact `[ring_start, ring_end)` `SampleIndex` bounds.
   - **Ring sizing (binding):** retain at least 250 ms plus the qualified maximum delay from the onset coordinate to its delivery to the engine. Before restarting, prove that the required context and unencoded suffix are present in the ring or the exact live PCM reader. If either is missing, invalidate the DTX session and request the scheduler's one fenced replay. Count cache context separately from newly encoded frames.
3. **Pause exit (zero duplicate samples, exact pre-encode cache):**
   - When speech re-onset is detected at `onset_sample`, compute the exact non-overlapping resume origin:
     $$\text{resume\_start} = \max\big(\text{onset\_sample.saturating\_sub}(2560),\; \text{dtx\_last\_encoded\_sample}\big)$$
   - Clamping to `dtx_last_encoded_sample` guarantees **zero already-encoded silence is ever re-encoded**, even if speech resumes 40 ms after entering `PausedDtx`.
   - Rebuild the `9`-frame (`90 ms` = `1,440`-sample) `pre_encode_cache` cleanly from the `1,440` samples in the resume ring immediately preceding `resume_start` (falling back to the saved pre-pause `pre_encode_cache` if `resume_start == dtx_last_encoded_sample`), reset `mel_fe` phase to `resume_start`, and record `chunk_start_sample = resume_start` into `frame_time_map`.
4. **Always reversible:** Canonical `Spool` (`takes/<id>/audio.pcm`) records every sample continuously without DTX gaps, so fallback replay (§7) and History playback always have the exact original recording.

**Required S4 DTX gate tests:** (a) voiceless plosive/fricative re-onset (`/p/`, `/t/`, `/k/`, `/s/`, `/f/`) after pauses of 50 ms, 400 ms, 2 s, and 10 s; (b) `WordToken.samples` drift `≤ 1` encoder frame (`80 ms`) after 5 pauses vs. contiguous streaming; (c) assertion that every encoded `SampleIndex` interval is strictly increasing and disjoint (`prev_end <= next_start`); (d) late/slow audio frames arriving out-of-cadence.

---

## 5. `ReleaseFence` & Engine-Side Terminal Graph

### 5.1 Fence Ownership (`03-audio.md`)

[03-audio.md](03-audio.md) §"Clocks, release and resampling" is the **sole owner** of `ReleaseFence`:
- Physical `CGEventGetTimestamp` calibrated to the HAL clock → compensated exclusive PCM coordinate `fence.fence_sample` (resampler group delay is wait time in `parliq-audio`, **never added** to `fence_sample`).
- Quiet release (proven silence in the 120 ms before key-up) → `0 ms` acoustic tail wait.
- Active speech at release → 120 ms base tail, extending in 20 ms frame steps **only** for a speech run already active in the last 80 ms before key-up, capped at **200 ms initial** (`400 ms` tested solely as a Spike S4 comparison arm).
- **No audio feedback during capture or tail.** Sounds default off. When enabled, 03 schedules the stop sound or cancel click after capture and the mic route close. Later gesture or route activity suppresses the pending cue.

On physical key-up, the coordinator notifies the engine immediately (so S3-capable sessions can enter `Sprint` while the fence resolves), then delivers the final `ReleaseFence` to `EngineSession::finalize(fence)`.

### 5.2 Short Terminal Graph & Synthetic Trailing Silence (Engine Side)

Releasing mid-`Cruise` chunk would otherwise pad a few frames of leftover audio up to `1120 ms` (14 encoder frames), wasting post-release ANE latency.

When `finalize(fence)` runs:
1. Consume canonical audio strictly up to `fence.fence_sample` (splitting any spanning `PcmBlock` at `fence.fence_sample`; if late control caused online consumption past `fence.fence_sample`, the scheduler rejects online output and runs the exact-fence replay per [03-audio.md](03-audio.md) and §7).
2. Flush `mel_fe` through `fence.fence_sample`.
3. Append synthetic trailing silence (`model_trailing_silence_ms = 320 ms` = `32` Mel frames = `4` encoder frames, or `0 ms` if the session was already in `PausedDtx` after its pause flush) **purely inside the engine** so RNN-T emits the final word and punctuation without extending the persisted `ReleaseFence` or Spool.
4. Drain remaining Mel frames through the smallest **trained** terminal bucket (`{1, 2, 7, 14}` encoder frames) + `valid_len` mask:

| Remaining Encoder Frames (`ceil((rem_mel) / 8)`) | Selected Trained Bucket (`att_context`) | Total Input Mel (`+9` cache) | Encoder Frames Produced |
|---|---|---|---|
| `1` (≤ 80 ms) | `step_terminal_1` (`[70, 0]`) | `8 + 9 = 17` | `1` (masked by `valid_len`) |
| `2` (≤ 160 ms) | `step_terminal_2` (`[70, 1]`) | `16 + 9 = 25` | `2` (masked by `valid_len`) |
| `3 ..= 7` (≤ 560 ms) | `step_terminal_7` (`[70, 6]`) | `56 + 9 = 65` | `7` (masked by `valid_len`) |
| `8 ..= 14` (≤ 1120 ms) | `step_terminal_14` (`[70, 13]`) | `112 + 9 = 121` | `14` (masked by `valid_len`) |
| `> 14` | Loop `step_cruise` (`14`), then smallest bucket | — | Exact remainder |

*(On Day-1 FluidInference `encoder-v2`, which ships only `7` and `14` encoder-frame exports: qualify the export's actual length/mask interface and reference parity in S1, and use a padded terminal path only after that check. If the export can't finalize that extent with parity, use one fenced replay or fail that adapter's streaming qualification. S3 may later deliver buckets `1` and `2`.)*

**As built (M2, Day-1 `encoder-v2` 1120 ms only):** the engine loads the 14-frame encoder alone, so the terminal path appends at least `TRAILING_SILENCE_MS = 320` of digital silence through the same stateful mel and pads with digital silence (not masked frames) to the chunk boundary; `mel_length` is always the full 121. The tail is one encoder call when `tail + 320 ms ≤ 1120 ms` and two otherwise (35 of 50 mid-speech cuts needed one on the say fixtures). Live and batch run the identical terminal, so they agree word for word. On 50 releases cut mid-speech with no fence tail, 320 ms leaves out the word the cut went through in 2 cases against a full extra chunk of silence, and 640 ms doesn't do better (`bench/spikes/s4.md`); the real gate is S4's 20 rapid-release clips on the M1 Pro.

All emitted `WordToken.samples` endpoints are clamped to `min(token_end, fence.fence_sample)`.

---

## 6. Incremental Session Loop & Stable/Tentative Preview

### 6.1 `NemotronStreamSession` Outline

```rust
pub struct NemotronStreamSession {
    engine: Rc<CoreMlNemotronEngine>,      // owner-local: the engine lives on the engine thread (04 `begin_session(self: Rc<Self>)`)
    enc_state: EncoderState,               // MLState (S3) or ExplicitPingPong (Day-1 / fallback)
    dec_state: DecoderState,               // 2-layer LSTM (h, c) + optional word checkpoints
    dec_scratch: DecoderScratch,           // Pre-allocated logits buffer
    mel_fe: StatefulMelFrontend,           // portable Rust mel, optional vDSP MelKernel on macOS (engine thread)
    pre_encode_cache: Vec<f32>,            // [128 * 9] tail of previous chunk's mel
    pending_mel: VecDeque<[f32; 128]>,     // Unencoded 10 ms mel frames
    pending_mel_origin: i64,               // signed sample offset of pending_mel[0] (negative during lead-in)
    frame_time_map: Vec<i64>,              // encoded frame index -> signed sample offset; clamped to SampleIndex once, on output
    emitted_pieces: Vec<DecodedPiece>,     // Decoded pieces so far
    enc_frame_ring: Vec<f32>,              // Optional FP16 ring for staged rescoring (25.6 KiB/s)
    cadence: StreamCadence,                // Independent of RT toggle
    dtx_gate: DtxGate,                     // Ingress SpeechActivity (contiguous until S4 DTX gate)
    bias: CompiledBias,                    // Offline/chunk shadow trie
    last_preview_emit_ns: u64,
}
```

**Note on `enc_frame_ring` memory:** At 12.5 encoder frames/s × 1,024 dims × 2 bytes (FP16), retaining encoder frames for staged post-decode rescoring costs **25.6 KiB/s** (~**3.0 MiB** for a 2-minute take, freed immediately on `finalize`), and is allocated *only* when staged rescoring is enabled and `bias.has_terms()`.

**On `push_lead_in()` (once, before the first `push`; R2 first-word rule, deterministic since R2b):**
1. Generate `lead_in_samples = lead_in_ms × 16` digital zeros (**initial** 160 ms = 2,560 samples, from the frozen manifest; 04 §2.2) and feed them through `mel_fe` and the normal chunk path, at the current cadence. Real pre-roll is never used here: it's already inside the Take from `SampleIndex(0)`. Live, batch, recovery, re-run, worker and Labs sessions therefore see identical input (03 acceptance test 6c). Encoder caches and the pre-encode mel tail are primed, so the first Take sample is never the first frame the encoder sees.
2. Set the timeline origin so that `frame_time_map` entries for lead-in frames are **negative offsets** relative to `SampleIndex(0)`. Internally that's the signed `i64` map of §4.2, converted to `SampleIndex` only once, on output. The `frame_time_map` formula above is unchanged, with `chunk_start_sample = -lead_in_samples` for the first chunk.
3. On output (`finalize` step 4 and previews), drop a word only when its last frame's chunk saw nothing but lead-in zeros (`lead_in_words_dropped` trace counter); a straddling word starts at 0, and a word emitted wholly on lead-in frames of a chunk that holds take audio is kept with no sample range (04 §2.2: the encoder emits the first token before the onset). DTX never engages inside the lead-in.
4. **First-word timing (R2b).** As soon as the first non-dropped word's start is stable on the Take timeline, `first_word_start()` returns it; the engine owner forwards it once as `FirstWordTiming` to the coordinator. 03's onset-clip rule uses it (first word ≤ 160 ms after the first valid sample on a cold start). It's usually known within the first chunk or two, so the HUD can show `start may be cut` during the take. Batch sessions report nothing separately: `finalize` consumes the session, so the coordinator derives the timing from the returned `Transcript`'s first non-dropped word. A daily worker sends it as the generation-tagged `FirstWordTiming` message (02b worker protocol), independent of any preview subscription.

**On `push(frame: AudioFrame<'_>)`:**
1. Update `dtx_gate` from ingress speech activity (if DTX is enabled and in `PausedDtx` after trailing flush, append `frame` to the tagged resume ring and return `Ok(None)` with 0 Mel/ANE work).
2. Feed `frame` into `mel_fe` → append 10 ms Mel frames to `pending_mel` (preserving `pending_mel_origin`).
3. Pick `chunk_mel` strictly from `self.cadence` (never from `RT`: `112` in `Cruise`, `16` in S3-enabled `Sprint`, or `56` in fixed-560 ms fallback/Day-1).
4. While `pending_mel.len() >= chunk_mel`:
   - Assemble `[1, 128, 9 + chunk_mel]` from `pre_encode_cache` + `chunk_mel` frames; copy last 9 frames into `pre_encode_cache`.
   - Dispatch ANE encoder inside `objc2::rc::autoreleasepool` → `enc_out [T_enc, 1024]`.
   - Record `T_enc` exact `SampleIndex` entries into `frame_time_map` starting at `pending_mel_origin`, and advance `pending_mel_origin`.
   - Run `decode_transducer_chunk(...)` ([04-models-runtime.md](04-models-runtime.md) §4.2) → appends `DecodedPiece`s.
5. If a preview subscriber is attached and `now_ns - last_preview_emit_ns >= 160_000_000`: build `StreamUpdate` (§6.2) and return `Ok(Some(update))`.
   *As built (M6b, ADR "Realtime preview as built"):* `push` returns `Ok(None)`; the engine thread calls the read-only `EngineSession::preview(&self)` after a push, only for live dictation sessions while the RT toggle subscribes (`EngineHandle::set_preview`), at most every 160 ms per take.

**On `finalize(self: Box<Self>, fence: ReleaseFence)`:**
1. Flush `mel_fe` through `fence.fence_sample` + synthetic trailing silence (§5.2).
2. Drain `pending_mel` through the smallest trained terminal bucket + `decode_transducer_chunk`.
3. Optionally run staged post-decode acoustic forward rescoring (`04` §8.2) if enabled.
4. Detokenize `emitted_pieces` → `Transcript` with exact `byte_range`, `frame_time_map`-mapped `samples` (clamped to `fence.fence_sample`), calibrated `confidence: Option<f32>`, `alternates`, and `WordFlags`.
5. Release `enc_state`, `dec_state`, `dec_scratch`, `enc_frame_ring` (`madvise(MADV_FREE_REUSABLE)` on arenas) and return `Transcript` to the scheduler.

### 6.2 Stable vs. Tentative Preview

- **Stable preview (`stable_preview`, rendered in `paper`):** Completed words ending at least 1 word (or 160 ms) behind the current encoder cursor (cache-aware Nemotron), or inside the left+chunk slice before right lookahead (buffered Parakeet Unified). Called **stable preview** (not immutable) because finalization, vocabulary rescoring, or cleanup can revise trailing tokens.
- **Tentative preview (`tentative_preview`, rendered in `ash`):** The trailing unfinished word / right-lookahead tail.
- The encoder **never resets** mid-take, which avoids context loss. (Steno-tap and its `DropFence` preview were removed in R2.)

---

### 6.3 Other platforms (M7/M8)

On Windows and Linux the session above runs with `parliq-ort` instead of Core ML ([04](04-models-runtime.md) §5). It's the same `EngineSession` trait, the same `StatefulMelFrontend` (a portable Rust FFT path where `vDSP` isn't available), the same `frame_time_map`, lead-in, DTX, cadence rules and fallback policy. Only the encoder dispatch in step 4 changes: an ORT `Session::run` with explicit cache-tensor inputs and outputs (or a qualified buffered window) replaces the ANE call and `MLState`, run on the engine thread that owns the session. Cache-aware ORT exports at the trained operating points are port spike P1 `[unverified]`. P1's outcome order is owned by 04 §5: ORT streaming, then whole-take ORT CPU through the scheduler's `transcribe_batch` path (§7) with the same zero lead-in, then `transcribe.cpp` in a daily worker only if ORT fails entirely.

**As built (desk-1, M8 groundwork):** `OrtNemotronSession` runs this loop over the sherpa-onnx cache-tensor export (1120 ms chunks, explicit `cache_last_channel`/`cache_last_time`/`cache_last_channel_len`), on the CPU EP or the CUDA EP, and answers `EngineSession::preview` with the same read as the Core ML session (`StreamUpdate::from_words`, shared). Through the capture owner and the engine thread at real-time pace, previews change once per encoder chunk (1,129 ms p50) and release pays only the last chunk, flat from 1 s to 69 s takes (`perf ort-stream`, 10 §3.1d; numbers in 04 §5). The CPU EP's release is one INT8 chunk (64.9 ms mean on desk-1), so a shorter trained export (560 ms) or 05 §5.2's terminal buckets are the CPU path's next lever.

## 7. Scheduler-Owned Whole-Clip Fallback Policy

Because canonical PCM (`takes/<id>/audio.pcm` + `blocks.idx`) is spooled continuously ([03-audio.md](03-audio.md)), streaming is fail-safe. **The `InferenceScheduler` owns fallback replay**, enforcing three hard invariants:
1. **Bounded attempts:** At most **1 fallback replay attempt per Take** (no retry loops).
2. **Exact fenced extent:** Replay reads exactly `[0, fence.fence_sample)` using 03's live prefix reader and retained pooled blocks, or the sealed reader when available, and replaces the stream output with one full `transcribe_batch` pass (never splicing an unverified tail). If the exact range can't be read, defer the Take. *As built (M2):* the engine thread keeps the live take's samples as canonical `i16` (exact, 1.9 MiB a minute, freed at `finalize`/`cancel`) and replays from that copy, because the spool stops checkpointing at key-up and its tail isn't on disk when the fence arrives. A session refuses its result with `EngineError::Replay(reason)`; a backend error during the take maps to `BackendRecovery`. A take whose copy isn't contiguous isn't replayed.
3. **Ordered-output deadline wins:** The coordinator closes automatic dispatch eligibility at the deadline measured from logical `FenceReady` (02 "Initial tunables"). A late result becomes a `Draft` only if no post started. Persistence and a stuck backend call can't extend eligibility.

| `FallbackReason` ([02-architecture.md](02-architecture.md) §"Core types") | Exact Condition | Scheduler Action |
|---|---|---|
| `FenceOvershoot` | Online session already consumed samples past the final `fence.fence_sample` (e.g., rapid second press or late stop control, [03-audio.md](03-audio.md)) | Reject online transcript; run 1 exact-fence `[0, fence_sample)` `transcribe_batch` replay |
| `MissingTerminalOutput` | `finalize()` yields empty/whitespace despite ingress `SpeechActivity ≥ 250 ms`, active speech in final `600 ms` with last timed token `> 900 ms` before `fence_sample`, or terminal timeout approaching the ordered-output deadline | Run 1 exact-fence `[0, fence_sample)` `transcribe_batch` replay (or close auto-paste eligibility at deadline and recover via batch to Draft) |
| `StreamingMismatch` | Buffered streaming drift (Parakeet Unified exceeds verified streaming stability cap / chunk cursor mismatch) or incremental-vs-fenced state mismatch | Run 1 pause-segmented `transcribe_batch` replay over `[0, fence_sample)` |
| `InvalidAlignment` | Non-monotonic or out-of-range encoder frame/sample alignment detected during chunk drain | Run 1 exact-fence `[0, fence_sample)` `transcribe_batch` replay |
| `InsufficientOnset` | Cold-open onset anomaly or truncated initial window flagged by ingress/engine coherence check (independent of 03's `onset_clip_suspected` flag, which never triggers replay because no earlier audio exists) | Preserve verified prefix; run 1 `transcribe_batch` replay over `[0, fence_sample)` if eligible |
| `BackendRecovery` | Core ML / ANE returns a runtime error (e.g., sleep/wake interruption) | Re-init session or run 1 `transcribe_batch` replay over `[0, fence_sample)` |

*(Note: `MissingClosingPunctuation` is removed from v1 defaults and kept only as a diagnostic metric in Labs.)* Every fallback records `Transcript.fallback_reason = Some(...)` in History and increments `fallback_rate` in Labs.

---

## 8. Confidence, Entropy & Alternates Propagation

Downstream cleanup (`07-cleanup-guards.md` S5 risky spellings & S6 phonetic snapping) and History uncertainty badges require calibrated per-word uncertainty signals **only when the active adapter supplies full logits**. Adapters using fused top-K or opaque backends set `emits_token_confidence = false` and emit `WordToken.confidence = None` (never inventing fake scores).

When full token log-probabilities $l_v = \log p_v$ over $V$ tokens + blank are available (e.g., `AccelerateDecoderRunner`):
1. **Per-piece normalized Shannon entropy** (`arXiv:2212.08703`, `< 5 µs`):
   $$H_t = -\frac{1}{\ln(V + 1)} \sum_{v=0}^{V} e^{l_v} \, l_v \in [0, 1], \qquad c_t^{\text{ent}} = 1 - H_t \in [0, 1]$$
2. **Margin-blended piece confidence (zero-centered on $[0, 1)$):** Let $\Delta_t = l_{(1)} - l_{(2)} \ge 0$ be the top-1 vs. top-2 log-probability margin. Because $\sigma(x) \ge 0.50$ for all $x \ge 0$, map the nonnegative margin onto $[0, 1)$ via the zero-centered logistic:
   $$c_t^{\text{margin}} = 2\sigma(\alpha \Delta_t) - 1 = \tanh\!\left(\frac{\alpha}{2}\Delta_t\right) \in [0, 1), \qquad c_t = \min\!\big(c_t^{\text{ent}},\; c_t^{\text{margin}}\big)$$
   With initial $\alpha = 1.4$ (calibrated per adapter on the S2 corpus), an exact tie ($\Delta_t = 0$) yields $c_t^{\text{margin}} = 0.0$, a narrow tie ($\Delta_t < 0.78$ nats, e.g., `"ruin"` vs `"Rune"`) cleanly pulls $c_t < 0.50$ (`LOW_CONF`), and a decisive margin ($\Delta_t \ge 3.0$ nats) yields $c_t^{\text{margin}} \ge 0.90$.
3. **Word-level aggregation:** A word composed of pieces $p_1, \dots, p_m$ receives:
   $$\text{WordToken.confidence} = \text{Some}\!\left(\min_{i=1\dots m} c_{p_i}\right)$$
   Using the **minimum** ensures a single uncertain subword inside a technical name flags the whole word as `LOW_CONF`.
4. **TDT duration anomaly (`WordFlags::DURATION_ANOMALY`):** On TDT models (Parakeet Ultra / v3), set `WordFlags::DURATION_ANOMALY` when a short token (`≤ 2` chars) consumes `≥ 3` encoder frames (`≥ 240 ms`) with $c_t < 0.70$.
5. **Alternates (`SmallVec<[Alternate; 2]>`):** Whenever $\Delta_t < 2.0$ nats and the runner-up token is non-blank, store up to 2 `Alternate { text, log_prob }` word hypotheses for Labs diagnostics (v1) and soft-decision annotations (v2).

## 9. Pause-Segmented Decode for Batch Models (ADR-109 "pause segmentation")

Batch-only models (Parakeet TDT v2/v3/Ultra and fine-tunes, Whisper, Cohere, Qwen3-ASR, SenseVoice, Granite, GigaAM) can't stream, so a whole-take decode after key-up would put the take's full length on the release path (Hex: ~450 ms release → text). Instead the take is cut at real pauses while the key is held, finished segments decode during the hold, and key-up decodes only the tail.

- **Owners.** The rule is `parliq_audio::segment::PauseSegmenter`; the engine wrapper is `parliq_engine::SegmentedEngine` around a `SegmentDecoder` (the GGUF adapter, 04 §6.2). It runs wherever the engine runs (the daily worker on macOS, Labs), so every path uses it.
- **The cut rule** (a pure function of the take's canonical samples from `SampleIndex(0)`; identical for any push size). Frames are the 03 speech gate's causal 20 ms frames on the take's epoch. A frame is *speech* when valid and above `max(0.00050, 4 · min(N10, 0.003))` of the 2 s before it. A cut goes in the middle of a run of non-speech frames when, at the run's frame end `p`: the open segment heard speech, it is ≥ 3 s long, and the run is ≥ 600 ms (≥ 300 ms once the segment is ≥ 8 s). A segment reaching 24 s is cut at the start of its quietest frame in the last 4 s. Constants after Hex's dictation pause segmenter (4c07a74).
- **Fence rule.** Each cut records `p`, the frame end that decided it. A take fenced at `F` uses exactly the cuts with `p ≤ F`: that is what a decode of `[0, F)` finds, so a cut decided in post-release audio is dropped and its segment re-decoded as part of the tail.
- **Per segment** `[s, e)`: the decoder gets the manifest's `lead_in_ms` of zeros, then the take's samples `[s, e)`. Words move to the take timeline (minus lead-in, plus `s`); a word wholly inside the lead-in is dropped. A segment is decoded when it is the take's only segment or holds a speech frame (a silent tail after a pause would make Whisper or Cohere invent text).
- **Join.** The trimmed, non-empty segment texts in order, separated by one space; byte ranges move with their text. No re-casing: a segment starting mid-sentence keeps the model's capital (the accuracy cost, ADR-109). Cleanup (07) sees the joined text.
- **Re-run and recovery.** `transcribe_batch` runs the same session over `[0, len)`, so History re-run, crash recovery, the one fenced replay and Labs produce the delivered text (`segmented::tests::live_and_batch_decode_identical_segments`). Nothing else needs storing: the rule and the lead-in come from code and the manifest.
- **Preview** (display only, §6.2): the joined finished segments as stable text, no tentative part; it changes once per segment.
- **Not segmented:** streaming adapters (Core ML / ORT Nemotron), which already do almost nothing at release.

## R2 changes
- R2b: lead-in is `lead_in_ms` of digital zeros generated by the session on every path (never real pre-roll); `first_word_start()` → `FirstWordTiming` feeds 03's onset rule during the take; §6.3 follows 04's P1 outcome order.
- Steno-tap removed: no `DropFence`, `StenoPreviewStatus` or `StenoOutcome` path, and §6.2 is now preview-only.
- New `push_lead_in` step: 160 ms initial lead-in primes the encoder, uses a signed timeline offset, drops lead-in-only words and clamps a straddling first word.
- The timeline diagram and notes now describe the 120 s warm window instead of opt-in linger.
- §6.3: the ORT streaming path at M7/M8 shares `EngineSession`. Batch fallback until spike P1 passes.

## M2 changes (as built)
- §2.1: the portable stateful mel replaces the FP16 Core ML preprocessor on every Nemotron path; no `vDSP` kernel unless the M1 Pro misses 0.4 ms.
- §5.2: Day-1 terminal is at least 320 ms of digital silence padded with silence to the 14-frame chunk.
- §6.1 step 3: the lead-in drop rule is chunk-aware; a first word emitted on a lead-in frame is kept.
- §7: the one fenced replay runs on the engine thread from its `i16` copy of the take.

## R2c changes

- Internal timeline coordinates (`frame_time_map`, `pending_mel_origin`) are signed `i64`, clamped to `SampleIndex` once on output.
- The portable mel is pure Rust; a `vDSP` kernel sits behind a `MelKernel` trait in `parliq-coreml`.
- The session holds `Rc<CoreMlNemotronEngine>`, matching 04. Batch first-word timing comes from the returned transcript; the daily worker sends `FirstWordTiming`.
