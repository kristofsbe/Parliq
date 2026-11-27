# perf ort-stream · desk-1 · 458d21e

AMD Ryzen 5 7600X 6-Core Processor · NVIDIA GeForce RTX 3060, 615.78.08, 12288 MiB · Linux 7.2.15-4-omarchy

Functional (desk-1, harness edges, in-memory delivery); `budget_eligible: false`. Passes: 2.

| Row (p50 / p95 ms unless noted) | cuda-fp32 |
|---|---|
| Runtime | ORT 1.31.0 (402979a), CUDA EP |
| Model | nemotron-en-ort-1120ms-fp32 |
| Load (session create) | 1368 / 1394 |
| Prewarm (first run) | 219 / 228 |
| First take key-up → transcript | 40.5 / 40.6 |
| Key-up → transcript (all takes) | 39.9 / 44.1 |
| Key-up → transcript (warm takes) | 39.7 / 44.1 |
|   key-up → fence (I0) | 20.1 / 20.4 |
|   fence → transcript (I1) | 19.8 / 23.7 |
| Cleanup | 0.1 / 0.5 |
| Key-up → text ready (I0+I1+clean+sim. delivery) | 40.1 / 44.6 |
| Encoder chunk compute (mean per take) | 22.7 / 28.3 |
| Preview cadence | 1130 / 1145 |
| Preview lag behind audio | 80.7 / 144 |
| RSS idle Warm (MiB, mean) | 1119 |
| RSS during takes (MiB, max) | 1180 |
| RSS baseline, no session (MiB) | 9.7 |
| VRAM idle Warm (MiB, max) | 2542 |
| VRAM during takes (MiB, max) | 2562 |
| CPU idle Warm (% of a core) | 0.0 |
| CPU during takes (% of a core) | 3.3 |
| GPU power during takes (W, device) | 45.9 |
| GPU power idle Warm (W, device) | 14.3 |
| GPU power baseline, no session (W, device) | 11.7 |
| GPU P-state idle Warm, per pass (device) | P8 P8 |
| Card back in P8 into idle Warm, per pass (s) | 17.5 16.4 |
| RSS idle Warm anon / file (MiB, max) | 703 / 347 |
| WER hello / LS-0 / LS-1 | 0.0 / 0.1 / 0.0 |
| Same delivered text every pass (see note) | true |
| Clean exits | 2/2 |

## Release by item (key-up → transcript p50 ms)

| Item | s | cuda-fp32 |
|---|---|---|
| fillers | 2.6 | 40.5 |
| hello | 1.0 | 40.8 |
| vocab-control | 2.4 | 41.5 |
| vocabulary | 3.0 | 39.6 |
| librispeech-0 | 6.6 | 39.5 |
| librispeech-1 | 16.7 | 39.7 |
| long-69s | 69.4 | 39.5 |

## Checks

- PASS cuda-fp32: every pass completed (2/2)
- PASS cuda-fp32: the engine thread ended and the process exited 0 (2/2)
- PASS cuda-fp32: every take delivered (Inserted, ExactText, clipboard Restored) (14 takes)
- PASS cuda-fp32: no fenced replay (0 fallbacks)
- PASS cuda-fp32: release does not grow with take length (long-69s vs librispeech-1 p50, ≤ 2× + 20 ms) (39.523 vs 39.703 ms)

I0 here waits for the next 10 ms capture block plus the 03 fence (quiet shortcut or 120–200 ms tail); key edges are harness commands, so no row is a 10 §1 budget. Preview lag includes the engine thread's 160 ms preview throttle. Each take's audio carries its own pre-roll room noise and press-to-block phase, so passes don't feed identical samples and a word can differ between passes; engine determinism on identical input is `parliq-ort`'s `session_pushes_match_batch` test. VRAM is the child's per-process figure; GPU power and utilisation are device-wide (the desktop shares the card).
