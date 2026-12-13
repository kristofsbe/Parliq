# Parliq

Dictate a message, note or coding prompt right where you type. Hold **Right Option**, wait for the bars, speak and release to paste. Speech recognition and cleanup run on your Mac.

**Apple silicon · macOS 26 or later · English by default · [Build from source](#try-it)**

![Parliq walkthrough showing the listening bubble, a verified paste and the edits in History](docs/images/dictation.gif)

[15-second walkthrough (MP4)](docs/images/dictation.mp4) · [Listening](docs/images/hud-listening.png) · [Paste result](docs/images/hud-pasted.png) · [History](docs/images/studio-history.png)

*Timed for reading, using macOS screenshots from a TextEdit test. Some labels have since changed.*

Parliq dropped “Um” and “uh” and kept “I think”. [See how the same sentence looks in TextEdit and Terminal.](#how-it-works)

## Try it

You'll need Xcode with the macOS 26 SDK or newer, stable Rust via [rustup](https://rustup.rs/) and CMake (`brew install cmake`). There are no prebuilt releases or notarised binaries.

```sh
git clone https://github.com/kristofsbe/Parliq.git
cd Parliq
tools/signing/create-identity.sh
cargo xtask bundle --install
```

The [signing script](tools/signing/create-identity.sh) creates a local identity in a dedicated keychain. Reuse it for rebuilds to preserve permissions. The last command builds, signs and launches `~/Applications/Parliq.app`.

1. Follow Studio’s **Microphone**, **Accessibility** and **Input Monitoring** prompts. Check for talk key conflicts and choose a warm mic setting.
2. Select **Get** to download and verify the English Nemotron model (about 609 MB).
3. Click in the **Try it** field or a blank TextEdit document. Hold the talk key, wait for the bars, speak and release. Keep the field focused until the result appears.

Open [Settings](docs/images/studio-settings.png) from the [menu bar](docs/images/menu-bar.png). Check **Microphone** if the meter stays flat, or **Talk key** and **Permissions** if the bubble never appears.

## Everyday use

| To… | Use |
|---|---|
| Dictate hands-free | Double-tap the talk key, then tap once to finish. |
| Cancel a take | Press Esc. When offered, press ⌃⌥Z within 60 seconds to recover it in the editor. |
| Review before pasting | Toggle editor mode with ⌃⌥E. Press ⌘Return to send the draft to its destination. |
| See a live preview | Toggle ⌃⌥R. The final words can change. |
| Fix a recurring mistake | Select the take in History and press T to teach a spelling. |

### Did it paste?

- **✓ pasted** means Parliq verified the insertion. **→ sent** means it couldn’t verify it. Check the destination before pasting again.
- **Kept as draft** means nothing was posted. Focus a safe field and use **Paste Last** (⌃⌥V) for the latest eligible text. Crash recovery never pastes automatically.
- **✂?** means the start may be cut. Check the first word. Recognition can still miss a name or number even with a complete recording.

## What stays on your Mac

- **Network.** No telemetry or remote transcription. Parliq uses the network for model downloads you request and Hugging Face metadata when you add a link. Downloads are hash-checked.
- **Microphone.** Warm mic keeps a rolling memory buffer for two minutes after dictation by default, except on Bluetooth. Your next take can include up to 300 ms before the press. Turn it off in **Settings → Microphone**. The orange macOS dot also appears during level checks.
- **History.** Parliq saves audio during dictation for recovery. Defaults are 30 days for audio, 24 hours for unrecovered cancellations and indefinite storage for text and pinned audio. Change **Settings → Retention** or delete takes in History. Data lives in `~/Library/Application Support/Parliq`.
- **Clipboard.** Other apps with clipboard access may see pasted text. Parliq restores the previous contents only while it still owns the clipboard.

## How it works

**When you press Right Option,** the menu bar agent remembers the focused app and selects its cleanup style. The walkthrough uses TextEdit’s default, **Light**.

**While you speak,** the default English model (Nemotron) transcribes audio in chunks on your Mac using Core ML. Saved vocabulary can help it recognise names. Live preview is off by default and only affects the display.

**On release,** Parliq finishes the last chunk and applies cleanup rules to the transcript. No LLM rewrites your words. You can set a style per app in **Settings → Cleanup**.

| Style | Text at the cursor |
|---|---|
| **Light** · default in TextEdit | So I think we should ship it on Friday. |
| **As I type** · default in Terminal | so i think we should ship it on friday |
| **Verbatim** · keeps the model’s words | Um, so I think we should uh ship it on Friday. |

**◆ 1 kept as said** means Parliq blocked one edit. A test vocabulary rule would have replaced “Friday” with “5”, adding a number nobody said. [History](docs/images/studio-history.png) shows how Parliq kept “Friday” and still removed both fillers.

**To paste,** Parliq rechecks the destination, puts the text on the clipboard and sends ⌘V once. If Parliq detects a focus change before sending, it keeps a draft. In editor mode, you review the text before sending it.

The Rust agent handles dictation even when Studio is closed. A separate local worker runs optional models and [Labs comparisons](docs/images/studio-labs.png).

[Architecture](docs/plan/docs/02-architecture.md) · [Audio and recovery](docs/plan/docs/03-audio.md) · [Streaming](docs/plan/docs/05-streaming.md) · [Cleanup rules](docs/plan/docs/07-cleanup-guards.md) · [Delivery](docs/plan/docs/06-delivery.md) · [Full design](docs/plan/docs/00-overview.md)

## Development

On a clean checkout, `cargo xtask update` fast-forwards the branch and reinstalls when idle. For a separate app with its own data and permissions, use `cargo xtask bundle --dev --install`. Windows and Linux have portable components only.

```sh
cargo test --locked -p parliq -p parliq-studio -p parliq-store -p parliq-clean -p parliq-deliver -p parliq-audio
rustup target add x86_64-pc-windows-msvc x86_64-unknown-linux-gnu
cargo xtask check-portable
cargo xtask lint
```

`cargo xtask doctor` also checks those cross-compilation targets. See the [build and test guide](docs/plan/docs/08-platform-build.md) for signing, permission checks and macOS end-to-end scenarios.

<details>
<summary>Performance measurements and open checks</summary>

The [physical key](bench/perf/mbp-m1/2026-11-27-physical.md) and [long dictation](bench/perf/mbp-m1/2026-11-27-long-take-physical.md) reports cover part of the M1 Pro baseline. The full baseline, including energy, is still open. The generated suite below is preliminary.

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

<!-- perf:end -->

</details>

## Licence

[MIT](LICENSE) · [Third-party notices](THIRD-PARTY.md). Fork freely. This personal project doesn't accept outside contributions or pull requests.
