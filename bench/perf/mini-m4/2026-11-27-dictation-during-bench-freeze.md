### `xtask perf dictation-during-bench` · 32d8152 · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 40 | 24.6 | 25.5 | 25.6 |
| fence_ready_to_transcript_ms_I1 | takes | 40 | 74.7 | 80.2 | 80.9 |
| key_up_to_transcript_ms | takes | 40 | 97.6 | 103.8 | 104.7 |
| transcript_to_paste_dispatched_ms_I2 | takes | 40 | 3.3 | 4.7 | 7.0 |
| key_up_to_text_observed_ms_I0_I3 | takes | 40 | 106.5 | 113.7 | 114.6 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| block0_quiet | 96.0 | 1.641 | 30.281 | 666.9 | 572.0 | 94.9 | 668.3 |
| block1_bench | 96.0 | 1.556 | 30.283 | 668.8 | 572.0 | 96.8 | 669.0 |
| block2_quiet | 95.8 | 1.423 | 29.76 | 668.8 | 572.0 | 96.8 | 669.1 |
| block3_bench | 95.5 | 1.131 | 23.872 | 669.1 | 572.0 | 97.1 | 669.4 |
| whole_run | 423.6 | 1.337 | 27.889 | 97.6 | 0.1 | 97.6 | 669.4 |

Load average (1/5/15 min): start [18.18,20.9,14.81], end [24.45,13.59,12.41].

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target, ✓ bench_ran_during_takes, ✓ pause_freeze_or_hard_stop_succeeds, ✓ no_bench_work_lost_to_hard_stops, ✓ release_latency_p50_within_10pct, ✓ release_latency_p95_within_15pct

## dictation-during-bench

| cohort | n | I0–I3 p50 | p95 | key-up → transcript p50 | p95 | I1 p50 |
|---|---|---|---|---|---|---|
| quiet | 20 | 109.9 | 113.9 | 100.0 | 104.4 | 76.3 |
| bench | 20 | 91.3 | 113.3 | 84.9 | 103.0 | 63.8 |

Bench vs quiet: I0–I3 p50 -16.9%, p95 -0.5% (budget +10% / +15%); key-up → transcript p50 -15.1%, p95 -1.3%.

Pauses: 20 bench-cohort presses → 0 cooperative, 10 frozen (10 thawed, frozen p50 6569.6 ms, max 6647.9 ms), 0 hard stops, 10 with no worker attached, 0 found the worker gone; 0 presses lost in-flight bench work. Press → settled p50 44.3 ms, p95 46.0 ms; press → guard wake p50 0.4 ms. 18 bench units ran, 0 bench failures.
