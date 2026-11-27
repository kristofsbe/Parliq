#!/bin/sh
# ACTION NEEDED (owner): the sudo half of 14 M6a's exit, "zero UI work when idle
# (powermetrics check)". Run it in a terminal on the Mac (mini-m4 now: BlackHole feeds the
# one harness take; the M1 Pro once it has the dev bundle and a loopback input), from the
# repo root or anywhere inside it:
#
#     tools/perf/idle-ui-powermetrics.sh [--no-bundle] [--idle-secs 30]
#
# It asks for your password once (sudo -v), keeps the ticket fresh while it runs, and runs
# `cargo xtask perf idle-ui --powermetrics`: the same windows as the agent-only gate (parked,
# one take, after the take; HUD hidden in both idle windows), with `powermetrics` (tasks
# sampler, 1 s) beside each idle window. Takes the mini-wide app lock like every perf run.
#
# Done when: it exits 0 and results/perf/<run>-idle-ui/report.md shows 0 HUD commits, a
# meter thread at 0 ms and powermetrics samples for both idle windows. Send the report path.
set -eu
# The mini copy is an rsync of desk-1 with no .git, so locate the root from this path.
cd "$(dirname "$0")/../.."
sudo -v
( while sleep 50; do sudo -n true || exit 0; done ) &
keep=$!
trap 'kill "$keep" 2>/dev/null || true' EXIT INT TERM
# The mini-wide app lock (`xtask mini` takes the same mkdir mutex): one installed dev bundle.
L="$HOME/Code/t/locks/mini-app"
mkdir -p "$HOME/Code/t/locks"
until mkdir "$L" 2>/dev/null; do
  echo "waiting for the mini-app lock ($(cat "$L/owner" 2>/dev/null))"
  sleep 10
done
pwd > "$L/owner"
trap 'kill "$keep" 2>/dev/null || true; rm -rf "$L"' EXIT INT TERM
cargo xtask perf idle-ui --powermetrics "$@"
