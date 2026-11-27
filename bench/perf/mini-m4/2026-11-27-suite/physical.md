### `xtask perf physical` · add323d · /Users/kristof/Library/Application Support/Parliq Dev/timings.jsonl

functional/preliminary: no line has physical edges on the M1 Pro (chips ["Apple M4"]); nothing is judged

| Metric | Cohort | n | p50 ms | p95 ms | budget p50 / p95 | pass |
|---|---|---|---|---|---|---|
| key_up_to_text_observed | warm takes ≤ 120 s | 259 | 112.6 | 119.3 | 150.0 / 300.0 | not judged |
| key_up_to_paste_posted_quiet | warm quiet release | 269 | 103.9 | 109.8 | 65.0 / 110.0 | not judged |
| press_to_ready_cue_warm | warm mic | 273 | 2.3 | 2.6 | – / 24.0 | not judged |
| press_to_ready_cue_cold | cold mic, all inputs | 90 | 41.0 | 56.9 | 90.0 / 150.0 | not judged |
| key_up_to_fence_ready | all takes | 363 | 25.2 | 25.6 | – / – | not judged |
| key_up_to_transcript | all takes | 363 | 98.6 | 106.9 | – / – | not judged |

Lines 363 (physical on the M1 Pro 0, physical 0, harness 363); outcomes {"draft":6,"empty":0,"failed":0,"inserted":344,"unconfirmed":13}; verified text 344; partial coverage 90; onset flagged 5.
