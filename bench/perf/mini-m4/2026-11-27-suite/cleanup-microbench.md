### `xtask perf cleanup-microbench` · add323d

mini-m4 (Apple M4): in-process microbench (no keys, no mic); not the M1 Pro, so never a 10 budget

| Bench | runs | p50 ms | p95 ms |
|---|---|---|---|
| clean_ait_320w_ms | 2000 | 0.433 | 0.435 |
| clean_identity_60w_ms | 5000 | 0.024 | 0.024 |
| clean_light_320w_ms | 2000 | 0.436 | 0.5 |
| clean_worst_holdback_ms | 1000 | 0.641 | 0.645 |
| rules_compile_500_ms | 50 | 3.235 | 3.251 |
