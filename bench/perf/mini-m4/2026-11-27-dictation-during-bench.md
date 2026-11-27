### `xtask perf dictation-during-bench` · 087a2b7 · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 40 | 25.3 | 25.6 | 25.6 |
| fence_ready_to_transcript_ms_I1 | takes | 40 | 77.1 | 80.2 | 81.6 |
| key_up_to_transcript_ms | takes | 40 | 101.6 | 105.5 | 107.2 |
| transcript_to_paste_dispatched_ms_I2 | takes | 40 | 4.2 | 4.7 | 9.4 |
| key_up_to_text_observed_ms_I0_I3 | takes | 40 | 110.9 | 116.0 | 117.3 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| block0_quiet | 96.0 | 1.647 | 30.562 | 665.9 | 572.0 | 93.9 | 666.2 |
| block1_bench | 96.0 | 1.547 | 30.625 | 667.2 | 572.0 | 95.2 | 667.5 |
| block2_quiet | 96.0 | 1.485 | 31.491 | 667.3 | 572.0 | 95.3 | 667.7 |
| block3_bench | 95.8 | 1.444 | 30.543 | 667.5 | 572.0 | 95.5 | 667.7 |
| whole_run | 426.1 | 1.412 | 29.121 | 96.0 | 0.1 | 96.0 | 667.7 |

Load average (1/5/15 min): start [7.4,3.39,2.29], end [2.12,2.29,2.12].

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target, ✓ bench_ran_during_takes, ✓ pause_or_hard_stop_succeeds, ✓ release_latency_p50_within_10pct, ✓ release_latency_p95_within_15pct

## dictation-during-bench

| cohort | n | I0–I3 p50 | p95 | key-up → transcript p50 | p95 | I1 p50 |
|---|---|---|---|---|---|---|
| quiet | 20 | 111.7 | 116.1 | 101.7 | 105.5 | 77.2 |
| bench | 20 | 109.7 | 113.8 | 100.5 | 104.4 | 77.1 |

Bench vs quiet: I0–I3 p50 -1.8%, p95 -2.0% (budget +10% / +15%); key-up → transcript p50 -1.2%, p95 -1.1%.

Pauses: 20 bench-cohort presses → 0 cooperative, 20 hard stops, 0 with no worker attached, 0 found the worker gone. Press → settled p50 74.5 ms, p95 76.3 ms; press → guard wake p50 0.4 ms. 6 bench units ran, 0 bench failures.
