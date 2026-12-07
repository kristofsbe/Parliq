# Parliq

Fast local voice dictation for macOS, written in Rust. Hold a key, wait for the bubble to say **listening**, speak, let go: your exact words land in the focused app, cleaned of fillers, never reworded.

![The Parliq bubble while listening](docs/images/hud-listening.png)
*The bubble while listening: Piq, the live level meter and the take timer.*

## What it does

1. Hold **Right Option** (configurable; double-tap to latch hands-free, `Esc` to cancel).
2. Wait for the bubble to fill and show **listening** (instant when the mic is warm).
3. Speak, then release. Moments later your text is pasted into the focused app.

- **Local models only.** Speech recognition runs on-device: streaming Core ML on the Apple Neural Engine by default (`Nemotron Speech Streaming EN 0.6B`), with optional GGUF models (`transcribe.cpp`) and ONNX Runtime models in a separate worker process, plus Hugging Face links and local GGUF files you add yourself.
- **No cloud, no telemetry, no LLM rewriting.** The only network calls are explicit model downloads from pinned URLs verified by SHA-256 (plus Hugging Face metadata reads when adding a model link). Nothing is sent off the machine and nothing is rephrased.
- **Careful clipboard and honest delivery.** Parliq snapshots all clipboard flavours during speech, writes once with transient and auto-generated markers, pastes with layout-aware `⌘V`, and restores the clipboard only if `changeCount` still matches. Outcomes never claim more than the evidence proves: `pasted` when verified, `sent` when posted without verification, and `kept as draft` when nothing was posted (secure field, vanished target, or focus moved before dispatch). It never pastes twice and never auto-pastes after a crash.
- **Custom vocabulary and three styles.** Switch between `Light`, `As I type` (the default for terminals and AI chat apps), and `Verbatim` per focused app. Define domain terms with sounds-like spellings, or teach misheard words directly from History with a live preview of how many earlier takes would change.

## What makes it different

- **Never silently loses the first word.** The bubble only says **listening** once real samples from your mic are flowing and the pre-roll ring covers them. Between takes a warm-mic window (120 s by default, off for Bluetooth) feeds only an in-memory ring, so the next press is listening on its first frame with up to 300 ms of audio from before the press. Every take records how much of its start was covered; a take that may be cut is marked, never padded, and cleanup may never delete the first content word.
- **Guarded cleanup with typed patches ("kept as said").** `parliq-clean` is a deterministic, pure-Rust pipeline checked by meaning guards. Every edit (filler removal, spoken formatting, numbers, your vocabulary) is a typed patch with a span, stage, rule id and reason. If a guard sees a patch that could change a negation, number, name or pronoun, only that patch is held back and the bubble shows `◆ kept as said`; you can apply it from History in one click.
- **Speed measured key-up → text.** The headline metric is physical key-up to text observed in the target app (budget: p50 ≤ 150 ms, p95 ≤ 300 ms for warm takes). Audio is decoded on the Neural Engine while you speak, the audio and hotkey callbacks never allocate, lock or log, and nothing is written to disk between key-up and the paste.
- **A light resident agent.** The menu-bar agent draws nothing while hidden, uses a native Core Animation panel for the bubble, parks the model after 3 idle minutes or under memory pressure, and links no optional inference runtime. Studio is a separate process that quits when closed, and benches and optional backends run in `parliq-worker`. `cargo xtask lint` enforces these boundaries.

## Screenshots

![Parliq HUD bubble after pasting with the kept-as-said marker](docs/images/hud-pasted.png)
*After the paste: `✓` verified, 9 words, and `◆ 1 kept as said` for a cleanup edit the guards held back. The ash `✂?` marks a take whose start may be cut (here, a test fixture played into a virtual mic).*

![Parliq macOS menu bar menu open](docs/images/menu-bar.png)
*The menu-bar menu: editor and realtime toggles, style, paste last, recover a cancelled take, Studio tabs and the model picker.*

