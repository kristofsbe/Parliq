#!/usr/bin/env bash
# Creates the per-Mac self-signed code-signing identity `Parliq Local Signing` in its
# own never-locking keychain, so `cargo xtask bundle` can sign without prompts
# (08 · Local signing). Idempotent: does nothing if the identity already exists.
#
#   tools/signing/create-identity.sh
#
# Overrides (tests only): PQ_SIGN_NAME, PQ_SIGN_KEYCHAIN, PQ_SIGN_DIR.
set -euo pipefail

ID="${PQ_SIGN_NAME:-Parliq Local Signing}"
DIR="${PQ_SIGN_DIR:-$HOME/.config/parliq-signing}"
KC="${PQ_SIGN_KEYCHAIN:-$HOME/Library/Keychains/parliq-signing.keychain-db}"
OPENSSL=/usr/bin/openssl # the system LibreSSL writes PKCS#12 that `security import` reads

if security find-identity -p codesigning | grep -q "\"$ID\""; then
  echo "identity \"$ID\" already exists:"
  security find-identity -p codesigning | grep "\"$ID\"" | head -1
  exit 0
fi

mkdir -p "$DIR" && chmod 700 "$DIR"
umask 077
PASS="$($OPENSSL rand -hex 24)"
printf '%s' "$PASS" >"$DIR/keychain-pass"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

cat >"$TMP/req.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $ID
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
EOF
$OPENSSL req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$TMP/req.cnf" \
  -keyout "$TMP/key.pem" -out "$DIR/parliq-local-signing.pem" 2>/dev/null
$OPENSSL pkcs12 -export -inkey "$TMP/key.pem" -in "$DIR/parliq-local-signing.pem" \
  -name "$ID" -out "$TMP/id.p12" -passout "pass:$PASS"

security create-keychain -p "$PASS" "$KC"
security set-keychain-settings "$KC" # no timeout, no lock on sleep
security unlock-keychain -p "$PASS" "$KC"
security import "$TMP/id.p12" -k "$KC" -P "$PASS" -T /usr/bin/codesign >/dev/null
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$PASS" "$KC" >/dev/null
# Append to the user search list (keeping the existing entries) so codesign finds it.
existing=()
while IFS= read -r line; do
  line="${line#"${line%%[![:space:]]*}"}"; line="${line%\"}"; line="${line#\"}"
  [ -n "$line" ] && existing+=("$line")
done < <(security list-keychains -d user)
security list-keychains -d user -s "${existing[@]}" "$KC"

SHA1="$(security find-identity -p codesigning | grep "\"$ID\"" | head -1 | awk '{print $2}')"
echo "created \"$ID\" ($SHA1) in $KC"
echo "Optional, so it also shows as valid in find-identity -v (one macOS password dialog):"
echo "  security add-trusted-cert -r trustRoot -p codeSign -k \"$KC\" \"$DIR/parliq-local-signing.pem\""
