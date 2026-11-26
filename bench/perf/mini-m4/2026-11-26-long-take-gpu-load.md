### `xtask perf long-take` · f68e538-dirty · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 9 | 22.7 | 25.7 | 25.7 |
| fence_ready_to_transcript_ms_I1 | takes | 9 | 29.6 | 68.3 | 68.3 |
| key_up_to_transcript_ms | takes | 9 | 52.8 | 90.4 | 90.4 |
| transcript_to_paste_dispatched_ms_I2 | takes | 9 | 2.9 | 5.4 | 5.4 |
| key_up_to_text_observed_ms_I0_I3 | takes | 9 | 60.8 | 116.3 | 116.3 |

| Take length | n | audio s | key-up → transcript p50 / p95 / max ms | I1 p50 / p95 ms | key-up → text observed p50 / p95 ms |
|---|---|---|---|---|---|
| 120s | 3 | 116.7 | 50.7 / 54.4 / 54.4 | 28.7 / 28.8 | 60.8 / 61.7 |
| 30s | 3 | 29.6 | 52.8 / 53.0 / 53.0 | 30.1 / 30.3 | 59.8 / 64.2 |
| 5s | 3 | 5.5 | 53.2 / 90.4 / 90.4 | 29.6 / 68.3 | 60.8 / 116.3 |

Load average: start { 5.08 3.21 3.30 }, end { 1.47 1.73 2.42 }

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| takes_phase | 482.8 | 4.131 | 103.792 | 669.5 | 572.0 | 97.5 | 695.7 |
| whole_run | 514.3 | 3.943 | 97.847 | 669.5 | 572.0 | 97.5 | 695.7 |

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ text_observed_in_target, ✓ release_time_flat
