### `xtask perf residency` · 5c12acf-dirty · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| key_up_to_fence_ready_ms_I0 | takes | 11 | 23.8 | 25.5 | 25.5 |
| fence_ready_to_transcript_ms_I1 | takes | 11 | 47.0 | 48.9 | 48.9 |
| key_up_to_transcript_ms | takes | 11 | 69.6 | 73.3 | 73.3 |
| transcript_to_paste_dispatched_ms_I2 | takes | 11 | 2.7 | 6.8 | 6.8 |
| key_up_to_text_observed_ms_I0_I3 | takes | 11 | 77.4 | 96.5 | 96.5 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| parked_at_launch | 20.0 | 0.033 | 4.149 | 19.1 | 0.0 | 19.1 | 67.6 |
| active_takes | 12.5 | 6.559 | 67.305 | 669.4 | 572.0 | 97.4 | 669.6 |
| warm_idle | 20.0 | 0.202 | 19.395 | 97.6 | 0.1 | 97.6 | 669.6 |
| parked_after_unload | 20.0 | 0.201 | 19.345 | 61.7 | 0.0 | 61.7 | 669.6 |
| parked_mic_closed | 20.0 | 0.032 | 4.499 | 62.2 | 0.0 | 62.2 | 670.2 |
| whole_run | 285.6 | 1.061 | 20.108 | 62.2 | 0.0 | 62.2 | 670.2 |

#### Residency

Dwell 45000 ms, observed Warm → Parked 45001.0 ms. Launch reload (first take from Parked) 252.2 ms. Reclaim 2 s after unload: 0.456 of the Warm-idle model footprint, 0.934 of the right-after-takes one; 0.464 of the Warm-idle one once the warm mic window closed.

| Metric | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| reload_loading_to_ready_ms | 6 | 189.2 | 195.4 | 195.4 |
| reload_press_to_engine_ready_ms | 6 | 189.3 | 195.4 | 195.4 |
| reload_key_up_to_transcript_ms | 6 | 56.7 | 73.3 | 73.3 |
| warm_key_up_to_transcript_ms | 4 | 69.9 | 71.0 | 71.0 |

| Snapshot | agent phys MiB | ANE share MiB | own MiB | aned RSS MiB | vm wired MiB | vm compressor MiB | load avg |
|---|---|---|---|---|---|---|---|
| parked_at_launch | 19.1 | 0.0 | 19.1 | 14.0 | 1767.6 | 1699.6 | [8.05,7.06,4.99] |
| right_after_takes | 669.4 | 572.0 | 97.4 | 14.1 | 2435.3 | 1699.5 | [8.11,7.15,5.06] |
| warm_idle | 97.6 | 0.1 | 97.6 | 14.2 | 1821.0 | 1699.0 | [5.31,6.56,4.91] |
| parked_at_unload | 97.6 | 0.0 | 97.6 | 14.2 | 1819.3 | 1699.0 | [4.72,6.37,4.87] |
| parked_unload_plus_2s | 61.7 | 0.0 | 61.7 | 14.2 | 1819.0 | 1699.0 | [4.72,6.37,4.87] |
| parked_after_unload | 61.7 | 0.0 | 61.7 | 14.2 | 1819.1 | 1698.8 | [3.67,6.02,4.78] |
| after_cycles | 670.2 | 572.0 | 98.2 | 13.1 | 2435.9 | 1697.2 | [3.23,5.69,4.71] |
| parked_after_cycles | 62.8 | 0.0 | 62.8 | 13.1 | 1843.1 | 1697.2 | [3.05,5.62,4.69] |
| parked_mic_closed | 62.2 | 0.0 | 62.2 | 13.1 | 1817.5 | 1694.1 | [1.69,4.13,4.22] |
| after_quit | – | – | – | 13.1 | 1682.3 | 1694.0 | [1.64,4.08,4.2] |

Load average (1/5/15 min): start [12.08,7.6,5.1], end [1.64,4.08,4.2].

Checks: ✓ first_take_from_parked, ✓ dwell_parks_on_time, ✓ cycles_start_parked, ✓ reload_hidden_in_take, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ text_observed_in_target
