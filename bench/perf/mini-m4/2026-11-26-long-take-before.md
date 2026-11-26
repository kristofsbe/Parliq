### `xtask perf long-take` · a7e3c12 · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 15 | 24.8 | 25.5 | 25.5 |
| fence_ready_to_transcript_ms_I1 | takes | 15 | 39.8 | 44.0 | 44.0 |
| key_up_to_transcript_ms | takes | 15 | 65.1 | 69.5 | 69.5 |
| transcript_to_paste_dispatched_ms_I2 | takes | 15 | 3.5 | 5.6 | 5.6 |
| key_up_to_text_observed_ms_I0_I3 | takes | 15 | 74.7 | 92.8 | 92.8 |

| Take length | n | audio s | key-up → transcript p50 / p95 / max ms | I1 p50 / p95 ms | key-up → text observed p50 / p95 ms |
|---|---|---|---|---|---|
| 120s | 5 | 116.8 | 61.9 / 65.5 / 65.5 | 39.3 / 40.1 | 71.4 / 76.4 |
| 30s | 5 | 29.6 | 66.8 / 69.5 / 69.5 | 42.0 / 44.0 | 76.8 / 80.8 |
| 5s | 5 | 5.6 | 62.3 / 65.2 / 65.2 | 39.8 / 40.8 | 71.5 / 92.8 |

Load average: start { 8.29 4.81 5.67 }, end { 1.19 1.67 3.11 }

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| takes_phase | 800.4 | 5.22 | 92.938 | 662.3 | 572.0 | 90.3 | 697.0 |
| whole_run | 811.7 | 5.15 | 91.781 | 662.3 | 572.0 | 90.3 | 697.0 |

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ text_observed_in_target, ✓ release_time_flat
