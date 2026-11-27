### `xtask perf m1` · ff801f7 · 27.2.1

functional/preliminary: mbp-m1 (Apple M1 Pro), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 26.2 | 33.3 | 39.9 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 3.9 | 5.5 | 8.6 |
| press_to_hud_first_frame_ms | warm | 20 | 4.7 | 7.8 | 8.7 |
| press_to_ready_cue_ms | cold | 20 | 52.5 | 61.2 | 66.5 |
| press_to_ready_cue_ms | warm | 20 | 8.6 | 10.5 | 11.8 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 24.6 | 27.3 | 33.9 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 83.3 | 96.4 | 96.5 |
| key_up_to_transcript_ms | takes | 20 | 106.6 | 122.6 | 122.6 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 1.7 | 2.2 | 12.2 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 108.5 | 124.5 | 124.6 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 112.0 | 132.5 | 136.3 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.0 | 0.1 |
| pickup | 20 | 0.0 | 0.2 | 0.3 |
| mel | 20 | 1.0 | 1.3 | 1.5 |
| ane_terminal | 20 | 75.7 | 88.6 | 89.0 |
| decode | 20 | 6.8 | 8.0 | 8.7 |
| reply | 20 | 0.1 | 0.1 | 0.1 |
| ane_chunk_in_hold | 20 | 73.1 | 119.3 | 121.9 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.06 | 3.249 | 22.0 | 0.0 | 22.0 | 22.6 |
| takes_phase | 55.6 | 9.436 | 53.701 | 661.5 | 572.0 | 89.5 | 661.6 |
| warm_mic_window_after_takes | 20.0 | 0.413 | 13.598 | 89.5 | 0.1 | 89.4 | 661.6 |
| whole_run | 156.7 | 6.288 | 26.605 | 89.5 | 0.1 | 89.4 | 661.6 |

Load average (1/5/15 min): start [2.16,1.69,2.74], end [1.72,1.78,2.6].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
