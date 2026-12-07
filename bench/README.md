# bench

Committed measurements. Nothing here is typed by hand: every file is written by `cargo xtask perf`, `cargo xtask bench` or a spike script, and the README's numbers are regenerated from `perf/` by `cargo xtask readme`.

| Folder | Contents |
|---|---|
| `perf/<machine>/` | `cargo xtask perf … --record` reports; `<date>-suite.json` is the full perf suite the README is built from. Budgets live in [`10-performance.md`](../docs/plan/docs/10-performance.md); only the MacBook Pro M1 Pro can pass or fail them. |
| `labs/<machine>/` | Labs bench runs (model comparisons, cleanup A/B) from `cargo xtask bench`. |
| `specs/` | Bench specs `cargo xtask bench` reads. |
| `spikes/` | Results of the pre-build spikes in [`12-spikes.md`](../docs/plan/docs/12-spikes.md), one `.md` summary per spike with its raw reports beside it. |
