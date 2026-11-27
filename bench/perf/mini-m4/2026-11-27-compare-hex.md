### `xtask perf compare-hex` · 15f2a64 · Hex 4c07a74

mini-m4 (Apple M4): preliminary, not the M1 Pro; both apps driven by their control channels (harness edges, not physical keys)

| Metric | Unit | Parliq | Hex | Claim |
|---|---|---|---|---|
| Release → text observed in the target | ms | p50 105.3 / p95 109.5 (n 20) | p50 451.6 / p95 476.8 (n 20) | Parliq faster |
| Idle after launch: phys_footprint | MiB | 21.2 · 21.3 | 150.3 · 148.6 | Parliq lighter |
| Idle after launch: CPU | % of one core | 0.0 · 0.2 | 1.5 · 1.5 | Parliq lighter |
| Idle after launch: wakeups | /s | 4.5 · 4.1 | 256.4 · 250.3 | Parliq lighter |
| Dictating: peak phys_footprint | MiB | 668.5 · 668.1 | 472.0 · 317.0 | Hex lighter |
| Dictating: CPU (takes and gaps) | % of one core | 3.1 · 3.1 | 11.5 · 11.5 | Parliq lighter |
| Idle after takes: phys_footprint | MiB | 96.7 · 96.3 | 116.9 · 115.3 | Parliq lighter |
| Idle after takes: CPU | % of one core | 0.3 · 0.2 | 1.7 · 1.5 | Parliq lighter |
| Idle after takes: wakeups | /s | 18.5 · 18.3 | 289.6 · 287.5 | Parliq lighter |

Footprint cells list each block's value in run order. A claim needs every block to agree and the medians to differ by at least 5%.
