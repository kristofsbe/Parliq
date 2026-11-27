# perf ort-stream · desk-1 · e82f17e

AMD Ryzen 5 7600X 6-Core Processor · NVIDIA GeForce RTX 3060, 615.78.08, 12288 MiB · Linux 7.2.15-4-omarchy

Functional (desk-1, harness edges, in-memory delivery); `budget_eligible: false`. Passes: 3.

| Row (p50 / p95 ms unless noted) | cpu-fp32 | cpu-int8 | cuda-fp32 | cuda-fp32-step | cuda-int8 |
|---|---|---|---|---|---|
| Runtime | ORT 1.31.0 (402979a), CPU EP | ORT 1.31.0 (402979a), CPU EP | ORT 1.31.0 (402979a), CUDA EP | ORT 1.31.0 (402979a), CUDA EP | ORT 1.31.0 (402979a), CUDA EP |
| Model | nemotron-en-ort-1120ms-fp32 | nemotron-en-ort-1120ms-int8 | nemotron-en-ort-1120ms-fp32 | nemotron-en-ort-1120ms-fp32 | nemotron-en-ort-1120ms-int8 |
| Load (session create) | 2046 / 2076 | 1604 / 1692 | 1375 / 1391 | 1363 / 1381 | 1988 / 3877 |
| Prewarm (first run) | 108 / 130 | 77.4 / 77.9 | 217 / 218 | 226 / 227 | 121 / 223 |
| First take key-up → transcript | 127 / 149 | 93.3 / 94.3 | 40.7 / 40.8 | 39.8 / 39.8 | 81.8 / 97.9 |
| Key-up → transcript (all takes) | 130 / 187 | 89.1 / 97.2 | 39.9 / 42.1 | 39.8 / 40.3 | 83.5 / 140 |
| Key-up → transcript (warm takes) | 130 / 188 | 86.4 / 98.4 | 39.9 / 42.3 | 39.5 / 40.6 | 83.5 / 229 |
|   key-up → fence (I0) | 20.2 / 20.4 | 20.1 / 20.3 | 20.1 / 20.3 | 20.1 / 20.4 | 20.1 / 20.3 |
|   fence → transcript (I1) | 109 / 166 | 68.9 / 77.0 | 19.8 / 21.8 | 19.4 / 20.2 | 63.1 / 120 |
| Cleanup | 0.1 / 0.4 | 0.1 / 0.4 | 0.1 / 0.4 | 0.1 / 0.4 | 0.1 / 0.4 |
| Key-up → text ready (I0+I1+clean+sim. delivery) | 130 / 187 | 89.1 / 97.3 | 40.3 / 42.2 | 39.9 / 40.3 | 83.8 / 140 |
| Encoder chunk compute (mean per take) | 111 / 122 | 64.9 / 66.8 | 22.7 / 26.4 | 21.1 / 22.5 | 62.7 / 99.1 |
| Preview cadence | 1129 / 1143 | 1129 / 1145 | 1129 / 1146 | 1128 / 1146 | 1128 / 1145 |
| Preview lag behind audio | 141 / 161 | 101 / 161 | 80.7 / 161 | 80.5 / 161 | 101 / 161 |
| RSS idle Warm (MiB, mean) | 2477 | 1154 | 1117 | 1112 | 1809 |
| RSS during takes (MiB, max) | 2548 | 1222 | 1177 | 1174 | 1870 |
| RSS baseline, no session (MiB) | 9.6 | 9.6 | 10.8 | 9.9 | 10.0 |
| VRAM idle Warm (MiB, max) | – | – | 2542 | 2682 | 212 |
| VRAM during takes (MiB, max) | – | – | 2562 | 2724 | 228 |
| CPU idle Warm (% of a core) | 0.0 | 0.0 | 0.0 | 0.1 | 0.0 |
| CPU during takes (% of a core) | 66.1 | 33.9 | 3.1 | 3.0 | 34.1 |
| GPU power during takes (W, device) | 11.4 | 11.0 | 45.8 | 45.8 | 46.1 |
| GPU power idle Warm (W, device) | 11.5 | 10.7 | 40.4 | 43.4 | 41.5 |
| GPU power baseline, no session (W, device) | 18.1 | 11.2 | 10.7 | 14.4 | 11.3 |
| GPU P-state idle Warm, per pass (device) | P8 P8 P8 | P8 P8 P8 | P2 P2 P2 | P2 P2 P2 | P2 P2 P2 |
| RSS idle Warm anon / file (MiB, max) | 2163 / 314 | 1133 / 25.1 | 699 / 348 | 689 / 351 | 1462 / 272 |
| WER hello / LS-0 / LS-1 | 0.0 / 0.0 / 0.0 | 0.0 / 0.0 / 0.0 | 0.0 / 0.0 / 0.0 | 0.0 / 0.1 / 0.0 | 0.0 / 0.0 / 0.0 |
| Same delivered text every pass (see note) | false | false | false | false | false |
| Clean exits | 3/3 | 3/3 | 3/3 | 3/3 | 3/3 |

