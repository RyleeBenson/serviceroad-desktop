#!/usr/bin/env bash
# After both builds: signs the Windows installers for the updater and writes
# latest.json, the file installed apps check (0.1.7 and later). Upload
# latest.json and every .sig with the installers to the GitHub release: the
# apps read https://github.com/RyleeBenson/serviceroad-desktop/releases/latest/download/latest.json
#
#   scripts/release-updates.sh <version> ["notes"] [base-url]
#
# base-url defaults to the GitHub release download folder for v<version>;
# pass another for a local test server.
set -euo pipefail
cd "$(dirname "$0")/.."
VER="${1:?version, e.g. 0.1.7}"
NOTES="${2:-Service Road $VER. See the release notes on GitHub.}"
BASE="${3:-https://github.com/RyleeBenson/serviceroad-desktop/releases/download/v$VER}"
DIR="dist-installers/$VER"
MAC="$DIR/Service.Road_${VER}_universal.app.tar.gz"
EXE="$DIR/Service.Road_${VER}_x64-setup.exe"
MSI="$DIR/Service.Road_${VER}_x64_en-US.msi"
[ -f "$MAC" ] && [ -f "$MAC.sig" ] || { echo "Missing $MAC(.sig): run scripts/build-mac.sh first." >&2; exit 1; }
[ -f "$EXE" ] || { echo "Missing $EXE: run npm run build:win and copy the installers into $DIR." >&2; exit 1; }
source scripts/updater-key.sh
for f in "$EXE" "$MSI"; do
  [ -f "$f" ] || continue
  if [ ! -f "$f.sig" ] || [ "$f" -nt "$f.sig" ]; then
    env -u TAURI_SIGNING_PRIVATE_KEY npx tauri signer sign -f "$KEY" --app-version "$VER" "$f" >/dev/null
  fi
done
python3 - "$VER" "$NOTES" "$BASE" "$MAC" "$EXE" "$MSI" > "$DIR/latest.json" <<'PY'
import json, os, sys, datetime
ver, notes, base, mac, exe, msi = sys.argv[1:]
def entry(f):
    return {"url": f"{base}/{os.path.basename(f)}", "signature": open(f + ".sig").read().strip()}
p = {"darwin-aarch64": entry(mac), "darwin-x86_64": entry(mac), "windows-x86_64": entry(exe), "windows-x86_64-nsis": entry(exe)}
if os.path.exists(msi):
    p["windows-x86_64-msi"] = entry(msi)
print(json.dumps({"version": ver, "notes": notes,
                  "pub_date": datetime.datetime.now(datetime.timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z"),
                  "platforms": p}, indent=2))
PY
echo "Wrote $DIR/latest.json for $VER ($(python3 -c "import json,sys;print(', '.join(json.load(open(sys.argv[1]))['platforms']))" "$DIR/latest.json"))."
