# 14 · Milestones and build order

This is the order to build Parliq in. Each milestone ends with something you can run and measure on the MacBook Pro.

**Rules:**
- **Spikes before code that depends on them.** See [12-spikes](12-spikes.md).
- **Every milestone leaves the app usable.** The first one is a real hold-to-talk loop, however rough.
- **Measure before optimising.** The perf harness in [10-performance](10-performance.md) is set up in M1 and runs in every later milestone.
- **Respect the priority order when choices conflict:** speed, then footprint, then accuracy.
- **Leave out anything marked v2 or Labs-later.**
- **Stay portable.** M0–M6 deliver macOS only, but no `cfg(target_os)` or native binding lives outside the platform and engine-backend crates, and `xtask check-portable` runs in every milestone.

Durations are rough guesses for one developer working with a coding agent. They are not commitments.

## Overview
```text
M0 skeleton + spikes ─→ M1 batch dictation loop ─→ M2 streaming + residency ─→ M3 cleanup + vocabulary
                                                                                      │
          M6b editor + realtime ←─ M6a proof ←─ M5 Labs bench ←─ M4 Studio + History ←──────┘
                            │
                            └─→ M7 Windows port ─→ M8 Linux port ─→ v2: meetings, file transcription
```

## M0 · Skeleton and blocking spikes (≈2 weeks)
**Goal:** prove the risky platform pieces on this Mac before writing the product.

One person presses the keys, records the clips and grants TCC, so the spikes don't really run in parallel. Meanwhile the coding agent builds `parliq-clean` (pure Rust, no human needed) against the 07 fixtures. Human-only steps are listed in AGENTS.md.