![Parliq Studio History tab](docs/images/studio-history.png)
*Studio's History: the removed fillers struck through in RAW → CLEAN, a held edit under KEPT AS SAID, the start-coverage line, and re-run with another installed model.*

![Parliq Studio Settings tab](docs/images/studio-settings.png)
*Studio's Settings: talk key, microphone with the warm-mic window, and the model list with Hugging Face and from-disk imports.*

![Parliq Studio Labs bench](docs/images/studio-labs.png)
*Labs: three pinned takes replayed through five local models (Core ML on the Neural Engine, ONNX Runtime and transcribe.cpp), with accuracy, latency, memory, CPU and energy per audio minute.*

## Status and platforms

Parliq is a personal side and portfolio project under the MIT licence: public source, no prebuilt releases, and no notarised binaries.

- **Built (macOS, Apple silicon):** Milestones M0–M5 and M6b are implemented—hold-to-talk and latched dictation, Core ML streaming on the Neural Engine, resident `parliq-worker` support for GGUF models (`transcribe.cpp`) with pause-segmented decoding, model switching and Hugging Face/disk imports, guarded cleanup (`parliq-clean`) with custom vocabulary and teach-from-history, Studio (`History`, `Vocabulary`, `Labs`, `Settings`, onboarding, stale-grant repair), the Labs model bench and Cleanup A/B, the floating editor (`⌃⌥E`), optional display-only realtime preview (`⌃⌥R`), open-at-login (`SMAppService`), and idle-safe local install/update (`cargo xtask update`).
- **Still open (M6a proof and owner checks):** The full baseline speed, footprint, and energy (`powermetrics`) gates still need to be run and recorded on a MacBook Pro M1 Pro (the performance baseline); the Numbers table below currently comes from a Mac mini M4 build host and is marked preliminary. Manual IME, VoiceOver, login-item, and update checks remain on the checklist, and post-v1 items (Belgian Dutch cleanup and model selection, `whisper.cpp` worker backend, suggestions inbox, re-run version history) are deferred.
- **Platforms:** macOS on Apple silicon (deployment target macOS 26.0) is the only runnable desktop build today. Windows (M7) and Linux (M8) ports are paused until the macOS app is in daily use. Portable crates are kept free of OS bindings behind `parliq-platform` traits and checked for Windows and Linux targets from M0 (`cargo xtask check-portable`); headless ONNX Runtime (`parliq-ort`) streaming groundwork already runs on a Linux desktop (CPU and CUDA execution providers).

## Build from source

