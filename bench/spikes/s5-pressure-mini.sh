#!/bin/zsh
# S5 · real memory-pressure path on mini-m4 (needs sudo, so a human runs it).
#
# Run in Terminal on mini-m4 (Screen Sharing), from the m2-residency checkout:
#   cd ~/Code/t/m2-residency && zsh bench/spikes/s5-pressure-mini.sh
# It takes the mini-wide app lock, asks for your password once (`sudo -v`), and runs
# `cargo xtask e2e pressure-dispatch`: one take, then `sudo memory_pressure -S -l warn`
# (sets the system level, allocates nothing), checks that the agent's dispatch source
# reports it and parks the model, sets `normal` again, and takes once more from Parked.
# Pass: the last line says `wrote …/verdict.json` and the command exits 0.
set -eu
mkdir -p ~/Code/t/locks
L=~/Code/t/locks/mini-app
until mkdir "$L" 2>/dev/null; do
  echo "waiting for mini-app lock ($(cat "$L/owner" 2>/dev/null))"
  sleep 10
done
echo "$(pwd) (s5-pressure-mini.sh)" > "$L/owner"
trap 'rm -rf "$L"' EXIT
cargo xtask e2e pressure-dispatch
