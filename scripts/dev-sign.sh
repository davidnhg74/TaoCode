#!/usr/bin/env bash
#
# Give local builds a stable code-signing identity.
#
# Why this exists
# ---------------
# A macOS keychain item's access control names the exact binary that created
# it. `tauri build` and `cargo install` sign ad-hoc, which produces a *new*
# identity every single build, so every rebuild looks like a stranger to the
# keychain and macOS raises an authorisation dialog. Answer it or not, the
# next build asks again. Leave one unanswered and the app freezes at startup,
# because deciding whether a key exists means reading the keychain.
#
# Signing every build with one self-signed certificate fixes that: the access
# control stays satisfied, and "Always Allow" means always.
#
# This is a *development* problem. Someone who downloads one release build and
# never rebuilds it is asked once, ever.
#
# Usage
#   scripts/dev-sign.sh                 # create identity if needed, sign builds
#   scripts/dev-sign.sh --keychain PATH # use another keychain (used by tests)
#   scripts/dev-sign.sh --identity-only # create the identity, sign nothing
#
set -euo pipefail

IDENTITY="Tao Code Dev"
KEYCHAIN="${HOME}/Library/Keychains/login.keychain-db"
IDENTITY_ONLY=0

while [ $# -gt 0 ]; do
  case "$1" in
    --keychain) KEYCHAIN="$2"; shift 2 ;;
    --identity-only) IDENTITY_ONLY=1; shift ;;
    --identity) IDENTITY="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

have_identity() {
  # Deliberately not `find-identity -v`. That lists only identities macOS
  # considers *valid*, meaning chained to a trusted root, and a self-signed
  # certificate never is: it reports "0 valid identities found" even when
  # codesign is perfectly happy to use it. Checking with find-identity made
  # this script mint a new certificate on every run, which is the exact
  # problem it exists to stop.
  security find-certificate -c "$IDENTITY" "$KEYCHAIN" >/dev/null 2>&1
}

make_identity() {
  echo "Creating a self-signed code-signing certificate: $IDENTITY"
  local tmp
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' RETURN

  # codeSigning EKU is what makes codesign willing to use it. CA:false keeps
  # it from looking like something that can vouch for anything else.
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
    -keyout "$tmp/key.pem" -out "$tmp/cert.pem" \
    -subj "/CN=$IDENTITY" \
    -addext "extendedKeyUsage=codeSigning" \
    -addext "basicConstraints=CA:false" \
    -addext "keyUsage=digitalSignature" >/dev/null 2>&1

  # OpenSSL 3 defaults to AES-256-CBC with a SHA-256 MAC, which Apple's
  # Security framework cannot read: `security import` fails with
  # "MAC verification failed during PKCS12 import (wrong password?)", which
  # is a misleading message for an algorithm it does not support. The legacy
  # 3DES/SHA-1 parameters below are what it does understand. They protect a
  # throwaway local development key for the seconds it exists on disk.
  openssl pkcs12 -export -out "$tmp/id.p12" \
    -inkey "$tmp/key.pem" -in "$tmp/cert.pem" \
    -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1 \
    -passout pass:taocode >/dev/null 2>&1

  # -T /usr/bin/codesign lets codesign use the key without a dialog per build.
  security import "$tmp/id.p12" -k "$KEYCHAIN" -P taocode \
    -T /usr/bin/codesign >/dev/null

  echo "Created. You may be asked for your login password once more below."
}

if have_identity; then
  echo "Identity already present: $IDENTITY"
else
  make_identity
fi

if [ "$IDENTITY_ONLY" -eq 1 ]; then
  security find-certificate -c "$IDENTITY" "$KEYCHAIN" >/dev/null 2>&1 \
    && echo "Identity present and usable by codesign: $IDENTITY"
  exit 0
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/target/release/bundle/macos/Tao Code.app"
CLI="$HOME/.cargo/bin/tao"

signed=0
for target in "$APP" "$CLI"; do
  if [ -e "$target" ]; then
    echo "Signing: $target"
    codesign --force --deep --sign "$IDENTITY" --keychain "$KEYCHAIN" "$target"
    signed=$((signed + 1))
  else
    echo "Skipping (not built): $target"
  fi
done

echo "Signed $signed item(s) as \"$IDENTITY\"."
echo
echo "Next: launch the app, answer the keychain dialog once with Always Allow."
echo "Rebuilds signed with this identity will not ask again."
