# 00 · Overview

Parliq is a Rust menu bar app for local dictation on Apple silicon. Hold the talk key, wait for the level bars, speak and release to paste. [Try Parliq](../../../README.md#try-it) for setup and an example.

This folder covers both implemented features and plans, including Windows and Linux ports. See the [milestones](14-milestones.md) for the build order.

## What makes it Parliq
1. **Fast release.** Speech is decoded on the Neural Engine while you talk. After key-up, only the last fraction of audio, a short terminal graph, the rule-based cleanup and the paste remain. The headline number is physical key-up → text observed in the target app ([10](10-performance.md)).
2. **Light, with measured numbers.**
   - On macOS the HUD is a prewarmed Core Animation panel that draws only when the meter changes, with a ≤ 2% CPU target while you talk ([12 §S-UI2](12-spikes.md), [ADR-040](15-decisions.md)). The editor and Studio use Rune, a Rust UI toolkit; on Windows and Linux the HUD is a Rune overlay too.
   - The model unloads after 3 minutes idle.
   - The main window is a separate Rune app that quits on close.
3. **Guarded cleanup.** Cleanup is a typed-patch pipeline with guards (S0–S9, G0–G8). Fillers go, paragraphs are added, and a guard holds back any edit that could change numbers, negations, names, pronouns, lists or quotes. Lists are formatted only when you clearly ask ("bullet points:", "number one… number two…"); otherwise an enumeration, or an instruction to an agent like "bullet points, no fluff", stays as said. Commas come from the model, which must punctuate well enough to be chosen. The bubble tells you "◆ N kept as said" ([07](07-cleanup-guards.md)).
4. **Capture and recovery.**
   - The level bars appear once samples are flowing. Warm mic can include audio from just before a press. A partial start gets a mark in the bubble and History ([03](03-audio.md)).
   - The agent spools audio to disk while you speak and can recover an interrupted take into the editor. It never pastes on restart.
   - If the agent cannot safely post a paste, it keeps a draft. If it posted but could not verify insertion, it shows “sent” ([06](06-delivery.md)).
5. **Labs model bench.** When a new local model is released, replay your own saved takes through it and get a scorecard: WER, critical-word errors, latency, memory and energy ([09](09-labs.md)).
6. **Personality.** Lo-fi retro design and Piq the parakeet, while staying calm during dictation ([13](13-ui-design.md)).

## System at a glance
```text
            ┌──────────────────────── parliq (resident agent, owns TCC) ─────────────────────────┐
 Right ⌥ ──►│ input tap ─► coordinator ◄─ engine (Core ML, ANE, streaming) ◄─ audio ingress ◄─ mic │
            │                 │  cleanup + guards (parliq-clean)            spool (audio.pcm)       │
            │                 └─► delivery (clipboard txn, ⌘V, AX verify) ─► target app            │
            │ CA HUD panel · Rune floating editor (lazy) · objc2 menu bar · SQLite writer        │
            └───────────────┬───────────────────────────────────────────────┬────────────────────┘
                     IPC socket                                     inherited pipes
            parliq-studio (Rune, on demand)                  parliq-worker (Labs, optional runtimes)
```

## How to read this folder
| If you want… | Read |
|---|---|
| What to build and why | [01 Product](01-product.md), [15 Decisions](15-decisions.md) |
| How it fits together | [02 Architecture](02-architecture.md), [02b Data & IPC](02b-data-ipc.md) |
| The pipeline, in order | [03 Audio](03-audio.md) → [04 Models](04-models-runtime.md) → [05 Streaming](05-streaming.md) → [07 Cleanup](07-cleanup-guards.md) → [06 Delivery](06-delivery.md) |
| Building, signing and permissions on this Mac | [08 Platform & build](08-platform-build.md) |
| Proving it is fast and small | [10 Performance](10-performance.md), [09 Labs](09-labs.md) |
| What to do first | [12 Spikes](12-spikes.md), [14 Milestones](14-milestones.md) |
| Look and feel | [13 UI & design](13-ui-design.md) |
| Later | Windows and Linux ports ([14 M7/M8](14-milestones.md)), then [11 v2 extensions](11-v2-extensions.md) |
| Working agreement for the coding agent | [AGENTS.md](../../../AGENTS.md) |

## Status of the numbers

The [committed reports](../../../bench/README.md) include [physical dictation on the M1 Pro](../../../bench/perf/mbp-m1/2026-11-27-physical.md). The [README](../../../README.md#development) shows the generated suite separately. Only the M1 Pro can establish whether Parliq meets the [budgets](10-performance.md).
