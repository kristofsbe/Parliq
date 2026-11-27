### `xtask perf m1` · 6d35bed · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 17.0 | 17.4 | 17.9 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 1.6 | 1.7 | 2.1 |
| press_to_hud_first_frame_ms | warm | 20 | 1.7 | 1.7 | 1.8 |
| press_to_ready_cue_ms | cold | 20 | 44.6 | 45.6 | 55.7 |
| press_to_ready_cue_ms | warm | 20 | 2.0 | 2.1 | 2.1 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 25.4 | 25.5 | 25.5 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 76.7 | 79.2 | 80.2 |
| key_up_to_transcript_ms | takes | 20 | 99.9 | 104.6 | 105.6 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 2.8 | 3.4 | 5.6 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 102.9 | 107.7 | 108.4 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 106.8 | 112.6 | 112.7 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.0 | 0.0 |
| pickup | 20 | 0.0 | 0.0 | 0.0 |
| mel | 20 | 1.6 | 1.6 | 1.7 |
| ane_terminal | 20 | 57.4 | 59.3 | 60.0 |
| decode | 20 | 17.5 | 18.2 | 18.4 |
| reply | 20 | 0.1 | 0.1 | 0.1 |
| ane_chunk_in_hold | 20 | 32.8 | 33.6 | 33.7 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.033 | 4.249 | 21.5 | 0.0 | 21.5 | 69.8 |
| takes_phase | 50.3 | 5.156 | 67.713 | 668.9 | 572.0 | 96.9 | 669.0 |
| warm_mic_window_after_takes | 20.0 | 0.198 | 19.195 | 97.2 | 0.1 | 97.1 | 669.0 |
| whole_run | 150.7 | 3.784 | 33.092 | 97.2 | 0.1 | 97.1 | 669.0 |

Load average (1/5/15 min): start [3.49,5.26,5.8], end [1.37,3.64,5.04].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
