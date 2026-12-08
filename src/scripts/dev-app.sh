#!/bin/bash
# Builds Typist Dev (ink.yelly.typist.dev, data in TypistDev) as a debug app, or with --release
# Typist (ink.yelly.typist, data in Typist) as a release app, and signs it with the certificate
# named in scripts/signing.local. macOS ties an Accessibility grant to the signature's designated
# requirement; with an ad-hoc signature that is the code hash, so every rebuild lost the grant.
# With one certificate it is "this bundle id, signed by this certificate", which every later build
# meets.
#
#   scripts/dev-app.sh            build Typist Dev, sign, print the app's path
#   scripts/dev-app.sh --release  build Typist, sign, print the app's path
#
# scripts/signing.local (untracked; copy scripts/signing.local.example) names the identity's SHA-1,
# the keychain that holds it, the login keychain item holding that keychain's password, and the
# lock path shared with any other app signed by the same certificate. This script only reads the
# keychain; it never changes it or the certificate. The keychain is on the user search list only
# while codesign runs: a locked custom keychain on the list deadlocked WindowServer at login, so a
# trap puts the list back to login.keychain-db alone and locks the keychain, also on failure.
# Never run show-keychain-info, dump-keychain or find-identity on the signing keychain outside the
# signing step: on a locked keychain they put an unlock dialog on screen.
set -euo pipefail

HERE="$(cd "$(dirname "$0")/.." && pwd)"
LOCAL="$HERE/scripts/signing.local"
if [ ! -f "$LOCAL" ]; then
  echo "missing $LOCAL: copy scripts/signing.local.example to it and fill in this Mac's signing values" >&2
  exit 78
fi
# shellcheck source=/dev/null
. "$LOCAL"
for v in SIGN_IDENTITY SIGN_KEYCHAIN SIGN_KEYCHAIN_PASSWORD_ITEM SIGN_LOCK; do
  if [ -z "${!v:-}" ]; then
    echo "$LOCAL does not set $v" >&2
    exit 78
  fi
done
KC="$SIGN_KEYCHAIN"
LOGIN="$HOME/Library/Keychains/login.keychain-db"

cd "$HERE/src-tauri"
if [ "${1:-}" = "--release" ]; then
  cargo tauri build --bundles app --no-sign >&2
  APP="$HERE/src-tauri/target/release/bundle/macos/Typist.app"
else
  cargo tauri build --debug --bundles app --no-sign \
    --config '{"productName":"Typist Dev","identifier":"ink.yelly.typist.dev"}' >&2
  APP="$HERE/src-tauri/target/debug/bundle/macos/Typist Dev.app"
fi

# One signed build at a time, shared with any other app signed by this certificate (it must use
# the same SIGN_LOCK path): a build that ends takes the keychain off the list, which would make
# another build's codesign fail half way.
LOCK="$SIGN_LOCK"
waited=0
until mkdir "$LOCK" 2>/dev/null; do
  owner="$(cat "$LOCK/pid" 2>/dev/null || true)"
  if [ -n "$owner" ] && ! kill -0 "$owner" 2>/dev/null; then
    rm -rf "$LOCK"
    continue
  fi
  if [ "$waited" -ge 3600 ]; then
    echo "another signed build has held $LOCK for an hour; giving up" >&2
    exit 75
  fi
  [ "$waited" = 0 ] && echo "waiting for another signed build to finish ($LOCK)" >&2
  sleep 5
  waited=$((waited + 5))
done
echo $$ > "$LOCK/pid"

restore() {
  security list-keychains -d user -s "$LOGIN"
  security lock-keychain "$KC" 2>/dev/null || true
  echo "keychain search list: $(security list-keychains -d user | tr -d ' "' | tr '\n' ' ')" >&2
  rm -rf "$LOCK"
}
trap restore EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

PW="$(security find-generic-password -a "$USER" -s "$SIGN_KEYCHAIN_PASSWORD_ITEM" -w "$LOGIN")"
security list-keychains -d user -s "$LOGIN" "$KC"
# shortcut: -p puts the password on this process's argv for a moment (local only); unlock-keychain
# has no stdin option.
security unlock-keychain -p "$PW" "$KC"
unset PW
# Inside out: the helper first, then the app that holds it.
codesign --force --timestamp=none --sign "$SIGN_IDENTITY" "$APP/Contents/MacOS/typist-helper"
codesign --force --timestamp=none --sign "$SIGN_IDENTITY" "$APP"
codesign --verify --strict "$APP"
echo "$APP"
