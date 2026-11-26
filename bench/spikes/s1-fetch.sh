#!/usr/bin/env bash
# S1: fetch the pinned FluidInference Core ML files listed in s1-files.txt.
#
#   bench/spikes/s1-fetch.sh [models-root] [local-dir-filter]
#
# Every file is fetched from huggingface.co at the pinned commit, its size is
# checked against the list, and its SHA-256 is checked against s1-files.sha256
# when that file has an entry (the first fetch on mini-m4 wrote it). New hashes
# go to <models-root>/s1-files.sha256.
#
# This is the S1 spike's tree (all candidates, 6.2 GB). The agent loads its model from
# the registry instead (04 §6): it migrates <models-root>/nemotron-en on first launch,
# and `cargo xtask model fetch [--dev]` fetches just the default model (609 MB) from the
# same pinned URLs, reusing files from this tree when present.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="${1:-$HOME/parliq-models}"
filter="${2:-}"
list="$here/s1-files.txt"
pinned="$here/s1-files.sha256"
out="$root/s1-files.sha256"
mkdir -p "$root"
: > "$out.tmp"

while read -r local repo commit size path; do
  [[ "$local" == \#* || -z "$local" ]] && continue
  [[ -n "$filter" && "$local" != "$filter" ]] && continue
  dest="$root/$local/$path"
  mkdir -p "$(dirname "$dest")"
  have=$(stat -f %z "$dest" 2>/dev/null || stat -c %s "$dest" 2>/dev/null || echo -1)
  if [[ "$have" != "$size" ]]; then
    echo "fetch $local/$path ($size B)" >&2
    curl -sfL --retry 3 -o "$dest.part" "https://huggingface.co/$repo/resolve/$commit/$path"
    mv "$dest.part" "$dest"
    have=$(stat -f %z "$dest" 2>/dev/null || stat -c %s "$dest")
    [[ "$have" == "$size" ]] || { echo "size mismatch: $dest ($have != $size)" >&2; exit 1; }
  fi
  sum=$(shasum -a 256 "$dest" 2>/dev/null | cut -d' ' -f1 || sha256sum "$dest" | cut -d' ' -f1)
  if [[ -f "$pinned" ]]; then
    want=$(awk -v k="$local/$path" '$2==k {print $1}' "$pinned")
    if [[ -n "$want" && "$want" != "$sum" ]]; then
      echo "SHA-256 mismatch: $local/$path ($sum != $want)" >&2; exit 1
    fi
  fi
  echo "$sum  $local/$path" >> "$out.tmp"
done < "$list"

mv "$out.tmp" "$out"
echo "ok: $(wc -l < "$out") files, hashes in $out" >&2
