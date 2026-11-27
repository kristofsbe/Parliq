### `xtask perf long-take` · ff801f7-dirty · 27.2.1

physical keys and voice: mbp-m1 (Apple M1 Pro)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 9 | 27.3 | 147.6 | 147.6 |
| fence_ready_to_transcript_ms_I1 | takes | 9 | 38.0 | 92.2 | 92.2 |
| key_up_to_transcript_ms | takes | 9 | 88.2 | 183.1 | 183.1 |
| transcript_to_paste_dispatched_ms_I2 | takes | 9 | 2.4 | 4.5 | 4.5 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 9 | 90.5 | 185.1 | 185.1 |
| key_up_to_text_observed_ms_I0_I3 | takes | 9 | 98.7 | 189.8 | 189.8 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 9 | 0.0 | 0.0 | 0.0 |
| pickup | 9 | 0.0 | 29.5 | 29.5 |
| mel | 9 | 0.4 | 1.0 | 1.0 |
| ane_terminal | 9 | 33.2 | 84.3 | 84.3 |
| decode | 9 | 4.0 | 7.7 | 7.7 |
| reply | 9 | 0.1 | 0.1 | 0.1 |
| ane_chunk_in_hold | 9 | 105.2 | 114.4 | 114.4 |

| Take length | n | audio s | key-up → transcript p50 / p95 / max ms | I1 p50 / p95 ms | key-up → text observed p50 / p95 ms |
|---|---|---|---|---|---|
| 120s | 3 | 112.0 | 88.2 / 125.0 / 125.0 | 58.1 / 92.2 | 98.7 / 134.6 |
| 30s | 3 | 28.2 | 65.2 / 183.1 / 183.1 | 37.9 / 38.0 | 77.8 / 189.8 |
| 5s | 3 | 5.3 | 111.6 / 117.0 / 117.0 | 87.0 / 87.8 | 119.6 / 140.0 |

Load average: start { 2.34 8.47 11.00 }, end { 1.58 2.19 5.52 }

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| takes_phase | 740.8 | 5.087 | 47.799 | 664.8 | 572.0 | 92.8 | 664.8 |
| whole_run | 752.3 | 5.014 | 47.24 | 664.8 | 572.0 | 92.8 | 664.8 |

Load average (1/5/15 min): start [2.34,8.47,11.0], end [1.58,2.19,5.52].

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target, ✓ release_time_flat