**Requirements (macOS):** Apple silicon Mac, macOS 26.0+ SDK via Xcode, stable Rust (`rustup`, Rust 2024 edition; `rust-toolchain.toml` selects `stable` with `rustfmt` and `clippy`), and `cmake` (for `parliq-worker`'s `transcribe.cpp` backend, e.g. `brew install cmake`). For cross-target portability checks, add the targets with `rustup target add x86_64-pc-windows-msvc x86_64-unknown-linux-gnu`.

Create a local self-signed code-signing identity once per Mac so TCC permissions (Microphone, Accessibility, Input Monitoring) persist across rebuilds:

```sh
tools/signing/create-identity.sh
```

Then check the environment and build/install `~/Applications/Parliq.app`:

```sh
cargo xtask doctor                   # verify toolchain, SDK, cmake, signing identity
cargo xtask bundle --install         # build release Parliq.app (Studio + worker embedded), sign, install
cargo xtask update                   # pull --ff-only and reinstall once idle (keeps data and TCC grants)
```

On first launch, Studio opens an onboarding checklist for permissions, talk-key conflict testing, warm-mic preference, and downloading the default model (you can also pre-fetch models with `cargo xtask model fetch`).

Useful development and verification commands:

```sh
cargo xtask bundle --dev --install   # separate Parliq Dev.app with its own data dir and TCC grants
cargo xtask lint                     # fmt, clippy (-D warnings), dependency-boundary and glyph checks
cargo xtask check-portable           # check portable crates for Windows and Linux targets
cargo test -p parliq-clean           # run the cleanup and meaning-guard fixture and property tests
```

See [`docs/plan/docs/08-platform-build.md`](docs/plan/docs/08-platform-build.md) for local signing details, bundle structure, and the full `cargo xtask` command reference.

## How it works

Parliq splits work across three executables inside one signed `Parliq.app` bundle, written in Rust with `objc2` for native macOS calls (no Swift):

```text
            ┌──────────────────────── parliq (resident agent, owns TCC) ─────────────────────────┐
 Right ⌥ ──►│ input tap ─► coordinator ◄─ engine (Core ML, ANE, streaming) ◄─ audio ingress ◄─ mic │
            │                 │  cleanup + guards (parliq-clean)            spool (audio.pcm)       │
            │                 └─► delivery (clipboard txn, ⌘V, AX verify) ─► target app            │
            │ Core Animation HUD (macOS) · Rune floating editor (lazy) · objc2 menu bar · SQLite    │
            └───────────────┬───────────────────────────────────────────────┬────────────────────┘
                     IPC socket                                     inherited pipes
            parliq-studio (Rune, on demand)                  parliq-worker (Labs, optional runtimes)
```

- **`parliq`** (`apps/parliq`): resident accessory agent (`LSUIElement=true`). Owns TCC prompts, the dedicated `CFRunLoop` hotkey tap, AUHAL mic capture and pre-roll ring, crash-safe PCM spool, Core ML engine thread, cleanup, clipboard/paste delivery, SQLite writer, the macOS Core Animation HUD, and the lazy Rune floating editor.
- **`parliq-studio`** (`apps/parliq-studio`): embedded helper (`Parliq Studio.app`) built with Rune. Reads History/settings and sends mutations over an owner-only Unix socket (`getpeereid`); exits on window close so its memory returns to the OS.
- **`parliq-worker`** (`apps/parliq-worker`): embedded helper talking over inherited pipes. Runs Labs benchmarks (with cooperative pause and freeze/hard-stop so live dictation never waits) and optional inference backends (`transcribe.cpp`, ONNX Runtime) outside the macOS agent.

### Crate layout

| Group | Crates | Role |
|---|---|---|
| Portable core & pipeline | `parliq-core`, `parliq-platform`, `parliq-audio`, `parliq-engine`, `parliq-decode`, `parliq-clean`, `parliq-deliver`, `parliq-ipc` | Shared types, native trait boundaries, mel/ring/fence/spool, streaming orchestration, tokenizer/decoder, guarded cleanup, delivery state machine, IPC codec. Checked for Windows and Linux targets by `xtask check-portable`. |
| Storage, Labs & UI | `parliq-store`, `parliq-labs`, `parliq-ui` | Bundled SQLite store and SHA-256 model registry, benchmark runner/scorer, shared Rune design tokens, widgets, and Piq sprite assets. |
| Platform & backends | `parliq-macos`, `parliq-coreml`, `parliq-ort`, `parliq-backends` | The only crates allowed `cfg(target_os)` or native bindings: `objc2` macOS integration, Core ML ANE engine, ONNX Runtime engine, and `transcribe.cpp` GGUF backend. |

### Architecture and spec docs

The full specification lives in [`docs/plan/docs/`](docs/plan/docs/00-overview.md) and stays in sync with the code:

| Area | Doc |
|---|---|
| Product and acceptance criteria | [`01-product.md`](docs/plan/docs/01-product.md) |
| Processes, threads, core types, crates | [`02-architecture.md`](docs/plan/docs/02-architecture.md) |
| SQLite schema, settings, IPC, worker protocol | [`02b-data-ipc.md`](docs/plan/docs/02b-data-ipc.md) |
| Capture, pre-roll, release fence, spool | [`03-audio.md`](docs/plan/docs/03-audio.md) |
| Engines, Core ML, decoder, registry, residency | [`04-models-runtime.md`](docs/plan/docs/04-models-runtime.md) |
| Incremental decoding, cadence, DTX | [`05-streaming.md`](docs/plan/docs/05-streaming.md) |
| Hotkey, delivery, clipboard, outcomes | [`06-delivery.md`](docs/plan/docs/06-delivery.md) |
| Cleanup pipeline, guards, fixtures | [`07-cleanup-guards.md`](docs/plan/docs/07-cleanup-guards.md) |
| Signing, TCC, bundles, `xtask`, ports | [`08-platform-build.md`](docs/plan/docs/08-platform-build.md) |
| Labs bench | [`09-labs.md`](docs/plan/docs/09-labs.md) |
| Performance budgets and measurement | [`10-performance.md`](docs/plan/docs/10-performance.md) |
| Surfaces, flows, design tokens, Piq | [`13-ui-design.md`](docs/plan/docs/13-ui-design.md) |
| Build order and milestones | [`14-milestones.md`](docs/plan/docs/14-milestones.md) |
| Architectural decisions (ADRs) | [`15-decisions.md`](docs/plan/docs/15-decisions.md) |

## Numbers

Every performance claim in this repository is regenerated by `cargo xtask readme` from committed `cargo xtask perf` runs and never typed by hand.

<!-- perf:begin (generated by `cargo xtask readme` from bench/perf; do not edit) -->
Generated by `cargo xtask readme` from committed `cargo xtask perf suite` runs; nothing here is typed by hand. The budgets are owned by [`10-performance.md`](docs/plan/docs/10-performance.md). Only the MacBook Pro M1 Pro, with physical key presses for key-timed rows, can pass or fail them; every other number is labelled preliminary.

#### mini-m4 (Apple M4) · 2026-11-27 · commit `add323d` · [summary](bench/perf/mini-m4/2026-11-27-suite.json)

mini-m4 (Apple M4): preliminary; not the M1 Pro, so no row passes or fails a 10 budget

| What | Budget | Measured | Verdict | Source | Note |
|---|---|---|---|---|---|
| Key-up → text observed in the target (warm takes ≤ 120 s) | p50 ≤ 150 / p95 ≤ 300 ms | p50 109 / p95 113 ms (n 20) | within (preliminary) | [m1](bench/perf/mini-m4/2026-11-27-suite/m1.json) |  |
| Key-up → paste dispatched (warm quiet release) | p50 ≤ 65.0 / p95 ≤ 110 ms | p50 104 / p95 107 ms (n 20) | over (preliminary) | [m1](bench/perf/mini-m4/2026-11-27-suite/m1.json) |  |
| Fence ready → final transcript (`I1`) | p50 ≤ 50.0 / p95 ≤ 85.0 ms | p50 77.5 / p95 78.7 ms (n 20) | over (preliminary) | [m1](bench/perf/mini-m4/2026-11-27-suite/m1.json) |  |
| Key-up → text under 90% GPU load, vs quiet | p50 ≤ 10.0 / p95 ≤ 15.0 % vs quiet | p50 -37.7 / p95 -13.4 % vs quiet (n 20) | not comparable | [asr-gpu-contention](bench/perf/mini-m4/2026-11-27-suite/asr-gpu-contention.json) | 20 vs 20 takes; p50 67.6 vs 108.5 ms; loaded takes vs `m1`'s from earlier in the run, not paired blocks; on mini-m4 a busy host gives a faster `I1` than a quiet one, so this ratio isn't a degradation |
| Key-up → text while a Labs bench runs, vs quiet | p50 ≤ 10.0 / p95 ≤ 15.0 % vs quiet | p50 -2.1 / p95 -2.4 % vs quiet (n 20) | within (preliminary) | [dictation-during-bench](bench/perf/mini-m4/2026-11-27-suite/dictation-during-bench.json) | 20 vs 20 takes; p50 109.4 vs 111.7 ms |
| Cleanup + guards, 320-word dump, Light style | p50 ≤ 0.30 / p95 ≤ 1.0 ms | p50 0.44 / p95 0.50 ms (n 2000) | over (preliminary) | [cleanup-microbench](bench/perf/mini-m4/2026-11-27-suite/cleanup-microbench.json) |  |
| Cleanup + guards, 320-word dump, As I type style | p50 ≤ 0.30 / p95 ≤ 1.0 ms | p50 0.43 / p95 0.43 ms (n 2000) | over (preliminary) | [cleanup-microbench](bench/perf/mini-m4/2026-11-27-suite/cleanup-microbench.json) |  |
| Reload Parked → Active (engine load) | p50 ≤ 250 / p95 ≤ 400 ms | p50 143 / p95 165 ms (n 6) | within (preliminary) | [residency](bench/perf/mini-m4/2026-11-27-suite/residency.json) |  |
| Key-down → HUD first frame (cold mic) | p50 ≤ 20.0 / p95 ≤ 24.0 ms | p50 1.6 / p95 1.8 ms (n 20) | within (preliminary) | [m1](bench/perf/mini-m4/2026-11-27-suite/m1.json) |  |
| Key-down → HUD first frame (warm mic) | p50 ≤ 20.0 / p95 ≤ 24.0 ms | p50 1.7 / p95 1.8 ms (n 20) | within (preliminary) | [m1](bench/perf/mini-m4/2026-11-27-suite/m1.json) |  |
| Key-down → `listening` shown (warm mic) | p95 ≤ 24.0 ms | p50 2.0 / p95 2.1 ms (n 20) | within (preliminary) | [m1](bench/perf/mini-m4/2026-11-27-suite/m1.json) |  |
| Key-down → `listening` shown (cold mic) | p50 ≤ 90.0 / p95 ≤ 150 ms | p50 48.7 / p95 51.3 ms (n 20) | within (preliminary) | [m1](bench/perf/mini-m4/2026-11-27-suite/m1.json) |  |
| Agent idle, Parked: `phys_footprint` | ≤ 45.0 MiB | 20.3 MiB | within (preliminary) | [residency](bench/perf/mini-m4/2026-11-27-suite/residency.json) | own (phys − ANE share) 20.3 MiB |
| Agent idle, Warm (model loaded): `phys_footprint` | ≤ 400 MiB | 94.8 MiB | within (preliminary) | [residency](bench/perf/mini-m4/2026-11-27-suite/residency.json) | own (phys − ANE share) 94.8 MiB |
| Agent dictating: `phys_footprint` (ANE share included, ADR-047) | ≤ 475 MiB | 667 MiB | over (preliminary) | [residency](bench/perf/mini-m4/2026-11-27-suite/residency.json) | own (phys − ANE share) 94.6 MiB |
| Studio open: `phys_footprint` | ≤ 90.0 MiB | 30.9 MiB | within (preliminary) | [studio-open-close](bench/perf/mini-m4/2026-11-27-suite/studio-open-close.json) | own (phys − ANE share) 30.9 MiB |
| Agent idle, Parked: CPU | < 0.10 % of one core | 0.03 % of one core | within (preliminary) | [residency](bench/perf/mini-m4/2026-11-27-suite/residency.json) |  |
| Agent idle, Parked: wakeups | < 10.0 /s | 3.9 /s | within (preliminary) | [residency](bench/perf/mini-m4/2026-11-27-suite/residency.json) |  |
| Agent idle, Warm: CPU | < 0.20 % of one core | 0.20 % of one core | not comparable | [residency](bench/perf/mini-m4/2026-11-27-suite/residency.json) | the warm mic window is still open in this window; 10 §3.1 #2 samples Warm with it off |
| Agent idle, Warm: wakeups | < 10.0 /s | 18.7 /s | not comparable | [residency](bench/perf/mini-m4/2026-11-27-suite/residency.json) | the warm mic window is still open in this window; 10 §3.1 #2 samples Warm with it off |
| Warm mic window (ring only): CPU | < 0.50 % of one core | 0.20 % of one core | within (preliminary) | [m1](bench/perf/mini-m4/2026-11-27-suite/m1.json) |  |
| Warm mic window (ring only): wakeups | < 60.0 /s | 18.5 /s | within (preliminary) | [m1](bench/perf/mini-m4/2026-11-27-suite/m1.json) |  |

Not measured in this run: Cold launch (Parked) → active hotkey tap (no scenario times launch → active tap yet); Studio launch → first frame (`studio-open-close` times launch → process start, not the first frame); HUD metering: CPU (measured by `xtask sui2` (S-UI2) on the MacBook Pro, outside the suite).

#### Same Mac, Hex at [`4c07a74`](https://github.com/anomalyco/hex/tree/4c07a743dabbf999fad02ff882b428378067753e) · mini-m4 (Apple M4) · commit `15f2a64` · [report](bench/perf/mini-m4/2026-11-27-compare-hex.json)

mini-m4 (Apple M4): preliminary, not the M1 Pro; both apps driven by their control channels (harness edges, not physical keys)

| Metric | Parliq | Hex | Claim |
|---|---|---|---|
| Release → text observed in the target (ms) | p50 105.3 / p95 109.5 (n 20) | p50 451.6 / p95 476.8 (n 20) | Parliq faster |
| Idle after launch: phys_footprint (MiB) | 21.2 · 21.3 | 150.3 · 148.6 | Parliq lighter |
| Idle after launch: CPU (% of one core) | 0.0 · 0.2 | 1.5 · 1.5 | Parliq lighter |
| Idle after launch: wakeups (/s) | 4.5 · 4.1 | 256.4 · 250.3 | Parliq lighter |
| Dictating: peak phys_footprint (MiB) | 668.5 · 668.1 | 472.0 · 317.0 | Hex lighter |
| Dictating: CPU (takes and gaps) (% of one core) | 3.1 · 3.1 | 11.5 · 11.5 | Parliq lighter |
| Idle after takes: phys_footprint (MiB) | 96.7 · 96.3 | 116.9 · 115.3 | Parliq lighter |
| Idle after takes: CPU (% of one core) | 0.3 · 0.2 | 1.7 · 1.5 | Parliq lighter |
| Idle after takes: wakeups (/s) | 18.5 · 18.3 | 289.6 · 287.5 | Parliq lighter |

Footprint cells list each block's value. A claim needs every block to agree and the medians to differ by at least 5%; otherwise the row says so.

<!-- perf:end -->

## Acknowledgements

- **[Hex](https://github.com/anomalyco/hex/tree/4c07a743dabbf999fad02ff882b428378067753e)** (MIT): reference for dictation UX, filler/replacement/style test vectors, GGUF model catalogue pins, local bundle packaging, and Rune pinning.
- **[Inlay](https://github.com/davis7dotsh/inlay/tree/738312067838b723ae89dfcceca4528ba7406e76)** (MIT): reference for one-pass dictionary matching, negation/preservation guards, and local signing layout.
- **[Rune](https://github.com/anomalyco/rune/tree/9d4b4636f1f7e6d172053a0b6469a334c0bfc227)**: the Rust UI toolkit used for Studio and the floating editor (and for the HUD overlay on future Windows and Linux ports).
- **Fonts** ([`assets/fonts/`](assets/fonts/README.md), all SIL OFL 1.1):
  - Space Grotesk ([`SpaceGrotesk-OFL.txt`](assets/fonts/SpaceGrotesk-OFL.txt))
  - Departure Mono ([`DepartureMono-OFL.txt`](assets/fonts/DepartureMono-OFL.txt))
  - Parliq Glyphs ([`ParliqGlyphs-OFL.txt`](assets/fonts/ParliqGlyphs-OFL.txt), derived from Adwaita Mono and Noto Sans Symbols 2 for HUD glyphs absent from Departure Mono)

## Licence

[MIT](LICENSE).
