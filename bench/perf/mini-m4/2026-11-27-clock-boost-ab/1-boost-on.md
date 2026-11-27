### `xtask perf m1` · 6d35bed · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 16.9 | 18.2 | 18.5 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 1.6 | 1.7 | 2.0 |
| press_to_hud_first_frame_ms | warm | 20 | 1.7 | 1.7 | 1.8 |
| press_to_ready_cue_ms | cold | 20 | 44.2 | 46.6 | 58.1 |
| press_to_ready_cue_ms | warm | 20 | 2.0 | 2.1 | 2.1 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 23.8 | 25.4 | 26.0 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 46.2 | 49.0 | 49.0 |
| key_up_to_transcript_ms | takes | 20 | 70.1 | 71.9 | 72.5 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 1.6 | 4.6 | 4.6 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 71.4 | 73.8 | 74.2 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 75.7 | 79.0 | 83.2 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.0 | 0.0 |
| pickup | 20 | 0.0 | 0.0 | 0.0 |
| mel | 20 | 0.8 | 1.0 | 1.2 |
| ane_terminal | 20 | 39.1 | 41.2 | 41.3 |
| decode | 20 | 5.9 | 6.5 | 6.6 |
| reply | 20 | 0.1 | 0.1 | 0.1 |
| ane_chunk_in_hold | 20 | 32.9 | 34.1 | 34.1 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.025 | 4.149 | 21.3 | 0.0 | 21.3 | 69.0 |
| takes_phase | 49.8 | 6.835 | 68.227 | 668.5 | 572.0 | 96.5 | 668.5 |
| warm_mic_window_after_takes | 20.0 | 0.202 | 16.496 | 96.8 | 0.1 | 96.7 | 668.6 |
| whole_run | 150.4 | 4.327 | 32.072 | 96.8 | 0.1 | 96.7 | 668.6 |

Load average (1/5/15 min): start [14.84,7.0,6.41], end [3.53,5.29,5.81].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
