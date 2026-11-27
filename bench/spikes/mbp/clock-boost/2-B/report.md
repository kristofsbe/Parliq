### `xtask perf m1` · ff801f7 · 27.2.1

functional/preliminary: mbp-m1 (Apple M1 Pro), harness edges; never passes a 10 budget (M1 Pro, physical keys only)

| Metric | Cohort | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|---|
| press_to_sample_ready_ms | cold | 20 | 26.3 | 32.6 | 33.7 |
| press_to_sample_ready_ms | warm | 20 | -300.0 | -300.0 | -300.0 |
| press_to_hud_first_frame_ms | cold | 20 | 3.9 | 6.9 | 7.6 |
| press_to_hud_first_frame_ms | warm | 20 | 4.8 | 9.3 | 9.4 |
| press_to_ready_cue_ms | cold | 20 | 52.6 | 60.1 | 68.2 |
| press_to_ready_cue_ms | warm | 20 | 9.0 | 12.2 | 13.1 |
| key_up_to_fence_ready_ms_I0 | takes | 20 | 24.2 | 25.9 | 27.2 |
| fence_ready_to_transcript_ms_I1 | takes | 20 | 157.0 | 169.5 | 173.1 |
| key_up_to_transcript_ms | takes | 20 | 181.0 | 192.4 | 196.4 |
| transcript_to_paste_dispatched_ms_I2 | takes | 20 | 2.8 | 7.7 | 9.2 |
| key_up_to_paste_dispatched_ms_I0_I2 | takes | 20 | 184.5 | 196.1 | 201.1 |
| key_up_to_text_observed_ms_I0_I3 | takes | 20 | 192.4 | 207.2 | 207.2 |

`I1` split (engine signposts; `ane_chunk_in_hold` is the last encoder chunk before key-up, for comparison):

| Stage | n | p50 ms | p95 ms | max ms |
|---|---|---|---|---|
| handoff | 20 | 0.0 | 0.1 | 0.1 |
| pickup | 20 | 0.0 | 0.2 | 0.3 |
| mel | 20 | 1.3 | 2.7 | 2.7 |
| ane_terminal | 20 | 137.4 | 146.8 | 152.0 |
| decode | 20 | 18.0 | 30.5 | 38.4 |
| reply | 20 | 0.1 | 0.2 | 0.4 |
| ane_chunk_in_hold | 20 | 99.2 | 113.4 | 117.7 |

| Process window | secs | CPU % (1 core) | wakeups/s | phys_footprint MiB | ANE share MiB | own (phys − ANE) MiB | lifetime max MiB |
|---|---|---|---|---|---|---|---|
| idle_before_takes | 20.0 | 0.059 | 3.349 | 21.9 | 0.0 | 21.9 | 22.3 |
| takes_phase | 53.9 | 6.901 | 51.911 | 664.4 | 572.0 | 92.4 | 664.5 |
| warm_mic_window_after_takes | 20.0 | 0.437 | 13.447 | 92.4 | 0.1 | 92.4 | 664.5 |
| whole_run | 154.9 | 5.416 | 25.499 | 92.4 | 0.1 | 92.4 | 664.5 |

Load average (1/5/15 min): start [1.53,1.72,2.55], end [2.46,2.2,2.62].

Checks: ✓ cue_signposts_present, ✓ cue_cohorts_as_intended, ✓ ready_cue_not_before_sample_ready, ✓ target_frontmost_at_key_up, ✓ signposts_match_harness, ✓ take_text, ✓ disk_signposts_present, ✓ no_disk_wait_on_paste_path, ✓ text_observed_in_target
