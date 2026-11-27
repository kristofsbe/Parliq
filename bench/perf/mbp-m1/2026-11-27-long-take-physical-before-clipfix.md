### `xtask perf long-take` · 4d169a9 · 27.2.1

physical keys and voice: mbp-m1 (Apple M1 Pro)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 9 | 25.3 | 25.4 | 25.4 |
| fence_ready_to_transcript_ms_I1 | takes | 9 | 25.0 | 79.8 | 79.8 |
| key_up_to_transcript_ms | takes | 9 | 48.7 | 105.1 | 105.1 |
| transcript_to_paste_dispatched_ms_I2 | takes | 4 | 2.1 | 4.6 | 4.6 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 4 | 51.2 | 84.2 | 84.2 |
| key_up_to_text_observed_ms_I0_I3 | takes | 5 | 64.7 | 251864.4 | 251864.4 |

| Take length | n | audio s | key-up → transcript p50 / p95 / max ms | I1 p50 / p95 ms | key-up → text observed p50 / p95 ms |
|---|---|---|---|---|---|
| 120s | 3 | 116.9 | 48.7 / 105.1 / 105.1 | 23.3 / 79.8 | – / – |
| 30s | 3 | 28.0 | 46.6 / 48.4 / 48.4 | 23.1 / 25.0 | 58.1 / 64.7 |
| 5s | 3 | 5.1 | 75.0 / 82.5 / 82.5 | 50.9 / 57.0 | 90.0 / 251864.4 |

Load average: start { 5.28 4.34 3.64 }, end { 2.62 2.83 3.06 }

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| takes_phase | 755.7 | 127.462 | 46.721 | 693.7 | 572.0 | 121.7 | 694.0 |
| whole_run | 766.9 | 125.61 | 46.181 | 693.8 | 572.0 | 121.8 | 694.0 |

Load average (1/5/15 min): start [5.28,4.34,3.64], end [2.62,2.83,3.06].

Checks: ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✗ text_observed_in_target, ✓ release_time_flat
