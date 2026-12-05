#!/usr/bin/env bash
# Sourced by the release scripts: points Tauri at the update signing key.
# The key and its password live in ~/.tauri (mode 600) with a copy in the
# team's Key Vault (names in docs/RELEASING.md). Never printed, never in git.
KEY="${SR_UPDATER_KEY:-$HOME/.tauri/serviceroad-updater.key}"
PWF="${SR_UPDATER_PASSWORD_FILE:-$HOME/.tauri/serviceroad-updater.password}"
if [ ! -f "$KEY" ] || [ ! -f "$PWF" ]; then
  echo "Update signing key not found ($KEY and its password file). Restore both from the Key Vault first (docs/RELEASING.md)." >&2
  exit 1
fi
export TAURI_SIGNING_PRIVATE_KEY="$KEY"
TAURI_SIGNING_PRIVATE_KEY_PASSWORD="$(cat "$PWF")"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD
