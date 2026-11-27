### `xtask perf m1` · 6d35bed · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 16.7 | 17.8 | 18.6 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 1.6 | 2.0 | 2.2 |
| press_to_hud_first_frame_ms | warm | 20 | 1.7 | 1.7 | 1.8 |
| press_to_ready_cue_ms | cold | 20 | 44.1 | 46.1 | 59.0 |
| press_to_ready_cue_ms | warm | 20 | 2.0 | 2.1 | 2.3 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 23.2 | 25.5 | 25.5 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 46.2 | 49.2 | 49.8 |
| key_up_to_transcript_ms | takes | 20 | 70.5 | 72.2 | 72.3 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 1.5 | 3.6 | 5.1 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 72.0 | 73.8 | 77.1 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 76.0 | 82.0 | 82.3 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.0 | 0.0 |
| pickup | 20 | 0.0 | 0.0 | 0.0 |
| mel | 20 | 0.8 | 1.0 | 1.2 |
| ane_terminal | 20 | 38.9 | 41.8 | 41.9 |
| decode | 20 | 6.0 | 6.6 | 6.7 |
| reply | 20 | 0.1 | 0.1 | 0.1 |
| ane_chunk_in_hold | 20 | 32.9 | 34.3 | 34.3 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.032 | 3.999 | 21.2 | 0.0 | 21.2 | 68.8 |
| takes_phase | 49.7 | 6.883 | 68.645 | 668.7 | 572.0 | 96.7 | 668.8 |
| warm_mic_window_after_takes | 20.0 | 0.199 | 18.846 | 97.0 | 0.1 | 96.9 | 668.8 |
| whole_run | 150.3 | 4.345 | 33.023 | 97.0 | 0.1 | 96.9 | 668.8 |

Load average (1/5/15 min): start [1.37,3.64,5.04], end [1.29,2.66,4.4].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
