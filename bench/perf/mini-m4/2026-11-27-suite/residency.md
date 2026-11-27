### `xtask perf residency` · add323d · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 11 | 22.8 | 25.5 | 25.5 |
| fence_ready_to_transcript_ms_I1 | takes | 11 | 74.9 | 79.0 | 79.0 |
| key_up_to_transcript_ms | takes | 11 | 98.5 | 104.4 | 104.4 |
| transcript_to_paste_dispatched_ms_I2 | takes | 11 | 3.5 | 5.6 | 5.6 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 11 | 101.4 | 107.8 | 107.8 |
| key_up_to_text_observed_ms_I0_I3 | takes | 11 | 105.8 | 113.3 | 113.3 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| parked_at_launch | 20.0 | 0.033 | 3.899 | 20.3 | 0.0 | 20.3 | 68.1 |
| active_takes | 12.6 | 6.047 | 65.736 | 666.6 | 572.0 | 94.6 | 666.8 |
| warm_idle | 20.0 | 0.202 | 18.745 | 94.8 | 0.1 | 94.8 | 666.8 |
| parked_after_unload | 20.0 | 0.198 | 19.095 | 58.8 | 0.0 | 58.8 | 666.8 |
| parked_mic_closed | 20.0 | 0.031 | 4.699 | 59.5 | 0.0 | 59.5 | 667.6 |
| whole_run | 286.1 | 0.932 | 20.723 | 59.5 | 0.0 | 59.5 | 667.6 |

#### Residency

Dwell 45000 ms, observed Warm → Parked 45001.0 ms. Launch reload (first take from Parked) 168.4 ms. Reclaim 2 s after unload: 0.481 of the Warm-idle model footprint, 0.94 of the right-after-takes one; 0.462 of the Warm-idle one once the warm mic window closed.

| Metric | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| reload_loading_to_ready_ms | 6 | 142.8 | 164.5 | 164.5 |
| reload_press_to_engine_ready_ms | 6 | 142.9 | 164.6 | 164.6 |
| reload_key_up_to_transcript_ms | 6 | 98.5 | 104.4 | 104.4 |
| warm_key_up_to_transcript_ms | 4 | 95.9 | 100.4 | 100.4 |

| Snapshot | agent phys MiB | ANE share MiB | own MiB | aned RSS MiB | vm wired MiB | vm compressor MiB | load avg |
|---|---|---|---|---|---|---|---|
| parked_at_launch | 20.3 | 0.0 | 20.3 | 17.0 | 1768.5 | 1738.8 | [1.92,5.42,7.86] |
| right_after_takes | 666.6 | 572.0 | 94.6 | 17.1 | 2441.2 | 1738.7 | [2.0,5.33,7.8] |
| warm_idle | 94.8 | 0.1 | 94.8 | 17.1 | 1826.9 | 1738.6 | [1.62,4.86,7.53] |
| parked_at_unload | 94.8 | 0.0 | 94.8 | 17.2 | 1825.5 | 1738.5 | [1.52,4.73,7.45] |
| parked_unload_plus_2s | 58.8 | 0.0 | 58.8 | 17.2 | 1825.5 | 1738.5 | [1.48,4.67,7.41] |
| parked_after_unload | 58.8 | 0.0 | 58.8 | 17.1 | 1825.6 | 1738.5 | [1.44,4.51,7.31] |
| after_cycles | 667.6 | 572.0 | 95.6 | 18.0 | 2439.0 | 1738.5 | [1.21,4.12,7.05] |
| parked_after_cycles | 60.2 | 0.0 | 60.2 | 17.9 | 1844.9 | 1738.5 | [1.21,4.12,7.05] |
| parked_mic_closed | 59.5 | 0.0 | 59.5 | 17.9 | 1823.7 | 1737.4 | [1.21,3.01,6.15] |
| after_quit | – | – | – | 17.9 | 1822.5 | 1737.4 | [1.2,2.98,6.12] |

Load average (1/5/15 min): start [2.3,5.86,8.1], end [1.2,2.98,6.12].

Checks: ✓ first_take_from_parked, ✓ dwell_parks_on_time, ✓ cycles_start_parked, ✓ reload_hidden_in_take, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
