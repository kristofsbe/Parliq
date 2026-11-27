### `xtask perf m1` · 4adfa31 · 27.2.1

functional/preliminary: mbp-m1 (Apple M1 Pro), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 5 | 27.5 | 32.3 | 32.3 |
| press_to_sample_ready_ms | warm | 5 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 5 | 3.2 | 4.2 | 4.2 |
| press_to_hud_first_frame_ms | warm | 5 | 6.1 | 8.4 | 8.4 |
| press_to_ready_cue_ms | cold | 5 | 57.5 | 65.9 | 65.9 |
| press_to_ready_cue_ms | warm | 5 | 9.1 | 11.0 | 11.0 |
| key_up_to_fence_ready_ms_I0 | takes | 5 | 24.6 | 24.8 | 24.8 |
| fence_ready_to_transcript_ms_I1 | takes | 5 | 80.7 | 99.1 | 99.1 |
| key_up_to_transcript_ms | takes | 5 | 105.5 | 123.5 | 123.5 |
| transcript_to_paste_dispatched_ms_I2 | takes | 5 | 1.7 | 3.6 | 3.6 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 5 | 107.0 | 125.1 | 125.1 |
| key_up_to_text_observed_ms_I0_I3 | takes | 5 | 125.0 | 131.1 | 131.1 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 5 | 0.0 | 0.0 | 0.0 |
| pickup | 5 | 0.0 | 0.2 | 0.2 |
| mel | 5 | 0.8 | 1.2 | 1.2 |
| ane_terminal | 5 | 72.8 | 91.6 | 91.6 |
| decode | 5 | 6.6 | 7.9 | 7.9 |
| reply | 5 | 0.1 | 0.1 | 0.1 |
| ane_chunk_in_hold | 5 | 76.4 | 117.6 | 117.6 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 10.0 | 0.055 | 3.299 | 21.9 | 0.0 | 21.9 | 22.0 |
| takes_phase | 13.2 | 10.575 | 52.637 | 659.5 | 572.0 | 87.5 | 659.7 |
| warm_mic_window_after_takes | 10.0 | 0.475 | 13.393 | 88.1 | 0.1 | 88.0 | 660.3 |
| whole_run | 57.1 | 4.633 | 20.218 | 88.1 | 0.1 | 88.0 | 660.3 |

Load average (1/5/15 min): start [3.82,2.37,2.38], end [3.96,2.84,2.56].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
