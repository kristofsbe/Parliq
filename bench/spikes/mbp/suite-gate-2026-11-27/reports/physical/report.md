### `xtask perf physical` · 4adfa31 · <home>/Library/Application Support/Parliq Dev/timings.jsonl

budget run: 24 physical takes on the M1 Pro (of 69 lines)

| Metric | Cohort | n | p50 ms | p95 ms | budget p50 / p95 | pass |
|---|---|---|---|---|---|---|
| key_up_to_text_observed | warm takes ≤ 120 s | 12 | 80.7 | 191.8 | 150.0 / 300.0 | ✓ |
| key_up_to_paste_posted_quiet | warm quiet release | 12 | 65.3 | 185.1 | 65.0 / 110.0 | ✗ |
| press_to_ready_cue_warm | warm mic | 17 | 8.4 | 13.3 | – / 24.0 | ✓ |
| press_to_ready_cue_cold | cold mic, all inputs | 7 | 79.7 | 84.8 | 90.0 / 150.0 | ✓ |
| key_up_to_fence_ready | all takes | 24 | 25.3 | 33.6 | – / – | not judged |
| key_up_to_transcript | all takes | 24 | 75.0 | 183.1 | – / – | not judged |

Lines 69 (physical on the M1 Pro 24, physical 24, harness 45); outcomes {"draft":5,"empty":0,"failed":0,"inserted":64,"unconfirmed":0}; verified text 64; partial coverage 10; onset flagged 0.
