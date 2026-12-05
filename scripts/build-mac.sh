#!/usr/bin/env bash
# Mac universal dmg plus the signed update file (.app.tar.gz + .sig), kept
# light on the Mac: one release build at a time (a second copy refuses to
# start), low CPU priority, and half the cores. Copies the release files to
# dist-installers/<version>/.
set -euo pipefail
cd "$(dirname "$0")/.."
LOCK="${TMPDIR:-/tmp}/serviceroad-desktop-build.lock"
if ! mkdir "$LOCK" 2>/dev/null; then
  echo "Another Service Road desktop build is running (lock $LOCK). Wait for it, or remove the lock if none is." >&2
  exit 1
fi
trap 'rmdir "$LOCK"' EXIT
# Official builds sign the update file; the public mirror's config turns the
# update files off, so it builds without the key.
UPDATES="$(node -p "require('./src-tauri/tauri.conf.json').bundle.createUpdaterArtifacts === true")"
[ "$UPDATES" = true ] && source scripts/updater-key.sh
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-$(( $(sysctl -n hw.ncpu) / 2 ))}"
nice -n 15 npx tauri build --target universal-apple-darwin --bundles app,dmg

VER="$(node -p "require('./src-tauri/tauri.conf.json').version")"
B="src-tauri/target/universal-apple-darwin/release/bundle"
OUT="dist-installers/$VER"
mkdir -p "$OUT"
cp "$B/dmg/Service Road_${VER}_universal.dmg" "$OUT/Service.Road_${VER}_universal.dmg"
if [ "$UPDATES" = true ]; then
  cp "$B/macos/Service Road.app.tar.gz" "$OUT/Service.Road_${VER}_universal.app.tar.gz"
  cp "$B/macos/Service Road.app.tar.gz.sig" "$OUT/Service.Road_${VER}_universal.app.tar.gz.sig"
fi
echo "Mac release files in $OUT"
