### `xtask perf dictation-during-bench` · d1c16fe-dirty · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 40 | 24.0 | 25.5 | 25.6 |
| fence_ready_to_transcript_ms_I1 | takes | 40 | 76.9 | 81.1 | 81.6 |
| key_up_to_transcript_ms | takes | 40 | 100.4 | 104.2 | 107.1 |
| transcript_to_paste_dispatched_ms_I2 | takes | 39 | 3.4 | 8.3 | 8.7 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 39 | 103.8 | 109.0 | 110.6 |
| key_up_to_text_observed_ms_I0_I3 | takes | 40 | 109.2 | 116.1 | 11800.6 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| block0_quiet | 96.1 | 1.758 | 28.263 | 668.4 | 572.0 | 96.4 | 668.6 |
| block1_bench | 96.1 | 1.8 | 32.458 | 670.2 | 572.0 | 98.2 | 670.5 |
| block2_quiet | 98.1 | 1.625 | 32.94 | 674.0 | 572.0 | 102.0 | 776.0 |
| block3_bench | 95.9 | 1.77 | 34.036 | 674.2 | 572.0 | 102.2 | 776.0 |
| whole_run | 422.1 | 1.653 | 30.537 | 674.2 | 572.0 | 102.2 | 776.0 |

Load average (1/5/15 min): start [12.71,7.51,4.41], end [1.42,3.1,3.39].

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✗ text_observed_in_target, ✓ bench_ran_during_takes, ✓ pause_freeze_or_hard_stop_succeeds, ✓ no_bench_work_lost_to_hard_stops, ✓ release_latency_p50_within_10pct, ✓ release_latency_p95_within_15pct

## dictation-during-bench

Bench candidate `nemotron-en-v2-1120ms` (coreml-ane).

| cohort | n | I0–I3 p50 | p95 | key-up → transcript p50 | p95 | I1 p50 |
|---|---|---|---|---|---|---|
| quiet | 20 | 109.2 | 116.2 | 100.2 | 103.9 | 75.9 |
| bench | 20 | 108.1 | 113.8 | 100.7 | 104.2 | 77.1 |

Bench vs quiet: I0–I3 p50 -1.1%, p95 -2.1% (budget +10% / +15%); key-up → transcript p50 +0.5%, p95 +0.2%.

Pauses: 20 bench-cohort presses → 13 cooperative, 7 frozen (7 thawed, frozen p50 6572.7 ms, max 6610.2 ms), 0 hard stops, 0 with no worker attached, 0 found the worker gone; 0 presses lost in-flight bench work. Press → settled p50 40.5 ms, p95 45.8 ms; press → guard wake p50 0.3 ms. 176 bench units ran on 2 worker(s), 0 bench failures.
