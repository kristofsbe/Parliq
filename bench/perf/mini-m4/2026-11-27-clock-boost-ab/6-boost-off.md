### `xtask perf m1` · 6d35bed · 27.2.1

functional/preliminary: mini-m4 (Apple M4), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 16.9 | 17.5 | 17.9 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 1.6 | 1.9 | 2.2 |
| press_to_hud_first_frame_ms | warm | 20 | 1.3 | 1.7 | 1.7 |
| press_to_ready_cue_ms | cold | 20 | 42.9 | 46.1 | 55.2 |
| press_to_ready_cue_ms | warm | 20 | 1.5 | 2.0 | 2.0 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 23.9 | 25.5 | 25.5 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 41.5 | 46.2 | 51.7 |
| key_up_to_transcript_ms | takes | 20 | 65.7 | 68.4 | 77.3 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 2.0 | 4.2 | 6.0 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 67.7 | 70.5 | 79.5 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 70.1 | 82.5 | 94.6 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.0 | 0.0 |
| pickup | 20 | 0.0 | 0.5 | 16.0 |
| mel | 20 | 0.6 | 1.7 | 1.7 |
| ane_terminal | 20 | 29.3 | 30.3 | 34.4 |
| decode | 20 | 11.3 | 13.8 | 15.4 |
| reply | 20 | 0.1 | 0.1 | 0.1 |
| ane_chunk_in_hold | 20 | 16.3 | 20.6 | 28.3 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.033 | 5.149 | 21.2 | 0.0 | 21.2 | 69.2 |
| takes_phase | 51.3 | 3.457 | 49.161 | 668.6 | 572.0 | 96.6 | 668.6 |
| warm_mic_window_after_takes | 20.0 | 0.257 | 17.749 | 96.9 | 0.1 | 96.8 | 668.7 |
| whole_run | 151.7 | 3.188 | 25.709 | 96.9 | 0.1 | 96.8 | 668.7 |

Load average (1/5/15 min): start [5.43,4.87,4.81], end [8.1,6.47,5.46].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
