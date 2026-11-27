# 12 · Validation Spikes (S-UI, S-UI2, S1–S11, P1–P2)

**Scope:** Ordered, timeboxed engineering spikes executed before building production features. Every spike has exact measurements, quantitative pass/fail gates, and a **concrete bounded fallback** for every failure mode, recorded in `15-decisions.md`.

**Related docs:** [02-architecture.md](02-architecture.md) · [03-audio.md](03-audio.md) · [04-models-runtime.md](04-models-runtime.md) · [05-streaming.md](05-streaming.md) · [06-delivery.md](06-delivery.md) · [08-platform-build.md](08-platform-build.md) · [09-labs.md](09-labs.md) · [10-performance.md](10-performance.md) · [S-ui-spike.md](../_reviews/S-ui-spike.md)

---

## 1. Spike Philosophy & Selection Rules

1. **Measure on the real M1 Pro first:** No architectural bet (Core ML ANE execution, `MLState`, Nemotron vs Parakeet Unified, Nemotron 3.5 vs Parakeet Ultra, in-process unload reclaim, AUHAL vs `cpal`, self-signed TCC survival) is assumed until its spike passes on **MacBook Pro 14" M1 Pro, macOS 27.2.1**.
2. **Strict selection priority order:** Qualifying floors (NER, CWER, 0 clipped endings, 0 false vocabulary insertions, manifest `punctuation: full` for the daily EN engine plus the punctuation floors in S2b) filter candidates first. Among qualifying candidates, selection weighs **(1) observed release-to-text speed, (2) footprint & SoC energy, (3) remaining accuracy** — never accuracy alone.
3. **Disposable code, permanent data:** Each spike writes machine-readable JSON to `bench/spikes/sN.json`. Every failure mode has a documented bounded fallback; never polish a failing bet past its timebox.
4. **Minimal daily path first:** Timebox the core daily path (S1, S2a–b, S4, S5, S8, S9, S-UI2) before optional work (S3 custom converter if Unified already wins, S6 energy calibration, S7 Apple Speech, staged streaming rescoring).

---

## 2. Spike Dependency Graph

```mermaid
flowchart LR
    SUI["S-UI (DONE): toolkit data\nRune / GPUI / AppKit"] --> SUI2["S-UI2: Rune HUD in agent +\nready cue"]
    S8 --> SUI2

    S1["S1: objc2-core-ml +\nIndependent Adapter Qualification"] --> S2b["S2b: Rust Decoder Parity +\nSpeed/Accuracy Shootout"]
    S2a["S2a: Record Personal Corpus\n(30 EN + 10 nl-BE + 20 RR\n+ RS live presses + 25 enum/list + 50 TF)"] --> S2b
    S2b --> S2c["S2c: Offline Shadow-Trie\nVocab Biasing"]
    S2b --> S4["S4: ReleaseFence + vDSP Mel +\nDTX + End-to-End & GPU Load"]
    S2b -. "only if Nemotron wins\nor needs 160ms/terminal" .-> S3["S3: Nemotron Converter\n(MLState + Trained Buckets)"]
    S3 -.-> S4
    S1 --> S5["S5: Residency, System Reclaim\n(incl. aned), Dwell & QoS"]
    S4 --> S6["S6: Energy Attribution\n(rusage vs powermetrics)"]
    S2b -. "optional post-MVP" .-> S7["S7: Apple SpeechAnalyzer\nProbe (nl-BE & Context)"]
    S8["S8: AUHAL vs cpal + AirPods HFP +\nWarm Window + Onset"] --> S4
    S2a --> S8
    S9["S9: Self-Signed TCC +\nIndependent Perm Probes"]
    S10["S10: Paste Route x App\nFixtures (06)"]
    S11["S11: Spool Crash &\nENOSPC Injection (03)"]
    M6["after M6"] -.-> P1["P1: Windows port\n(ORT, hook, paste)"]
    M6 -.-> P2["P2: Linux/Hyprland port\n(bind, layer-shell, paste)"]
```

**Key unblocking rule:** **S4 is NOT blocked by S3.** If Parakeet Unified EN wins S2b on speed + footprint + accuracy (or if Day-1 Nemotron `encoder-v2` already meets latency gates), S4 runs immediately on the winning Day-1 adapter without waiting for custom conversion. M0 runs S1, S2a, S8 and S9 (one person does the presses, recordings and TCC grants, so "parallel" means interleaved, not simultaneous); S-UI2 starts once the M0 agent shell and the S8 capture prototype exist. **S10 and S11 move to M1** (R2b): S10 needs the M1 delivery transaction and S11 crash-tests the spool M1 builds. P1 and P2 are port spikes that start after M6 and gate M7/M8 only.

---

## 3. Detailed Spike Specifications

### S-UI · Studio & Resident Surface UI Toolkit — **DONE (25 Nov 2026), conclusion revised by R2**

- **Status:** **Complete.** Full measured report in [S-ui-spike.md](../_reviews/S-ui-spike.md) (M1 Pro, macOS 27.2.1). The measurements stand as data; R2 (ADR-026) changed what they decide.
- **Measured outcomes:**
  - **Studio — Rune:** 233 ms median window order (GPUI 232 ms), 36.5 MiB and `< 0.01%` CPU at 30 s idle (GPUI 40.0 MiB, 0.76% CPU, 120 wakeups/s), AccessKit semantic accessibility and multiline TextEdit/IME (GPUI has no accessibility tree). Quits on close → 0 MiB residual. Costs: 24.07 MiB binary with default features, 612 ms first trial, 6 git patches pinned as a unit (Hex pin `9d4b4636…`).
  - **HUD:** AppKit/CALayer 14.3 ms prewarmed reveal, +0.20 MiB, 0.60% CPU, no Metal. Prewarmed Rune overlay 18.6 ms reveal, 14.8 MiB hidden, 18.5 MiB and 5.7% CPU while animating at 30 Hz continuous presents. Lazy Rune 59.3 ms reveal; GPUI lazy 67.4 ms.
  - **Editor:** AppKit `NSTextView` passed a marked-text/AX check; Rune's `rune-kit` `TextArea` documents IME preedit, commit and candidate placement.
