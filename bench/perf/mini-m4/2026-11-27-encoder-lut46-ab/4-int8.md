### `xtask perf m1` · 82fe711-dirty · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 16.4 | 17.9 | 18.2 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 1.6 | 1.9 | 2.5 |
| press_to_hud_first_frame_ms | warm | 20 | 1.7 | 1.8 | 1.9 |
| press_to_ready_cue_ms | cold | 20 | 43.5 | 45.2 | 57.8 |
| press_to_ready_cue_ms | warm | 20 | 2.0 | 2.2 | 2.2 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 25.1 | 25.4 | 25.5 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 45.4 | 47.8 | 51.0 |
| key_up_to_transcript_ms | takes | 20 | 70.3 | 72.6 | 73.1 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 1.5 | 3.2 | 4.9 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 71.7 | 73.9 | 74.6 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 76.1 | 81.1 | 82.5 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.0 | 0.0 |
| pickup | 20 | 0.0 | 0.0 | 0.0 |
| mel | 20 | 0.8 | 0.9 | 1.2 |
| ane_terminal | 20 | 38.6 | 40.3 | 43.3 |
| decode | 20 | 6.1 | 6.3 | 6.4 |
| reply | 20 | 0.1 | 0.1 | 0.1 |
| ane_chunk_in_hold | 20 | 32.9 | 33.6 | 34.5 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.035 | 4.899 | 21.4 | 0.0 | 21.4 | 68.6 |
| takes_phase | 49.7 | 6.883 | 71.518 | 668.6 | 572.0 | 96.6 | 668.7 |
| warm_mic_window_after_takes | 20.0 | 0.203 | 18.445 | 96.9 | 0.1 | 96.8 | 668.7 |
| whole_run | 150.1 | 4.328 | 34.537 | 96.9 | 0.1 | 96.8 | 668.7 |

Load average (1/5/15 min): start [1.32,3.23,5.75], end [1.48,2.58,5.07].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
