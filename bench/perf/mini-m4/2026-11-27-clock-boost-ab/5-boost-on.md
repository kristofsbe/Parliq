### `xtask perf m1` · 6d35bed · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 9.7 | 14.2 | 14.5 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 0.8 | 1.3 | 1.3 |
| press_to_hud_first_frame_ms | warm | 20 | 1.7 | 1.8 | 1.8 |
| press_to_ready_cue_ms | cold | 20 | 35.9 | 42.0 | 42.5 |
| press_to_ready_cue_ms | warm | 20 | 2.0 | 2.1 | 2.2 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 23.8 | 25.3 | 26.7 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 30.5 | 46.6 | 60.2 |
| key_up_to_transcript_ms | takes | 20 | 54.6 | 67.9 | 85.4 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 1.2 | 1.5 | 3.2 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 56.0 | 69.3 | 86.6 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 59.8 | 73.5 | 89.1 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.0 | 0.0 |
| pickup | 20 | 0.0 | 0.0 | 0.0 |
| mel | 20 | 0.6 | 0.8 | 1.0 |
| ane_terminal | 20 | 25.9 | 27.5 | 39.6 |
| decode | 20 | 4.0 | 17.6 | 32.9 |
| reply | 20 | 0.0 | 0.1 | 0.1 |
| ane_chunk_in_hold | 20 | 16.5 | 21.5 | 32.5 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.034 | 4.299 | 21.2 | 0.0 | 21.2 | 69.4 |
| takes_phase | 50.3 | 5.224 | 49.358 | 668.4 | 572.0 | 96.4 | 668.5 |
| warm_mic_window_after_takes | 20.0 | 0.196 | 19.545 | 96.8 | 0.1 | 96.7 | 668.5 |
| whole_run | 150.8 | 3.564 | 26.179 | 96.8 | 0.1 | 96.7 | 668.5 |

Load average (1/5/15 min): start [1.71,2.31,3.96], end [5.43,4.87,4.81].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
