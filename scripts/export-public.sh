#!/usr/bin/env bash
# Export a clean, single-commit tree for the public download repo.
# It never pushes: it only writes ../serviceroad-desktop-public and makes one
# local commit there. Private history, caches and build output stay behind.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT="${1:-../serviceroad-desktop-public}"

if [ -n "$(git status --porcelain)" ]; then echo "Commit first: the export is taken from HEAD."; exit 1; fi
rm -rf "$OUT" && mkdir -p "$OUT"
git archive HEAD | tar -x -C "$OUT"
# Internal-only paths stay out of the public tree.
rm -rf "$OUT/CLAUDE.md" "$OUT/PROJECT.md" "$OUT/docs" "$OUT/crates" "$OUT/scripts/azure-win" "$OUT/scripts/build-win-azure.sh" "$OUT/scripts/publish-public.sh"
# The Azure build script stays private, so the public build:win builds natively (on Windows).
node -e 'const f=process.argv[1],p=require(f);p.scripts["build:win"]="tauri build --bundles nsis,msi";require("fs").writeFileSync(f,JSON.stringify(p,null,2)+"\n")' "$OUT/package.json"
# Public builds have no update signing key, so they make no update files
# (the official releases still do; a self-built copy still checks them).
node -e 'const f=process.argv[1],c=require(f);c.bundle.createUpdaterArtifacts=false;require("fs").writeFileSync(f,JSON.stringify(c,null,2)+"\n")' "$OUT/src-tauri/tauri.conf.json"

# Scrub check: no secrets, keys or personal addresses may leave.
if grep -rIlE --exclude=export-public.sh -- '-----BEGIN [A-Z ]*PRIVATE KEY|AccountKey=|sv=20[0-9]{2}-|@gmail\.com|\.dev\.vars|kv-solutions|sr-solutions-pg' "$OUT"; then
  echo "Scrub check failed on the files above. Nothing was committed."; exit 1
fi

cd "$OUT"
git init -q -b main
git add -A
GIT_AUTHOR_NAME="Service Road" GIT_AUTHOR_EMAIL="noreply@serviceroad.ca" \
GIT_COMMITTER_NAME="Service Road" GIT_COMMITTER_EMAIL="noreply@serviceroad.ca" \
  git commit -q -m "Service Road desktop $(node -p "require('./package.json').version")"
echo "Public tree ready at $(pwd) (one commit, no remote)."
