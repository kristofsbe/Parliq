### `xtask perf dictation-during-bench` · add323d · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 40 | 25.3 | 25.6 | 25.7 |
| fence_ready_to_transcript_ms_I1 | takes | 40 | 76.8 | 80.3 | 81.7 |
| key_up_to_transcript_ms | takes | 40 | 101.3 | 105.1 | 107.2 |
| transcript_to_paste_dispatched_ms_I2 | takes | 40 | 3.5 | 4.7 | 5.7 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 40 | 105.0 | 109.1 | 111.9 |
| key_up_to_text_observed_ms_I0_I3 | takes | 40 | 109.9 | 116.1 | 117.2 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| block0_quiet | 96.0 | 1.649 | 30.607 | 666.7 | 572.0 | 94.7 | 667.0 |
| block1_bench | 96.0 | 1.561 | 30.779 | 668.5 | 572.0 | 96.5 | 668.8 |
| block2_quiet | 96.0 | 1.508 | 31.807 | 668.6 | 572.0 | 96.6 | 668.9 |
| block3_bench | 96.3 | 1.331 | 27.57 | 668.9 | 572.0 | 96.9 | 669.1 |
| whole_run | 446.6 | 1.346 | 27.808 | 97.4 | 0.1 | 97.4 | 669.1 |

Load average (1/5/15 min): start [1.2,2.98,6.12], end [23.77,8.54,6.74].

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target, ✓ bench_ran_during_takes, ✓ pause_or_hard_stop_succeeds, ✓ release_latency_p50_within_10pct, ✓ release_latency_p95_within_15pct

## dictation-during-bench

| cohort | n | I0–I3 p50 | p95 | key-up → transcript p50 | p95 | I1 p50 |
|---|---|---|---|---|---|---|
| quiet | 20 | 111.7 | 116.1 | 102.4 | 106.3 | 77.0 |
| bench | 20 | 109.4 | 113.2 | 99.1 | 103.4 | 76.1 |

Bench vs quiet: I0–I3 p50 -2.1%, p95 -2.4% (budget +10% / +15%); key-up → transcript p50 -3.3%, p95 -2.8%.

Pauses: 20 bench-cohort presses → 0 cooperative, 20 hard stops, 0 with no worker attached, 0 found the worker gone. Press → settled p50 74.1 ms, p95 76.6 ms; press → guard wake p50 0.3 ms. 6 bench units ran, 0 bench failures.
