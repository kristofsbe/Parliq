### `xtask perf dictation-during-bench` · 34037da · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 20 | 25.2 | 25.5 | 25.5 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 75.6 | 77.9 | 77.9 |
| key_up_to_transcript_ms | takes | 20 | 100.2 | 101.7 | 102.5 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 3.4 | 6.1 | 7.8 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 109.5 | 112.4 | 115.8 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| block0_quiet | 90.5 | 1.208 | 25.722 | 94.4 | 0.1 | 94.4 | 667.6 |
| block1_bench | 90.5 | 1.144 | 23.605 | 95.8 | 0.1 | 95.7 | 667.6 |
| block2_quiet | 90.5 | 1.027 | 25.913 | 95.9 | 0.1 | 95.8 | 667.7 |
| block3_bench | 90.8 | 0.934 | 20.757 | 96.0 | 0.1 | 96.0 | 667.8 |
| whole_run | 406.6 | 0.994 | 22.827 | 96.0 | 0.1 | 95.9 | 667.8 |

Load average (1/5/15 min): start [3.44,3.94,4.18], end [7.76,5.82,4.72].

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target, ✓ bench_ran_during_takes, ✓ pause_or_hard_stop_succeeds, ✓ release_latency_p50_within_10pct, ✓ release_latency_p95_within_15pct

## dictation-during-bench

| cohort | n | I0–I3 p50 | p95 | key-up → transcript p50 | p95 | I1 p50 |
|---|---|---|---|---|---|---|
| quiet | 10 | 109.5 | 115.8 | 100.2 | 102.5 | 75.3 |
| bench | 10 | 108.2 | 111.0 | 98.0 | 101.7 | 76.1 |

Bench vs quiet: I0–I3 p50 -1.2%, p95 -4.1% (budget +10% / +15%); key-up → transcript p50 -2.2%, p95 -0.8%.

Pauses: 10 bench-cohort presses → 0 cooperative, 10 hard stops, 0 with no worker attached, 0 found the worker gone. Press → settled p50 71.2 ms, p95 75.5 ms; press → guard wake p50 0.3 ms. 30 bench units ran, 0 bench failures.
