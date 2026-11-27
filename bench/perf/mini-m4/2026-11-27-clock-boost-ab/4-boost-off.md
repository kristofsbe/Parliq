### `xtask perf m1` · 6d35bed · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 16.9 | 17.7 | 17.9 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 1.6 | 1.8 | 2.1 |
| press_to_hud_first_frame_ms | warm | 20 | 1.6 | 1.8 | 1.8 |
| press_to_ready_cue_ms | cold | 20 | 43.6 | 46.3 | 57.9 |
| press_to_ready_cue_ms | warm | 20 | 2.0 | 2.2 | 2.2 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 25.4 | 25.5 | 25.6 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 77.2 | 79.8 | 80.7 |
| key_up_to_transcript_ms | takes | 20 | 101.8 | 104.1 | 105.3 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 2.9 | 3.4 | 5.7 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 104.9 | 106.9 | 108.1 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 109.3 | 112.1 | 114.4 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.0 | 0.0 |
| pickup | 20 | 0.0 | 0.0 | 0.0 |
| mel | 20 | 1.6 | 1.6 | 1.7 |
| ane_terminal | 20 | 56.9 | 60.2 | 60.3 |
| decode | 20 | 17.5 | 18.4 | 18.6 |
| reply | 20 | 0.1 | 0.1 | 0.2 |
| ane_chunk_in_hold | 20 | 32.8 | 33.9 | 33.9 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.032 | 5.15 | 21.3 | 0.0 | 21.3 | 68.5 |
| takes_phase | 50.2 | 5.161 | 68.209 | 668.6 | 572.0 | 96.6 | 668.7 |
| warm_mic_window_after_takes | 20.0 | 0.195 | 18.745 | 96.9 | 0.1 | 96.8 | 668.7 |
| whole_run | 150.7 | 3.777 | 33.195 | 96.9 | 0.1 | 96.8 | 668.7 |

Load average (1/5/15 min): start [1.29,2.66,4.4], end [1.71,2.31,3.96].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
