### `xtask perf suite` (gate) · 4adfa31 · 27.2.1

mbp-m1 (Apple M1 Pro): budget run; rows marked eligible pass or fail

| Budget | Doc | Budget | Measured | Verdict | Source | Note |
|---|---|---|---|---|---|---|
| Key-up → text observed in the target (warm takes ≤ 120 s) | 10 §1.2 | p50 ≤ 150 / p95 ≤ 300 ms | p50 80.7 / p95 192 ms (n 12) | ✓ pass | physical |  |
| Key-up → paste dispatched (warm quiet release) | 10 §1.2 | p50 ≤ 65.0 / p95 ≤ 110 ms | p50 65.3 / p95 185 ms (n 12) | ✗ fail | physical |  |
| Fence ready → final transcript (`I1`) | 10 §1.2 | p50 ≤ 50.0 / p95 ≤ 85.0 ms | p50 80.7 / p95 99.1 ms (n 5) | ✗ fail | m1 |  |
| Key-up → text under 90% GPU load, vs quiet | 10 §1.2 | p50 ≤ 10.0 / p95 ≤ 15.0 % vs quiet | – | unavailable | – | not measured in this run (from asr-gpu-contention) |
| Key-up → text while a Labs bench runs, vs quiet | 10 §1.2 | p50 ≤ 10.0 / p95 ≤ 15.0 % vs quiet | – | unavailable | – | not measured in this run (from dictation-during-bench) |
| Cleanup + guards, 320-word dump, Light style | 10 §1.2 | p50 ≤ 0.30 / p95 ≤ 1.0 ms | p50 0.33 / p95 0.36 ms (n 2000) | ✗ fail | cleanup-microbench |  |
| Cleanup + guards, 320-word dump, As I type style | 10 §1.2 | p50 ≤ 0.30 / p95 ≤ 1.0 ms | p50 0.35 / p95 0.40 ms (n 2000) | ✗ fail | cleanup-microbench |  |
| Cold launch (Parked) → active hotkey tap | 10 §1.2 | p50 ≤ 150 / p95 ≤ 250 ms | – | unavailable | – | no scenario times launch → active tap yet |
| Reload Parked → Active (engine load) | 10 §1.2 | p50 ≤ 250 / p95 ≤ 400 ms | – | unavailable | – | not measured in this run (from residency) |
| Key-down → HUD first frame (cold mic) | 10 §1.2 | p50 ≤ 20.0 / p95 ≤ 24.0 ms | p50 3.2 / p95 4.2 ms (n 5) | within (preliminary) | m1 |  |
| Key-down → HUD first frame (warm mic) | 10 §1.2 | p50 ≤ 20.0 / p95 ≤ 24.0 ms | p50 6.1 / p95 8.4 ms (n 5) | within (preliminary) | m1 |  |
| Key-down → `listening` shown (warm mic) | 10 §1.2 | p95 ≤ 24.0 ms | p50 8.4 / p95 13.3 ms (n 17) | ✓ pass | physical |  |
| Key-down → `listening` shown (cold mic) | 10 §1.2 | p50 ≤ 90.0 / p95 ≤ 150 ms | p50 79.7 / p95 84.8 ms (n 7) | ✓ pass | physical |  |
| Studio launch → first frame | 10 §1.2 | p50 ≤ 350 / p95 ≤ 650 ms | – | unavailable | – | `studio-open-close` times launch → process start, not the first frame |
| Agent idle, Parked: `phys_footprint` | 10 §1.1 | ≤ 45.0 MiB | 21.9 MiB | ✓ pass | m1 | own (phys − ANE share) 21.9 MiB |
| Agent idle, Warm (model loaded): `phys_footprint` | 10 §1.1 | ≤ 400 MiB | – | unavailable | – | not measured in this run (from residency) |
| Agent dictating: `phys_footprint` (ANE share included, ADR-047) | 10 §1.1 | ≤ 475 MiB | 659 MiB | ✗ fail | m1 | own (phys − ANE share) 87.5 MiB |
| Studio open: `phys_footprint` | 10 §1.1 | ≤ 90.0 MiB | 55.3 MiB | ✓ pass | studio-open-close | own (phys − ANE share) 55.3 MiB |
| Agent idle, Parked: CPU | 10 §1.3 | < 0.10 % of one core | 0.06 % of one core | ✓ pass | m1 |  |
| Agent idle, Parked: wakeups | 10 §1.3 | < 10.0 /s | 3.3 /s | ✓ pass | m1 |  |
| Agent idle, Warm: CPU | 10 §1.3 | < 0.20 % of one core | – | unavailable | – | not measured in this run (from residency) |
| Agent idle, Warm: wakeups | 10 §1.3 | < 10.0 /s | – | unavailable | – | not measured in this run (from residency) |
| Warm mic window (ring only): CPU | 10 §1.3 | < 0.50 % of one core | 0.47 % of one core | within (preliminary) | m1 |  |
| Warm mic window (ring only): wakeups | 10 §1.3 | < 60.0 /s | 13.4 /s | within (preliminary) | m1 |  |
| HUD metering: CPU | 10 §1.3 | ≤ 2.0 % of one core | – | unavailable | – | measured by `xtask sui2` (S-UI2) on the MacBook Pro, outside the suite |

| Step | Status | Report | Detail |
|---|---|---|---|
| cleanup-microbench | ok | bench/spikes/mbp/suite-gate-2026-11-27/reports/cleanup-microbench/report.json |  |
| m1 | ok | bench/spikes/mbp/suite-gate-2026-11-27/reports/m1/report.json |  |
| studio-open-close | checks_failed | bench/spikes/mbp/suite-gate-2026-11-27/reports/studio-open-close/report.json | agent_footprint_unchanged_after_close |
| physical | ok | bench/spikes/mbp/suite-gate-2026-11-27/reports/physical/report.json |  |

Eligible rows: 12. Failed budgets: ["key_up_to_paste_quiet","fence_to_transcript","cleanup_light_320w","cleanup_ait_320w","active_footprint"]. Suite pass: false.