- **Decision after R2 (ADR-026):** **Rune for every surface** — Studio, the prewarmed HUD overlay and the lazy floating editor — because the user accepts tens of MB, and one toolkit is what makes the Windows and Linux ports cheap (Hex ships the same Rune HUD on all three OSes). The menu stays an objc2 `NSStatusItem` (Rune's `Tray` lacks macOS). **GPUI 0.2.2** remains the fallback for every Rune surface. The AppKit/CALayer HUD is kept as a measured macOS-only fallback, behind the same `HudSurface` trait, triggered by S-UI2.
- **Remaining packaged UI checks (deferred to build milestones per [08-platform-build.md](08-platform-build.md) tests 5–6 & [14-milestones.md](14-milestones.md)):** packaged process-cold Rune first frame (`10` §1.2), live IME & VoiceOver passes (Rune editor + Studio), and 5,000-row History scroll.
- **Enforcement:** `xtask lint` now allows Rune in the agent and bans optional inference runtimes from the macOS agent ([08](08-platform-build.md)).

---

### S-UI2 · Rune HUD Inside the Agent & the Ready Cue

- **Objective:** Prove that the prewarmed Rune overlay meets the HUD budgets *inside* `parliq` — with Rune owning the main thread's winit loop, the dedicated event-tap CFRunLoop thread, the objc2 `NSStatusItem` and a live capture — and that the `arming` → `listening` cue is fast and truthful.
- **Timebox:** 1.5 days (M0, after the agent shell and the S8 capture prototype).
- **What to build & measure:**
  - The production `HudSurface` on Rune: prewarmed non-activating overlay with the **bubble-level** ready states of [13](13-ui-design.md): `arming` = outline-only bubble (no fill, ash border, bars hidden), `mic starting…` after 400 ms of arming; `listening` = filled ink bubble with an ember border for 300 ms, then the normal border. Meter bars present only when the quantized level changes, capped at 20 Hz, with no continuous animation during dictation; the state changes add no presents beyond the change itself. HUD chips use Rune hit regions (the rest of the overlay stays click-through).
  - Physical key-down → `hud.first_frame` (WindowServer ordering primary, first Rune present secondary), and the two ready timestamps of [02b](02b-data-ipc.md): ingress `sample_ready_us` and renderer `ready_cue_us` (the first presented `listening` frame, read back from the renderer). WindowServer ordering can't see a state change inside an already-visible window, so `ready_cue_us` is validated against visible state by screen capture of the overlay region on a sample of trials. 100 trials per state: warm window running, cold built-in, cold USB, cold AirPods; plus trials with the main loop deliberately stalled 100–200 ms to prove `ready_cue_us` records the late frame, not the sample time.
  - Metering CPU and wakeups over 30 s of synthetic levels and of real speech; footprint and graphics/IOSurface share hidden (after 10 s), visible and animating; presents in the 10 s after hide.
  - Event-tap health while the HUD animates: tap callback p99, zero tap-disabled-by-timeout events, and Esc/hotkey suppression still observed.
  - `NSStatusItem` menu responsiveness and objc2 main-thread calls scheduled on Rune's loop.
- **Pass criteria:**
  1. HUD first frame p50 `≤ 20 ms`, p95 `≤ 24 ms`; warm `listening` (`ready_cue_us`) on the same frame.
  2. Metering CPU: `≤ 2%` of one core averaged over 30 s **passes**; `2–3%` may be tuned and accepted by ADR (fallback below); `> 3%` triggers the AppKit fallback. `0` presents and `0` UI timers while hidden.
  3. Rune HUD share `≤ 20 MiB` hidden and `≤ 24 MiB` animating, measured in the agent.
  4. `listening` never appears before the first valid sample: `ready_cue_us ≥ sample_ready_us` in 100% of trials, and screen capture agrees with `ready_cue_us` within one frame; cold `ready_cue_us` recorded per device for S8's budget.
  5. `0` tap timeouts; tap callback p99 unchanged (`≤ +10%`) vs the HUD hidden.
- **Bounded fallbacks:**
  - *Metering CPU between 2% and 3%:* lower the present cap to 15 Hz and coarsen level quantization; record the measured number as the budget in an ADR.
  - *Metering CPU `> 3%` or reveal p95 `> 24 ms` after tuning:* on macOS switch the HUD to the measured AppKit/CALayer implementation behind `HudSurface` (14.3 ms, 0.60%); Windows and Linux keep Rune. The editor and Studio stay Rune.
  - *Rune's main loop delays the tap or status item:* keep all tap work on its own thread (already the rule), move objc2 main-thread work to a scheduled Rune task, and file an issue against the pin; if it can't be fixed, run the HUD in the AppKit fallback and keep Rune for the editor and Studio only.
  - *Hidden share `> 20 MiB`:* try `release_gpu_when_hidden` on the HUD and measure whether the lazy reveal still meets 24 ms with prewarmed state; if not, accept the measured share with an ADR (the user accepts tens of MB).

---

### S1 · Rust `objc2-core-ml` & Independent Per-Adapter Qualification

- **Objective:** Qualify **each runnable Core ML adapter independently** in pure Rust (`MLComputeUnits::CPUAndNeuralEngine`, `autoreleasepool`) on M1 Pro with 0 B app Metal and zero autorelease leaks.
- **Timebox:** 1 day.
- **Adapters qualified independently (each gets its own pass/fail record):**
  1. **Nemotron EN Day-1 (`encoder-v2`):** `FluidInference/nemotron-speech-streaming-en-0.6b-coreml` (`encoder-v2/{560,1120}ms/encoder_int8_v2.mlmodelc` + `decoder_joint.mlmodelc` — mandatory `encoder-v2`, since v1 ran on CPU).
  2. **Parakeet Unified EN:** `FluidInference/parakeet-unified-en-0.6b-coreml` (`70_2_2_int8`, `70_7_1_int8`, `70_7_7_int8`, `70_13_13_int8`, and offline `_encoder_int8`).
  3. **Parakeet Ultra (`nl-BE` offline):** `FluidInference/parakeet-ultra-coreml` (`Encoder.mlmodelc`, `Decoder.mlmodelc`, `JointDecisionv3.mlmodelc`).
  4. **Nemotron 3.5 Multilingual (`nl-BE` streaming):** `FluidInference/Nemotron-3.5-ASR-Streaming-Multilingual-0.6b-CoreML` (`latin/1120ms`, `multilingual/1120ms`, `multilingual/2240ms`) — explicitly verify `nl-NL` `prompt_id` support in `latin/` vs `multilingual/` and record per-tier latency.
- **Measurements per adapter:** `MLComputePlan` preferred-placement ratios (`preferred_ane_op_pct`, `preferred_gpu_op_pct`), actual per-chunk prediction latency over 100 iterations, `proc_pid_rusage` (`RusageInfoV6`) delta between iteration 10 and 100, and `vmmap --summary` Metal check.
- **Pass criteria (per adapter):**
  1. Loads and produces valid outputs in pure Rust (`objc2-core-ml`).
  2. `MLComputePlan` reports `≥ 90%` preferred ANE ops and `0` GPU ops, **paired with** actual prediction latency confirming ANE acceleration (not silent CPU fallback; the probe requires a `≥ 2×` speedup over a `CPUOnly` load of the same encoder); `vmmap` confirms `0 B` inference Metal growth over the pre-load baseline. IOSurface is recorded, not gated: Core ML backs `MLMultiArray`/ANE I/O with it even on `CPUOnly` (ADR-035).
  3. Iteration 10 → 100 footprint delta `< 2 MiB`.
- **Bounded fallbacks for every failure:**
  - *Missing macOS 27 `objc2-core-ml` selector:* add a `≤ 150`-LOC ObjC `.m` shim via `cc`.
  - *One adapter misses ANE placement:* fail only that adapter; proceed immediately to S2b with every passing adapter.
  - *All Core ML exports miss ANE placement on M1 Pro:* verify `encoder-v2` / FP16 variant (without INT8) first; if M1 1st-gen ANE still falls back to CPU across all exports, fall back to a dedicated `parliq-worker` running `transcribe-cpp` Q8 Metal (explicitly documenting the GPU/energy trade-off ADR in `15-decisions.md`).

---

### S2a · Record Personal Voice Corpus (Runs Day 1, Parallel with S1)

- **Objective:** Capture the permanent personal corpus needed by every downstream spike and Labs scorecard.
- **Timebox:** 1 day across M0 (the live rapid-start presses are recorded during S8).
- **Deliverable:** 30 real English brain dumps (5–120 s, dense with `superwhisper`, `hex`, `inlay`, `nora vance`, `glaido`, `granola`, `omarchy`, `t3code`, `gpui`, `rune`, `sol 6.2 high`, `opus 5.5 high`, `gemini neon high`, `mbp-m1`, negations, numbers) + 10 Belgian Dutch (`nl-BE`) takes + 20 rapid-release clips (mid-word and quiet releases) + **rapid-start live presses** (owned by S8, R2b: **≥ 50 cold and ≥ 50 warm on the built-in mic**, speech beginning the instant the key goes down, scripted first words including weak onsets — "so", "first", "hey", "three", "no" — and a missing whole word followed by silence, e.g. "no ‖pause‖ ship it"; plus **20 waited-for controls** where the speaker waits for `listening`; a smaller USB/AirPods subset for per-device numbers; each press has a synchronized continuous reference recording, see S8) + **25 punctuation clips** (15 casual enumerations such as "use sol gemini and opus as subagents" and 10 explicit spoken lists such as "numbered list: …" or "number one … number two …", spoken naturally; used for the punctuation floors in S2b) + 50 term-free LibriSpeech clean clips, stored in canonical Spool format with audio-reviewed `reference_text` and recorded `key_up_offset_ms` (and `key_down_offset_ms` for rapid-start clips). (Kept local outside the public repo; synthetic/redistributable fixtures back public reproduction.)

---

### S2b · Pure-Rust Accelerate Decoder Parity & Speed/Footprint/Accuracy Shootout

- **Objective:** Validate `parliq-decode` (`AccelerateDecoderRunner` via `cblas_sgemv`) and rank all S1-qualified EN and `nl-BE` adapters on paced short and long takes.
- **Timebox:** 2 days.
- **What to build & measure:**
  - Implement `parliq-decode` (`decode_transducer_chunk` with golden tests for 0-dur, blank, exact cap, cross-chunk skip; SentencePiece Unigram tokenizer; `AccelerateDecoderRunner` testing FP32 ~36 MiB weights vs FP16+BNNS/vDSP conversion).
  - Run paced short (3–10 s) and long (60–120 s) release matrix across **all S1-qualified adapters** (including **Parakeet Unified's lowest-lookahead tiers `70_2_2` / `70_7_1` / `70_7_7`**, **Nemotron EN `encoder-v2` 560/1120 ms**, and for Dutch: **Nemotron 3.5 Multilingual** vs **Parakeet Ultra** vs **Parakeet TDT v3**).
  - Record fresh-PID `phys_footprint` peak, `aned` delta, process-billed energy, simulated release latency, NER, CWER, and clipped endings.
- **Pass criteria:**
  1. Bit-for-bit token parity vs reference NeMo / FluidAudio greedy output on LibriSpeech fixture.
  2. `AccelerateDecoderRunner` beats Core ML per-step dispatch latency cleanly (target `< 15 ms` per 10 s clip).
  3. Qualifying floor: EN winner clears `NER ≥ 97.5%`, `0` clipped endings, manifest `punctuation: full`, and the punctuation floors on the 25 S2a punctuation clips (initial): **enumeration comma recall ≥ 80%** on the 15 casual enumerations, **explicit-list hit rate ≥ 8/10** (Parliq's S5L forms the list from the model's output), **false lists 0/15**. Ranked strictly by **(1) observed release speed, (2) footprint & energy, (3) remaining accuracy**. The same punctuation floors are part of M3's exit criteria ([14](14-milestones.md)).
  4. **Deferred until after M6b (ADR-032):** Dutch winner selected between **Nemotron 3.5 Multilingual** (streaming) and **Parakeet Ultra** (offline pause-segmented) by the same floors + priority order on the 10 `nl-BE` takes.
- **Bounded fallbacks:**
  - *Weight extraction hits an undocumented layer quirk:* ship Day-1 with `CoreMlStepDecoderRunner` (`decoder_joint.mlmodelc`) while finishing extraction.
  - *Parakeet Unified beats Nemotron EN on speed + footprint while clearing floors:* promote **Parakeet Unified EN** to daily default and **skip S3** (proceed directly to S4).
  - *(after M6b)* *Nemotron 3.5 Multilingual misses `nl-BE` accuracy floor:* select **Parakeet Ultra Core ML** (`CC-BY-4.0`) as Dutch default.

---

### S2c · Offline Shadow-Trie Vocabulary Biasing

- **Objective:** Validate `parliq-decode` shadow-trie biasing (`04` §8.1) on Kristof's 30 EN dumps and 50 term-free clips.
- **Timebox:** 1 day.
- **Pass criteria:** Lifts custom-term recall **≥ +25% relative** with **0 false term insertions** on the 50 term-free clips and **≤ 1.10×** decoder time.
- **Result (M3, desk-1 ORT on 80 `say` clips, [bench/spikes/s2c.md](../../../bench/spikes/s2c.md)):** recall 4/36 → 19/36 (+375 %), 0 false insertions, 1.084× decoder time: **pass**. The personal-corpus run on the M1 Pro is still owed.
- **Bounded fallback:** If shadow-trie triggers false insertions or exceeds 1.15× decode time, tighten logit window / lower `boost_nats` (2.5 → 2.0) or rely on `parliq-clean` S5 + S6 in v1 while iterating on biasing in Labs. *(Streaming post-decode acoustic forward rescoring stays staged until S2c baseline is measured.)*

---

### S3 · Custom `tools/convert/` Nemotron Converter (`MLState` + Trained Buckets) — *Conditional*

- **Objective:** Export `nvidia/nemotron-speech-streaming-en-0.6b` (`sha: ebe59e5a8171`) with trained operating points `att_context_size = [70, R]` (`R ∈ {0, 1, 6, 13}` → `{1, 2, 7, 14}` encoder frames + `valid_len`), testing mid-take cadence switching, cross-function `MLState`, and M1 Pro precision. *(Run only if Nemotron EN is in contention after S2b; S4 does not wait on S3 if Unified wins.)*
- **Timebox:** 4–5 days.
- **Pass criteria:**
  1. **Mixed-cadence accuracy:** `Cruise [70,13] → Sprint [70,1] → DTX → Sprint → terminal` stays within **≤ 0.2 pt WER and CWER** of fixed `[70, 13]` on `golden`.
  2. **Cross-function `MLState` & ANE:** `MLState` passed across functions succeeds on M1 Pro with **≥ 95%** preferred ANE ops in `MLComputePlan` *and* verified ANE latency (`step_terminal_2` ≥ 2× faster than `step_cruise`).
  3. **Memory sharing:** Loading all functions keeps total RSS **≤ 1.1×** a single function.
  4. **Precision:** Chosen build (INT8 per-channel vs LAYERPOS mixed INT8/6-bit LUT) shrinks disk & RAM **≥ 45%** vs FP16 without slowing ANE latency by `> 10%` or degrading WER `> 0.2 pt`.
- **Bounded fallback ladder (adopted immediately on failure, [05-streaming.md](05-streaming.md) §3.1):**
  - *(a)* Cross-function `MLState` fails or falls back to CPU → **`EncoderState::ExplicitPingPong`** (plain I/O, portable across functions).
  - *(b)* Multi-function loading duplicates weights `> 1.1×` → **single function with `EnumeratedShapes`** over `{1, 2, 7, 14}` encoder frames.
  - *(c)* Mixed-cadence switching degrades WER/CWER `> 0.2 pt` → **fixed `560 ms` (`[70, 6]`) + `PausedDtx` only** (no `Sprint` switching).
  - *(d)* Custom export still loses on speed/footprint to Day-1 **Parakeet Unified EN** → adopt Parakeet Unified EN.

---

### S4 · Sample-Clock `ReleaseFence`, Stateful `vDSP` Mel, DTX, End-to-End Speed & GPU Contention

- **Status (2026-11-26): preliminary on mini-m4, M1 Pro pending.** Results and per-gate status in [`bench/spikes/s4.md`](../../../bench/spikes/s4.md); the M1 Pro run is [`bench/mbp-session-m2.md`](../../../bench/mbp-session-m2.md). The mel is the portable Rust kernel (no `vDSP` unless the M1 Pro misses 0.4 ms); DTX isn't built and contiguous streaming ships (the fallback below).

- **Objective:** Prove end-to-end release-to-observed-text latency, exact fence behavior (03's 200 ms cap), DTX timeline integrity, and zero Metal GPU contention on the winning adapter (Unified or Nemotron).
- **Timebox:** 2 days.
- **What to build & measure:**
  - Wire stateful `vDSP` Mel (`max_abs_diff < 1e-4` vs reference), `03`'s `ReleaseFence` (200 ms initial cap + explicit 400 ms comparison arm), contiguous streaming baseline, DTX timeline tests, and an **instrumented target app** measuring real physical/injected key-up → exact received text (`I0–I3`).
  - Test edge cases: rapid-release final syllables, **second-press clipping inside tail**, **late stop control + exact-fence replay**, DTX multi-pause timestamps & zero duplicate samples, **15-min latched long-take fixture** (`03` test 6 / `10` #10), and 90% Metal GEMM GPU contention.
- **Pass criteria:**
  1. **Headline end-to-end (`I0+I1+I2+I3`, warm takes ≤ 120 s):** **p50 ≤ 150 ms, p95 ≤ 300 ms** on observed exact text.
  2. **Post-fence ASR (`I1`):** **p50 ≤ 50 ms, p95 ≤ 85 ms**; quiet dispatch (zero captured tail; physical key-up → native paste dispatch, `I0+I1+I2`) **p50 ≤ 65 ms, p95 ≤ 110 ms**; **0 blocking `fsync`** on paste critical path.
  3. **0 clipped final syllables** across the 20 rapid-release fixtures; second-press clipping & exact-fence replay pass 100%.
  4. Under 90% Metal load: **≤ +10% p50 / ≤ +15% p95** latency degradation.
  5. **DTX gate:** `≤ 1` frame timestamp drift after 5 pauses, `0` duplicate encoded samples, `0` clipped re-onset plosives/fricatives.
- **Bounded fallbacks:**
  - *Rapid-release clips lose final syllables at 200 ms cap:* evaluate the 400 ms comparison arm or raise `base_tail_ms` (120 → 160 ms) and update `03` + `15-decisions.md`.
  - *DTX fails onset or timestamp tests:* ship v1 with **contiguous streaming** (DTX off by default, kept behind a Labs flag until fixed).
  - *Pre-paste `I1` exceeds 50/85 ms on winning model:* test lower-lookahead Unified tier or fixed 560 ms Nemotron; if headline `≤ 150/300 ms` still holds, record revised `I1` planning allocation.

---

### S5 · Memory Residency, System Unload Reclaim (incl. `aned`), Dwell Tuning & QoS

- **Objective:** Measure full **system** memory reclaim on `Warm → Parked`, decide in-process Core ML vs. daily `parliq-worker`, tune the **3 min** warm-dwell default from measured reload times, and verify pressure/QoS handling.
- **Timebox:** 1 day.
- **What to build & measure:**
  - Cycle `Parked → Loading → Active (10 takes) → Warm → Parked`, sampling `parliq` `phys_footprint` + `ri_neural_footprint`, **`aned` daemon `phys_footprint` delta**, and `vm_stat` wired/compressed delta.
  - Measure `Parked → Active` OS page-cache reload latency (p50/p95) and compare short-utterance latency vs. idle occupancy across `0 / 60 / 180 / 300 / 600 s` dwells.
  - Trigger `sudo memory_pressure -S -l warn` and `taskpolicy -b` (`PRIO_DARWIN_BG`) self-checks.
- **Pass criteria:**
  1. Initial `Parked` `parliq` footprint: **≤ 45 MiB** including the prewarmed Rune HUD (`0 B` inference Metal); `Active` peak **≤ 475 MiB** (`Warm ≤ 400 MiB`) — the R2 budgets in [10](10-performance.md).
  2. `Warm → Parked` reclaims **≥ 80%** of system model footprint (`parliq` + `aned` delta) within **2 s**, leaving `parliq` **≤ 45 MiB** (hard) after unload.
  3. Apply the reload gates in [10-performance.md](10-performance.md) §1.2. Reassess the 3-minute default using reload cost hidden within short speech and measured time spent Warm.
  4. `DispatchSourceMemoryPressure` (`NORMAL | WARN | CRITICAL`) and `PRIO_DARWIN_BG` self-check pass 100%.
- **Bounded fallbacks for every outcome:**
  - *In-process unload leaves `parliq` between 45 and 120 MiB (or `< 80%` reclaim):* move `CoreMlEngine` into a dedicated daily **`parliq-worker`** process behind `SpeechEngine`, and time end-to-end spawn + reload + pipe overhead; adopt worker if it stays inside the `≤ 150/300 ms` speed bar.
  - *Worker reload adds unacceptable latency OR `aned` retains OS-managed pages even after worker exit:* keep the faster route, document the exact OS-attributed `aned` floor in `10-performance.md` & `15-decisions.md`, and explicitly revise the `Parked` budget ADR rather than masking it.
  - *Cold/warm reload exceeds short speech (> 400 ms):* raise default warm dwell (e.g., 5–10 min) and document in `15-decisions.md`.

---

### S6 · Energy Attribution Calibration (`proc_pid_rusage` vs. `powermetrics`)

- **Objective:** Calibrate `ri_energy_nj` (process-billed energy) against NUL-separated `powermetrics` raw & baseline-subtracted SoC Joules, verify the ANE energy advantage over the ORT CPU arm (the M5 comparison backend; `transcribe-cpp` Metal is deferred past M6b by ADR-032), and measure display-only `RT` delta.
- **Timebox:** 0.5 day.
- **Pass criteria:**
  1. Fresh worker PID per candidate; exact correlation ratio `ri_energy_nj / SoC_Joules` documented for ANE vs the ORT CPU arm.
  2. Core ML ANE (`RT = off`) consumes **≥ 30% fewer net SoC J/min** than the same model on `backend-ort` CPU on identical takes (re-run against `transcribe-cpp` Metal Q8 once that backend lands after M6b), staying **≤ 18 J/min** net SoC.
  3. Display-only `RT = on` SoC delta is **≤ +5%**.
- **Bounded fallbacks:**
  - *`ri_energy_nj` under-reports ANE draw:* keep Labs UI labeled **`Process-billed mJ/min`** and treat `cargo xtask perf --powermetrics` as authoritative SoC energy.
  - *ANE energy is not lower than the ORT CPU arm:* inspect `MLComputePlan` + Instruments Neural Engine for silent CPU fallback and re-evaluate precision from S3.

---

### S7 · Apple `SpeechAnalyzer` (`SpeechTranscriber`) Probe — *Optional, Post-MVP*

- **Objective:** Probe macOS 26/27 `SpeechTranscriber` behind `--features backend-apple-speech` for `nl-BE` support, `AnalysisContext.contextualStrings` effect, Speech TCC permission requirements, and combined app + OS daemon memory.
- **Precondition (R2b):** runs **only if a Rust-callable path exists without Swift** (a supported Objective-C/C entry point reachable through objc2). There is no Swift anywhere in Parliq, so no Swift shim or staticlib. Otherwise S7 is dropped.
- **Timebox:** 0.5 day (only after daily MVP gates pass).
- **Bounded fallback:** Keep uncompiled in default builds (or drop) if no Swift-free path exists, TCC friction, missing `contextualStrings` effect, or `nl-BE` accuracy disappoints; rely on Parakeet Ultra / Nemotron 3.5 Core ML.

---

### S8 · Input-Only AUHAL vs. `cpal`, Clock Calibration, AirPods HFP, Warm Window & Onset

- **Objective:** Compare input-only AUHAL vs `cpal` on cold open latency, `CGEventGetTimestamp ↔ AudioTimeStamp` calibration and AirPods A2DP preservation; measure the cost of the default 120 s **warm mic window** (R2-3); and prove the first-word hard rule's capture side: the cold first-valid-sample distribution and the onset-clip detector.
- **Timebox:** ≈ 3–4 days (R2c: ~400 cold-open trials plus ~120 live rapid-start presses with a reference recording; one person at the keys, so not really parallel with S1). The live rapid-start presses are recorded **during S8** itself; S2a only supplies the scripts and stores the clips as fixtures.
- **What to measure:**
  - **Cold open:** physical key-down → first valid sample, 100 trials per device: built-in mic, USB mic, AirPods as input (HFP), and built-in input while AirPods play A2DP. Report p50/p95/p99 and the worst case per device; these characterize the device; the cold ready-cue budget in [10](10-performance.md) §1.2 is set from the **renderer-presented `ready_cue_us` p95** measured on the same trials (with the HUD running), never from the first-sample p95.
  - **Warm window cost:** a running input unit feeding only the in-memory ring for 120 s and for `always`: CPU, package-idle and interrupt wakeups, process-billed energy and `powermetrics` SoC delta; the macOS orange mic indicator is visible throughout (documented, not a failure).
  - **Rapid-start live presses (R2b):** **≥ 50 cold and ≥ 50 warm on the built-in mic** plus 20 waited-for controls (scripts from S2a, recorded here), as **live presses, not replays**: a replay of Parliq's own captured PCM can't show what the mic missed. Ground truth is a **synchronized continuous reference recording** (a second recorder or mic running throughout, aligned by a clap or timed tone outside the take) or timed external playback of scripted phrases. Scripts include weak onsets ("so", "first", "hey", "three", "no"), a missing whole word followed by silence ("no ‖pause‖ ship it"), and a weak initial consonant. Also exercise warm ring gaps, stale epochs and a delayed Arm, which use the same coverage test as a cold start.
  - **Coverage and onset, reported separately:** (a) **coverage**: `start_uncovered_us` and `start_coverage` per take, and whether every `partial` take showed the ash `✂?` glyph with its `start_coverage_cause`; (b) **known missing onset**: speech present in the reference before the first trustworthy sample; (c) **onset detector** precision and recall of `onset_clip_suspected` (cold start and either an active gate in one of the first two 20 ms frames against a noise-relative threshold, or a first decoded word starting ≤ 160 ms after the first valid sample); (d) **cold first-word recall** as a published number.
- **Pass criteria:**
  1. AUHAL runs with 0 RT-callback allocations, calibrated monotonic clock (`≤ 2 ms` drift over 120 s), and measured cold-open → first-valid-sample delay per device.
  2. Selecting built-in/USB mic while AirPods play A2DP causes **0 HFP switch** and **0 audio glitch**.
  3. **Warm:** 100% first-word recall on the warm rapid-start presses; `listening` (`ready_cue_us`) shown on the HUD's first frame.
  4. **Cold:** **0 silent losses**: every cold press whose reference shows missing onset is marked (the ash `✂?` glyph for any partial coverage, plus `start may be cut` when the detector fires); 100% of `partial` takes show `✂?`. **Detector recall ≥ 90%** (initial) of reference-confirmed missing onsets. Waited-for controls: `0` `start may be cut` flags (the `✂?` glyph is expected there).
  5. **Decision rule:** if more than **10%** (initial) of cold rapid-start presses on the built-in mic lose or flag the first word, the warm-window default goes back to the user with that number (`120 s` vs `always on AC`), recorded in `15-decisions.md`.
  6. Warm-window idle cost within the [10](10-performance.md) §1.3 targets (`< 0.5%` CPU, `≤ 15 mW` `[unverified]`), or the measured numbers recorded as the budget with an ADR.
- **Bounded fallbacks:**
  - *AUHAL driver edge cases exceed the timebox:* ship M1 with `cpal` + native UID/transport queries behind `MicDriver` and swap AUHAL in once hardened.
  - *Cold p95 key-down → first valid sample `> 150 ms` on a device:* keep the warm window default on, show that device's cold delay in onboarding, and suggest `always` for it; the cue still never lies.
  - *Warm-window cost above target:* shorten the default window (e.g. 60 s) rather than turn it off, and record the trade-off in `15-decisions.md`; `off` stays a user choice.
  - *Onset detector false-flags waited-for controls:* tune the noise-relative threshold against `N10`; never trade away cold recall. Coverage markers don't depend on the detector, so a missed acoustic flag still leaves the `✂?` glyph and the take is never unmarked.
  - *HFP switch still triggers on a specific Bluetooth headset/macOS build:* warn in onboarding/HUD, recommend explicit built-in/USB mic UID, and never mutate global macOS audio defaults.
- **Status (2026-11-26):** the capture prototype is built (`AuhalDriver`, the `parliq-audio` ring and pre-roll coverage test, `cargo xtask s8`) and ran on mini-m4 against BlackHole only, so its numbers are preliminary (`bench/spikes/s8.md`, ADR-036). Every gate above waits for the M1 Pro session in `s8.md`; the live rapid-start presses also need M1's hotkey take path and the S-UI2 cue.

---

### S9 · Local Self-Signed Signing & Independent TCC Persistence Probes

- **Objective:** Verify TCC persistence across consecutive binary-changing rebuilds using [08-platform-build.md](08-platform-build.md)'s exact identities (`~/Applications/Parliq Dev.app`, `app.parliq.agent.dev`, `app.parliq.studio.dev`, `app.parliq.worker.dev`). *(HUD budgets inside the agent are proven by **S-UI2**.)*
- **Timebox:** 0.5 day (parallel with S1).
- **Pass criteria:** After granting once and running two binary-changing `cargo xtask bundle --dev --install` rebuilds, **all five independent functional probes** pass without re-prompting: (1) Mic capture frames, (2) `CGPreflightListenEventAccess`, (3) active `CGEventTapCreate` edge capture, (4) `AXIsProcessTrusted` + test focus read, (5) `CGEventPost` paste into an onboarding test field.
  - *(Binding wording:* after a grant, verify all five independent 08 probes across two binary-changing installed rebuilds, including an observed physical edge through a listen-only tap and observed suppression through the active tap.)
- **Bounded fallback:** If self-signed designated requirement fails TCC persistence on macOS 27.2.1, switch `xtask` default signing to the free **Xcode Personal Team** (`Apple Development`), re-verify across 2 rebuilds, and document the stale-grant `tccutil reset` repair path in `08`.

---

### S10 & S11 · Delivery & Durability Fixtures — **M1** (Owned by `06` & `03`)

- **S10 · Paste Route × App Fixtures (0.5 day, during M1 with the delivery transaction):** Validate `CGEventPostToPid` vs `CGEventPost(kCGHIDEventTap)` across `NSTextView`, Safari/Chromium, Electron, and Ghostty with Belgian AZERTY/US/Dvorak layouts and held modifiers ([06-delivery.md](06-delivery.md) acceptance tests 2–3). Include a stalled pasteboard provider during a new press: the snapshot read hits its hard deadline and the take becomes Draft. *Fallback:* per-bundle-ID route table (persisted route kind per [02b](02b-data-ipc.md)).
- **S11 · Spool Crash & `ENOSPC` Injection (0.5 day, during M1 with the spool):** Inject abrupt `SIGKILL` and `ENOSPC` at PCM append, index append, checkpoint, fence trim, and seal rename ([03-audio.md](03-audio.md) acceptance test 5). *Fallback:* tighten block flush ordering / recovery prefix validator before M1.

---

### P1 · Windows Port Spike — *after M6, gates M7*

- **Objective:** Prove the Windows daily path on Windows 11 on desk-1 (hook, paste and UIA in the KVM VM; latency and DirectML-vs-CPU numbers only on the dual-boot drive, bare metal): ONNX Runtime streaming with our own mel, tokenizer and TDT decoder; the hotkey hook; paste and verification.
- **Timebox:** 3 days.
- **What to build & measure:**
  - `parliq-ort` running Parakeet Unified EN and Nemotron EN ONNX exports **with cache tensors** for chunked streaming (export or convert them if no published export carries the caches), on the DirectML EP and the CPU EP; per-chunk latency, terminal latency after key-up, footprint, and token parity against the macOS decoder on the S2a corpus.
  - `WH_KEYBOARD_LL` on its own message-loop thread: Right Ctrl hold/latch/Esc, chord pass-through, hook-timeout behavior under load, and the UIPI gap with an elevated window.
  - WASAPI shared-mode capture: cold open → first valid sample, ready cue, rapid-start clips.
  - Clipboard transaction with `GetClipboardSequenceNumber` restore, `SendInput` Ctrl+V into Notepad, Chrome, Slack and Windows Terminal; UI Automation verification coverage.
  - Rune overlay (`WS_EX_NOACTIVATE`, click-through) and Rune `Tray`.
  - **Adapter contract, qualified per adapter and per EP (R2b):** whether the export is a buffered-window or a cache-tensor contract; exact input lengths; cache reset and update between chunks; tail flush on key-up; token and timestamp parity per execution provider against the macOS decoder.
  - **DirectML session requirements:** sequential execution mode, memory patterns disabled, and `Run` calls serialized per session (the engine thread owns the session). GPU end-to-end timings (DirectML, CUDA in P2) **include host↔device transfers**.
  - Clipboard edge cases: clipboard held open by another process (bounded retry, then Draft), `GetClipboardSequenceNumber` returning 0 or unavailable (restore skipped, recorded), and an elevated target: UIPI blocks `SendInput` into it, so the outcome is Draft plus a message, never a silent failure.
- **Pass criteria:** token parity on the reference set; key-up → text p95 measured and recorded as the M7 budget (no macOS number is borrowed); first-word gates of [10 §1.4](10-performance.md) pass; clipboard survives 100 dictations; overlay never steals focus; elevated targets end as Draft.
- **Outcome order (bounded fallbacks, R2b; one rule with 04, R2c):** (1) streaming ORT on the faster of DirectML/CPU, with **either** a qualified cache-tensor export **or** a qualified buffered-window export (both count as streaming); (2) *neither a cache-tensor nor a buffered-window contract qualifies:* **whole-take batch on ORT CPU** for M7 with the release-time cost recorded, streaming later; (3) *DirectML slower than CPU on the bare-metal test machine:* CPU EP default; (4) *only if ORT fails entirely:* `transcribe.cpp` (Vulkan/CPU) behind `SpeechEngine`, run in a **daily worker process**, not linked into the agent.

---

### P2 · Linux / Hyprland Port Spike — *after M6, gates M8*

- **Objective:** Prove the Wayland daily path on Omarchy desk-1 (Hyprland): hotkey edges, layer-shell HUD, clipboard paste or input-method commit, PipeWire capture, and the ORT engine.
- **Timebox:** 3 days.
- **What to build & measure:**
  - Hotkey routes, **each graded separately**: the GlobalShortcuts portal (Activated/Deactivated edges; timestamps have an undefined base, so ordering only; whether it grants bare Right Ctrl at all, else a tested non-modifier key) vs a `bind`/`bindr` pair running `parliq ctl down|up` (typed, authenticated edges per the single spec in 06: instance epoch, shared `flock` counter, `CLOCK_MONOTONIC` stamp before the lock; out-of-order arrival from independent `exec` processes, including a delayed `Down` that wins the lock after its `Up` (ambiguous → cancelled); lost-release timeout; stale-epoch rejection after an agent restart); edge latency of each, and the evdev opt-in as a measured last resort.
  - Rune layer-shell overlay: overlay layer, input region limited to the toggle-chip hit regions (never an empty region, which would make the chips unusable), no focus steal, placement on the focused output; XWayland/X11 fallback on an i3 session.
  - Paste routes, **each graded separately**: data-control clipboard with restore plus virtual-keyboard Ctrl+V; `zwp_input_method_v2` commit (no clipboard; needs an active text-input context and fails when another IME holds the seat); RemoteDesktop portal (may prompt, needs a keyboard grant, clipboard is a separate capability); a qualified terminal paste chord (Ctrl+Shift+V); into a GTK, a Qt, a Chromium and an Electron app; AT-SPI verification coverage. Draft/Copy when ownership or destination safety can't be established.
  - PipeWire capture: cold open → first valid sample, ready cue, rapid-start clips.
  - `parliq-ort` CPU EP (and CUDA if present) with the same parity and latency measurements as P1; Rune `Tray` in Waybar. *Engine half started on desk-1:* `cargo xtask perf ort-stream` (10 §3.1d) compares CPU EP INT8 and CUDA EP FP32 through the capture owner and engine thread; parity against the macOS decoder and real edges are still P2's.
- **Pass criteria:** each hotkey route is graded on its own (press and release edges, ordering, latency); a route that delivers no release passes only with the lost-release timeout path proven (take closes as latched-cancel → Draft, nothing pasted); the overlay never takes focus and its chips accept clicks through Rune hit regions; text lands in all four app types by at least one graded route; first-word gates pass; key-up → text p95 measured and recorded as the M8 budget.
- **Bounded fallbacks:** *Portal lacks release events or can't bind bare Right Ctrl:* compositor bind route as default on Hyprland, documented per compositor, or a tested non-modifier key. *Input-method commit unreliable:* clipboard paste default, input method behind a setting. *No layer-shell (GNOME):* XWayland overlay, as Rune does; HUD optional there.

---

## 4. Go / No-Go Gates by Milestone

Before M1, record S1, S2a, S8, S-UI2 and S9 results or applicable bounded fallbacks. M1 exits with S10 and S11 passed (or bounded fallbacks recorded), S2b decoder parity and an instrumented target trace. M2 exits with paced S2b ranking, S4 and S5, and S3 only if the selected Nemotron route needs it. Run S2c with the vocabulary work and S6 with formal Labs energy runs. S7 stays optional. Every required row needs a recorded artifact in `bench/spikes/` and an ADR in `15-decisions.md`:

- [x] **S-UI** ([S-ui-spike.md](../_reviews/S-ui-spike.md)): toolkit data recorded; after R2, Rune for every surface (GPUI fallback), AppKit/CALayer HUD kept as the measured macOS fallback.
- [ ] **S-UI2** (`bench/spikes/s-ui2.json`): Rune HUD inside the agent meets reveal `≤ 24 ms` p95 and metering `≤ 2%` CPU, or `2–3%` tuned and accepted by ADR, or AppKit fallback adopted above 3%; bubble-level arming/listening states shown; `ready_cue_us` validated against visible state and never before `sample_ready_us`; tap health unchanged. *M1 Pro, 2026-11-26:* reveal p95 2.2 ms and footprint 17/21 MiB pass; metering 6.64% fails, so the macOS HUD takes the AppKit fallback (ADR-040). *Core Animation HUD on the M1 Pro, 2026-11-26:* reveal p95 0.51 ms, metering 1.37% (pass), 0 presents while hidden. Still open: `ready_cue_us` against a screen capture, and tap health under physical presses.
- [x] **S1** (`bench/spikes/s1.json`): Each Core ML adapter (`encoder-v2`, Unified, Ultra, Nemotron 3.5 Multilingual) independently qualified (`≥ 90%` preferred ANE + real ANE timing, `0 B` Metal, 0 leaks). Gate run on the M1 Pro on 2026-11-26: Nemotron EN, Unified and Ultra pass; Nemotron 3.5 passes only at 2240 ms, and its 1120 ms tiers fail ANE placement (ADR-039).
- [ ] **S2a–c** (`bench/spikes/s2.json`): Personal corpus recorded (incl. 25 punctuation clips); Accelerate decoder parity passes; EN default ranked (the `nl-BE` ranking is deferred until after M6b, ADR-032) by **Speed → Footprint/Energy → Accuracy** after qualifying floors incl. `punctuation: full` and the comma/list floors; shadow-trie biasing verified.
- [ ] **S3** (`bench/spikes/s3.json`, *conditional*): Custom Nemotron converter (`MLState`, trained `{1,2,7,14}` buckets, mixed-cadence accuracy) passed or fallback ladder locked.
- [ ] **S4** (`bench/spikes/s4.json`): End-to-end `I0–I3` ≤ 150/300 ms, quiet dispatch ≤ 65/110 ms, 0 clipped endings, 0 blocking `fsync`, < 10% GPU contention, DTX timeline tests passed (or contiguous streaming locked).
- [ ] **S5** (`bench/spikes/s5.json`): In-process vs daily `parliq-worker` decision locked; `parliq` + `aned` reclaim measured; 3 min dwell tuned; pressure & QoS verified. *Preliminary, mini-m4, 2026-11-26 (`bench/spikes/s5.md`, ADR-055):* residency built. Parked at launch 19 MiB, Warm 98 MiB, reload 189/195 ms p50/p95 and always hidden before key-up, dwell exact, `PRIO_DARWIN_BG` self-check passes, harness-injected pressure parks. A park leaves the agent at ~62 MiB (~41 MiB of live Core ML state), so pass 2 fails there; the in-process vs worker choice is with the owner. Still open: the M1 Pro run (`bench/mbp-session-m2-residency.md`), the real dispatch source under `sudo memory_pressure -S`, and a cold-page-cache reload.
- [ ] **S6** (`bench/spikes/s6.json`): Process-billed `ri_energy_nj` vs NUL-separated `powermetrics` calibrated; ANE ≤ 18 J/min net SoC.
- [ ] **S8** (`bench/spikes/s8.json`): AUHAL vs `cpal` selected; clock calibrated; AirPods A2DP preservation verified; cold first-valid-sample distribution per device recorded; warm-window cost measured; live rapid-start presses (≥ 50 cold + ≥ 50 warm + 20 controls) with synchronized reference: warm first-word recall 100%, cold 0 silent losses and 100% partial-coverage marking, cold first-word recall published, >10% decision rule applied. *M1 Pro session A, 2026-11-26:* AUHAL selected with a prepared unit (cold p95 32.9 ms vs 75.1 ms), clock calibrated (+3.5 ppm), warm window 0.24–0.35% CPU. *Session A2 (AirPods as input):* 30/30 per backend; the prepared unit is ready in 26.7/28.0 ms p50/p95 (fresh AUHAL 58/69, cpal 62/67), but the first non-zero sample comes ~66 ms after the press (HFP link start-up). *Session B (energy):* warm-window CPU 0.47/0.32%, but the `powermetrics` row is inconclusive and needs a clean re-run. Still open: A2DP preservation with AirPods as output and the built-in mic as input, energy, and the live presses.
- [x] **S9** (`bench/spikes/s9.json`, M0): Independent TCC probes survive 2 rebuilds (`app.parliq.agent.dev`). Passed on mini-m4 and on the M1 Pro on 2026-11-26 (ADR-034), including the physical Right Option edge on the M1 Pro.
- [x] **S10–S11** (`bench/spikes/s10-s11.json`, M1): paste routes (incl. stalled pasteboard provider) & Spool crash/ENOSPC fixtures pass. *2026-11-26:* S11 kill-point and ENOSPC fixtures pass (ADR-043); S10 passes on mini-m4 across 11 targets × 2 routes with `ToPid` everywhere and the stalled provider bounded to a Draft (ADR-048). Slack and T3 Code are untested until installed.
- [ ] **S7** (*post-MVP optional*): Apple `SpeechAnalyzer` evaluated after daily MVP gates pass, only if a Swift-free Rust path exists; otherwise dropped.
- [ ] **P1** (`bench/spikes/p1.json`, *before M7*): ORT streaming parity and latency on desk-1's dual-boot Windows, hook, WASAPI, paste and UIA results; M7 budgets recorded.
- [ ] **P2** (`bench/spikes/p2.json`, *before M8*): Hyprland hotkey route, layer-shell HUD, paste/input-method, PipeWire and ORT results; M8 budgets recorded.

## R2 changes

- S-UI conclusion revised: Rune for every surface, GPUI fallback, AppKit/CALayer HUD kept as the measured macOS fallback; the measurements are unchanged.
- New S-UI2: Rune HUD inside the agent, metering CPU at ≤ 20 Hz present-on-change, hidden share, ready-cue truthfulness, tap health, AppKit fallback trigger.
- S8 extended: cold first-valid-sample distribution per device, warm-window cost, rapid-start clips, onset-detector precision; first-word pass criteria.
- S2a adds 20 rapid-start clips; S5 gates follow the R2 footprint budgets.
- New port spikes P1 (Windows on desk-1: VM + dual-boot drive) and P2 (Linux/Hyprland, Omarchy desk-1), after M6.
- R2b: S8/S2a use live rapid-start presses (≥ 50 cold + ≥ 50 warm + 20 controls) with a synchronized reference recording; coverage, known missing onset, detector and cold recall reported separately; >10% decision rule. S2a adds 25 punctuation clips and S2b gains `punctuation: full` plus comma/list floors.
- R2b: S-UI2 validates renderer `ready_cue_us` against visible state and the bubble-level states; HUD CPU branch ≤ 2% / 2–3% ADR / > 3% fallback. S10/S11 move to M1; S7 only without Swift; P1 outcome order, DirectML session rules and transfer-inclusive timing; P2 grades each route separately.

## R2c changes

- S8 timebox ≈ 3–4 days; live rapid-start presses are recorded during S8; the cue budget comes from presented-frame `ready_cue_us` p95; `✂?` replaces `◆ cold start`; detector recall ≥ 90%.
- S6 compares ANE against the ORT CPU arm; nl-BE selection deferred until after M6b; P1 outcome order counts a qualified buffered-window export as streaming.
