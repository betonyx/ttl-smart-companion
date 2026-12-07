#!/usr/bin/env bash
# TTL Smart Companion — Low-RAM Browser Bridge Launcher (Linux/macOS)
# Usage: ./scripts/launch-browser-bridge.sh "@creator" [./data]
set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <@handle> [data_dir]" >&2
  exit 1
fi

HANDLE="${1#@}"
DATA_DIR="${2:-./data}"
mkdir -p "$DATA_DIR"
ABS_DATA="$(cd "$DATA_DIR" && pwd)"
PROFILE_DIR="$ABS_DATA/browser_bot"
EXT_DIR="$ABS_DATA/addons/browser-bridge-ext"
if [[ ! -d "$EXT_DIR" ]]; then
  SCRIPT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  EXT_DIR="$SCRIPT_ROOT/addons/browser-bridge-ext"
fi

BROWSER=""
for bin in google-chrome chromium chromium-browser microsoft-edge; do
  if command -v "$bin" >/dev/null 2>&1; then
    BROWSER="$bin"
    break
  fi
done
if [[ -z "$BROWSER" ]]; then
  echo "Error: No Chromium-based browser found on PATH." >&2
  exit 1
fi

exec "$BROWSER" \
  "--app=https://www.tiktok.com/@${HANDLE}/live" \
  "--user-data-dir=${PROFILE_DIR}" \
  "--load-extension=${EXT_DIR}" \
  "--disable-extensions-except=${EXT_DIR}"
