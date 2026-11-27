### `xtask perf end-to-end-target` · add323d · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 20 | 23.9 | 25.5 | 25.5 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 38.6 | 67.1 | 68.7 |
| key_up_to_transcript_ms | takes | 20 | 61.9 | 90.4 | 94.1 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 2.2 | 3.1 | 6.2 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 64.0 | 93.6 | 97.2 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 67.6 | 97.5 | 100.8 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| takes_phase | 48.9 | 4.304 | 73.585 | 666.6 | 572.0 | 94.6 | 666.6 |
| whole_run | 82.9 | 2.566 | 45.93 | 666.6 | 572.0 | 94.6 | 666.6 |

Load average (1/5/15 min): start [23.77,8.54,6.74], end [8.4,7.42,6.49].

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