| Work | Docs | Exit criteria |
|---|---|---|
| Cargo workspace with all crates as empty shells, `parliq-platform` traits, `xtask doctor/bundle/sign/verify/check-portable`, dev and normal bundle ids | [02](02-architecture.md#workspace-and-public-api), [08](08-platform-build.md) | `cargo xtask bundle --dev --install && open ~/Applications/"Parliq Dev.app"` shows a menu bar item; `cargo xtask check-portable` passes for the Windows and Linux targets on the portable crates (`parliq-ui` is excluded until M7, see [08](08-platform-build.md)) |
| **S9:** self-signed identity, TCC persistence across rebuilds | [12 §S9](12-spikes.md), [08](08-platform-build.md) | After a grant, all five independent 08 probes pass across two binary-changing installed rebuilds, including an observed physical edge through a listen-only tap and observed suppression through the active tap |
| **S1:** `objc2-core-ml` loads FluidInference exports (`encoder-v2`) and runs a 10 s WAV | [12 §S1](12-spikes.md), [04](04-models-runtime.md) | Each adapter is qualified or rejected independently, and placement is inspected |
| **S8:** input-only AUHAL vs `cpal`, clock calibration, AirPods HFP avoidance, cold key-down → first valid sample per device, warm-window idle cost, onset detector | [12 §S8](12-spikes.md), [03](03-audio.md) | A choice recorded in [15](15-decisions.md) with numbers; cold ready-cue p95 and warm-mic idle CPU recorded; default `audio.warm_window` confirmed or changed by ADR |
| **S-UI2:** Rune HUD inside the agent next to the event-tap thread, arming → listening cue | [12 §S-UI2](12-spikes.md), [13](13-ui-design.md) | Reveal ≤ 24 ms p95; metering ≤ 2% CPU passes, 2–3% passes only with an accepted ADR recording the tuned value, > 3% adopts the AppKit HUD fallback; the presented `listening` frame (`ready_cue_us`) never precedes the first valid sample; arming/listening are bubble-level states ([10](10-performance.md)) |
| **S2a:** record a personal corpus with reference text | [12 §S2a](12-spikes.md), [09](09-labs.md) | 30 EN + 10 nl-BE + 20 rapid-release + 50 term-free clips + 25 punctuation clips (15 casual enumerations, 10 explicit lists), kept as local private voice fixtures; the live rapid-start presses (≥ 50 cold + ≥ 50 warm + 20 controls, with a synchronized reference recording) run in S8 |
| Parallel agent work: `parliq-clean` S0–S9, S5L and G0–G8 against the 07 fixtures | [07](07-cleanup-guards.md) | The pure fixture suite runs in `cargo test`; no platform code needed |

## M1 · Batch dictation loop (≈1–2 weeks)
**Goal:** hold a key, speak, release, and correct text is pasted. Whole-take batch inference is fine here.

| Work | Docs | Exit criteria |
|---|---|---|
| **S10/S11:** paste route × app fixtures; spool crash and ENOSPC injection (moved from M0 in R2b, because they test what M1 builds) | [12 §S10–S11](12-spikes.md), [06](06-delivery.md), [03](03-audio.md) | S10 paste routes and S11 spool crash/ENOSPC fixtures pass, or have a recorded bounded fallback |
| Input tap thread and hold/latch reducer, Right ⌥ default | [06](06-delivery.md) | The hotkey works in Ghostty, Chrome, Slack, Notes and T3 Code; short presses are discarded (shown as `too short · discarded` if `listening` was already visible); an abandoned chord never starts the warm window |
| Audio ingress behind `MicDriver`, SPSC ring, warm window (120 s default), pre-roll, encoder lead-in, onset-clip flag, release fence (200 ms cap), spool `audio.pcm` + `blocks.idx` | [03](03-audio.md) | **First word never lost:** warm takes keep up to 300 ms before the press; every take records `start_coverage`/`start_uncovered_us`; partial coverage always shows the ash `✂?` glyph (coverage persisted, mandatory once sealed), and acoustic evidence shows `start may be cut` during the take. The same zero lead-in is used on live, recovered and worker paths (parity test). The live rapid-start gates in [10 §1.4](10-performance.md) pass. Killing the agent mid-take recovers its valid checkpointed prefix |
| Core ML engine (batch), own tokenizer + TDT greedy decoder (**S2b** parity) | [04](04-models-runtime.md), [12 §S2b](12-spikes.md) | Matches reference greedy output on the fixture set; an instrumented target trace exists |
| Delivery: clipboard transaction, layout-correct ⌘V, restore by `changeCount`, outcomes `Inserted/Unconfirmed/Failed/Draft` | [06](06-delivery.md) | The clipboard survives 100 dictations unchanged; no double paste |
| Minimal draft sink: `Draft`/`Failed` text saved to the 02b `drafts` table, HUD "kept as draft · ⌃⌥V", Paste Last re-delivers | [06](06-delivery.md), [02b](02b-data-ipc.md) | A secure-field take is retrievable with ⌃⌥V; no text is lost |
| Minimal Rune HUD overlay (arming / listening / processing / done) behind `HudSurface` | [13 §3.1](13-ui-design.md) | Shows within one frame of key-down; bubble-level arming → listening, presented only once samples flow; one `◆` item (`start may be cut` › `kept as said`) plus the ash `✂?` glyph on partial coverage; nothing presents when hidden |
| SQLite store v1 migration, takes and dumps written asynchronously | [02b](02b-data-ipc.md) | No disk wait on the paste path, as shown by signposts |
| Perf harness: signposts, `xtask perf`, key-up → text observed in a fixture editor | [10](10-performance.md) | The first published p50/p95 numbers |
| **E2E harness:** `cargo xtask e2e hello` on mini-m4 (dev bundle, BlackHole fixture, `harness` control edges, instrumented target + TextEdit, screen recording) | [08 §E2E](08-platform-build.md#end-to-end-harness-cargo-xtask-e2e) | One command from desk-1 produces a passing `verdict.json` and an MP4 that shows arming → listening → done and "Hello world." in TextEdit; `first-word-warm/cold` and `draft-secure-field` scenarios also pass |

**From M1 on,** every user-visible exit criterion in this file has a matching `cargo xtask e2e` scenario, and a milestone isn't done until those scenarios pass with checked video proof (AGENTS.md §Testing policy).

## M2 · Streaming and residency (≈2 weeks)
**Goal:** release time stays flat however long you talk, and memory stays small when idle.

| Work | Docs | Exit criteria |
|---|---|---|
| **S4:** sample-clock fence, stateful vDSP mel, DTX, end-to-end speed under GPU load | [12 §S4](12-spikes.md), [05](05-streaming.md) | Meets the S4 gates in 12 |
| Incremental decoding (`EngineSession::push/finalize`), terminal graph, fence replay fallback | [05](05-streaming.md) | Release-to-text for a 120 s take ≈ for a 5 s take |
| **S3** (conditional): custom Nemotron converter with trained buckets and the fallback ladder | [12 §S3](12-spikes.md) | Run only if S1/S2b pick Nemotron and the export lacks the needed buckets |
| **S5:** residency states, 3 min dwell, memory pressure, `aned` reporting, QoS | [04 §7](04-models-runtime.md), [12 §S5](12-spikes.md) | Parked footprint and reload cost meet [10](10-performance.md) |
| Default model decision (speed → footprint → accuracy) | [12](12-spikes.md) | Recorded in [15](15-decisions.md) |

## M3 · Cleanup, guards and vocabulary (≈1–2 weeks; can start in parallel from M1)
**Goal:** your exact words, with fillers removed and names, numbers and "not"s locked.

| Work | Docs | Exit criteria |
|---|---|---|
| `parliq-clean`: S0–S9 (S1 reserved), typed patches, G0–G8, hold-back, identity path, first-word survival check | [07](07-cleanup-guards.md) | All fixture cases plus property tests pass, including the first-content-word invariant on normal and fallback paths; ≤1 ms p95 for 320 words |
| Explicit lists (S5L): bullets or numbers only on a spoken list command or ≥ 2 in-order labels; everything else stays a sentence | [07 §S5L](07-cleanup-guards.md) | Every list case in [07 §6.9.3](07-cleanup-guards.md) passes, plus the "no trigger, no list" property tests; `cleanup.lists` defaults per style (As I type → `labels`); the spoken-list floors from S2a hold on the chosen model (comma recall ≥ 80%, list hit ≥ 8/10, false lists 0/15) |
| Vocabulary terms, sounds-like spellings, one-pass dictionary, gated snap (**S2c** shadow-trie biasing) | [07](07-cleanup-guards.md), [04 §8.1](04-models-runtime.md), [12 §S2c](12-spikes.md) | Custom-name recall goes up with zero false insertions on the term-free set |
| Output styles (Light, As I type, Verbatim) and per-app style table | [07](07-cleanup-guards.md), [01](01-product.md) | Styles switch per bundle id at key-down |
| "◆ N kept as said" in the HUD | [13](13-ui-design.md) | Clicking it shows the held-back edits and their reasons |

## M4 · Studio and History (≈2 weeks)
**Goal:** look back, fix, teach.

| Work | Docs | Exit criteria |
|---|---|---|
| `parliq-studio` in Rune (pinned like Hex), embedded helper bundle, quits on close | [13 §3.3](13-ui-design.md), [08](08-platform-build.md) | Agent footprint unchanged with Studio open or closed |
| IPC (Unix socket, typed enums), committed-change invalidations | [02b](02b-data-ipc.md) | Live status and settings changes without a restart |
| History: search, play, re-run, teach-from-history with the "would change N takes" preview | [01](01-product.md), [13](13-ui-design.md) | Teaching a term fixes it in the preview before saving |
| Settings, onboarding and permissions checklist | [13 §2.10](13-ui-design.md), [08](08-platform-build.md) | A fresh account gets to a first dictation in under 2 minutes |
| Retention (text forever, audio 30 d, bench pins) | [02b](02b-data-ipc.md) | The retention job respects edit, delete and pin races |

## M5 · Labs (≈1–2 weeks)
**Goal:** when a new model is released, replay your own takes through it and get a scorecard.

| Work | Docs | Exit criteria |
|---|---|---|
| `parliq-worker` binary, cooperative pause and hard stop, background QoS | [09](09-labs.md), [02b](02b-data-ipc.md#worker-protocol) | A hotkey press during a bench doesn't slow dictation (perf scenario in 10) |
| Corpus snapshots, bench runs and attempts, metrics (WER, CWER, NER score, latency, RTF, footprint, energy) | [09](09-labs.md), [10](10-performance.md) | One click → scorecard → Markdown/CSV export |
| Cleanup A/B | [09](09-labs.md) | Diff, survival and hold-back rate per rule |
| `backend-ort` in the worker (the same crate becomes the Windows/Linux daily engine in M7) | [04 §5](04-models-runtime.md) | An ONNX export of a newly released model benches without being linked into the macOS agent |
| **S6:** energy attribution calibration | [12 §S6](12-spikes.md) | Energy labels in Labs are honest about what they measure |

## M6a · Proof (≈1 week)
**Goal:** the published numbers that back the pitch. This comes before any optional UI.

| Work | Docs | Exit criteria |
|---|---|---|
| README with budgets and measured numbers, perf CI on this Mac | [10](10-performance.md) | Numbers come from `xtask perf`, never typed by hand |
| Same-Mac comparison with Hex: key-up → text, idle and active footprint | [10](10-performance.md) | A reproducible table; "light" is claimed only where the numbers show it |
| Piq HUD atlas, design tokens via `xtask tokens`, the Polly egg | [13](13-ui-design.md) | Zero UI work when idle (powermetrics check) |

## M6b · Long-dump tools (≈1–2 weeks)
**Goal:** the floating editor and realtime text. The M1 draft sink and ⌃⌥V already prevent text loss, so these come after the proof.

| Work | Docs | Exit criteria |
|---|---|---|
| Floating editor (Rune overlay with `rune-kit` `TextArea`, `prewarm: false`, `release_gpu_when_hidden()`, `KeyPolicy::OnDemand`) as the draft surface, append-to-dump, cancel and recover, draft fallback | [01](01-product.md), [13](13-ui-design.md), [06](06-delivery.md) | Every flow in 13 §2 is covered by a fixture or a manual checklist; tested with a real IME and VoiceOver |
| Realtime display toggle (display only) | [05](05-streaming.md), [13](13-ui-design.md) | Delivered text is byte-identical with RT on or off |

**Deferred until after M6b (ADR-032):** nl-BE model selection; the `backend-whisper-cpp` worker backend (`backend-transcribe-cpp` is built: the daily worker engine, ADR-0XX "daily worker"); the suggestions inbox, correction watch and experiment cards; re-run versions; the docs egg, nightcap, lab scene, credits scroll and text-size scaling.

## M7 · Windows port (after M6b; ≈2–3 weeks)
**Paused by the owner (2026-11-27):** no Windows or Linux work until the macOS app is in daily use on the MacBook Pro. The M8 groundwork below stays as built; nothing more is started.

**Goal:** the same hold-to-paste loop on Windows 11 on desk-1: a KVM/QEMU VM for builds and functional tests (hook, paste, UIA), and the dual-boot Windows drive (bare metal, RTX 3060) for every latency, footprint and DirectML number. macOS budgets stay authoritative; Windows budgets are set here from measurements.

| Work | Docs | Exit criteria |
|---|---|---|
| **P1:** ORT (DirectML vs CPU) runs the chosen Parakeet/Nemotron export with our mel, tokenizer and TDT decoder, streaming via cache tensors or a buffered window; `WH_KEYBOARD_LL`; SendInput paste; UIA verify | [12 §P1](12-spikes.md) | Go/no-go recorded in [15](15-decisions.md), in the order of [12 §P1](12-spikes.md): ORT streaming (a qualified cache-tensor **or** buffered-window export) → whole-take ORT CPU only if neither qualifies → `transcribe.cpp` in a daily worker only if ORT fails entirely |
| `parliq-windows`: hotkey (Right Ctrl default), WASAPI `MicDriver`, clipboard transaction (`GetClipboardSequenceNumber`), paste, focus probe, autostart | [06 §Ports](06-delivery.md), [03](03-audio.md), [08](08-platform-build.md) | M1 exit criteria pass on Windows, including zero silent first-word losses |
| `parliq-ort` as the daily engine in the agent (conditional on P1 not falling back to `transcribe.cpp`, which then runs in a daily worker); Rune tray and overlay | [04](04-models-runtime.md), [13 §1.4](13-ui-design.md) | Published Windows p50/p95 from `xtask perf` |

## M8 · Linux port (after M7; ≈2–3 weeks)
**Goal:** the same loop on Omarchy desk-1 (Hyprland). X11 second, GNOME/KDE best-effort.

| Work | Docs | Exit criteria |
|---|---|---|
| **P2:** GlobalShortcuts portal vs Hyprland `bind`/`bindr` → `parliq ctl down\|up`; layer-shell HUD; data-control + virtual-keyboard paste vs input-method commit; PipeWire | [12 §P2](12-spikes.md) | Route choices recorded in [15](15-decisions.md) |
| `parliq-linux`: hotkey, PipeWire `MicDriver`, clipboard and paste, AT-SPI probe, XDG autostart or systemd user unit; SNI tray | [06 §Ports](06-delivery.md), [08](08-platform-build.md) | M1 exit criteria pass on Hyprland; `Unconfirmed` is shown honestly where AT-SPI can't verify |
| ORT CPU/CUDA or `transcribe.cpp` Vulkan/CPU engine | [04](04-models-runtime.md) | Published Linux p50/p95 from `xtask perf` |

**Groundwork done (desk-1, before M7):** `parliq-ort` runs the daily path headless through the capture owner, engine thread, cleanup and delivery reducer on the CPU and CUDA EPs (`cargo xtask perf ort-stream`, 10 §3.1d), with first numbers and a default-EP recommendation in 04 §5 (ADR-096). Still open for M8: the runtime EP choice and its CUDA library discovery, the agent's quit path calling `EngineHandle::shutdown`, the CUDA model's dwell and VRAM budget, and every `parliq-linux` piece (P2).

## v2 (not now; the seams exist from M1)
- **Meetings:** process-tap system audio plus mic as separate tracks, long recordings, notes fused with the transcript, diarization later. See [11](11-v2-extensions.md).
- **File transcription:** drag a file into History, and a `parliq transcribe <file>` CLI over the IPC socket with a `--standalone` fallback. An MCP server comes later as a read-only adapter. See [11](11-v2-extensions.md).
- **Labs-later:** night-shift personal adaptation (LoRA), Apple SpeechAnalyzer engine (S7), tiny cleanup tagger behind the same guards.

## R2 changes
- M0 adds `parliq-platform` traits, `xtask check-portable`, S-UI2 and the extended S8; the corpus adds 20 rapid-start clips.
- M1 capture carries the first-word hard rule (warm window, lead-in, onset flag) and the HUD is a Rune overlay with arming → listening.
- M3 adds explicit lists (S5L); S1 is reserved.
- M6 editor is Rune; steno-tap removed.
- New M7 Windows and M8 Linux ports, both before v2.
- R2b: M0 is ≈2 weeks with `parliq-clean` built alongside; S10/S11 move to M1; the live rapid-start and punctuation-floor gates are added; the HUD CPU branch matches 10/12.
- R2b: M6 is split into M6a (proof, Hex comparison) and M6b (editor, realtime); deferrals recorded as ADR-032.
- R2c: `◆ cold start` replaced by the ash `✂?` glyph; HUD 2–3% CPU only with an accepted ADR; M7's ORT deliverable is conditional on the P1 outcome order.
