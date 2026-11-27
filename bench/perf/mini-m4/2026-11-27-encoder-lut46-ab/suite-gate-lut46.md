### `xtask perf suite` (gate) · 82fe711-dirty · 27.2.1

mini-m4 (Apple M4): preliminary; not the M1 Pro, so no row passes or fails a 10 budget

| Budget | Doc | Budget | Measured | Verdict | Source | Note |
|---|---|---|---|---|---|---|
| Key-up → text observed in the target (warm takes ≤ 120 s) | 10 §1.2 | p50 ≤ 150 / p95 ≤ 300 ms | p50 69.3 / p95 76.2 ms (n 5) | within (preliminary) | m1 |  |
| Key-up → paste dispatched (warm quiet release) | 10 §1.2 | p50 ≤ 65.0 / p95 ≤ 110 ms | p50 64.9 / p95 65.5 ms (n 5) | within (preliminary) | m1 |  |
| Fence ready → final transcript (`I1`) | 10 §1.2 | p50 ≤ 50.0 / p95 ≤ 85.0 ms | p50 38.9 / p95 40.7 ms (n 5) | within (preliminary) | m1 |  |
| Key-up → text under 90% GPU load, vs quiet | 10 §1.2 | p50 ≤ 10.0 / p95 ≤ 15.0 % vs quiet | – | unavailable | – | not measured in this run (from asr-gpu-contention) |
| Key-up → text while a Labs bench runs, vs quiet | 10 §1.2 | p50 ≤ 10.0 / p95 ≤ 15.0 % vs quiet | – | unavailable | – | not measured in this run (from dictation-during-bench) |
| Cleanup + guards, 320-word dump, Light style | 10 §1.2 | p50 ≤ 0.30 / p95 ≤ 1.0 ms | p50 0.19 / p95 0.19 ms (n 2000) | within (preliminary) | cleanup-microbench |  |
| Cleanup + guards, 320-word dump, As I type style | 10 §1.2 | p50 ≤ 0.30 / p95 ≤ 1.0 ms | p50 0.19 / p95 0.20 ms (n 2000) | within (preliminary) | cleanup-microbench |  |
| Cold launch (Parked) → active hotkey tap | 10 §1.2 | p50 ≤ 150 / p95 ≤ 250 ms | – | unavailable | – | no scenario times launch → active tap yet |
| Reload Parked → Active (engine load) | 10 §1.2 | p50 ≤ 250 / p95 ≤ 400 ms | – | unavailable | – | not measured in this run (from residency) |
| Key-down → HUD first frame (cold mic) | 10 §1.2 | p50 ≤ 20.0 / p95 ≤ 24.0 ms | p50 1.2 / p95 1.6 ms (n 5) | within (preliminary) | m1 |  |
| Key-down → HUD first frame (warm mic) | 10 §1.2 | p50 ≤ 20.0 / p95 ≤ 24.0 ms | p50 1.7 / p95 1.7 ms (n 5) | within (preliminary) | m1 |  |
| Key-down → `listening` shown (warm mic) | 10 §1.2 | p95 ≤ 24.0 ms | p50 2.0 / p95 2.1 ms (n 5) | within (preliminary) | m1 |  |
| Key-down → `listening` shown (cold mic) | 10 §1.2 | p50 ≤ 90.0 / p95 ≤ 150 ms | p50 38.9 / p95 51.0 ms (n 5) | within (preliminary) | m1 |  |
| Studio launch → first frame | 10 §1.2 | p50 ≤ 350 / p95 ≤ 650 ms | – | unavailable | – | `studio-open-close` times launch → process start, not the first frame |
| Agent idle, Parked: `phys_footprint` | 10 §1.1 | ≤ 45.0 MiB | 21.3 MiB | within (preliminary) | m1 | own (phys − ANE share) 21.3 MiB |
| Agent idle, Warm (model loaded): `phys_footprint` | 10 §1.1 | ≤ 400 MiB | – | unavailable | – | not measured in this run (from residency) |
| Agent dictating: `phys_footprint` (ANE share included, ADR-047) | 10 §1.1 | ≤ 475 MiB | 459 MiB | within (preliminary) | m1 | own (phys − ANE share) 89.5 MiB |
| Studio open: `phys_footprint` | 10 §1.1 | ≤ 90.0 MiB | 33.3 MiB | within (preliminary) | studio-open-close | own (phys − ANE share) 33.3 MiB |
| Agent idle, Parked: CPU | 10 §1.3 | < 0.10 % of one core | 0.03 % of one core | within (preliminary) | m1 |  |
| Agent idle, Parked: wakeups | 10 §1.3 | < 10.0 /s | 4.1 /s | within (preliminary) | m1 |  |
| Agent idle, Warm: CPU | 10 §1.3 | < 0.20 % of one core | – | unavailable | – | not measured in this run (from residency) |
| Agent idle, Warm: wakeups | 10 §1.3 | < 10.0 /s | – | unavailable | – | not measured in this run (from residency) |
| Warm mic window (ring only): CPU | 10 §1.3 | < 0.50 % of one core | 0.21 % of one core | within (preliminary) | m1 |  |
| Warm mic window (ring only): wakeups | 10 §1.3 | < 60.0 /s | 19.2 /s | within (preliminary) | m1 |  |
| HUD metering: CPU | 10 §1.3 | ≤ 2.0 % of one core | – | unavailable | – | measured by `xtask sui2` (S-UI2) on the MacBook Pro, outside the suite |

| Step | Status | Report | Detail |
|---|---|---|---|
| cleanup-microbench | ok | results/perf/1795817207-cleanup-microbench/report.json |  |
| m1 | ok | results/perf/1795817221-m1/report.json |  |
| studio-open-close | ok | results/perf/1795817282-studio-open-close/report.json |  |
| physical | ok | results/perf/1795817317-physical/report.json |  |

Eligible rows: 0. Failed budgets: []. Suite pass: true.
