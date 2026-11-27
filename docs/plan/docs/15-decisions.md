# 15 · Decision log

Each record gives the decision, why it was made, the alternatives considered and who pushed for what. Sources:
- [the brief](../_brief/00-project-brief.md);
- the round-D reviews ([Sol](../_reviews/R-sol.md), [Gemini](../_reviews/R-gemini.md), [Opus](../_reviews/R-opus.md));
- [the resolutions](../_reviews/D-resolutions.md);
- [the UI spike](../_reviews/S-ui-spike.md);
- the final sign-offs (`_reviews/F-*.md`).

Status values:
- **Accepted:** decided.
- **Spike-gated:** a spike decides; the default named here applies until then.
- **User:** the user decided.

When a spike settles something during the build, add a new record instead of rewriting an old one.

## Scope

### ADR-001 · Local-only macOS dictation; meetings and file transcription in v2 (User)
- **Decision:** v1 is hold-to-talk dictation on Apple Silicon macOS, with local models only.
- **Not doing:** no cloud ASR or LLMs, no iOS, no Windows or Linux, and no editor, terminal or remote-session integrations.
- **v2:** meetings and local file transcription, with their seams designed in from M1 ([11](11-v2-extensions.md)).
- **Why:** it's a focused portfolio project, and the user doesn't want the support burden.

### ADR-002 · No releases, no notarization, no contributors (User)
- **Decision:** public MIT source that you build yourself. Signing uses a stable self-signed identity, with the free Personal Team as fallback ([08](08-platform-build.md)). No paid Apple Developer account.
- **Why:** it's a side project for demos; others can fork it.

### ADR-003 · Brain dumps are the main input; correct words beat polish (User + HIVE study)
- **Decision:** the target text is vague English prompts and brain dumps to agents and people.
- **What cleanup does:** it never rephrases. It removes fillers, adds light punctuation and paragraphs, and locks names, numbers and negations ([07](07-cleanup-guards.md)).
- **Why:** the user's own prompts are lowercase and lightly punctuated, and agents read them fine. Research suggests restructured dictation hurts LLM readers (arXiv:2608.03970).

### ADR-004 · Priorities: speed, then footprint, then accuracy (User)
- **Decision:** when goals conflict, the higher one wins.
- **The speed headline:** physical key-up → text observed in the target, measured end to end ([10](10-performance.md)).

## Architecture

### ADR-005 · Three executables: agent, studio, worker (Accepted)
- **Decision:**
  - `parliq` is the resident agent. It holds the menu bar, hotkey, audio, engine, cleanup, delivery, HUD, editor and store writer, and it owns every TCC grant.
  - `parliq-studio` is the main window. It starts on demand and quits on close.
  - `parliq-worker` is a separate signed binary for Labs bench jobs and the optional runtimes.
- **Packaging:** one `Parliq.app` with Studio embedded as a helper app ([02](02-architecture.md), [08](08-platform-build.md)).
- **Why:** it keeps the resident footprint small and keeps third-party inference runtimes out of the always-on process on macOS. (Since R2 the agent links Rune for the HUD and editor, see ADR-026. Studio stays separate so closing it returns its window memory.)
- **Positions:** all three agents agreed on two-plus processes. Sol pushed for the separate worker executable over `parliq --worker`.

### ADR-006 · Threads with fixed roles, no async runtime (Accepted)
- **Decision:** threads communicate over bounded queues and atomics. No Tokio in v1. There's no allocation on the HAL thread, and the tap never blocks ([02](02-architecture.md)).