## Release by item (key-up → transcript p50 ms)

| Item | s | cpu-fp32 | cpu-int8 | cuda-fp32 | cuda-fp32-step | cuda-int8 |
|---|---|---|---|---|---|---|
| fillers | 2.6 | 127 | 93.3 | 40.7 | 39.8 | 81.8 |
| hello | 1.0 | 134 | 79.1 | 41.2 | 40.2 | 87.7 |
| vocab-control | 2.4 | 132 | 90.1 | 42.1 | 40.3 | 82.0 |
| vocabulary | 3.0 | 187 | 91.3 | 39.9 | 39.3 | 95.5 |
| librispeech-0 | 6.6 | 126 | 89.1 | 39.9 | 39.4 | 78.9 |
| librispeech-1 | 16.7 | 130 | 80.2 | 39.8 | 39.5 | 84.5 |
| long-69s | 69.4 | 123 | 76.4 | 39.8 | 39.5 | 80.8 |

## Checks

- PASS cpu-int8: every pass completed (3/3)
- PASS cpu-int8: the engine thread ended and the process exited 0 (3/3)
- PASS cpu-int8: every take delivered (Inserted, ExactText, clipboard Restored) (21 takes)
- PASS cpu-int8: no fenced replay (0 fallbacks)
- PASS cpu-int8: release does not grow with take length (long-69s vs librispeech-1 p50, ≤ 2× + 20 ms) (76.356 vs 80.196 ms)
- PASS cuda-fp32: every pass completed (3/3)
- PASS cuda-fp32: the engine thread ended and the process exited 0 (3/3)
- PASS cuda-fp32: every take delivered (Inserted, ExactText, clipboard Restored) (21 takes)
- PASS cuda-fp32: no fenced replay (0 fallbacks)
- PASS cuda-fp32: release does not grow with take length (long-69s vs librispeech-1 p50, ≤ 2× + 20 ms) (39.844 vs 39.769 ms)
- PASS cpu-fp32: every pass completed (3/3)
- PASS cpu-fp32: the engine thread ended and the process exited 0 (3/3)
- PASS cpu-fp32: every take delivered (Inserted, ExactText, clipboard Restored) (21 takes)
- PASS cpu-fp32: no fenced replay (0 fallbacks)
- PASS cpu-fp32: release does not grow with take length (long-69s vs librispeech-1 p50, ≤ 2× + 20 ms) (122.951 vs 129.604 ms)
- PASS cuda-int8: every pass completed (3/3)
- PASS cuda-int8: the engine thread ended and the process exited 0 (3/3)
- PASS cuda-int8: every take delivered (Inserted, ExactText, clipboard Restored) (21 takes)
- PASS cuda-int8: no fenced replay (0 fallbacks)
- PASS cuda-int8: release does not grow with take length (long-69s vs librispeech-1 p50, ≤ 2× + 20 ms) (80.752 vs 84.466 ms)
- PASS cuda-fp32-step: every pass completed (3/3)
- PASS cuda-fp32-step: the engine thread ended and the process exited 0 (3/3)
- PASS cuda-fp32-step: every take delivered (Inserted, ExactText, clipboard Restored) (21 takes)
- PASS cuda-fp32-step: no fenced replay (0 fallbacks)
- PASS cuda-fp32-step: release does not grow with take length (long-69s vs librispeech-1 p50, ≤ 2× + 20 ms) (39.509 vs 39.508 ms)

I0 here waits for the next 10 ms capture block plus the 03 fence (quiet shortcut or 120–200 ms tail); key edges are harness commands, so no row is a 10 §1 budget. Preview lag includes the engine thread's 160 ms preview throttle. Each take's audio carries its own pre-roll room noise and press-to-block phase, so passes don't feed identical samples and a word can differ between passes; engine determinism on identical input is `parliq-ort`'s `session_pushes_match_batch` test. VRAM is the child's per-process figure; GPU power and utilisation are device-wide (the desktop shares the card).
