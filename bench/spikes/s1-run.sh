#!/usr/bin/env bash
# S1: fetch, build and run the whole probe on this Mac, then write the summary.
#
#   bench/spikes/s1-run.sh [models-root] [results-root]
#
# Defaults: models in ~/parliq-models, results in bench/spikes/results/s1/<host>-<stamp>/.
# On the M1 Pro the verdicts are gates ("pass"/"fail"); elsewhere they are "preliminary-*".
set -euo pipefail

repo="$(cd "$(dirname "$0")/../.." && pwd)"
root="${1:-$HOME/parliq-models}"
results="${2:-$repo/bench/spikes/results/s1}"

LEAD_IN_MS="${LEAD_IN_MS:-160}"  # manifest lead-in (04 §2.2, initial 160 ms)
EN_TEXT="Parliq listens while you hold the key and pastes the text when you let go. The first word is never lost, and every edit is checked before it reaches the screen. It all runs locally."
NL_TEXT="Hallo, dit is een korte test van de Belgische spraakherkenning. We willen weten of het model de eerste woorden goed hoort en de zinnen juist opschrijft. Alles draait lokaal."

"$repo/bench/spikes/s1-fetch.sh" "$root"

# Synthetic 10 s fixtures (macOS voices; not committed).
fx="$root/fixtures"
mkdir -p "$fx"
make_wav() { # voice text out
  [[ -f "$3" ]] && return
  if ! say -v '?' | grep -q "^$1 "; then
    echo "macOS voice '$1' is missing: System Settings > Accessibility > Spoken Content >" \
      "System voice > Manage Voices, add it, then rerun" >&2
    exit 1
  fi
  say -v "$1" -o "$3.aiff" "$2"
  afconvert -f WAVE -d LEI16@16000 -c 1 "$3.aiff" "$3"
  rm -f "$3.aiff"
}
make_wav Samantha "$EN_TEXT" "$fx/s1-en.wav"
make_wav Ellen "$NL_TEXT" "$fx/s1-nl.wav"

(cd "$repo" && cargo build --release -p parliq-coreml --example s1_probe)
probe="$repo/target/release/examples/s1_probe"

out="$results/$(hostname -s)-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$out"
run() { # adapter args...
  local id="$1"; shift
  echo "== $id" >&2
  "$probe" run --models "$root" --adapter "$id" --lead-in-ms "$LEAD_IN_MS" "$@" > "$out/$id.json" 2> "$out/$id.log" \
    || echo "$id failed, see $out/$id.log" >&2
}
run nemotron-en      --wav "$fx/s1-en.wav" --ref "$EN_TEXT"
run parakeet-unified --wav "$fx/s1-en.wav" --ref "$EN_TEXT"
run parakeet-ultra   --wav "$fx/s1-nl.wav" --ref "$NL_TEXT"
run nemotron-ml      --wav "$fx/s1-nl.wav" --ref "$NL_TEXT" --language nl-NL

cp "$root/s1-files.sha256" "$out/"
"$probe" summarize "$out" "$repo/bench/spikes/s1-files.txt" "$out/s1-files.sha256" > "$out/s1.json"
echo "wrote $out/s1.json" >&2