### ADR-007 · Cargo workspace of small crates (Accepted)
- **Decision:** a workspace instead of one package. Use a crate only where it enforces a real boundary: platform-free core and cleanup, optional backends, the Studio-only UI toolkit ([02](02-architecture.md#workspace-and-public-api)).
- **Why:** dependency isolation (Rune only in Studio, backends only in the worker), clarity for a portfolio repo, and fast tests for pure crates.
- **Positions:** A1 (Sol) first suggested a single package. All three agreed on a workspace in round C.

### ADR-008 · Pragmatic dependencies, our own core pipeline (User)
- **Decision:** use good crates where they save time: the objc2 family, rusqlite, serde, aho-corasick, Unicode crates, Rune.
- **What we write ourselves:** the hotkey reducer, audio timeline and release fence, spool, mel front end, tokenizer, TDT decoder, streaming orchestration, cleanup and guards, delivery transaction, history model and Labs scoring.
- **Why:** the user chose "pragmatic like Hex" over near-zero dependencies. The core pipeline is where Parliq's identity and portfolio value live.

### ADR-009 · Event tap on its own CFRunLoop thread (Accepted)
- **Decision:** a dedicated user-interactive thread. The callback only does constant-time bookkeeping. Pasteboard, TIS and UI stay on main ([06](06-delivery.md)).
- **Why:** if main stalls during pasteboard reads, the tap risks being disabled by timeout. Hex does the same (`src/suppression.rs`).
- **Positions:** raised by Gemini (B5) and Opus. Sol adopted it.

### ADR-010 · No disk sync on the paste path (Accepted)
- **Decision:**
  - SQLite runs in WAL mode with `synchronous=NORMAL`.
  - The spool seal and History writes happen asynchronously after dispatch.
  - Audio is checkpointed during speech.
  - An in-memory one-shot slot prevents double pastes.
  - After a crash nothing is pasted automatically ([02](02-architecture.md), [02b](02b-data-ipc.md)).
- **Positions:** Gemini raised it (B1). Sol redesigned recovery around it.

## Audio and models

### ADR-011 · Our own input-only AUHAL capture; cpal only as a comparator (Spike-gated: S8)
- **Decision:** device-pinned raw capture with timestamped pre-roll. Built-in mic option to avoid AirPods HFP. No voice processing by default ([03](03-audio.md)).

### ADR-012 · Release fence owned by 03 (Accepted)
- **Decision:**
  - 200 ms tail cap.
  - The tail extends only for a speech run already active in the last 80 ms before key-up.
  - Resampler group delay is not added to the stored coordinate.
  - No tones during capture ([03](03-audio.md)).
- **Positions:** Gemini's first draft used a 400 ms cap and added group delay. All three reviewers converged on 03's definition.

### ADR-013 · Core ML (CPU+ANE) in the agent for daily use; optional runtimes in the worker (Accepted)
- **Decision:** Core ML is driven from Rust via `objc2-core-ml`. `transcribe-cpp`, `whisper.cpp` and ONNX Runtime sit behind cargo features and link only into `parliq-worker` ([04](04-models-runtime.md)).
- **Why:** the Neural Engine is the fastest and most power-efficient path, and it leaves the GPU free. Metal memory from the optional runtimes is freed when the worker exits.
- **Fallback:** if in-process Core ML misses S5's Parked or reclaim gates, qualify a separate daily worker before choosing a route.

### ADR-014 · Default model chosen by spike: Nemotron Streaming EN vs Parakeet Unified EN (Spike-gated: S1/S2b/S4)
- **Decision:** both start from FluidInference Core ML exports. Day 1 uses `encoder-v2`, because the v1 encoder ran on the CPU.
- **Selection order:** speed, then footprint/energy, then accuracy, on the user's own recordings ([12](12-spikes.md)).
- **Dutch candidates:** Parakeet Ultra and Nemotron 3.5 ASR Multilingual.

### ADR-015 · Streaming only at trained Nemotron operating points (Accepted, switching spike-gated: S3)
- **Decision:** chunks are 80, 160, 560 or 1120 ms. Terminal buckets are {1, 2, 7, 14} encoder frames plus `valid_len`.
- **Spike-gated:** mid-take cadence switching and cross-function `MLState`.
- **Fallback ladder:** ping-pong caches → one function with enumerated shapes → fixed 560 ms + DTX ([05](05-streaming.md)).
- **Positions:** Opus (B1) found that the chunk size is a trained attention setting.

### ADR-016 · The realtime toggle is display-only (Accepted)
- **Decision:** same session, same cadence, byte-identical delivered text ([05](05-streaming.md), [13](13-ui-design.md)).

### ADR-017 · Model residency: 3-minute dwell, memory pressure overrides (Accepted, tuned by S5)
- **Decision:** unload after 3 minutes without a take. This is a setting. Report `aned` memory separately in footprint gates ([04](04-models-runtime.md)).
- **Positions:** Sol proposed 60 s, Gemini 3 min, Opus 10 min. The orchestrator picked the middle until S5 measures reload cost.

## Text, delivery and data

### ADR-018 · Rule-only cleanup with typed patches and guards (Accepted)
- **Decision:** stages S0–S9 and guards G0–G8. A failing guard holds back only the offending edit, reported as "◆ N kept as said". The pipeline never returns an unverified candidate ([07](07-cleanup-guards.md)).

### ADR-019 · Unconfirmed is never a draft (Accepted)
- **Decision:** a paste that might have landed stays in History with its evidence, and the HUD says "sent". Drafts are only for editor output or when no paste was posted: a secure field, a target that's gone, or a focus change before dispatch ([06](06-delivery.md)).
- **Why:** this avoids the same text ending up twice.

### ADR-020 · Retention: text forever, audio 30 days, bench-pinned audio forever (User, confirmed in R2)
- **Decision:** all three values are configurable. Deleting a take's text also purges the derived Labs results and exports ([02b](02b-data-ipc.md)).
- **Positions:** Sol wanted 180 days with a "keep forever" option. Opus and Gemini wanted forever. The user confirmed forever for text and 30 days for audio (R2).

### ADR-021 · Spool format: `audio.pcm` + `blocks.idx` (Accepted)
- **Decision:** indexed, checksummed 16 kHz mono s16 blocks. A FLAC archive is optional, later ([03](03-audio.md)).

### ADR-022 · One owner per contract (Accepted)
| Contract | Owner |
|---|---|
| Core types | 02 |
| Schema, settings and IPC | 02b |
| Release fence | 03 |
| Delivery outcomes | 06 |
| Patch types and guards | 07 |
| Budgets | 10 |
| Design tokens | 13 |

Other documents link to the owner instead of restating the contract.

## UI

### ADR-023 · Studio in Rune; HUD, editor and menu bar in AppKit (Superseded by ADR-026; the measurements stay valid)
- **Decision:** Rune for `parliq-studio`, pinned like Hex (rev `9d4b4636…`), with GPUI as fallback. AppKit via objc2 for the HUD (CALayer), the floating editor (lazy NSPanel + NSTextView) and the NSStatusItem.
- **Why (UI spike on the M1 Pro):**

| Measurement | Rune | GPUI | AppKit HUD |
|---|---|---|---|
| Studio idle at 30 s | 36.5 MiB, <0.01% CPU | 40 MiB, 0.76% CPU | n/a |
| Accessibility tree | AccessKit | none | n/a |
| HUD reveal | n/a | n/a | 14.3 ms |
| HUD while animating | 18–19 MiB, ~5.5% CPU (Rust overlay) | 20 MiB, ~4.8% CPU (Rust overlay) | +0.2 MiB, 0.6% CPU, no Metal |

- **User directive:** prefer Rune, then GPUI; native only where it's a real benefit. For the resident HUD and editor it is.

### ADR-024 · Design language and Piq (User + Opus)
- **Decision:**
  - Lo-fi retro-computing.
  - Tokens: ink, paper, ash and ember.
  - Fonts: Space Grotesk and Departure Mono.
  - Square corners and 1 px borders.
  - Slow ambient motion, and dictated text is never animated.
  - Piq, a 12×12 parakeet, is the creature.
  - Easter eggs live only in Studio and the docs ([13](13-ui-design.md)).

## Revision R2 (user decisions, 2026-11-25)
Source: [the R2 brief](../_brief/02-revision-r2.md). GPT Astra 6.2 ([review](../_reviews/R2-astra.md), BLOCK) and Claude Fable 5.2 ([review](../_reviews/R2-fable.md), sign-off with conditions) reviewed it. Every finding was accepted and applied in R2b ([resolutions](../_reviews/R2b-resolutions.md)), which refine ADR-027 and ADR-028 below.

### ADR-025 · Steno-tap drop removed (User)
- **Decision:** no Right ⇧ tap and no "drop the last phrase" during a take. F4, 13 §2.4 and cleanup stage S1 are reserved, so IDs stay stable. `DropFence`, `StenoOutcome` and the steno columns are gone.
- **What stays:** hold to talk, double-tap to latch, Esc to cancel, ⌃⌥V to paste last, hold again to append, and spoken self-repairs (S4 `repair.typed`).

### ADR-026 · Rune for every surface; AppKit only where Rune has no API (Accepted; S-UI2 can trigger the HUD fallback)
- **Decision:** Studio, the HUD (a prewarmed Rune overlay) and the floating editor (`rune-kit` `TextArea`, lazy) are all Rune. The macOS menu bar stays an objc2 `NSStatusItem`, because Rune's `Tray` doesn't support macOS yet. There's no Swift anywhere.
- **Why:**
  - The user accepts tens of MB.
  - One toolkit is what makes the Windows and Linux ports cheap. Hex ships the same Rune HUD on all three OSes, using layer-shell on Wayland.
  - The S-UI numbers still hold: a Rune HUD reveals in 18.6 ms and takes about 15 MiB when hidden. It used 5.7% CPU at 30 Hz with continuous presents, and the target is ≤ 2% by presenting only when the meter changes ([12 §S-UI2](12-spikes.md)).
- **Fallback:** the AppKit/CALayer HUD behind the same `HudSurface` trait, on macOS only, if Rune misses ≤ 3% CPU or a 24 ms reveal. GPUI is the fallback for every Rune surface if the pin becomes unmaintainable.
- **Rune vs GPUI:**

| | Rune | GPUI 0.2.2 |
|---|---|---|
| Who and how | Anomaly (Hex's authors). Pre-release, pinned by git rev plus 6 patches, no PRs | Zed. Published crate, no patches, shaped by Zed's editor |
| Platforms | macOS (native Metal), Windows and Linux (wgpu), web | macOS, Windows, Linux |
| Overlays and tray | Overlays on all three, including Wayland layer-shell; tray on Windows and Linux | Popups; overlay and layer-shell support `[unverified]` |
| Accessibility | AccessKit on all three | None found |
| Widgets | `rune-kit`: TextArea with IME, lists, controls | Bring your own, or gpui-component |
| Agent tooling | Headless PNG render, element-tree dump, scripted input | None comparable |
| Measured (S-UI) | 24 MiB binary, Studio 36.5 MiB, <0.01% CPU idle | 4.4 MiB binary, Studio 40 MiB, 0.76% CPU idle |

- **Do we need all of Rune?** No. Parliq uses a few windows, a list, text inputs, one text area, a canvas, one overlay and a tray. Build with `default-features = false` plus `metal-backend`, `accessibility` and, on Linux only, `dbus`. Drop `embedded-fonts`, `ogg-audio`, `avif` and release `tooling` ([08](08-platform-build.md)).

### ADR-027 · The first word is never lost (User, hard rule)
- **Decision:**
  - **Truthful ready cue:** the HUD shows **arming** at key-down and **listening** only once real samples flow.
  - **Warm mic by default:** the mic stays warm for 120 s after a take (`audio.warm_window`: off / 120 s / always), so the next press is instant with up to 300 ms of pre-roll.
  - **Cold starts are flagged, never silently trimmed:** if speech was already active in the first valid frame, the take gets `onset_clip_suspected`.
  - **Lead-in:** a 160 ms encoder lead-in stops models from dropping an abrupt first word.
  - **Cleanup:** it may delete the first token only if it's a closed-set filler.
  - **Proof:** 20 rapid-start clips; warm first-word recall 100%, and zero silent cold losses ([03](03-audio.md), [10](10-performance.md), [12](12-spikes.md)).
- **No start sound:** the mic would record it.
- **Trade-off:** the macOS orange mic indicator shows during the warm window. Onboarding explains it and offers the choice.

### ADR-028 · Lists only on an explicit signal (User)
- **Decision:** S5L formats bullets or numbers only after a spoken list command ("bullet points", "numbered list") or at least 2 in-order labels ("number one … number two …").
- **Everything else stays a sentence:** "use sol gemini and opus as subagents", "first … then …" and "number one priority" are all left as said. Commas come from the model. The list is applied whole or held whole, and G5 proves the item words are unchanged ([07 §S5L](07-cleanup-guards.md), C90–C136).
- **Labs only:** a pause-comma rule is a Labs A/B candidate, not v1 cleanup.

### ADR-029 · Portable from M0; macOS first; Windows and Linux ports after M6 (Orchestrator recommendation; user may reorder)
- **Decision:**
  - **Platform boundary:** `parliq-platform` traits, with `parliq-macos` now and `parliq-windows`/`parliq-linux` at M7/M8.
  - **Portability rule:** no `cfg(target_os)` or native bindings outside the platform and engine-backend crates. `xtask check-portable` checks the portable crates against the Windows and Linux targets from M0.
  - **Order:** v2 comes after the ports.
- **Why:** it's cheap if done from day one and expensive to retrofit. Hex proves the shape. macOS budgets are never blocked on port parity.

### ADR-030 · Engines per OS (Accepted; P1/P2 decide the details)
- **macOS:** Core ML on the ANE is the daily engine. ORT, whisper.cpp and transcribe.cpp stay worker-only.
- **Windows and Linux:** the daily engine is `parliq-ort` in the agent: DirectML or CPU on Windows, CUDA or CPU on Linux. It runs the same Parakeet/Nemotron exports with our own mel front end, tokenizer and TDT decoder. `transcribe.cpp` (Vulkan or CPU) is the fallback.

### ADR-031 · Default hotkeys per OS (Accepted)
- **macOS:** hold Right ⌥, double-tap to latch, Esc to cancel, ⌃⌥V to paste last.
- **Windows and Linux:** Right Ctrl, because Right Alt is AltGr on Belgian AZERTY and left Alt opens menus. On Linux the route is the GlobalShortcuts portal, or Hyprland `bind`/`bindr` running `parliq ctl down|up` ([06](06-delivery.md)).

### ADR-027 refinement (R2b) · Coverage is recorded, and evidence is shown live
- **Coverage:** every take stores `start_coverage` and `start_uncovered_us`, from the physical press to the first trustworthy sample. Partial coverage covers a cold start, a warm ring gap, a stale epoch or a delayed Arm, and it always shows the ash `✂?` glyph (R2c; a separate slot, so it never hides `◆ N kept as said`). A partially covered take is never unmarked.
- **Acoustic evidence:** two early frames against a noise-relative threshold, or a first decoded word within 160 ms. It shows `start may be cut` **during** the take, so Esc-and-redo is cheap.
- **Cue timing:** two timestamps, ingress `sample_ready_us` and renderer `ready_cue_us`. The budgets use the presented frame.
- **The cue itself:** a bubble-level change (outline-only while arming, filled while listening). `mic starting…` appears after 400 ms.
- **Lead-in:** deterministic zeros of manifest length on every path (live, batch, recovery, worker), so replays match live.
- **Warm window:** treated as off for Bluetooth input. An abandoned press never starts it.
- **Proof:** live presses (≥ 50 cold and ≥ 50 warm on the built-in mic, plus controls) against a synchronized reference recording. If more than 10% of cold rapid-start presses lose or flag the first word, the warm default goes back to the user with that number.

### ADR-028 refinement (R2b) · List triggers narrowed for agent prompts
- **Commands:** only noun commands ("bullet points", "numbered list"…), at a clause start and followed by `:` or a sentence end. Imperatives such as "make a list" and "as bullets" no longer trigger, because prompts ask *the agent* for lists in those words.
- **Labels:** every label sits at a clause start, with a stop-word check so "number one priority is…" stays prose.
- **List shape:** one split mode per list (comma or sentence), a `ListEnd` patch, and a lead-in `.` is kept.
- **Item text:** treated exactly as prose. G5 compares items with the prose rendering.
- **`cleanup.lists`:** `off | labels | labels+commands`. As I type (agent targets) defaults to `labels`, and Light to `labels+commands`.
- **Punctuation:** the daily model must punctuate (`punctuation: full`) and meet spoken-list floors, because commas come from the model.

### ADR-032 · Proof before extras; deferrals (Accepted, Fable F8)
- **M6a, proof:** README numbers, perf CI, a same-Mac comparison with Hex, the Piq HUD atlas and the Polly egg.
- **M6b, after it:** the floating editor and realtime text. The M1 draft sink and ⌃⌥V already prevent text loss.
- **Deferred until after M6b:**
  - nl-BE model selection;
  - the `transcribe.cpp` and `whisper.cpp` worker backends. `backend-ort` stays in M5, so Labs can bench ONNX releases and M7 reuses it;
  - the suggestions inbox, correction watch and experiment cards;
  - re-run versions;
  - the docs egg, nightcap, lab scene, credits scroll and text-size scaling.
- **Also:** "tiny" is replaced by "light, with measured numbers" until the comparison exists.
- **Why:** the top-3 priorities are proven by M0–M3 plus published numbers, so the optional UI must not delay them.

### ADR-033 · Portability gate and platform contracts (Accepted, Astra A2/A6/A9/A10)
- **IPC:** `parliq-ipc` is a codec only. Transport and peer authentication sit behind `IpcTransport`.
- **Mic:** `MicDriver::open` takes a `RawBlockSink`, defined in `parliq-platform`.
- **`check-portable`:** covers 8 crates. `parliq-ui` is excluded until M7 and checked natively on the target machines.
- **Threads:**
  - a windowless Rune app with overlays registered before `try_run`;
  - AX only on the AX worker;
  - a clipboard snapshot with a hard deadline, falling back to Draft;
  - native inference objects confined to the engine thread behind `EngineHandle`.
- **Delivery:** works on an opaque prepared operation with capability evidence. `PasteRoute` has 7 persisted kinds.
- **Linux control edges:** typed, authenticated, sequence-numbered and stamped with `CLOCK_MONOTONIC`, with a lost-release timeout.
- **P1 order:** ORT streaming, then whole-take ORT CPU, then `transcribe.cpp` in a daily worker.
- **S7:** runs only if SpeechAnalyzer is reachable from Rust without Swift.

## Build (M0 onward)

### ADR-034 · S9: the self-signed identity keeps TCC grants (Accepted, S9 on mini-m4)
- **Decision:** keep `Parliq Local Signing` (self-signed, certificate leaf pinned in an explicit designated requirement) as the default signer. The Personal Team fallback isn't needed.
- **Evidence:** after one grant, two binary-changing `cargo xtask bundle --dev --install` rebuilds (different CDHashes) passed all five machine probes without a prompt (`bench/spikes/s9.json`). The physical-key edge and physical suppression are still to be observed at a real keyboard on the MBP.
- **Consequences for M1 (`parliq-macos` hotkey and paste):**
  - A created listen-only tap is not proof of Input Monitoring; use `CGPreflightListenEventAccess` and observed events.
  - Tear a tap down in order: disable it, remove and invalidate its run-loop source, invalidate the port, then stop the thread. A tap left enabled on a stopped loop swallows events.
  - Post the paste chord as a keyboard would: modifiers as flags-changed, explicit flags on every event, about 15 ms between events.

### ADR-035 · S1: the vmmap gate, Day-1 encoder files and lead-in evidence (Accepted; applied on the M1 Pro gate run, 2026-11-26)
- **vmmap gate:** S1 (and every later "0 B inference Metal" check) requires no growth of `IOAccelerator` / `AGX` / `Metal` regions over the pre-load baseline. IOSurface is recorded, not gated. On mini-m4 a `CPUOnly` load of the Nemotron EN 1120 ms encoder already maps 15.5 MiB of IOSurface (36 MiB with `CPUAndNeuralEngine`), and IOAccelerator stays at its 144 KiB pre-load level either way, so "0 B IOSurface" can't be met by any Core ML model and doesn't indicate GPU use. IOSurface pages count inside `phys_footprint`, which 10 §1.1 already budgets.
- **Neural footprint:** on macOS 27 the ~0.6B encoder weights are billed to `ri_neural_footprint` (545–607 MiB on M4), not `phys_footprint` (14–75 MiB after load, 20–118 MiB after 100 predictions). 10 §1.1 already reports the two separately. S5 decides which budget the neural share counts against; S1 doesn't.
- **Nemotron 3.5 Day-1 files:** `encoder-v2/<tier>ms/encoder_v2.mlmodelc` (shared by `latin/` and `multilingual/`) plus the variant's `decoder_joint`, `preprocessor` and `tokenizer.json`. `prompt_id` is an encoder input; `nl-NL` = 16 in both variants, so `latin/` serves Dutch.
- **Lead-in evidence:** with 0 ms lead-in, all three Nemotron 3.5 tiers dropped the first word ("Hallo,") of a clip whose speech starts 19 ms in; the initial 160 ms lead-in restored it (WER 0). Nemotron EN and the offline adapters kept their first word at 0 ms. This supports the initial 160 ms; S2b still tunes it on real presses.
- **Why:** read literally, "0 B IOSurface" would fail every adapter for a reason that has nothing to do with the GPU. The change keeps the Metal guarantee and records the real cost.
- **Alternatives:** keep "0 B IOSurface" and fail every adapter; or gate on IOSurface above a `CPUOnly` baseline (rejected: it needs a second load per gate, and the `CPUOnly` figure isn't a stable reference).

### ADR-036 · S8 capture prototype: AUHAL, a prepared unit, timer-drained warm idle (Accepted for wired inputs after M1 Pro session A, 2026-11-26; Bluetooth pending session A2)
- **M1 Pro result (built-in mic, 100 trials per backend):** press → first sample p95 is 75.1 ms with a fresh AUHAL, 70.5 ms with cpal and **32.9 ms with the prepared unit**; ingress ready p95 87.5 → 45.5 ms. The prepared unit saves ~36 ms on every cold press; the mic's own power-up (~31 ms) remains. The device never ran while prepared (0/100). Warm window 0.35% / 0.24% CPU (per-block / timer drain), 0 HAL-thread allocations, clock +3.5 ppm. `bench/spikes/s8.json`.
- **AUHAL, not cpal.** On macOS cpal drives the same HAL output unit through coreaudio-rs, so cold timing is identical (press → first sample p50/p95 36.7/39.7 ms AUHAL vs 37.4/39.3 ms cpal, 100 trials each, BlackHole on mini-m4, `bench/spikes/s8.json`). Calling AUHAL directly also gives the device sample time and timestamp flags (cpal hides the sample time, so discontinuities are invisible), UID selection without enumeration, and the prepare/start split below. cpal stays the S8 comparator and 12's M1 fallback.
- **Prepared unit.** When the warm window is off or has expired, keep the selected device's AUHAL instantiated, configured and initialized but stopped (`Closed` holds a prepared unit; 03). A press then only calls `AudioOutputUnitStart`: press → first sample p50/p95 7.4/7.9 ms instead of 36.7/39.7 ms. While prepared the device isn't running (0 of 100 trials), the orange mic indicator stays off (screen recording on mini-m4), and the unit costs about 0.2 MiB of footprint. Re-prepare on a route or format change, wake and unlock. **Pending on the MBP:** the built-in mic's own power-up may dominate there; a prepared Bluetooth input must not pull the headset into HFP (session A2).
- **Timer-drained `WarmIdle`.** In `WarmIdle` the producer doesn't wake ingress per block; ingress drains the ring every ≤ 100 ms (the ring holds ≥ 500 ms). `Arm` re-enables per-block wakes and wakes ingress at once, so the press path is unchanged. Warm-window CPU fell from 0.26% to 0.18% and process-billed energy from 0.18 to 0.13 mW, at the cost of ~15 rusage wakeups/s (the 100 ms timer). The same run shows why `Arm` must re-enable the wakes: with them off, the window-open cold start was seen 61 ms after the press instead of 47 ms.
- **What "wakeups" means.** The rusage package-idle and interrupt counters (10 §2.1) don't count the HAL IO thread's wakeups, which arrive as IPC from `coreaudiod`: ~94 callbacks/s at 512 frames and 48 kHz show up as ~0/s. 10 §1.3's warm-mic wakeup budget is measured with the rusage counters; S8 reports estimated thread wakeups (callbacks + ingress drains) beside them.
- **Key timestamps.** Posted CGEvents carry mach-clock **nanoseconds** on macOS 27 (M4), the domain `RawBlockMeta.host_ns` uses after the timebase conversion, so 06's key-down time projects into capture without rescaling. A physical HID key event is checked on the MBP.
- **Consequence:** 03 gains the prepared unit and the timer-drained warm idle; 12 §S8 keeps every gate open until the M1 Pro session.
- **Portability (owner question, 2026-11-26).** Choosing AUHAL doesn't make the ports harder. The shared code sits above `MicDriver`: `parliq-audio` (raw-block ring, pre-roll, coverage test, clock fit, fence, spool) and everything after it run unchanged on every OS. The driver below it is about 600 lines per OS either way, because the first-word rule needs what cpal hides on every backend: device sample time and discontinuities (AUHAL), `DATA_DISCONTINUITY` and an independent `TIMESTAMP_ERROR` check (WASAPI, 03), and a start/stop split that removes ~30 ms from every cold press. So the cpal comparator stays, and at M7 it moves out of `parliq-macos` into a small platform-side crate that any OS can use as its bring-up driver; each port then swaps in its native driver when its P1/P2 gate needs it. On Linux, 03 already lets cpal ship if it passes the S8-style checks.

### ADR-037 · Cleanup spec corrections from the M0 build (Accepted)
- **Context:** building `parliq-clean` against 07's fixture table and property tests turned up rows that contradicted the guard order, a missing pause, and seams where the pipeline wasn't idempotent.
- **Decision:**
  - **Guard attribution:** a held patch is attributed to the first guard, in G0–G8 order, whose failure names it. G7 always wins and sends the chunk to the fallback ladder. So a deletion of the take's first content origin is a G0 hold (C78, C81), and `you know` is a G4 hold (C76).
  - **Stages read the current view:** stutters see through closed-set fillers ("the um the"), and a filler inside a spoken number is absorbed by the S7 patch ("twenty um five" → "25").
  - **G0 closes the whitespace fast path:** a `Whitespace` patch must touch only whitespace, and patch bytes glued onto an untouched word fail G0.
  - **Case-only decorator edits** may touch `Number` and `Term` spans (C117 "One, two, three").
  - **Interim choices:** a hand-written common-word list (about 1 350 words) stands in for the 20k list, and the phonetic key is a reduced Double Metaphone primary code.
- **Why:** each change holds back or proves at least as much as the text it replaces, and the property tests (13, run at 25 000 cases) now pass. Details are in 07 "M0 implementation changes".
- **Open:** source and license the 20k common-word list, then re-check S6 near-miss suggestions against it.

### ADR-038 · The `arming` bubble is filled, dashed and empty (Accepted)
- **Context:** S-UI2 on mini-m4 showed the outline-only `arming` bubble (1 px ash border, no fill) disappearing on a bright wallpaper. The owner asked for something more distinct, suggesting a black box with an orange (ember) outline, solid or dotted.
- **Decision:** `arming` is the ink bubble with a 1 px dashed paper@55% border (3 pt dash, 3 pt gap), no shadow, and nothing inside: no ready dot, no bars, no Piq. After 400 ms it shows `mic starting…` in ash. `listening` stays the solid bubble with its shadow, a 300 ms ember border, the ember dot and live bars.
- **Why:** the ink fill makes it readable on any wallpaper, and dashed + empty vs solid + shadow + bars is still a bubble-level change you see out of the corner of your eye. The outline is paper rather than ember because ember is the truthful "mic is live" signal (13 §3.1.2: nothing turns ember before real samples arrive). An ember outline during `arming` would make people start talking before the mic is ready.
- **Alternatives:** ember outline, solid or dashed (rejected for the reason above); keep the unfilled ash outline (rejected: it can't be seen on bright wallpapers).

### ADR-039 · S1 on the M1 Pro: Nemotron 3.5 streams on the 1st-gen ANE only at 2240 ms (Accepted)
- **Result:** the M1 Pro gate run (2026-11-26, `bench/spikes/s1.json`) passes 9 of 11 variants: Nemotron EN 560/1120 ms, all five Parakeet Unified tiers, Parakeet Ultra offline, and Nemotron 3.5 `multilingual/2240ms`. Nemotron 3.5 `latin/1120ms` and `multilingual/1120ms` fail the real-ANE-timing check: encoder p95 ~191–194 ms per chunk and RTFx ~4.6, so the 1st-gen ANE doesn't accelerate them (both pass on the M4). Transcripts were still exact (WER 0).
- **Decision:** following 12's bounded fallback, only those two variants fail; every other variant goes on to S2b. The 2240 ms export is not used for daily streaming, because it isn't a trained operating point (04). For `nl-BE` on the baseline machine, **Parakeet Ultra (offline, pause-segmented) is the candidate** in the deferred Dutch shootout (ADR-032), unless an export of Nemotron 3.5 at a trained cadence that places on the M1 ANE appears by then (an S3-style converter could provide one).
- **Why:** running Nemotron 3.5 1120 ms on the CPU would cost ~17% of a core while dictating Dutch, against priority 2 (footprint), and English isn't affected. Dutch is optional and its ranking is deferred anyway.
- **Alternatives:** use the 2240 ms export (rejected for daily use: untrained cadence and twice the partial latency; Labs may still bench it); accept CPU Nemotron 3.5 (rejected: footprint).

### ADR-040 · The macOS HUD uses the AppKit/CALayer fallback (Accepted, S-UI2 on the M1 Pro)
- **Result:** on the M1 Pro (2026-11-26, `bench/spikes/s-ui2.json`) the Rune HUD inside the agent passes reveal (p95 2.2 ms) and footprint (17.2 MiB hidden, 21.3 MiB animating), but metering costs **6.64%** of one core at 18.6 presents/s, above 12's 3% line. Each Rune present costs ~3.4 ms of process CPU on the M1 Pro (~1.7 ms on the M4), spread over Rune's frame build, Metal command submission and Core Animation, with no single hotspot. A 15 Hz cap would still be ~5.5%, so tuning can't reach 3%.
- **Decision:** apply 12 §S-UI2's bounded fallback. On macOS the HUD is a non-activating `NSPanel` with Core Animation layers (bubble, border, ready dot, 15 bar layers, text layers) behind `HudSurface`, in `parliq-macos`. Bar updates change layer properties inside a `CATransaction` with actions disabled, so the WindowServer composites them and the agent does almost no per-frame work (S-UI measured 0.60% and a 14.3 ms reveal). The HUD logic (phases, timers, meter quantisation, status copy, ready-cue stamping) moves to portable code shared by both renderers; only drawing differs. **Windows and Linux keep the Rune HUD; the editor and Studio stay Rune on every OS.** The agent still links Rune for the editor; the HUD overlay stops being registered on macOS.
- **Why not GPUI** (owner suggestion, 2026-11-26): memory turned out fine on the M1 Pro (the ~100 MiB was specific to the M4), and the problem is per-present CPU. GPUI also renders in-process through Metal, so it would pay the same kind of per-frame cost, plus a second GPU toolkit in the agent. Core Animation layers move the rendering out of the process.
- **First measurement (mini-m4, same harness, 2026-11-26):** metering 0.49% CPU vs Rune's 2.93%, footprint 16.7 MiB vs 75 MiB, reveal p95 0.21 ms vs 0.93 ms (`cargo xtask sui2` and `sui2 --rune-hud`). The M1 Pro re-run decides the gate. `--rune-hud` keeps the Rune overlay available on macOS for comparison runs.
- **Alternatives:** cut the meter to ~6 Hz to fit Rune under 3% (rejected: it looks broken); profile and patch Rune's per-present path upstream (worth filing, but it's not a fix on the pin); GPUI (above).

### ADR-041 · Build M1 now; the remaining M0 human gates run alongside (Accepted, owner decision 2026-11-26)
- **Decision:** the owner chose to start the product (M1) without waiting for the rest of the human-run M0 gates. The architecture they test is already fixed by accepted ADRs (034 TCC, 035/039 Core ML, 036 AUHAL, 040 HUD), and M1 builds on it as-is.
- **Still open, to run when the MBP suits the owner:** the S-UI2 metering re-run with the Core Animation HUD (`bench/mbp-session.md` steps 0, 2, 4); S8 session A2 (AirPods HFP avoidance), session B (energy, `sudo`) and the live rapid-start presses (now session C, which needs M1's hotkey and capture anyway); S2a corpus recording (needs a recorder tool, built during M1). S2b decoder parity is M1 work and runs on mini-m4.
- **Risk accepted:** if a deferred gate fails, the fix lands behind the trait it already sits behind (`HudSurface`, `MicDriver`, the engine adapter), so M1 code above those seams stays. 14's "spikes before code" rule is relaxed for these gates only; M1 exit still needs them, because its first-word and HUD criteria are the same measurements.

### ADR-042 · M1 store: the whole v1 DDL, a never-blocking writer, conservative recovery (Accepted)
- **Schema:** `parliq-store/migrations/0001_v1.sql` is the complete 02b DDL (core and bench) copied verbatim, although M1 writes only takes, dumps, transcript versions, attempts, drafts, the model registry and settings/rule revision 1. 02b names that whole block as `0001_v1.sql`; shipping a subset would mean editing v1 after dev DBs exist, or a second migration that only adds what v1 should have had.
- **Writer:** one thread owns the read-write connection. `StoreHandle::try_post` uses a bounded `sync_channel` and never blocks: on a full queue or a stopped writer the command comes back to the caller (boxed `PostError`), which keeps the paste path free of SQLite waits by construction. Each command is one immediate transaction; commits are reported through an `EventSink` after commit. WAL auto-checkpoint is off; the writer runs a passive checkpoint after 1 s of an idle queue.
- **Recovery:** writes are asynchronous, so a missing row proves nothing. At open, every take whose `output_state` is still `pending` becomes `Unconfirmed`/`CrashUncertain` with a `recovery` attempt (no payload), a dangling attempt intent is settled the same way, `capturing` becomes `partial`, and missing coverage becomes `partial` + `unknown`. Only a settled output counts as no-post evidence. A recovered take isn't eligible for Paste Last until the user saves it explicitly (06).
- **Interim types:** `DeliveryOutcome`, `DeliveryEvidence`, `ClipboardDisposition` and `PasteRoute` aren't in `parliq-core` yet, so they live in `parliq_store::delivery` with their SQL codes kept in a store-local trait. Moving them to core moves only the type definitions. Settings revision 1 is the 02b defaults as untyped JSON (seeded by the caller, with macOS defaults by default) until the typed `SettingsV1` codec lands. Rule revision 1 digests `{"v":1,"terms":[],"rules":[]}` plus a bootstrap compiler version, which M3's rule compiler replaces.

### ADR-043 · Speech gate, release fence and spool as built in M1 (Accepted)
- **Context:** M1 builds 03's speech gate, step-4 fence, onset-clip detector and spool in portable `parliq-audio`. A few points 03 left open, or that fixtures showed needed a guard, needed a decision.
- **Decision:**
  1. **The gate runs only on Take audio.** It works on the quantized canonical samples, and the Take is its epoch (frames aligned to `SampleIndex(0)`, reset at the start and at gaps). Warm idle runs no gate (priority 2). `N_ref` for the onset check is the last reliable `N10` of the previous Take on the same device. A warm Take starts at most 300 ms before the press, so a release within ~0.4 s of the press has fewer than 10 prior frames and gets the base tail, not the quiet shortcut.
  2. **`N10` is capped at 0.003 inside the threshold** (`max(0.00050, 4 · min(N10, 0.003))`). Fixtures F10/G4 showed that uninterrupted speech drives `N10` to speech level, so `4 × N10` calls speech inactive. That loses the earned extension, and with ≥ 10 frames it would take the zero-tail quiet shortcut mid-word. A real room floor is far below the cap. S4 tunes it with real speech.
  3. **Fence windows are release-relative**, and a break is confirmed on the third consecutive non-active window; the fence ends there. After key-up, audio beyond the smallest possible fence is held back until the fence decides, so no consumer ever sees audio past the fence. A `Release` that arrives after audio past `K` was emitted disables the quiet shortcut.
  4. **Quantize once, in the capture owner.** The engine gets `i16 / 32768.0` and the spool gets the same `i16`, so live and replay are bit-identical (03 step 6, acceptance 2).
  5. **The capture owner drives the spool; the coordinator triggers the seal.** `CaptureCmd::Arm` carries the `TakeId`. Ingress only enqueues into a writer thread (2 s budget, pooled buffers). Checkpoints stop at key-up and resume with `SpoolHandle::seal` after the post (10's zero-fsync invariant), with an auto-seal 15 s after the fence as a safety net.
  6. **Bounded `ENOSPC` fallback:** a failed append, checkpoint or acceptance marker records a hard partial boundary at the last complete block (or last checkpoint) and stops writing that Take. Dictation and delivery continue, and the seal is `Partial` with the missing range. Without a durable acceptance marker, recovery deletes the Take.
  7. **CRC-32 and SHA-256 are implemented in-crate** (~150 lines, checked against standard vectors) instead of adding `crc32fast`/`sha2` to the portable graph.
- **Why:** each choice keeps the release path short (no syncs or extra waits after key-up) and the agent light, and resolves ambiguity on the conservative side: base tail rather than zero tail, partial rather than complete.
- **Open:** S4 tunes the cap, the 40 ms bridge and the 4× factor on real speech. Darwin `sync_data` maps to `F_FULLFSYNC` in std, so the checkpoint cost on the M1 Pro and the power-loss claim still need measuring on mini-m4 (S11 ran on desk-1: process kills only).

### ADR-044 · Nemotron EN decoder: Core ML split stays the macOS default; Accelerate and portable runners ship with token parity (Provisional, S2b on mini-m4)
- **Result (mini-m4, 2026-11-26, `bench/spikes/s2.json`):** `decoder.parliq-bin` is converted from the pinned upstream checkpoint and proven against the Core ML FP16 weights (bit-equal after the gate permutation). On the S1 fixture, `AccelerateDecoderRunner` and `CpuDecoderRunner` emit exactly the Core ML split decoder's tokens, and full transcripts match; both are within ~1e-6 of a float64 PyTorch golden. Per 10 s take Accelerate decodes in ~96% of Core ML's time (predictor ~260 µs vs ~213 µs per step, because FP32 weights are DRAM-bound; joint ~6 µs vs ~38 µs). It also costs **+38 MiB `phys_footprint`**, because Core ML's FP16 decoder weights aren't billed and the FP32 pack is.
- **Decision:** `NemotronEngine::load` keeps the split Core ML decoder on macOS. `NemotronEngine::load_with(dir, lead_in, DecoderKind::{Accelerate, Cpu})` selects the pack runners, and the fixture test asserts token parity for all three on every run. `CpuDecoderRunner` is the portable reference and the Windows/Linux decoder.
- **Why:** speed is the first priority, but its metric is key-up → text. Only the last chunk's decode is on that path, and that's about 2 ms for either runner, so the 4% whole-take gain doesn't show up there. Footprint (priority 2) is clearly worse. "When unsure, keep the agent lighter."
- **Risk:** the FP32 path has a near tie on the fixture (top-2 margin 0.039) smaller than the FP16-vs-FP32 logit gap (0.19 on the winner). On other audio, Core ML and the FP32 runners may pick different tokens. The FP32 runners are the closer match to the reference.
- **Revisit when** any of these lands: (1) the same test on the M1 Pro (different bandwidth and Core ML call overhead; the gate machine decides); (2) an mmap'd pack, whose clean file-backed pages would bring footprint to parity and flip the decision on speed; (3) a fused FP16 kernel (S2b bench: ~1/3 faster than FP32 `sgemv`, half the pack; needs inline asm while Rust's `f16` is unstable, and FP16-rounded weights). Switching is a one-line change in `NemotronEngine::load`.
- **M2 note (mini-m4):** with the M2 stateful mel the risk above showed up. On `s1-en` the split Core ML decoder has an exact FP16 tie (top-2 margin 0.0) at its 9th joint call, and the FP32 runners emit the same token two frames earlier. Token ids and text stay identical; word ranges differ by ≤ 2 frames. The S2b test now compares logits only where both runners saw the same inputs, and allows a split only on an FP16 near-tie. Live and batch use the same decoder, so AC-9.2 parity is unaffected.
- **Also:** `DecoderRunner` gains a provided no-op `begin_chunk(enc_frames, t_len)` hint, called once per chunk by `decode_transducer_chunk`. Runners must give the same tokens with or without it, and the loop's behaviour is unchanged.

### ADR-045 · M1 delivery as built (Accepted, `--deliver-probe` on mini-m4)
- **Snapshot readers:** M1 counts every outstanding clipboard reader against 06's cap of 1, healthy or stalled, so at most one reader thread exists. A press that overlaps a ~1 ms healthy read gets a Draft. Revisit if the probe or e2e ever shows it.
- **Snapshot and restore APIs:** the snapshot reads through the Carbon Pasteboard so system-translated flavors can be skipped; restore writes `NSPasteboardItem`s with one `writeObjects:`. Some translated flavors (`public.utf16-plain-text`) aren't flagged on boards our own process wrote, so they're restored too; before and after still compare equal.
- **Field identity at dispatch:** if the AX recheck fails at dispatch, the outcome is Draft, because the field identity is uncertain (06 step 4).
- **Types:** `CaretContext` stays in `parliq-deliver` until a second crate needs it. The delivery result enums (`DeliveryOutcome`, `DeliveryEvidence`, `ClipboardDisposition`, `PasteRoute`) live once in `parliq-core::delivery`, shared by `parliq-deliver` and the store.
- **Probe result (mini-m4, 2026-11-26):** exact text in an own field and in TextEdit via `CGEventPostToPid`, selection replaced, 100/100 dictations exact with the sentinel clipboard identical afterwards and no double paste, secure field → Draft with nothing posted (`results/deliver/`).

### ADR-046 · Perf harness: payload-stamped signposts read back from the unified log (Accepted)
- **Signposts:** the portable names and calls live in `parliq_platform::signpost` (a process-wide sink installed once at the composition root; one atomic load when none is installed), and the macOS sink is `parliq_macos::signpost::OsSignposter`: a ~60-line C shim (`csrc/signpost.c`, built by `cc`) expands the `os_signpost` macros, which need literal names, under the profile's agent subsystem, category `pipeline`. Every mark's payload is `t_ns=<Mach host ns> v=<i64>`, the host time the mark stands for. Interval ids are the gesture generation (`GestureId.0`), which the coordinator, ingress and HUD all know without sharing state; `TakeId` is a ULID and doesn't fit a signpost id.
- **Intervals come from payloads, not emission times.** Intervals that 10 defines from the physical key-down (`hud.first_frame`, `capture.sample_ready`, `capture.ready_cue`, `take.total`) are begun on the coordinator a moment after the key event, with the key event's timestamp in the payload; `xtask perf` subtracts payloads, so the late begin doesn't skew numbers, and Instruments still shows the right intervals to the eye.
- **Read-back:** `xtask perf` reads the run's marks with `log show --signpost --style ndjson` (verified on macOS 27.2.1: signposts persist and carry `eventMessage` with the payload). No in-process recorder or extra IPC: the numbers come from the same signposts Instruments shows. A check fails the run if signpost key-up → transcript differs from the harness report.
- **Instrumented target:** `tools/target-app` (`parliq-target`), an `NSTextView` window with an Edit menu, logging every change (full text) and focus/activation with `mach_absolute_time` × timebase, the agent's clock. xtask wraps it as an ad-hoc-signed `Parliq Target.app` and launches it with `open` so it's a normal frontmost app. A take's text is observed when a change after its key-up inserted exactly that text.
- **Cue trials** are down → `listening` → Esc → up, all before the intent threshold, so the hold reducer abandons the press (the HUD shows `too short · discarded`). An abandoned press never starts or extends the warm window (03), so cold trials stay cold in one long-running agent, and warm trials stay inside the window opened by the last accepted take. The cohort is verified from the sign of `sample_ready_us` (negative = pre-roll).
- **Numbers:** mini-m4 runs are labelled functional/preliminary (harness edges stamped on arrival, M4) and carry `budget_eligible: false`; `--record` writes them to `bench/perf/<host>/`. Budgets are only passed on the M1 Pro with physical keys.
- **Alternatives:** an in-process recorder streaming marks over the harness socket (rejected: a second timing path that could disagree with Instruments; kept as the fallback if `log show` ever drops marks); emitting begins only at the real key-event time from the tap callback (rejected: the tap callback does constant-time bookkeeping only).

### ADR-047 · The agent's phys_footprint carries the encoder's ANE share; gates report it as its own line (Accepted for measurement; budget open for S5, mini-m4 2026-11-26)
- **Finding:** the ~580 MiB that the first M1 perf run saw during takes (10 §3.1b) is the Nemotron int8 encoder's ANE share: 571.5 MiB, i.e. the 562 MiB `weight.bin` plus ~10 MiB. It isn't a leak or an extra copy made by our code. How the kernel bills it depends on how the process was launched:
  - **Process launched through LaunchServices** (the agent, an `LSUIElement` app): the share is billed *into* `phys_footprint`. `footprint <pid>` lists it as `572 MB Owned physical footprint (unmapped) (neural)`, and `ri_neural_footprint` reads 0.
  - **Shell process, or a child spawned by an app** (S1's probe, the fixture test, a worker): the same share goes to `ri_neural_footprint`, and `phys_footprint` stays at the process's own 75–120 MiB.
  - **The real cost is the same in every context:** system wired memory rises by ~600 MiB. Only the ledger differs.
  - **In the agent** (`cargo xtask mini perf m1`, `bench/perf/mini-m4/2026-11-26-m1-ane-split.md`): `phys_footprint` is 661.4 MiB at the end of the take loop, a 572.0 MiB ANE share plus 89.4 MiB of the agent's own. It is 77.4 MiB idle and 89.9 MiB in the warm-mic window, with the share at 0.1 MiB.
  - S1's "weights are billed to `ri_neural_footprint`" was a property of its shell-launched probe. Reproducer: `crates/parliq-coreml/examples/residency_contexts.sh`.
- **The OS evicts the share:** it is resident from the first prediction until 5–10 s after the last one. Then the OS releases it: wired memory and `phys_footprint` drop back to the process's own ~75–90 MiB, and the `MLModel` stays loaded.
  - The next prediction reloads it at ~45–50 ms extra on that encoder call. A 0.8 s take encodes in 72–78 ms after 20 s idle, against 27–28 ms warm (mini-m4).
  - A long take hides the reload in its first mid-speech chunk. A take whose only chunk is encoded at finalize (≲ 0.96 s of speech with the 160 ms lead-in) pays it in `I1`.
- **Ruled out** (same probe, in both contexts):
  - the decoder variant: the share is 571.5 MiB with the Core ML split or the Accelerate pack, and Accelerate adds its +38 MiB to the process's own share, as in ADR-044;
  - per-chunk tensors and autorelease pools: the own share stays flat across takes;
  - the capture bridge's per-block `to_vec()`: the probe pushes the same way;
  - IOSurface: a constant ~36 MB, as in S1 (ADR-035).
- **Side finding for S5:** Core ML's compiled-ANE cache is per executable. The same model took 6.5–7.3 s to load the first time under a new binary path, against ~0.4 s for a binary that had loaded it before. Every new dev-bundle path pays one ANE compile.
- **Decision:**
  1. Footprint gates and `xtask perf` report the share whichever ledger carries it: `ane_share` = the neural-tagged memory inside `phys_footprint` (from `footprint <pid>`) + `ri_neural_footprint`, and `own` = `phys_footprint` − the neural memory inside it. 10 §1.1's rows are read against both lines. Moving the share to another ledger or process doesn't remove it.
  2. No engine code change. Nothing in our live path inflates the share, and Core ML has no API to shrink or pin it.
- **Consequences for 04 §7 and S5 (not built in M1):**
  - (a) The OS already provides an "ANE-evicted Warm" state: `MLModel` loaded, own share only (77 MiB in the agent), ~50 ms reload on the next encoder call. The `Warm → Parked` dwell saves only the `MLModel` and its Core ML state, not the 572 MiB. S5 weighs `Parked → Active` reload against this ~50 ms.
  - (b) A daily worker isn't a footprint fix. It moves the share into the worker's `ri_neural_footprint`, where a `phys_footprint` gate would miss it.
  - (c) A 0.6B int8 encoder can't meet the Active row (≤ 475 MiB): the 572 MiB share plus ~85 MiB own is ~660 MiB. The options for S5/M2 are a lower-bit encoder (share ≈ 420 MiB at 6 bits or ≈ 290 MiB at 4 bits; S3 conversion plus the accuracy gates), or an ADR that budgets the ANE share as its own row. This ADR doesn't change any budget.
  - (d) For short takes after an eviction, a key-down "touch" of the encoder (one dummy chunk while the user speaks) would take the ~50 ms reload off `I1`, at the price of bringing the share back for every accepted press. M2's residency machine decides.

### ADR-048 · S10 paste routes: `ToPid` everywhere, `Hid` posts a balanced Command pair (Accepted, `cargo xtask s10` on mini-m4)
- **Route:** `CGEventPostToPid` landed every S10 payload in TextEdit, Notes, Terminal, Ghostty, Safari and Chrome (`<textarea>`, `<input>`, `contenteditable`) and VS Code, under U.S., Belgian AZERTY, Dvorak–QWERTY⌘ and Dvorak. `ToPid` is the only route used. The qualified `Hid` list in `parliq_macos::deliver::route` is empty, and a target is added only when `ToPid` fails there and `Hid` lands (06 · Route fixture table). The receipt and the attempt facts record the route and input source.
- **HID posting:** `Hid` posts Command down, V down, V up, Command up at the HID tap. With only a ⌘-flagged V pair, the HID system state kept Command held, so every later take drafted on `modifiers_held` and the user's next keys would have carried ⌘. This was found by S10's first run and fixed in `EventPair::post_hid`.
- **Stalled provider:** confirmed on the real board. A provider that never answers drafts the take at the 150 ms snapshot deadline, later presses draft at once while the reader is outstanding, nothing is posted, and the stuck read returns when the provider goes away (06 acceptance test 6).
- **Open (lead/`parliq-deliver`):** some evidence is weaker than the landed text. Safari composes combining marks to NFC, and terminals' AX text areas don't move their selection on paste. Both give `ObservedMismatch` ("sent · couldn't verify") although the text arrived. Chrome and Electron expose no web AX by default, so their pastes are `DispatchOnly`. Two options to decide: compare under canonical equivalence in `judge`, and treat a terminal text area whose selection doesn't track as opaque (`DispatchOnly`, "sent"). Neither ever turns a miss into `Inserted`.
- **Evidence follow-up (lead, same day):** `judge` compares under Unicode canonical equivalence (NFC) with the caret checked against the text that actually landed, and the AX observer treats a view whose `AXValue` isn't settable (terminal scrollback) as opaque. S10 re-run (`results/s10/1795723430-s10.json`): Safari accents now `Inserted · ExactText`; Terminal and Ghostty `Unconfirmed · DispatchOnly` ("→ sent") instead of a false "couldn't verify"; the only remaining mismatches are Safari `<input>` multi-line payloads, whose line feeds the field really turns into spaces.

### ADR-049 · Model registry as built: compiled-in pins, staged installs, S1-fetch migration, downloads only from xtask for now (Accepted, desk-1 + `e2e hello` on mini-m4)
- **Where:** `parliq_store::models` (04 §6). `Registry::new(data_dir(profile, …))` owns `models/catalog/<id>/` and `models/custom/custom-<16hex>/`. The agent calls `resolve(default_model(), legacy_s1_dirs(…))` at startup (off the release path) and gets an `InstalledModel`. Its `manifest.audio.lead_in_ms` goes to the engine (no hard-coded 160), and its `model_ref()` (id + `root_sha256`) goes to History (AC-13.1).
- **Pins are code:** catalog manifests are compiled in (`crates/parliq-store/catalog/*.json`). An installed catalog manifest whose files differ from the build's pins is `Outdated` and never loaded. If only its metadata differs, it is rewritten in place. The default model is `nemotron-en-v2-1120ms`: FluidInference `encoder-v2` 1120 ms plus the split Core ML predictor and joint (ADR-044). That is 18 files, 609 MB, hashed from `bench/spikes/s1-files.sha256`. The 560 ms tier, the fused `decoder_joint` and the locally converted `decoder.parliq-bin` aren't part of it.
- **One install path:** migration, import and download all stage into `<name>.partial/`. Each artifact's size and SHA-256 are checked as it arrives; a failing file is deleted and the rest stays staged. Then the manifest and `receipt.verified.json` are written, and the directory is renamed into place (any old copy is moved aside, then deleted). The `models/.download.lock` `flock` serializes writers across processes. A busy lock is a typed `Busy` error, never a wait.
- **Receipt:** `(size, mtime_ns, inode)` per artifact, never `st_dev` (04 §6.1). If a stamp changed, the next open re-hashes everything and rewrites the receipt. A real mismatch fails that open, and `resolve` heals it from the S1 fetch when one is present. Windows has no stable inode in std, so it uses size and mtime.
- **Migration, not re-download:** `legacy_s1_dirs` covers `$PARLIQ_MODELS/nemotron-en`, then `~/parliq-models/nemotron-en`, with symlinks followed (the MBP's `~/parliq-models → ~/Code/p/Parliq/models`). A directory qualifies only when every pinned file is present at its pinned size. Its files are copied with `std::fs::copy`, which clones on APFS (no extra space, independent inodes), then verified like a download. The S1 tree stays as it is for the spikes and `parliq-coreml` examples. `model fetch` uses the same directories as seeds before going to HTTPS.
- **Network boundary:** the only HTTP client is `ureq` (rustls, compiled-in webpki roots, no gzip), behind parliq-store's optional `download` feature. `cargo xtask model fetch` enables it; the agent doesn't. `xtask lint` fails if any other crate depends on an HTTP client, if parliq-store's dependency stops being optional, or if a portable crate or the agent graph contains one. In-app download (AC-17.1/18.2) lifts the agent part of this rule with its own ADR. URLs are `download.base_url` (must be `https://`) + artifact path, and redirects are followed. Integrity rests on the compiled-in SHA-256, not on the host.
- **Proof (mini-m4, `e2e hello`):** the first launch migrated `~/parliq-models/nemotron-en` in 0.38 s (clone and hash, 609 MB) and passed. Core ML's compiled-ANE cache is also keyed by the model's path (compare ADR-047's per-executable cache), so that first launch paid a one-time recompile: `engine ready` came 9 s after start, and the first take's key-up→text was 1983 ms. The next launch trusted the receipt (`rehashed=false`), was ready in 0.25 s and did key-up→text in 66.7 ms, in line with earlier runs (62–70 ms).
- **`root_sha256`:** SHA-256 of `"<sha256>  <path>\n"` lines sorted by path bytes, i.e. `sha256sum <files> | LC_ALL=C sort -k2 | sha256sum`.
- **Not built yet:** the 2× free-space check (no portable `statvfs` without a native dependency; a full disk fails the write with a typed I/O error and keeps the partial for resume), the `MLComputePlan` placement check at install (`preferred_ane_op_pct` stays `null`; it belongs to `parliq-coreml`), `import --in-place` and `.mlpackage` compilation, and the `model_registry` download states (`downloading`/`paused`/`failed`). Only `ready` rows are written today, at startup.

### ADR-050 · Crash recovery: the recovered text becomes a new draft, the take stays Unconfirmed; shown in the menu bar (Accepted, `e2e recover-after-kill` on mini-m4)
- **No proof of no-post exists after a kill.** Store writes are asynchronous, and the spool's key-up `hold` writes nothing to the sidecar, so neither a missing `TakeClosed` nor an unsealed spool proves the paste never happened. A durable pre-post marker would put a disk wait on the release path. So every take that `Store::open` finds unresolved stays `Unconfirmed / CrashUncertain` (02b rule 1), including one killed while still held.
- **What recovery does** (`apps/parliq/src/recovery.rs`, its own thread after dictation is up):
  1. It seals each open spool take to its validated prefix: `spool::seal_recovered` cuts the torn suffixes, then writes a `Partial` seal with the new `EndReason::Recovered`. Then it posts `AudioClosed`.
  2. An accepted spool take with no store row gets `TakeAccepted` + the new `StoreCmd::TakeRecovered`. A sealed take whose `AudioClosed` was lost gets it again.
  3. It replays the sealed prefix through the same engine thread, with the same manifest zero lead-in (160 ms) and the same `pcm16_to_f32` conversion as live capture. Between chunks it yields to live takes.
  4. It stores the result as a `rerun` transcript version and saves it as a **new draft** (reason `recovered`) linked through `draft_sources`.
  The take's output is never rewritten, so "Unconfirmed is never converted to a draft" holds. Paste Last offers the draft with `may_duplicate` while a source take is `unconfirmed` (06: "show that posting again may duplicate"). Nothing is posted until the user presses ⌃⌥V.
- **Indicator:** 13 and 06 say nothing about how a recovered take is shown. The HUD is per gesture, and presenting it at launch would cost a frame and could steal attention. So the lighter option wins: a static `⌁ Paste recovered take ⌃⌥V` menu item plus a `⌁` after the status glyph, set on main through the dispatch queue and cleared after the next delivered Paste Last.
- **Quit drain (06):** the menu's Quit no longer sends `terminate:` straight to AppKit, which exited without running any Rust teardown. Instead:
  1. the coordinator interrupts a held take (it becomes a draft) and lets a finalizing one deliver;
  2. the spool shuts down (fenced takes seal `Complete`, the rest `Partial(shutdown)`);
  3. the coordinator turns the seal notices into History and stops;
  4. the store flushes and closes.
  A main-queue timer terminates at 2 s regardless. Whatever is left stays recoverable on disk.
- **Release path:** the coordinator now defers History writes and spool seals from key-up until the take's outcome settles. Before this change, `TakeClosed` and `TranscriptStored` were committed between key-up and the paste. A stale window expires after 10 s. `StoreHandle::set_quiet` holds the writer's idle WAL checkpoint during the window. The `disk.store_commit`, `disk.spool_sync` and `disk.spool_seal` signposts (id `DISK_ID`) let `xtask perf` fail `no_disk_wait_on_paste_path` when one starts between a pasted take's key-up and its `deliver.post`. A span already running at key-up is reported, not failed. Spool checkpoints of a newer take still being spoken are durability work for that take and aren't deferred. Perf scenarios don't overlap takes.

### ADR-051 · Bluetooth input: the ready cue waits for the first non-zero sample (Accepted, M1)
- **Finding:** S8 session A2 on the M1 Pro (AirPods, HFP): ingress is ready ~27 ms after the press, but the link sends digital zeros until ~66 ms. A `listening` cue at ingress ready would let a word spoken at the cue lose its first ~40 ms, in breach of the hard rule (`listening` only when real samples flow).
- **Options:** (a) hold `Ready` for Bluetooth input until the first non-zero sample, bounded; (b) show `listening` at once and count the zero run as `start_uncovered_us`.
- **Decision: (a), which also gives (b)'s record.** With the gate on, the pre-roll treats exact-zero samples before the first non-zero one as untrustworthy, like samples before the first clock anchor: the epoch's first sample, the Take's `SampleIndex(0)` and `origin_host_ns` move to the first non-zero sample, and `start_uncovered_us` (press → that sample) includes the zero run. The wait ends after **initial** 200 ms from the run's first block (`CaptureConfig::signal_wait`); then the next block is trusted and the Take proceeds, `partial` and logged. Only Bluetooth and BLE inputs are gated; wired inputs trust zeros, because BlackHole and muted lines are really silent and gating them would stall every harness take.
- **Why:** (b) would keep a truthful record but break the cue's promise: users speak at `listening`. (a) costs ~40 ms of cue on AirPods only, adds nothing between key-up and the paste, and never pads or invents audio. Bluetooth starts were already cold and marked `✂?`.
- **Proof:** `preroll::tests::leading_zero_run_is_uncovered_on_bluetooth` (table: wired, HFP mid-block, HFP immediate signal, timeout) and `tests/capture.rs::bluetooth_zero_run_holds_ready_and_counts_as_uncovered` through the capture owner. The live AirPods number comes from the next MBP session (S8 A2 re-run or daily use with the physical-take log).

### ADR-052 · HUD glyph fallback: a bundled Parliq Glyphs subset, checked at build (Accepted, M1)
- **Finding:** Departure Mono lacks `✓ ◆ ⌁ ⚑ ▣ ⌫ ↶ ▶ ⌃ ↩ ✎ ✂`, so `✓ pasted`, `◆ start may be cut`, `⌁ kept as draft`, `✂?` and `⌃⌥V` depended on whatever each OS's font cascade picked (13 §5.6 said SF Mono, which nothing named and nothing checked).
- **Decision:** bundle **Parliq Glyphs** (`assets/fonts/ParliqGlyphs-Regular.ttf`, 4 KB): those 14 outlines from Adwaita Mono 51.0 and Noto Sans Symbols 2 (both SIL OFL 1.1, renamed as OFL asks), redrawn on Departure Mono's advance and line metrics by `tools/convert/parliq_glyphs.py` (deterministic). The macOS HUD gives Departure Mono a Core Text cascade list naming it; Rune uses the family list `Departure Mono, Parliq Glyphs`. `cargo xtask assets --check-glyphs` (and a `cargo test -p xtask` test) fails when any glyph a HUD string can draw, or any 13 §5.6 glyph, is mapped by neither font (`🔒` stays system-rendered).
- **Why not SF Mono or drawn layers:** SF Mono isn't ours to bundle, can't be checked from desk-1, and doesn't carry `✂`/`⌁`. Drawn CA layers would need a second implementation in Rune. One small font covers both renderers and every platform, and the check runs anywhere.

### ADR-053 · Cancel line without `⌃⌥Z recover` until recovery exists (Accepted, M1)
- 13 §2.5 shows `cancelled · ⌃⌥Z recover`, and 01 AC-5.3 says `⌃⌥Z` transcribes the cancelled take into the editor. The editor and the Recover action are M6b (14); in M1 the cancelled take's audio is sealed `Cancelled` in the spool, but nothing can recover it yet.
- **Decision:** the HUD shows `cancelled` for 2 s, with no shortcut, until M6b builds recovery; M6b restores the full line together with the `⌃⌥Z` tap rule (06). A dead shortcut on screen is worse than a shorter line. Esc before the intent threshold stays an abandoned press (`too short · discarded` once `listening` showed).

### ADR-054 · The agent logs every take's timings; `perf physical` judges budgets from them (Accepted, M1)
- **Why:** 10's speed budgets count only with physical key presses on the M1 Pro, the harness can't make them, and the developer now dictates daily on that machine.
- **Decision:** after each take's outcome settles, the agent appends one line to `timings.jsonl` in its data directory (10 §3.1c): timings on the key-event clock from the tap's own timestamps, outcome, route, target bundle id, coverage, edge source and the host's chip. No transcript text, word counts or target content. The delivery owner reports its attempt start in host ns (`AttemptFacts::started_ns`) so `posted` and `observed` land on the same clock. `cargo xtask perf physical` summarizes the file; only lines with physical edges from an M1 Pro chip are judged, and a report is `budget_eligible` only then.
- **Costs:** a few µs on the coordinator after delivery and an append on a writer thread; nothing on the release path. The log grows ~600 bytes per take; rotation can come with retention (02b) if it ever matters.
- **Open:** the cold ready-cue row mixes device classes (10 wants built-in, USB and AirPods apart) until the capture start report names the input class.

### ADR-056 · Cleanup in the agent: after finalize, style frozen at key-down, held edits recorded (Accepted, M3)
- **Where:** the coordinator runs `parliq_clean::clean` on the finalized `Transcript`, on its own thread, before handing text to delivery. Only `CleanResult::text` is delivered. It's always a verified candidate; on the `Verbatim` renderer-bug path it's the source as said. `clean()` sits inside the `clean.pipeline` signpost, so `xtask perf` reports it per take, and its wall time goes into the transcript's `timing_json` (`clean_us`). Nothing waits on the store.
- **Style at key-down:** `OutputSink::target_bundle` exposes the bundle id that delivery froze at the physical press. The coordinator resolves `Style` and `cleanup.lists` from 02b's `per_app_style` table (exact match, else `default_style`; lists fall back to the style default) and freezes them in the take. Until Settings exist, the table comes from `parliq_store::default_settings_v1()`, the one copy of the default list. The resolved style, list mode, bundle and the compiled rules hash (`Rules::revision()`) go into `takes.resolved_settings_json`. `takes.rule_revision_id` stays the current `rule_revisions` row until Vocabulary writes revisions: it's a foreign key, not the hash.
- **Target:** `Target::Standalone { single_line: false }`. 06's prepared delivery doesn't read a `CaretContext` yet. Without it, S9 adds no leading space and S2/S5L don't know a field is single-line. Trade-off: a spoken "new line" in a single-line field is pasted as a line break. That's rare, and it's 06's to fix when the focus probe's role reaches the coordinator before finalize.
- **Persistence:** no migration. The v1 DDL already has `transcript_versions.clean_text` and `clean_record_json`, which now hold the `CleanRecord` (applied and held patches, each with span, stage, rule id, reason and evidence, plus the guard report).
- **HUD:** `HudPhase::Outcome` carries the held count. After `done` or `sent`, the line reads `✓ N w  ◆ K kept as said` for 4 s, and `start may be cut` keeps the one `◆` slot. The `⌃⌥H` hint from 13 is left out until the popover exists. It would advertise a shortcut that does nothing, and the full line (~220 pt at Departure Mono 11's 7.2 pt advance) doesn't fit the 232 pt bubble beside the dot and the `✂?` slot. The CA HUD now keeps the status line clear of the `✂?` slot whenever the mark shows (found in the e2e frames: `⌃⌥H` overlapped `✂?`). The `◆` is still drawn in the status colour, not ember; an attributed run is M4 work along with the popover. `cleanup.show_held_badge = false` hides only the badge. The click target, `⌃⌥H` and the popover (13 §3.1.4) come with M4 Studio/History and read the stored `CleanRecord`. On macOS the popover is a second Core Animation panel beside `CaHud` (ADR-040). The e2e harness already reports every held edit with its reason.
- **Cost:** the `light_320w` bench is ≈ 0.55 ms p95 on desk-1 and ≈ 0.47 ms on a loaded mini-m4, after the Myers trace fix (≈ −50 µs). On the key-up → text path (e2e on mini-m4, 9-word takes), `clean()` took 507 µs on the first take after launch and 160 µs on a take two minutes later, against 76–80 ms key-up → transcript. That's page faults and cold caches, not pipeline work, so `Cleaner::new` now warms the pipeline once at startup, off the release path. The M1 Pro `cleanup-microbench` gate is still to run.
- **Test hook:** dev-harness builds accept `--user-rule from=to`. `cargo xtask e2e cleanup-fillers` launches with `friday=5`, a user rule G1 must hold ("would add a number"), to prove the hold and the `◆` badge end to end until Vocabulary exists.
- **Not done:** vocabulary, sounds-like spellings and S2c biasing (rules are empty); the "0 allocations on the identity path" check; the S2a spoken-list floors on the daily model (they need the personal corpus).

### ADR-057 · M2 front end and terminal: a portable stateful mel replaces the FP16 preprocessor; at least 320 ms of silence, padded to the chunk (Accepted on mini-m4; M1 Pro timing pending)
- **Finding (M2 step 1):** the M1 engine already encoded and decoded each 1120 ms chunk during the take; `finalize` handled only the last partial chunk, and release-to-text was already flat in take length (`xtask perf long-take`, `bench/spikes/s4.md`). What wasn't right was the front end and the tail:
  - S1 ran the bundled `preprocessor.mlmodelc` per chunk. Its `model.mil` computes the whole graph in **FP16** and centre-pads every chunk with zeros, so the first and last frames of every chunk saw zeros instead of the neighbouring audio.
  - The last partial chunk was padded with log-mel **0** (power 1, loud), not silence, and a take ending exactly on a chunk boundary got no final encoder call at all.
- **Decision:**
  1. `parliq_audio::mel::StatefulMel` (portable, `f64` inside) computes NeMo's preprocessor over the whole stream (lead-in, take, trailing silence) on every Nemotron path. It matches a direct-DFT `f64` reference to < 1e-4 and librosa's Slaney filterbank exactly. One Core ML dispatch per chunk goes away, and the preprocessor isn't loaded.
  2. No `vDSP` `MelKernel` for now: the Rust kernel costs 0.21–0.43 ms per chunk inside the engine on a loaded mini-m4 (~0.25 ms standalone on desk-1). Build the kernel only if the M1 Pro misses 05's 0.4 ms (`bench/mbp-session-m2.md` step 1).
  3. `finalize` appends at least `TRAILING_SILENCE_MS = 320` of digital silence through the same front end and pads with silence to the chunk boundary (the Day-1 export has only the 14-frame bucket; `mel_length` stays 121). That's one encoder call at release when `tail + 320 ms ≤ 1120 ms`, else two.
- **Evidence (mini-m4, `bench/spikes/s4.json`):** the long-take tests show live = batch word for word for every push pattern. `finalize` takes ~13 ms with one tail chunk and ~26 ms with two. On 50 mid-speech cuts with no fence tail, 320 ms differs from a full extra chunk of silence in 2 endings, both the one word the cut went through; 640 ms gives the same 2 and needs the second chunk twice as often.
- **Why:** the release path stays one (sometimes two) encoder calls, the agent loses a model, and the mel no longer depends on where the chunk edges fall.
- **Revisit:** S3 terminal buckets (`1`, `2`, `7`) would make the tail one small call; the 20 rapid-release clips on the M1 Pro may ask for more trailing silence (S4 gate 3).

### ADR-058 · A word emitted on a lead-in frame is the take's first word (Accepted)
- **Finding:** takes whose speech starts within the first ~25 ms (the `say` long-take fixtures; a rapid-start press with warm pre-roll is the same) lost their first word ("Please", "I", "Here"), on main as well as on the M2 build. The decoder did produce it: Nemotron sees up to 13 frames ahead inside a chunk, and emits the take's first token one or two frames *before* the onset, on a lead-in frame. 04 §2.2's rule ("a word ending at or before `SampleIndex(0)` is dropped") then threw it away. Lead-ins of 160, 320 and 480 ms all lost it; 1120 ms kept it only because the onset then sat on a chunk boundary, and 1280 ms lost it again.
- **Decision:** a word is dropped as lead-in only when the chunk of its last frame saw nothing but the lead-in zeros (`FrameMap::chunk_frames`). Any other word is kept. One emitted wholly before the take's first sample gets `samples: None` (timing unknown), not a range at 0: in e2e `long-take` a range at 0 made 03's `EarlyFirstWord` flag `start may be cut` on a cold take whose speech began 265 ms in (checked in the spooled audio). A real cut at the first sample is still caught by `EarlyGate`. The 160 ms lead-in stays.
- **Why:** the lead-in is digital zeros, so a token in a chunk that holds take audio can only come from the take. The old rule was meant to drop hallucinations from silence, and the new one still does.
- **Fixture:** `parliq-decode` `chunked_lead_in_keeps_words_whose_chunk_saw_the_take`; `long_take.rs` asserts the script's first word on all three fixtures.
- **Note for 07:** frame-derived word starts move with the chunk phase. The 15-minute test shows a first word starting ~0.5 s before its onset, so pause detection should treat them as ordering and coarse timing, not as onset times.

### ADR-059 · The one fenced replay runs on the engine thread from an `i16` copy of the take (Accepted)
- **Context:** 05 §7 replays `[0, fence_sample)` from 03's live prefix reader or the sealed spool. In M1 the spool stops checkpointing at key-up and seals after the post, so when the fence arrives the tail isn't on disk. Capture never emits audio past the fence (ADR-043), so `FenceOvershoot` can only come from a caller's mistake; a Core ML runtime error (`BackendRecovery`) is the realistic case.
- **Decision:** `EngineHandle`'s thread keeps each live take's samples as canonical `i16` (exact, 1.9 MiB a minute, freed at `finalize`/`cancel`). A session refuses its result with `EngineError::Replay(reason)`. On that, or on an inference/decoder error during the take, the thread runs `transcribe_batch` once over exactly `[0, fence_sample)` and records `fallback_reason` and `replay_us`. `Cancelled`, load errors and takes with a non-contiguous copy are never replayed. `MissingTerminalOutput` isn't detected yet (it needs ingress speech activity in the engine).
- **Why:** no disk read or writer coordination between key-up and the paste. The memory is transient and bounded by the take (28 MiB for a 15-minute latched take), not idle footprint.
- **Revisit:** when 03's live prefix reader exists, replay from it and drop the copy.

### ADR-060 · How M2 measures "release time stays flat" (Accepted)
- `cargo xtask perf long-take` holds interleaved 5, 30 and 120 s takes of fixed scripts spoken by `say` (Samantha, rate 150, 16 kHz; `fixtures/e2e/long/*.txt`, regenerated each run with the WAV's SHA-256 in the report) into the target app through BlackHole. It reports key-up → transcript, `I1` and key-up → text observed per length, and the load average.
- **Pass:** the 120 s p50 is at most `max(25 ms, 25 %)` above the 5 s p50. The engine's own share is also checked in-process (`long_take.rs`, same bound).
- `--gpu-load` runs `gpu_load` (the Nemotron encoder on `CPUAndGPU`, two threads) for S4 gate 4 and records the GPU's `Device Utilization %`.
- mini-m4 numbers are preliminary; the M1 Pro run is in `bench/mbp-session-m2.md`.

## Open for the user
- **ANE share vs the Active budget (ADR-047):** the 0.6B int8 encoder's 572 MiB ANE share counts in `phys_footprint` during a take and for 5–10 s after it, so Active dictation is ~660 MiB against a 475 MiB budget. *Owner, 2026-11-26:* fine for now; revisit later (S5 reports the ANE share as its own line).

### ADR-055 · Residency as built: launch Parked, load on the press, 3 min dwell kept, pressure parks (Provisional; S5 preliminary on mini-m4, M1 Pro run pending)
- **Shape (04 §7.1–7.3):** a pure reducer, `parliq_engine::Residency::on_event` (events: lease, release, abandon, warm request, load finished, pressure, tick, model verified/removed; actions: load, unload, deferred), owned by the engine thread in `EngineHandle::spawn_resident`. The agent launches `Parked` with 0 ASR weights. A take's `begin` is its lease: from `Parked` it starts the load immediately on the engine thread while the take's pushes queue behind it (the queue already held a press made during start-up). So no separate "prewarm on press" command exists, and the coordinator didn't change its press path. Finalize or cancel of an accepted take ends the lease and restarts the dwell; the last release goes to `Warm`. The dwell is the engine thread's `recv_timeout`; on expiry the model handles are dropped (`Parked`).
- **Abandoned presses (R2b):** the coordinator calls `EngineHandle::abandon` for any press that was never accepted (including Esc before acceptance), `cancel` otherwise. An abandon never starts or extends the dwell. A model loaded only for abandoned presses parks as soon as its load ends. That is the cooperative boundary, because Core ML's load can't be interrupted.
- **Pressure (04 §7.2, 08):** `parliq_macos::residency::DispatchPressure` (memory-pressure dispatch source, utility queue) posts `coordinator::Event::Pressure`. The coordinator calls `EngineHandle::memory_pressure`: an atomic store plus a non-blocking nudge, so nothing blocks the dispatch handler. Warn and Critical park a Warm model, even with Keep hot, and park an Active one after its last release. Normal only clears that flag and never loads. Critical refuses a load from `Parked` (`EngineError::Unavailable`, audio kept in the spool); the Pending/retry recovery of such a take comes with recovery (M4).
- **QoS (04 §7.3):** the engine thread runs at user-interactive QoS (`thread_init`). The agent clears an inherited `PRIO_DARWIN_BG` at start. An App Nap activity is held from `Loading`/`Active` until 3 s after the model goes idle, which covers delivery.
- **Observability:** `EngineHandle::residency()` is a lock-free read for the HUD's `warming` (owned by the HUD work). One residency observer feeds the App Nap bracket, the `engine.load` signpost (id = load count) and `Event::Engine`, which the e2e harness streams as `{"engine": …}`. Every take report carries `engine_at_press`.
- **Measured (mini-m4, preliminary, `cargo xtask mini perf residency --record` at 5c12acf: `bench/perf/mini-m4/2026-11-26-residency.md`, summary in `bench/spikes/s5.md`; load average 12.1 at the start, falling to 1.6, from other agents' work):**
  - Parked at launch: 19.1 MiB `phys_footprint`, 0.03% CPU, 4 wakeups/s.
  - Warm idle: 97.6 MiB, with the ANE share evicted.
  - Active: 669.4 MiB, including the 572.0 MiB ANE share (ADR-047).
  - Parked after a park: 61.7 MiB.
  - Reload, press from `Parked` → engine ready: 189 / 195 ms (p50/p95, n = 6). The first load after launch takes 252 ms. Every reload finishes before key-up on ~1.9 s takes, so key-up → transcript is no slower than warm (57 vs 70 ms p50).
  - System: wired memory falls back to within ~50 MiB of the launch level after a park (system-wide and noisy), and `aned` RSS stays within ±1 MiB (13–14 MiB).
  - The dwell parks on time (45 000 ms dwell → 45 001 ms).
  - Self-check: under `taskpolicy -b`, `parliq --qos-check` reports `before: 1, after: 0`.
- **Finding: a park leaves ~41 MiB in the process.** A park frees Core ML's ~36 MiB IOSurface, but Malloc Small and Malloc Large stay at +28/+13 MB. The same residue appears in a shell process that only loads, runs and drops the engine (`examples/residency --park-dwell-ms`: 1.7 MiB at start, 42.5 MiB after the park). `malloc_zone_pressure_relief` frees 0 B, so these are live allocations held after the `MLModel`s are released, not freed pages. A reload reuses them (+1–2 MiB over 7 cycles). S5 pass 2 (Parked ≤ 45 MiB after unload, ≥ 80% reclaim) therefore fails on mini-m4: 62 MiB, 46% of the Warm-idle model footprint (93% of the right-after-takes one).
- **Decisions:**
  1. **Dwell stays 3 min.** 04 §7.1's rule shortens it only if reload p95 ≤ 150 ms and raises it above 250 ms; mini-m4 gives 195 ms, so no change. Warm costs only ~36 MiB over Parked once the ANE share is evicted, so the dwell is cheap either way. The M1 Pro run (`bench/mbp-session-m2-residency.md`) confirms or moves it.
  2. **Core ML stays in-process for now.** The owner accepted the memory budget as is for M2. The residue is the S5 fallback's trigger (45–120 MiB after unload → test the daily worker). It goes to the owner with the M1 Pro number instead of building the worker now.
- **Not verified here:** the real dispatch source under `sudo memory_pressure -S` (`bench/spikes/s5-pressure-mini.sh`, human-run; the reducer path is proven by the harness-injected `pressure-park` e2e), reload with a cold page cache (`sudo purge`), and every M1 Pro number.

### ADR-061 · M5 worker and `backend-ort` as built: the agent's Nemotron EN through ORT, a 02b worker, and `xtask bench` (Accepted, desk-1 + mini-m4)
- **Model:** the ORT candidate is the same model the agent runs on Core ML, Nemotron Speech Streaming EN 0.6B at 1120 ms, from the sherpa-onnx INT8 export (`csukuangfj2/sherpa-onnx-nemotron-speech-streaming-en-0.6b-1120ms-int8-2026-04-25` at `b0b6bae`). It's pinned in the catalog as `nemotron-en-ort-1120ms-int8` (adapter `ort-nemotron-en-sherpa`, backend `ort`). It fits 04 §5 as is: a cache-aware encoder with explicit cache tensors (`window_size` 121 = 9 cached + 112 new mel frames, cache `[1,24,70,1024]` / `[1,24,1024,8]`) and separate predictor and joint graphs. The two LibriSpeech test-clean clips and their transcript from the same repo are pinned with it (`reference_audio`, `reference_text`) as the bench's longer clips. `cargo xtask model fetch nemotron-en-ort-1120ms-int8 --dev` installs it (631 MB).
- **Same pipeline (04 §5):** ORT runs only the three graphs. The mel is `parliq_audio::mel::StatefulMel`, copied verbatim from the streaming branch, so the two branches merge cleanly. The chunking is the Core ML engine's `[9 cached | 112 new]` window with silence padding to the chunk boundary and a 320 ms trailing silence. The predictor and joint sit behind `parliq_decode::DecoderRunner` (`OrtStepRunner`), so the greedy loop, tokenizer and token evidence are the shared code. The adapter validates its manifest sections (`audio` against the mel it computes, `decoder_config`) and the encoder's ONNX metadata, so a mismatched export fails at load. Sessions pushed in odd-sized blocks give the batch transcript exactly (test).
- **Cross-backend check (mini-m4):** on the same three clips, the Core ML engine (`parliq-coreml` `examples/transcribe`) and ORT give the same text, except one comma on `librispeech-1` ("mortals, and" vs "mortals and"). Strict token parity against `CpuDecoderRunner` doesn't apply: that runner needs the Core ML model's `decoder.parliq-bin`, while this export carries its own INT8 predictor and joint.
- **ORT build:** `ort` 2.0.0-rc.15 with pyke's prebuilt ONNX Runtime 1.31.0. `ort-sys` downloads it at **build** time from a pinned URL and checks its hash; the shipped worker makes no network call. The environment is built with telemetry off (Microsoft builds enable ORT telemetry by default). Only the CPU EP is used for now: CUDA on desk-1 and DirectML wait for P1 (M7). On macOS, `parliq-ort`'s build script links Xcode's `libclang_rt.osx.a`, because ORT's Core ML provider calls `__isPlatformVersionAtLeast` and the release link failed without it.
- **Prepacking stays on:** ORT's weight prepacking costs ~440 MiB resident on desk-1 (1.19 GiB vs 0.75 GiB peak for `librispeech-1`) and buys ~20% encoder speed (893 vs 1090 ms encode, ~12 ms on key-up → text). Speed outranks footprint, so it stays on. `OrtOptions::no_prepacking` keeps the other choice one flag away for M7/M8.
- **Worker (02b):** `apps/parliq-worker` speaks the 02b protocol over stdin/stdout (frames only; tracing on stderr). The frame codec (`parliq_ipc::frame`) is the one Studio will use. A reader thread applies Pause/Resume/Cancel as they arrive. When the job thread is idle, the reader acknowledges a pause itself; otherwise the job thread acknowledges it at the next safe point, which comes before every backend call (one `push` per `Samples`). Samples flow under a credit window of 4 × 32 768 frames. Input length and SHA-256 are checked at `EndInput`. Results are staged as hashed chunks and fail closed. Each worker runs one job (fresh PID per candidate). It exits on EOF, `Shutdown`, a refused handshake or after 120 s idle. The job thread runs at background QoS on macOS (user-interactive and a cleared background policy only for `--timing-mode interactive`); on Linux/Windows the background policy waits for the M7/M8 platform crates. `Prepared` gains a defaulted `runtime` string (a minor addition).
- **Client:** `parliq_labs::WorkerControl` spawns and supervises the worker; the agent and Studio will call it. **The hard stop is terminate-and-reap of the exact child**, retried from the last committed unit. `SIGSTOP` suspension needs a platform-crate call and isn't built. `parliq-backends::synthetic` (a model-free engine that sleeps through each backend call) makes the pause and stop tests deterministic: a 5 s stalled call is hard-stopped and reaped well inside the 1 s bound after the 40 ms grace, a pause mid-item holds at a safe point with no backend call until Resume, and a pause between items holds the next `Start`.
- **`cargo xtask bench <spec>`:** builds the worker with `backend-ort`, resolves candidates in the registry, replays the spec offline (WER-raw, simulated key-up → text, RTF, peak footprint) and writes `results/bench/<run>/scorecard.{json,md}`; `--record` writes `bench/labs/<host>/`. Spec `bench/specs/ort-e2e.json`: `fixtures/e2e/*.wav` + the two LibriSpeech clips, 5 passes. Corpus snapshots, CWER/NER, energy and Cleanup A/B are still to come (09).
- **Measured (`bench/labs/desk-1/2026-11-26-ort-e2e.md`, `bench/labs/mini-m4/2026-11-26-ort-e2e.md`; no M1 Pro budget applies to either):**
  - `hello.wav` reads "Hello world" everywhere. WER-raw over the three clips is 1.47% on both hosts; the one error is the first word of `librispeech-0` (next ADR).
  - desk-1 (Ryzen 5 7600X, CPU EP, git `8eb52f8`): RTF median 0.057 (17.5×). Simulated key-up → text is 55.6 ms p50 and 125.8 ms max. The max is `hello`: the whole clip fits inside the first chunk, so both chunks run at `finalize`. Load + prewarm 1.67 s; peak RSS 1168 MiB.
  - mini-m4 (interactive timing, git `ddcdef5`, other agents' load on the host): RTF 0.067 (14.9×), key-up → text 62.3 / 150.1 ms p50 / max, load + prewarm 1.03 s, 977 MiB peak `phys_footprint`. An earlier one-pass run at background QoS took about twice as long (RTF 0.107), which is the intended effect.
- **Boundaries:** `xtask lint` now bans `parliq-ort` and `parliq-backends` (as well as `ort`, `ort-sys`) from the macOS agent graph. A canary requires `ort` in the macOS worker graph with `backend-ort` and none without it, so the agent check can't pass vacuously. It passes on desk-1 and on mini-m4. `check-portable` also `cargo check`s `parliq-ort` and `parliq-labs` for Windows and Linux.
- **Not built:** the agent and Studio side (admission control, pause on a physical press, the 5 s resume timer); the 10 perf scenario `dictation-during-bench`; `SIGSTOP`; corpus replay from the spool under read leases; paced replay.

### ADR-062 · Finding: Nemotron EN 1120 ms drops a soft first word that lands in the first chunk at the 160 ms lead-in, on Core ML and ORT alike (Resolved by ADR-058, re-checked 2026-11-27)
- **Seen:** LibriSpeech `test_wavs/0.wav` starts with 400 ms of near-silence (RMS ~0.001), then a soft "After". Both the agent's Core ML path on mini-m4 and the ORT path return "early nightfall, …", so the first word is gone. Moving the speech later by 80 ms or more (zero padding in front) brings "After" back on ORT. Filling the 9-frame pre-encode cache with log-silence instead of zeros, or sherpa-style first windows, doesn't. So the cause is the model's empty-cache first chunk, not the adapter or the mel.
- **Why it matters:** this is the "never lose the first word" rule at the engine level. Cleanup and capture can't restore a word the engine never emits. The rapid-start corpus (S2a) and the first-word replay (09 §3.6) are what decide it, on the M1 Pro.
- **Options:** a longer `lead_in_ms` (more zeros in front costs encoder time on the first chunk only), a first-chunk replay with extra lead-in when the first word comes late, or accept and measure. Nothing changes until the S2a/S8 numbers exist.
- **Re-check on main with ADR-058 (2026-11-27): "After" is kept, with the 160 ms lead-in unchanged.** The original runs predate ADR-058, whose old rule dropped a word whose last frame sat at or before `SampleIndex(0)`; the soft "After" was emitted on a lead-in frame of a chunk that also held take audio. ORT on desk-1 (`cargo xtask bench ort-e2e`, 2 passes, git `1fdb93e`): `librispeech-0` reads "After early nightfall, …", WER-raw 0.00% over all clips (`bench/labs/desk-1/2026-11-27-adr062-ort-e2e.md`). Core ML on mini-m4 (`parliq-coreml` `examples/transcribe`, batch and the new `--stream` live-session path with 20 ms pushes): "After early nightfall, …" on both (`bench/labs/mini-m4/2026-11-27-adr062-coreml.txt`). No `lead_in_ms` change is needed for this clip. The rapid-start replay (S2a, 09 §3.6) still decides the general case on the M1 Pro.

### ADR-063 · Retention job as built: decide in the writer, unlink from the purge queue, tombstones by trigger (Accepted, M4; desk-1 tests + `e2e retention` on mini-m4)
- **Shape (02b §Recovery and retention, rules 1–5).** A pass first decides in the writer, in one transaction serialized with every edit, pin and delete. Then it unlinks outside any transaction, from `purge_queue`. The queue row is both the crash-safe "queued unlink" and the tombstone, and it is never deleted. No new table was needed. Migration `0002_retention.sql` only adds two partial indexes (`take_audio_expiry` on takes that still hold audio, `purge_pending`) and two guard triggers: a tombstoned take ID can't be inserted again, and `audio_state` can't leave `gone`. The triggers enforce rule 5 for every writer, including future ones (stale worker results, lost-row spool reconciliation), not only for the code paths that remember to check.
- **Leases in memory, durable holds from rows.** 02b wants lease deadlines on monotonic time, which ends with the process. So `AudioLeases` is an in-memory table. The retention decision holds its lock through commit, and `lease_audio` checks committed state under the same lock, so they never interleave. Work that outlives a restart holds audio through its own rows: a `running`/`paused` job, or a bench run that is `queued`/`running`/`paused`. A live lease withholds renewal instead of revoking, so playback or a re-run drains (rule 3). Delete revokes (rule 2).
- **Pin after expiry.** If the pin arrives after the decision committed, expiry has won. The pin is stored (it still selects the text for text-only bench use), and the audio stays gone. A pin before the decision keeps the audio. Unpinning brings back the ordinary threshold. Pinned deadlines are counted from `accepted_at_ms`, like every other deadline.
- **Unrecovered cancelled = never recovered.** A cancelled take is deleted after 24 h if it has no transcript version, no draft link and no recover-cancelled job, and isn't pinned. A recovered cancelled take follows the audio rule.
- **Bounded and off the release path.** Each pass decides at most 32 takes and unlinks at most 32 keys. The thread runs at utility QoS (08), starts after startup recovery has finished, then runs hourly, or every second while work remains. Before every step it yields to the coordinator's busy flag. A pass never runs between key-up and paste, and it doesn't compete with a take for the disk or the writer.
- **Defaults until the settings table lands.** The job reads `retention` from the current `settings_revisions` row (the 02b wire form `{"type":"days","data":N}` / `{"type":"forever"}`). A field it can't read keeps its 02b default (audio 30 days, pinned forever). It never falls back to a shorter window. Merge note: the M4 settings work owns the typed codec, and `RetentionPolicy::from_settings` should switch to it.
- **Overlap with the IPC agent.** `StoreCmd::DeleteTake` and `StoreCmd::SetPin` are the store side of the History delete and pin mutations. The IPC `DeleteHistory`/`SetPin` requests should call them (adding revision compare-and-set), not duplicate the purge.
- **Not built:** text expiry, the `Tombstoned` invalidation event, and the managed-export purge (no exports yet).

### ADR-065 · Settings and Studio IPC as built: typed record in core, compare-and-set in the writer, applied between gestures, UID-only socket (Accepted, desk-1 + `e2e settings-live` on mini-m4)
- **Record:** `parliq_core::settings::SettingsV1` holds the seven 02b groups with typed defaults and `validate()`. It lives in core because the store, the codec and the agent all need it. Its JSON is exactly the untyped revision-1 seed M1 wrote, so existing stores read back as the typed defaults. No data migration was needed, and 0001 already had `settings_revisions`, `store_state` and `operation_receipts`. Ranges 02b leaves open are chosen here: `hold_ms` 100–2000, `double_tap_ms` 150–1000, `max_latch_ms` 1–60 min. Retention accepts 7/30/90/180/365 days (02b lists 30–365; 13 §3.3.4 adds 7 for audio). `OutputStyle` and `ListsSetting` mirror `parliq_clean::{Style, Lists}` with snake-case wire names. `clean_profile` stays untyped JSON until the cleanup owner types it.
- **Save:** `UpdateSettings` runs on the client's IPC thread. It patches whole groups, validates, then calls `StoreHandle::save_settings_blocking`, a writer message (not a `StoreCmd`). In one immediate transaction that message does the compare-and-set on `current_settings_id`, inserts the next revision, records the request receipt (request ID + SHA-256 of the re-serialized typed request) and bumps `commit_revision`. The IPC thread waits for it; the coordinator never does. A replayed ID with the same digest returns the stored revision; a different digest is `DuplicateId`; a stale `expected` is `Conflict` with the current revision.
- **Live apply:** after commit, the revision is posted to the coordinator as `Event::Settings`. The coordinator applies it only when no gesture is active or in flight, so a change never alters a running take, even one still arming. It applies the hold, double-tap and latch thresholds, and `CaptureCmd::SetWarmWindow`. A settings hook applies the talk key (tap atomics) and `engine.warm_dwell` at the same moment; `--warm-dwell-ms` still pins the dwell for harness runs. A warm window that is running closes at once when the new value is `off`, is capped by a shorter one, and `always` never expires. Each accepted take stores its settings revision and a versioned partial `ResolvedTakeSettings` (input, warm window, global style and lists, output).
- **IPC:** the served subset is `GetStatus`, `Subscribe`, `GetSettings` and `UpdateSettings`; any other 02b request type is answered `Unsupported` without closing, so Studio can grow the enum per owner. Each connection handles one request at a time, so the 16-outstanding limit holds trivially. Events go through a bounded 64-deep queue per client; on overflow the client gets `Resnapshot`, and a 2 s write timeout disconnects a client that stops reading. Every store commit publishes `StoreChanged { topics }` from the writer's event sink with a `try_send`. `TakeCommitted` waits until commands report the take's row revision. Status deltas (residency, mic, settings revision) come from coordinator observer hooks.
- **Peer authentication:** same UID through `getpeereid`, as 02b and 08 specify, with no code-signing check of the client. `ClientKind` asserts nothing beyond the user check, a same-UID process can already read the private root, and a signing check would lock out unsigned dev clients (`cargo xtask ipc`, the e2e driver). The socket is `<confstr(_CS_DARWIN_USER_TEMP_DIR)>/<agent bundle ID>.sock`, with mode 0600 in an owner-only parent. If that path would overflow `sun_path`, it falls back to `/tmp/parliq-<uid>/`. It is bound only under the instance lock.
- **E2E:** settings persist in the dev profile's store, so every scenario first resets them to the defaults over IPC. Harness key edges still use the dev harness socket; moving them to `Ctl` + `ControlEdge` over this socket (08 step 4) is left for later.
- **Not verified here:** a peer with another UID being refused (needs a second account; the code path logs and closes), and `always` stopping at session lock (not built).

### ADR-068 · M5 Labs as built: History corpora under leases, the 09 scorer, Cleanup A/B, and dictation pre-empting the bench (Accepted, desk-1 + mini-m4)
- **Corpora.** `parliq_store::bench` reads a History corpus from `bench_corpus_takes`; the built-in `pinned` corpus falls back to the last 50 pinned takes with the newest version's kept (else cleaned) text as an **unreviewed** reference, until Studio writes explicit membership. `cargo xtask bench --corpus <id> --models a,b` takes the History instance lock (so it refuses while the agent runs), leases each sealed take's audio (`AudioLeases`, ADR-063), reads it with `SpoolReader` against the stored digest, and freezes the snapshot (09 `snapshot_sha256` over ordinal, PCM digest and reference). Fixture specs stay external items and aren't stored.
- **Stored as 02b specifies.** Snapshot, run, attempts and per-unit results go through writer messages (`StoreHandle::bench_blocking`, one transaction each, bumping `commit_revision`). A unit result commits once: an identical repeat is acknowledged, a different one for the same `(attempt, ordinal, pass)` fails closed. `bench_committed` lists committed units, and `ResultSink::committed` makes a resumed attempt skip them. Deleting a member take drops the run (the existing purge, now covered by a test).
- **Scorer (09 §3).** Class-A units come from `parliq_clean::classify` (new public module: the guards' negation, quantifier and number sets, spoken and written values), plus expected terms, proper names and acronyms (mixed-case references only), code identifiers and a closed modal list. Spoken number runs, `no one` and multi-word terms are one unit; `twenty five` ↔ `25` aligns as a match. WER-raw scores `raw_text`; CWER, NER and the critical-word counts score the delivered `cleaned_text`. Casing counts only against a mixed-case reference and punctuation only against a punctuated one (LibriSpeech references are bare caps); apostrophe style is minor. The cleanup first-word check approximates 07's first content origin (skips fillers, S0 markers, a leading structural instruction or list label, and list markers); `token_survival` stays `None` because G8 survival isn't exposed.
- **Scorecard.** The full 09 §2.3 struct with `measured_counts`; a NULL metric is never averaged as 0. Markdown, a per-metric CSV and a per-take CSV are written for every run. The worker reports cumulative rusage CPU time and, on macOS, `ri_energy_nj` with each unit (defaulted 1.x additions to `Footprint`), so the scorecard gives worker CPU seconds per audio minute and CPU utilisation everywhere and process-billed mJ/min on macOS, over the measured passes after one unmeasured warm-up item. Labels say rusage and process-billed; SoC energy waits for S6.
- **Cleanup A/B (09 §5.1).** `parliq_labs::cleanup_ab` runs two `parliq-clean` configs over frozen raw transcripts: per-rule applied, held and survival, held-by-guard counts, CWER and NER cleanup deltas, and the takes whose delivered text differs. Inputs: a scorecard's raw transcripts (`--from`), a History corpus (`--corpus`), or the 07 suites (`--suite cleanup-fast|cleanup-full`, generated from `cases.toml`; cases needing fixture rules or injected faults are skipped). `--a-lists/--b-lists` give the explicit-lists pair.
- **Core ML in the worker.** `parliq-backends` gains `backend-coreml` (macOS only, on by default in the worker), so the daily model benches in a fresh worker like any candidate (09 §1 rule 1). `bench/specs/coreml-vs-ort.json` compares the two.
- **Dictation wins (10 §3.1 #8).** `WorkerHandle` is the shareable part of `WorkerControl`: the reader thread records each `Paused` in shared state, so another thread pauses (falling back to terminate-and-reap after the grace), resumes or hard-stops while the bench thread is inside `run_unit`. `BenchGuard` takes `dictation_begin`/`dictation_end` lock-free (two atomics and an unpark); its own thread does the pause within 40 ms; the bench thread checks admission before every unit and every `Samples` frame (now at most 1.12 s of audio), resumes 5 s after the last release (a new press restarts the interval), and respawns a fresh worker after a hard stop, retrying the uncommitted unit. In the agent, the coordinator reports its busy edge (key-down turn → no gesture, take or delivery in flight) through a constant-time hook to `BenchHost`; the guard thread exists only once a bench has started. The harness starts, stops and queries the looping bench; Studio's Labs IPC will call the same API.
- **`perf dictation-during-bench` on mini-m4 (preliminary: harness edges, M4, other agents' load on the host; the M1 Pro run decides).** Bench: `nemotron-en-ort-1120ms-int8` on ORT CPU in the bundle's worker at background QoS, looping its LibriSpeech clips and `hello.wav`. Run 1 (git `b82118d`, 20 + 20 takes, 6.5 s gaps): I0–I3 p50 111.7 → 111.8 ms (+0.0 %), p95 116.3 → 115.9 ms (−0.4 %). Re-run on the merge with M4 integration (git `087a2b7`, `bench/perf/mini-m4/2026-11-27-dictation-during-bench.md`, which replaced run 1's file): p50 111.7 → 109.7 ms (−1.8 %), p95 116.1 → 113.8 ms (−2.0 %); all ten checks pass in every run. Run 2 (`…-gap15000ms.md`, 10 + 10 takes, 15 s gaps so presses land mid-compute): I0–I3 p50 −1.2 %, p95 −4.1 %. **Every one of the 50 bench-cohort presses across the three runs was a hard stop** (press → reaped p50 71–74 ms, p95 ~76 ms; guard wake < 1 ms): an ORT encoder chunk at background QoS outlasts the 40 ms grace, so the cooperative path only ever fires between calls (proven with the synthetic backend in `apps/parliq-worker/tests/protocol.rs`). Dictation doesn't notice; the bench pays a respawn and model reload per press, and with 6.5 s gaps it starved (3 units per block, every press caught the worker loading).
- **Recommendation (owner):** build 02b's `SIGSTOP` suspension (a `parliq-platform` call the agent passes to `WorkerHandle`) so a press freezes the worker without losing the loaded model, and keep terminate-and-reap as its fallback. Until then ORT-on-CPU benches behave as "pre-empted by kill", which is within the dictation budget but slow under frequent dictation. Accepted and built: ADR-072.
- **Proof runs (no M1 Pro budget applies to any of them).**
  - History corpus on mini-m4 (`bench/labs/mini-m4/2026-11-27-corpus-pinned.md`): the 6 newest takes of a perf run's own History pinned with `cargo xtask bench pin`, then `bench --corpus pinned --models nemotron-en-v2-1120ms,nemotron-en-ort-1120ms-int8 --cleanup light`. Both candidates in fresh workers at background QoS: WER-raw 0 %, NER 100 % on the unreviewed references. Core ML key-up → text p50 90 ms, RTF 0.076, peak 82 MiB, process-billed 4.5 J/min, 1.8 CPU-s per audio minute; ORT 155 ms, RTF 0.129, 977 MiB, 294 J/min, 21.3 CPU-s. The store holds one completed run, 2 attempts, 12 results and a 6-item snapshot. The Core ML worker's first load took 38 s (a fresh process compiling the models at background QoS); the next one 0.44 s.
  - `coreml-vs-ort` on mini-m4 (`bench/labs/mini-m4/2026-11-27-coreml-vs-ort.md`, 3 passes, cleanup light): Core ML p50 40.5 ms, RTF 0.049, 3.3 J/min billed; ORT 124 ms p50 with a 2.95 s background-QoS outlier, RTF 0.127, 128 J/min billed. Process-billed energy leaves out the ANE's work billed to `aned`, so the ANE/CPU ratio isn't an energy claim until S6.
  - desk-1 (`bench/labs/desk-1/2026-11-27-ort-e2e.md`): WER-raw 0 %, NER 99.63 %, key-up → text p50 55.6 ms, 21.7 CPU-s per audio minute (Linux has no per-process energy counter). Cleanup A/B over the 07 suite: `…-cleanup-ab-verbatim-vs-light-cleanup-full.md` (117 cases, Light: NER cleanup delta negative, held takes 1.71 %, 0 first-word deletions) and the explicit-lists pair `…-light-lists-off-vs-light-lists-labels-commands-cleanup-full.md`.
- **S6 (not run: needs sudo).** `bench/spikes/s6-energy.sh` brackets each candidate with a 30 s `powermetrics` baseline and a measured window, and `s6-assemble.py` integrates the NUL-separated plists into raw and net SoC J per audio minute and the process-billed/SoC ratio. Until it runs, Labs shows rusage CPU time and `Process-billed mJ/min` only, labelled as such.
- **Not built:** paced replay (`paced_stream`), `SIGSTOP`, `wer_term_norm`, G8 token survival, the punctuation floors, rapid-start coverage marking, `aned` footprint, Studio's Labs UI (the integration agent owns Studio's IPC).

### ADR-073 · Studio Labs as built: the agent runs the bench, Studio shows and exports it (Accepted, M5; desk-1 tests + `e2e studio-labs` on mini-m4)
- **The agent runs every bench (13 §2.13 step 2, 09 §1).** Studio sends `StartBench`; the agent's Labs host (`apps/parliq/src/labs.rs`) freezes the corpus and stores snapshot and run (`parliq_labs::run::admit`), then a run thread benches each candidate in a fresh `parliq-worker` under the `BenchGuard` the coordinator's busy edge already feeds (`BenchHost::labs_guard`), so dictation pre-empts Studio runs exactly as it pre-empts the looping bench (ADR-068; bench-freeze owns the pause/freeze policy). One bench at a time; closing Studio doesn't stop it; a run left `running` by a stopped agent becomes `cancelled` at the next launch (no resume yet). Progress goes to `Topic::Bench` as `BenchProgress` after every committed unit; a 200 ms ticker that exists only during a run reports `paused · dictating` while the guard keeps admission closed. Nothing touches the coordinator or the release path.
- **One run path for Studio and the CLI.** Corpus freezing (History under audio leases, digest-checked), the store sink and the attempt/run bookkeeping moved from `xtask bench` into `parliq_labs::run`; `xtask bench --corpus` now calls it. The store-backed modules (`run`, `views`, `export`) sit behind parliq-labs' `store` feature so `check-portable` keeps cross-checking the portable core without SQLite's C build.
- **Fixture corpus `fixtures:reference-clips`.** Every installed model's pinned `reference_audio` artifacts with their `reference_text` lines (the ORT Nemotron ships two LibriSpeech clips), stored as an `external` snapshot so fixture runs live in History like any run. It needs no takes, so an e2e run over a fresh History can bench; it works in any install that has a model with reference clips. References count as unreviewed.
- **Exports come from the store only** (`parliq_labs::export`): Markdown (run, snapshot sha, host stamp, each candidate's labelled scorecard rows, per-unit table), a per-unit CSV with the `bench_take_results` columns (floats in Rust's shortest round-trip form, so a cell parses back to the stored `REAL`), and the per-metric scorecard CSV. The agent renders them into a 5-minute in-memory export lease; Studio reads it in chunks (02b `ExportBench`/`ReadExport`), checks the SHA-256 and writes `<stem>.md`, `<stem>-takes.csv`, `<stem>-scorecard.csv` atomically into the directory the user typed. **Default `~/Parliq/labs`**, not Downloads/Documents: those raise a macOS Files and Folders prompt, which Studio must never cause unasked. Without an agent Studio reads stored runs and renders exports itself from the read-only store.
- **IPC deviations from 02b** (recorded in 02b M5 changes): `ListBenchCorpora` answers corpora *and* installed models in one reply; `ExportFormat::ScorecardCsv` is added; `RunCleanupAb` is new (09 §5.1 had no request); `ControlBench` serves only `Cancel` (09 pauses for dictation only); `expected` revisions aren't checked yet. The 09 `Scorecard` moved to `parliq_core::bench` (with its labelled `rows()` and formatters) so the IPC views carry it typed; `parliq_labs::bench::Scorecard` re-exports it.
- **Studio** (`labs.rs` view and state, `labs_link.rs` worker-thread client, `labs_present.rs` formatting with tests for best-per-column, deltas, cohorts and the progress bar). Columns `NER WER CWER HELD% P50 P95 RTF PEAK CPU/min PB E/min` with `n/K` and `—`, best value inverse only for a unique best among ≥ 2 measured values, `Δ vs first` rows, run-to-run comparison matched on model + cleanup style, per-take drill-down, and the Cleanup A/B card (per rule applied/held/survival/hold-back by side and guard, example takes per rule). 13's one-time ASCII scramble of result numbers is **not** built: AGENTS.md forbids animating trusted numbers, and the hard rule wins.
- **Fixed on the way:** bench writer commits published `StoreChanged { History }` (the fall-through), so a running bench made Studio re-read History after every unit; they now publish `Topic::Bench`.
- **Not built:** paced replay, `SaveBenchCorpus` (Studio doesn't edit corpus membership; `pinned` falls back to the last 50 pinned takes per ADR-068), Make active, Import, user pause/resume and retry, resume of an interrupted run, a bench summary in `StatusSnapshot` (and the menu bar's `bench 33/50`).

## Open for the user
- **First word in the first chunk (ADR-062):** re-checked on main with ADR-058: the soft "After" is now kept on Core ML and ORT at the 160 ms lead-in, so nothing to decide for that clip. The S2a rapid-start replay still checks the general case.
- **Residue after a park (ADR-055):** dropping the model leaves ~41 MiB of live Core ML process state in the agent: 62 MiB Parked after takes vs 19 MiB at launch (mini-m4; the M1 Pro run is pending). S5 says to try the daily worker above 45 MiB, which would take the residue with it when it exits, at the cost of a process spawn on every reload. Choose: accept ~62 MiB Parked, or build the worker in M2.
- **ANE share vs the Active budget (ADR-047):** in the agent, the 0.6B int8 encoder's 572 MiB ANE share counts in `phys_footprint` during a take and for 5–10 s after it, so Active dictation is ~660 MiB against a 475 MiB budget. S5 chooses between a lower-bit encoder (accuracy risk) and a separate ANE-share budget.
- **Lists in agent targets:** with As I type (Ghostty, Terminal, T3 Code, Claude, ChatGPT), `cleanup.lists` defaults to `labels`: only "number one … number two …" formats, and "bullet points" stays an instruction to the agent. Switch it to `labels+commands` if you want spoken list commands to format there too (ADR-028).
- **Port order:** M7 Windows and M8 Linux come after M6b and before v2 (ADR-029). Swap or defer them if you prefer.
- **Warm-window default:** 120 s (ADR-027). S8 measures its idle cost and the cold first-word numbers. You may prefer `always` (instant every time) or `off` (no orange dot, but cold starts are marked).

### ADR-064 · Studio reads History directly until IPC lands; mutations wait for the agent (Accepted, M4)
- **Why:** M4 builds Studio and the agent ↔ Studio IPC in parallel. 13 §1.1 lets Studio read the store and requires IPC for every mutation; 02b's `ListHistory`/`GetTake`/`AcquireAudio` would make even reads go through the agent. Studio needed real History to be built and proven before that protocol exists.
- **Decision:**
  1. Studio opens its own `query_only` read-only SQLite connection on the profile's database (`StoreReader::open_read_only`, which refuses a missing, foreign or differently versioned database), and reads sealed audio with `SpoolReader`, checked against the digest the store recorded. Both sit behind `HistorySource` on a backend thread (no file I/O on the UI thread). The IPC client replaces `LocalStore` with the 02b requests without changing the views.
  2. Every mutation (re-run, pin, delete, apply held edit) and the header's live status go through `AgentLink`. Until IPC is connected, `Disconnected` answers "needs the agent" and the view says so. **Re-run goes through the agent, never the worker or Studio:** 02b defines it as `IpcRequest::Rerun`, and Studio links no engine (Core ML stays in the agent; 09's worker is for Labs).
  3. Playback writes a WAV export view (03: PCM is canonical, WAV is an export view) into a per-process 0700 temp directory, removed when Studio quits, and plays it with Rune's `Player`.
  4. History rows are takes, newest first and grouped by day, with `+n` when a dump has more than one take. Until append-to-dump ships (M6b), every dump has exactly one take, so this matches 13 §2.12's "rows are dumps".
  5. The agent launches Studio with `--data-dir <profile store> --tab history` through `NSWorkspace`, and keeps no handle on it. `xtask lint` fails if Studio would add a Cargo feature to any crate the agent links, because Cargo unifies features across the bundle's single build.
- **Costs:** until IPC, Studio can read a take while retention deletes it. It then shows "audio unavailable" or "this take is gone", never stale text, because a purged take reads as empty. Studio's tab switch while it is already running waits for IPC's `Navigate` event (LaunchServices only brings it to the front).
- **Measured (mini-m4, `cargo xtask mini perf studio-open-close`, `results/perf/1795737783-studio-open-close/report.json`, 20 s windows, Studio on an empty run-local History):** agent `phys_footprint` 18.02 MiB with Studio closed, 18.11 MiB with it open, 18.11 MiB 3 s after it closed (+0.09 MiB, within ±1 MiB); agent CPU 0.03 % throughout. Studio open and idle: 29.06 MiB, 0.018 % CPU, 0.7 wakeups/s (budget ≤ 90 MiB); it exits 81 ms after a Quit event. Stripped binaries (release, `xtask verify`): `parliq` 21.73 MiB, `parliq-studio` 20.03 MiB. Proof of the History view: `e2e studio-history` (`results/e2e/1795737618-studio-history/`). The M1 Pro numbers are still to come.

### ADR-066 · Studio over IPC as built: History through the agent, a read-only store fallback, held apply as a new version (Accepted, M4; desk-1 tests + `e2e studio-actions` on mini-m4)
- **Reads go through the agent; the store stays a fallback.** With `--socket` (the agent passes its path when it opens Studio), `HistorySource` is `IpcHistory`: `ListHistory`, `GetTake`, and `AcquireAudio`/`ReadAudio`/`ReleaseLease` under a playback lease, so a delete or expiry racing a read is decided by the agent (ADR-064's cost is gone). 13 §1 lets Studio read the store and 02b defines the reads over IPC; both hold. `LocalStore` stays as the read-only path when no agent answers within 2 s, and for headless snapshots on desk-1, where no agent runs. Mutations never fall back: they answer `needs the agent`.
- **One read model.** `HistoryRow`, `TakeDetail` and their parts moved from `parliq-store` to `parliq_core::history` with serde, so the store builds them, the agent sends them and Studio shows them without a second set of view types. The store keeps the SQL codes and re-exports the types. Rows carry a 600-byte preview of the final text (a page of 50 fits a frame); `GetTake` carries the full detail in one frame, and a detail too large for 256 KiB is a typed `TooLarge` until `ReadText` paging is built.
- **Mutations in the writer.** `StoreHandle::edit_blocking` applies pin, delete, a re-run's version and a held override in one immediate transaction each: request-receipt replay (`DuplicateId` on a different digest), compare-and-set on the take's row revision (`Conflict` naming the current one), a missing row is `Gone`, receipt and `commit_revision` in the same transaction. Delete re-computes the `PreviewDelete` impact digest at commit and calls the existing `retention::delete_take` (ADR-063), then wakes the retention job (`RetentionWake`) so the queued unlink runs within a second instead of at the hourly pass.
- **Re-run.** Admitted on the IPC thread (revision, model, a `LeaseHolder::Rerun` audio lease), replied to at once, run on a `parliq-rerun` thread, one at a time: `recovery::replay` feeds the engine thread exactly as recovery does (the manifest's zero lead-in, the canonical PCM, `finalize` at the audio's end, yielding between 1 s chunks while a live take is busy), then cleanup runs with the take's style resolved from the chosen basis (`Current`: today's settings for its app; `Original`: the take's frozen cleanup). The result is a `rerun` version with its own resolved settings, never delivered. The request ID is deduplicated in memory: there is no durable job row yet, so a re-run interrupted by Quit is lost and a retry after a restart makes another version.
- **Apply held edit.** 13 §2.6 step 4 says apply outside the editor copies. History's `A` sends `ResolveHeld { action: Copy }`: the agent re-renders the stored `CleanRecord` with that patch (`parliq_clean::render_record_with`, G0 only, as every override; the rules compiled now must be at the record's `rules_revision`, else `Precondition`), stores a `held_override` version whose record moves the patch (a whole list when it belongs to one) from `held_back` to `applied`, and logs `held_overrides`. Studio then copies that version's text itself: the agent's clipboard stays the delivery transaction's alone, so a History apply can never race a paste or its `changeCount` restore.
- **Events.** A commit that leaves a take row publishes `TakeCommitted` with the row revision (one indexed read after commit on the writer thread); a deleted take publishes `Tombstoned` and Studio drops its row and audio; other commits keep `StoreChanged`. Studio re-reads once per frame however many arrive (a live take commits ~10 times).
- **Navigate and UI state.** A second Open Studio publishes `Navigate` to Studio subscribers and keeps it in `StatusSnapshot.navigation` until `AckNavigation`; LaunchServices still brings the window forward. 13 §3.3.1's restore state has no 02b request, so this adds `SaveStudioState`/`GetStudioState`: tab, selection and query, kept in the agent's memory for its instance (Studio quits on close; the agent doesn't). An explicit `--tab` wins over the saved tab.
- **E2E driving.** `e2e studio-actions` can't post keys to Studio (System Events is a TCC prompt). Studio's `dev-harness` cargo feature (dev bundles only, like the agent's) reads `--harness-script` and calls the same handlers the keys call, logging each step.
- **Not built:** `ReadWaveform`, `ReadText`, `ListTranscriptVersions`, Dump scope, `Editor` overrides, the 5-derived-version cap, `RecoverCancelled`, `CleanUpNow`.

### ADR-067 · Settings consumers as built: one Style type, cleanup and capture follow the saved settings (Accepted, M4; desk-1 tests + `e2e per-app-style` on mini-m4)
- **One type.** `parliq_clean::Style` and `Lists` re-export core's `OutputStyle` and `ListsSetting` (02b: "OutputStyle (a type alias for 07's `Style`)"). The wire names are core's snake-case; serde aliases accept the PascalCase names `parliq_clean::Style` used to serialize. Nothing persisted used them (cleanup stores styles by name), so no data changed.
- **Cleanup.** The coordinator's cleaner holds the applied revision's `CleanupSettings` (applied between gestures with the rest) and resolves each take at key-down from the frozen bundle ID: `style_for`, `lists_for`, `show_held_badge`, `stages` (S2 commands, S3 fillers, S4 repairs, S5 dictionary and S5L lists, S6 snap, S7 numbers, S8 style; S9 join stays on, 07 owns it) and `clean_profile`. `clean_profile` is decoded by `parliq_clean::CleanProfile` (version 1: `low_conf`, snap, paragraph, `survival_min` 0.9–1, `max_rounds` 1–3, chunk and alignment bounds); a profile that fails validation is ignored with a warning, never half-applied. The take's `resolved_settings_json` now also records its stages and profile, which re-runs and held applies read back.
- **Capture.** `audio.device`/`audio.channel` reach the capture owner as `CaptureCmd::SetInput`. A changed device stops the warm window and closes the prepared unit so the next press prepares the new device; sent during a take, it waits for the take to end. `SystemDefault { prefer_non_bluetooth }` leaves the choice to the platform default input: preferring a wired mic needs device enumeration, which the Settings › Audio picker brings. `CaptureCmd` lost `Copy` for the UID; it was moved, not copied, on the hot path.
- **Retention** reads `retention.*` through the typed record (`RetentionPolicy::from_settings(&RetentionSettings)`); an unreadable record keeps 02b's defaults, never a shorter window (as before).
- **Left to their owners:** `engine.*` beyond `warm_dwell` (model choice: Settings › Models), `output.destination` (the editor, M6b), `labs.*` (M5), `input.*` beyond the hold/latch thresholds and talk key, `audio.device`'s Bluetooth preference (above).

### ADR-069 · Vocabulary as built: the store's library, one rule revision per edit, frozen per take (Accepted, M3; desk-1 tests + `e2e vocabulary` on mini-m4)
- **No migration.** `terms`, `user_rules` and `rule_revisions` were already in the v1 DDL, and bootstrap wrote revision 1 (`{"v":1,"terms":[],"rules":[]}`). `TermSpec`, `UserRuleSpec`, `RulesWarning`, `Owner` and 02b's `NewTerm`, `VocabularyEdit` and `VocabularyEntry` moved to `parliq_core::text`, so the store and IPC carry them without linking `parliq-clean` (which re-exports them).
- **Store.** `StoreHandle::save_vocabulary_blocking(expected, edits, compile, receipt)` does everything in one immediate writer transaction:
  - a request-receipt replay check;
  - a compare-and-set on `store_state.current_rules_id` (`Conflict` names the current id);
  - the edits on `terms` and `user_rules` (row `revision` + 1 on update; `NotFound` on a missing id);
  - the caller's compiler over the whole edited library (`Err` is `Invalid`, and nothing is written);
  - the next `rule_revisions` row: the complete `dictionary_json`, `rules_sha256 = SHA-256(json + "\n" + compiler_version)` as bootstrap does, and `compiler_version` from the agent (`parliq-clean/<ver>+common-scowl-2020.12.07-l20`);
  - the pointer move.

  Readers: `current_rules`, `rule_revision(id)` (old revisions stay readable after their terms are deleted) and `vocabulary()`. The commit is reported as `vocabulary_saved`, with `CommitIds.rules`.
- **Agent.** The current revision is compiled once into an `Arc<Vocabulary>`: cleanup's `Rules`, the engine's `BiasContext` and the revision id. It's shared through a `VocabularyCell`.
  - Each press freezes the cell's value in the take. The take's cleanup, its engine biasing (`EngineHandle::begin`) and `takes.rule_revision_id` (no longer `None` → current pointer) therefore always agree, even when an edit lands mid-take.
  - The resolved settings still carry the compiled `rules_hash`.
  - History's re-run and held-edit actions clean with the cell's current value. As before, applying a held edit after a vocabulary change says to re-run cleanup first (ADR-066).
  - `Settings › Engine vocabulary_bias = false` sends an empty `BiasContext`. Cleanup's S5/S6 still use the terms.
- **IPC.**
  - 02b `ListVocabulary { page }` (terms then rules by id; the cursor is an offset) and `EditVocabulary { expected_rules, edit }` are served. The edit is a mutation, so it has a receipt.
  - `EditVocabulary` replies `VocabularySaved { rules_revision, warnings }` or `Conflict` with the current id. It publishes the recompiled vocabulary for the next press and invalidates `Topic::Vocabulary`.
  - Studio's Vocabulary tab isn't built.
- **Dev harness.**
  - `--vocab-term "Canonical|sounds like|…"` adds terms through the same store call at launch, so it writes a real revision. `e2e vocabulary` uses it.
  - `--user-rule from=to` stays. Its rules are added to every compiled revision and are never stored.
- **Proof:**
  - `parliq-store` `vocabulary_edits_write_rule_revisions` covers CAS, receipts, compile refusal, row revisions and old snapshots.
  - The agent's `vocabulary::saved_term_reaches_cleanup_and_bias` takes a term saved in the store through S5 and into the `BiasContext`; a take frozen before the edit keeps the old rules.
  - `e2e vocabulary` on mini-m4 (`results/e2e/1795772996-vocabulary/`, all 9 checks pass). The launch saves `Ghostty` (no sounds-like spelling), creating revision 2.
    - S2c clip t19 ("Open a new tab in Ghostty and run the tests.", `say -v Moira`): the Core ML engine itself spells `Ghostty`, which it doesn't do unbiased (`Ghosty`). It's pasted into TextEdit as `Open a new tab in Ghostty and run the tests.`
    - The near-miss control `Our ghost story kept the kids awake.` and `Hello world` are unchanged.
    - All three takes store `rule_revision_id = 2`.
    - Key-up → text: 59 / 54 / 99 ms.
    - The first take is a cold press (11 ms uncovered, `✂?` and `start may be cut`, as designed), and its text is complete.

### ADR-070 · S2c shadow-trie biasing as built: riding shadows, window 3.0 nats, judged on equal frames (Accepted, M3; desk-1 ORT measurement, Core ML spot check on mini-m4; M1 Pro personal-corpus run pending)
- **Where.** `parliq_decode::decode_transducer_chunk_biased` with a per-take `BiasState`. `parliq_engine::bias::bias_state` builds it from the take's `BiasContext`, and both the Core ML and ORT sessions do the same. Warm-up probes never get one (04 §8.3). The fenced replay passes the take's context.
- **How (04 §8.1, made exact).**
  - The trie spells every term's canonical and typed forms as written, with a sentence-start capital and in lower case (cleanup's S5 recases), in **any** piece segmentation. The vocab file has no Unigram scores, so 04 §4.3's Viterbi encode isn't needed: a shadow may emit any piece that continues its spelling.
  - At each greedy word start, every spelling whose best first piece is within `spawn_window_nats` of greedy's best spawns a shadow (≤ 8). A shadow may emit only its term's next pieces (+`boost_nats` × weight when it chooses against blank) or blank, then continues as plain greedy.
  - Shadows run frame-synchronously, so no encoder frames are kept. A shadow whose first piece is greedy's own **rides** greedy at no cost until its choice differs. That was 177 of the first 237 spawns, and it took decoder overhead from 1.18× to 1.08×.
  - A complete shadow is judged where both paths have consumed exactly the same frames since the spawn: greedy starting a word on a fresh frame, greedy resting on a blank-only frame, or `finish` at finalize. It wins if `shadow_lp + boost × term_pieces > greedy_lp` (04 §8.2's rule). A win rewrites the take's pieces since the spawn (earlier chunks included; the pieces are session-wide), continues from the shadow's predictor state, and flags the words `WordFlags::VOCAB_BIASED`.
  - Pruning: 4 nats behind greedy, 12 frames to finish the term, 6 tail pieces.
  - RNN-T only: TDT duration jumps would put the two paths on different frames. The daily model is RNN-T.
- **Changed from 04 §8.1:**
  - The spawn window is **3.0** nats, not 4.0. It gives the same recall with fewer spawns (1.084× vs 1.100× decoder time).
  - The "phonetically distant 0.6×" weight isn't built: at spawn time there's no heard word to compare yet.
- **Measured (`bench/spikes/s2c.md`, `s2c.json`; desk-1, ORT CPU, 80 `say` clips: 36 term occurrences, 50 term-free):**
  - Decoder recall 4/36 → **19/36** with **0** false insertions.
  - Decoder time **1.084×** (pass bar: ≥ +25 % relative, 0 insertions, ≤ 1.10×).
  - With cleanup (terms only): 24/36. With sounds-like spellings too: 26/36 (cleanup alone gives 20/36). Strong (4.0) reaches 22/36 decoder, 29/36 with cleanup, still with 0 insertions, at 1.095×.
  - Acceptance on acoustics alone wins nothing (4/36), so the boost credit is what does the work.
- **Core ML (mini-m4, `examples/transcribe --term …`):** the same S2c clips give `Nematron`→`Nemotron`, `Ghosty`→`Ghostty`, `GPUI` kept and `Amarqui`→`omarchy` (S5 recases it). `ghost story` and `Christopher` stay unchanged.
- **Open:** 12's own S2c set (Kristof's 30 dumps, 50 term-free clips, M1 Pro timing) needs the personal corpus. Misses like `Pali can`, `are marky` and `Schockaert` need a different first sound than the model heard; 04 §8.2's staged rescoring is the next lever.

### ADR-071 · Common-word list from SCOWL; S6 never snaps an ASR acronym (Accepted, M3; supersedes ADR-037's interim list)
- **Finding (S2c, real model output):** cleanup's S6 inserted `Ghostty` for `ghost` on a term-free clip and `GPUI` for `GPU`. ORT and Core ML give no word confidences, so the gate rests on "no token is COMMON", and the 1,351-word hand-written list (ADR-037) lacked both words.
- **Decision:**
  - `en_common.txt` is now that list united with SCOWL 2020.12.07 levels 10 and 20: 12,365 lowercase words, closer to 07 §6.10's ~20k. SCOWL's licence is permissive (copyright notice kept in the file header, tarball SHA-256 recorded). It is not public domain as 07 asked; its level 10/20 words come from the public-domain Moby and 12Dicts lists.
  - The S6 gate also counts an all-caps ASR acronym (`ACRONYM`) like a common word.
  - Fixtures C139 and C140; 07 §6.9.3 now has 137 live cases.
- **Cost:** a few snaps that leaned on the old list's gaps are gone. Baseline cleanup-only recall on S2c went from 14/36 to 11/36, with 0 insertions instead of 2. `Rules::compile` builds a 12k-word set, about 1 ms, once per vocabulary revision, off the release path.

### ADR-072 · The bench worker is frozen, not killed, when a pause misses its grace (Accepted, M5; desk-1 tests + `perf dictation-during-bench` on mini-m4, preliminary until the M1 Pro run)
- **Why the cooperative pause missed (measured).** The worker checks for a pause before every backend call, and a `Samples` push of at most 1.12 s is one call, so a pause is acknowledged when the push in flight ends. `apps/parliq-worker/tests/pause_probe.rs` (ignored by default) loops the LibriSpeech clips through the real worker at background timing and requests pauses at pseudo-random moments with a 5 s grace:
  - ORT `nemotron-en-ort-1120ms-int8`, mini-m4: 158 ms per push, 96 % of compute in the encoder (one ORT `run`); press → `Paused` p50 77 ms, p95 539 ms, max 899 ms; 8 of 40 within 40 ms.
  - Core ML `nemotron-en-v2-1120ms`, mini-m4: 54 ms per push (encode 71 %, decode 29 %); p50 31 ms, p95 47 ms; 32 of 40 within 40 ms.
  - ORT on desk-1: 59 ms per push; p50 28 ms, p95 61 ms; 28 of 40.
  The M5 run's 0 of 50 is worse than the probe's 8 of 40, because a press also starts the agent's own take, which slows a background-QoS worker further, and with 6.5 s gaps half the presses landed in a respawned worker's `Prepare` (one long call).
- **No finer check point.** For ORT the encoder chunk is a single `run`, and the engine runs it only when a full 1.12 s chunk is in, so neither a check point between encoder and decoder nor smaller pushes would bring it under 40 ms. Core ML already makes the grace 80 % of the time, and a decoder-side check point would need a hook through `EngineSession`, which the agent's daily engines share. Freezing covers both, so no check point was added.
- **Decision.**
  - **Freeze.** When the pause isn't acknowledged within 40 ms, the guard thread suspends the worker through `parliq_platform::ProcessSuspend` (`parliq_macos::process::Signals`: `SIGSTOP` through `kill(2)`; `NtSuspendProcess` is the M7 seam, `SIGSTOP` again at M8). It signals under the lock that guards the reap, so the PID is always the unreaped child's. The key-down path is unchanged: `dictation_begin` is still two atomics and an unpark, and the signal is sent from the guard thread.
  - **Thaw.** When admission reopens (5 s after the last release; any press restarts it), the guard sends `SIGCONT` itself, so a bench thread blocked writing to the stopped worker's full pipe is released. Otherwise the bench thread does it in `take_pause`. Either way, the interrupted call finishes, the worker acknowledges the pending pause at its next safe point, and the bench's `Resume` releases it: the same worker carries on, with its model still loaded. If a press lands after the thaw but before the `Resume`, the worker is frozen again at once.
  - **Kill as the fallback.** The worker is killed and respawned (retrying the uncommitted unit) when the stop or the thaw fails, after **60 s** frozen, or on a Warn/Critical memory-pressure notification (`BenchHost::pressure_hook`, fed by the agent's `DispatchPressure`). A frozen worker still holds its model (~1 GiB for the ORT candidates, 82 MiB Core ML). 60 s frozen means back-to-back dictation (presses less than 5 s apart for a minute, or a latched take near a minute long), where the bench wouldn't resume soon anyway, and a respawn's reload (ORT 1.7 s on desk-1, Core ML 0.34–0.44 s warm on mini-m4) is small next to it.
  - **Timings.** The worker times its calls on a wall clock that keeps running while it is stopped, and which call a freeze landed in isn't known. So a unit that ran across a freeze stores every timing (`sim_keyup_to_text_ms`, compute, RTF, stage times) as NULL and records `frozen_ms` (09 §1 rule 4: a press invalidates the timing interval). Text, scores and footprint stand, the scorecard's `measured_counts` shows the exclusion, a frozen `Prepare` isn't recorded as `cold_load`, and the resource window subtracts frozen time from wall time (CPU and energy need no correction: a stopped process uses neither).
- **Nothing the agent needs is held across a stop.** The worker has no `parliq-store` dependency and opens no SQLite connection or spool file. Results commit through the agent's writer after `ResultEnd`. The only shared objects are the pipes, and each has its own reader thread on the agent side. Holding the lock is checked on Core ML only by reasoning: an ANE request in flight finishes in `aned` and its reply waits for the thaw. The perf run below benches ORT; a Core ML freeze under live dictation is still to be measured.
- **A stopped worker can't outlive the agent.** A `SIGSTOP`ped child in the agent's process group survives the agent's death, still stopped and holding its memory (checked on macOS 27 and Linux with a parent that dies without reaping). `ProcessSuspend::isolate_child` spawns a freezable worker in its own process group, and then the kernel sends the orphaned group `SIGHUP` + `SIGCONT` and the worker exits (checked on both). A worker that is running still exits on stdin EOF.
- **Proof.**
  - desk-1: `guarded_bench_freezes_and_thaws_on_the_same_worker` (`ps` shows `T` while the lease is held; same PID afterwards; the frozen unit's timings are NULL and `frozen_ms` ≥ held + quiet) and `frozen_worker_is_killed_past_the_limit_or_on_pressure`. The tests suspend through `kill(1)`.
  - `perf dictation-during-bench` on mini-m4 (git `32d8152`, preliminary: harness edges, M4, load average 18–24 from other agents; `bench/perf/mini-m4/2026-11-27-dictation-during-bench-freeze.md`): I0–I3 p50 109.9 → 91.3 ms (−16.9 %), p95 113.9 → 113.3 ms (−0.5 %), against +10 % / +15 % budgets, all 11 checks pass. The p50 drop is host noise, not a speed-up. Of the 20 bench-cohort presses, 10 froze the worker (press → frozen p50 44.3 ms, p95 46.0 ms; frozen 6.53–6.65 s, all thawed), 0 cooperative, **0 hard stops, 0 lost in-flight work**. The other 10 found no worker attached, because the bench thread was starting the next loop's worker and nothing was in flight. The M5 runs lost every press to a hard stop. The target received 40 `Hello world`s, each exactly once. `ad1e68a` (the re-freeze case) came after this run and changes only that rare path.
- **Open.** The M1 Pro run with physical keys decides the budget. Bench throughput in the agent's loop is now limited by `BenchHost` respawning a worker for every loop (18 units in ~190 s of bench blocks), not by dictation. A harness `pressure` injection reaches the coordinator but not the bench (only the real pressure source does).
