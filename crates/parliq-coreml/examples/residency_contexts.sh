#!/bin/bash
# ADR-047 reproducer (mini-m4, from the repo root):
#   cargo xtask mini-sh "bash crates/parliq-coreml/examples/residency_contexts.sh"
# Runs the `residency` example (engine on an EngineHandle thread, takes in 10 ms blocks) in
# three launch contexts and prints phys_footprint, ri_neural_footprint and system wired:
#   1. a shell (ssh): the ANE share is billed to ri_neural_footprint;
#   2. an LSUIElement app launched through LaunchServices (`open`), like the agent: the same
#      share is billed into phys_footprint (`footprint` shows it as "(neural)");
#   3. a child process spawned by such an app (a worker): billed to ri_neural_footprint again.
# Scratch bundles live in /tmp/pq-residency; they are not the dev app and need no TCC grant.
set -euo pipefail
W=${1:-$HOME/parliq-models/fixtures/s1-en.wav}
R=target/release/examples/residency
D=/tmp/pq-residency
cargo build --release -p parliq-coreml --example residency 2>&1 | grep -E '^(error|warning)|Finished'
mk() { # bundle, executable name
  rm -rf "$1"; mkdir -p "$1/Contents/MacOS"
  cat > "$1/Contents/Info.plist" <<P
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>app.parliq.residency-probe.$2</string>
<key>CFBundleExecutable</key><string>$2</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSUIElement</key><true/>
</dict></plist>
P
}
rm -rf "$D"; mkdir -p "$D"
A=$D/App.app; mk "$A" residency; cp "$R" "$A/Contents/MacOS/residency"; codesign -f -s - "$A" 2>/dev/null
C=$D/Parent.app; mk "$C" launcher; cp "$R" "$C/Contents/MacOS/residency"
printf '#!/bin/sh\n"$(dirname "$0")/residency" "$@"\n' > "$C/Contents/MacOS/launcher"
chmod +x "$C/Contents/MacOS/launcher"; codesign -f -s - "$C" 2>/dev/null
ARGS=(--takes 3 --idle-s 15 --cold-gap-s 30 "$W")

echo "== 1. shell"
"$R" "${ARGS[@]}" | grep -v '^text'
echo "== 2. app via LaunchServices (like the agent)"
open -n --stdout "$D/app.txt" --stderr "$D/app.err" "$A" --args "${ARGS[@]}"
sleep 4
pid=$(pgrep -f App.app/Contents/MacOS/residency | head -1)
footprint "$pid" 2>&1 | sed -n '1,12p'
while pgrep -f App.app/Contents/MacOS/residency >/dev/null; do sleep 1; done
grep -v '^text' "$D/app.txt" "$D/app.err" || true
echo "== 3. child of an app (worker-like)"
open -W -n --stdout "$D/child.txt" --stderr "$D/child.err" "$C" --args --takes 2 --idle-s 1 "$W"
grep -v '^text' "$D/child.txt" "$D/child.err" || true
