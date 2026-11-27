#!/usr/bin/env bash
# S6 · energy attribution calibration (12 §S6, 10 §2.3, 09 §4.3). NEEDS SUDO: the owner runs
# it, on AC power, on the MacBook Pro M1 Pro for the budget numbers (mini-m4 gives a
# preliminary calibration only). From the repo root of a fresh clone:
#
#   bash bench/spikes/s6-energy.sh            # both candidates, 3 passes each
#   PASSES=7 LABEL=mbp-m1 bash bench/spikes/s6-energy.sh
#
# For each candidate (the daily Core ML model with its ANE encoder, then the same model on
# ORT/CPU), in a fresh worker each (09 §1 rule 2):
#   1. 30 s quiet-host baseline under `powermetrics` (cpu, gpu, ane power);
#   2. `cargo xtask bench` of that one candidate under `powermetrics` (+ tasks, process
#      energy), which also records the worker's rusage `ri_energy_nj` (process-billed) and
#      CPU time in its scorecard;
#   3. `s6-assemble.py` integrates the NUL-separated plists (never assuming a 100 ms tick)
#      into raw and baseline-subtracted SoC J per audio minute and per wall minute, and the
#      ratio of process-billed to net SoC energy per candidate (S6 pass criterion 1), plus
#      the ANE-vs-CPU comparison (criterion 2: ANE ≥ 30 % fewer net SoC J/min, ≤ 18 J/min).
# Output: results/s6/<unix>/{report.md,report.json,*.plist,*-scorecard.json}. Copy
# report.md into bench/spikes/s6.md and fill the energy fields' labels in Labs from it.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
LABEL=${LABEL:-$(hostname -s)}
PASSES=${PASSES:-3}
OUT=results/s6/$(date +%s)
mkdir -p "$OUT"
[ "$(uname)" = Darwin ] || { echo "S6 runs on macOS (powermetrics)"; exit 1; }
pmset -g batt | grep -q "AC Power" || echo "warning: not on AC power; the calibration wants AC"

echo "== building (before any measurement window)"
cargo build --release --locked -p parliq-worker
cargo build --release --locked -p xtask

echo "== sudo for powermetrics (one prompt)"
sudo -v

for model in nemotron-en-v2-1120ms nemotron-en-ort-1120ms-int8; do
  spec="$OUT/spec-$model.json"
  python3 - "$model" "$spec" <<'PY'
import json, sys
s = json.load(open("bench/specs/coreml-vs-ort.json"))
s["name"] = "s6-" + sys.argv[1]
s["candidates"] = [{"model": sys.argv[1]}]
json.dump(s, open(sys.argv[2], "w"), indent=2)
PY
  echo "== $model: 30 s baseline"
  sudo powermetrics --samplers cpu_power,gpu_power,ane_power -i 100 -n 300 \
    --format plist -o "$OUT/$model-baseline.plist" > /dev/null
  echo "== $model: bench under powermetrics"
  sudo powermetrics --samplers cpu_power,gpu_power,ane_power,tasks --show-process-energy \
    -i 100 --format plist -o "$OUT/$model-run.plist" > /dev/null &
  PM=$!
  sleep 1
  cargo xtask bench "$spec" --label "$LABEL" --passes "$PASSES" | tee "$OUT/$model-bench.log"
  sudo kill -INT "$PM" 2>/dev/null || true
  wait "$PM" 2>/dev/null || true
  run_dir=$(sed -n 's#^wrote \(results/bench/[^/]*\)/.*#\1#p' "$OUT/$model-bench.log" | tail -1)
  cp "$run_dir/scorecard.json" "$OUT/$model-scorecard.json"
  sleep 5
done
python3 bench/spikes/s6-assemble.py "$OUT"
echo "== done: $OUT/report.md"
