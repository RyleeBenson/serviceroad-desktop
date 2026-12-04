#!/usr/bin/env bash
# Mac universal dmg, kept light on the Mac: one release build at a time (a
# second copy refuses to start), low CPU priority, and half the cores.
set -euo pipefail
cd "$(dirname "$0")/.."
LOCK="${TMPDIR:-/tmp}/serviceroad-desktop-build.lock"
if ! mkdir "$LOCK" 2>/dev/null; then
  echo "Another Service Road desktop build is running (lock $LOCK). Wait for it, or remove the lock if none is." >&2
  exit 1
fi
trap 'rmdir "$LOCK"' EXIT
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-$(( $(sysctl -n hw.ncpu) / 2 ))}"
nice -n 15 npx tauri build --target universal-apple-darwin --bundles dmg
