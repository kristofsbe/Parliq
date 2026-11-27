### `xtask perf dictation-during-bench` · b82118d · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 40 | 25.4 | 25.6 | 25.6 |
| fence_ready_to_transcript_ms_I1 | takes | 40 | 78.4 | 81.3 | 83.1 |
| key_up_to_transcript_ms | takes | 40 | 102.1 | 106.7 | 108.6 |
| transcript_to_paste_dispatched_ms_I2 | takes | 40 | 3.5 | 4.8 | 9.1 |
| key_up_to_text_observed_ms_I0_I3 | takes | 40 | 111.8 | 116.3 | 119.4 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| block0_quiet | 96.0 | 1.687 | 29.867 | 665.9 | 572.0 | 93.9 | 666.0 |
| block1_bench | 96.1 | 1.613 | 31.31 | 667.1 | 572.0 | 95.1 | 667.4 |
| block2_quiet | 96.0 | 1.535 | 31.773 | 667.3 | 572.0 | 95.3 | 667.6 |
| block3_bench | 95.9 | 1.564 | 31.823 | 667.5 | 572.0 | 95.5 | 667.7 |
| whole_run | 426.2 | 1.473 | 29.435 | 96.0 | 0.1 | 96.0 | 667.7 |

Load average (1/5/15 min): start [7.94,7.27,5.41], end [1.54,2.97,3.94].

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target, ✓ bench_ran_during_takes, ✓ pause_or_hard_stop_succeeds, ✓ release_latency_p50_within_10pct, ✓ release_latency_p95_within_15pct

## dictation-during-bench

| cohort | n | I0–I3 p50 | p95 | key-up → transcript p50 | p95 | I1 p50 |
|---|---|---|---|---|---|---|
| quiet | 20 | 111.7 | 116.3 | 101.7 | 107.0 | 77.6 |
| bench | 20 | 111.8 | 115.9 | 102.1 | 105.9 | 78.9 |

Bench vs quiet: I0–I3 p50 +0.0%, p95 -0.4% (budget +10% / +15%); key-up → transcript p50 +0.4%, p95 -1.0%.

Pauses: 20 bench-cohort presses → 0 cooperative, 20 hard stops, 0 with no worker attached, 0 found the worker gone. Press → settled p50 73.8 ms, p95 75.8 ms; press → guard wake p50 0.7 ms. 6 bench units ran, 0 bench failures.
