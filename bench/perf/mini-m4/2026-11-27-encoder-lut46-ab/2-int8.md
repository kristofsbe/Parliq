### `xtask perf m1` · 82fe711-dirty · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 16.8 | 17.7 | 19.0 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 1.6 | 1.9 | 2.4 |
| press_to_hud_first_frame_ms | warm | 20 | 1.7 | 1.7 | 1.8 |
| press_to_ready_cue_ms | cold | 20 | 44.6 | 45.8 | 57.5 |
| press_to_ready_cue_ms | warm | 20 | 2.0 | 2.1 | 2.2 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 23.3 | 25.3 | 25.3 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 45.1 | 47.9 | 49.7 |
| key_up_to_transcript_ms | takes | 20 | 69.0 | 71.5 | 71.5 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 1.4 | 3.5 | 4.7 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 70.4 | 73.0 | 73.1 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 75.6 | 77.3 | 80.7 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.0 | 0.0 |
| pickup | 20 | 0.0 | 0.0 | 0.0 |
| mel | 20 | 0.8 | 1.0 | 1.2 |
| ane_terminal | 20 | 38.3 | 40.6 | 41.8 |
| decode | 20 | 5.7 | 6.4 | 6.5 |
| reply | 20 | 0.1 | 0.1 | 0.1 |
| ane_chunk_in_hold | 20 | 33.1 | 34.5 | 34.5 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.033 | 4.249 | 21.4 | 0.0 | 21.4 | 69.7 |
| takes_phase | 49.7 | 6.799 | 71.395 | 668.6 | 572.0 | 96.6 | 668.6 |
| warm_mic_window_after_takes | 20.0 | 0.195 | 18.645 | 96.9 | 0.1 | 96.8 | 668.7 |
| whole_run | 150.1 | 4.297 | 34.378 | 96.9 | 0.1 | 96.8 | 668.7 |

Load average (1/5/15 min): start [1.97,6.45,7.64], end [1.35,4.4,6.6].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
