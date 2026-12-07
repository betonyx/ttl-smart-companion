#!/usr/bin/env bash
# TTL Smart Companion — Low-RAM Browser Bridge Launcher (Linux/macOS)
# Usage: ./scripts/launch-browser-bridge.sh [url_or_@handle] [data_dir]
set -euo pipefail

DEFAULT_URL="https://livecenter.tiktok.com/live_monitor?apply_mode=11"
TARGET_ARG="${1:-}"
DATA_DIR="${2:-./data}"

if [[ -z "$TARGET_ARG" ]]; then
  TARGET_URL="$DEFAULT_URL"
elif [[ "$TARGET_ARG" == http://* || "$TARGET_ARG" == https://* ]]; then
  TARGET_URL="$TARGET_ARG"
else
  HANDLE="${TARGET_ARG#@}"
  TARGET_URL="https://www.tiktok.com/@${HANDLE}/live"
fi

mkdir -p "$DATA_DIR"
ABS_DATA="$(cd "$DATA_DIR" && pwd)"
PROFILE_DIR="$ABS_DATA/browser_bot"
EXT_DIR="$ABS_DATA/addons/browser-bridge-ext"
if [[ ! -d "$EXT_DIR" ]]; then
  SCRIPT_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  EXT_DIR="$SCRIPT_ROOT/addons/browser-bridge-ext"
fi

BROWSER=""
for bin in brave-browser brave microsoft-edge google-chrome chromium chromium-browser; do
  if command -v "$bin" >/dev/null 2>&1; then
    BROWSER="$bin"
    break
  fi
done

if [[ -z "$BROWSER" ]]; then
  for app_bin in \
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser" \
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge" \
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"; do
    if [[ -x "$app_bin" ]]; then
      BROWSER="$app_bin"
      break
    fi
  done
fi

if [[ -z "$BROWSER" ]]; then
  echo "Error: No Chromium-based browser (Brave, Edge, Chrome, or Chromium) found." >&2
  exit 1
fi

exec "$BROWSER" \
  "--app=${TARGET_URL}" \
  "--user-data-dir=${PROFILE_DIR}" \
  "--load-extension=${EXT_DIR}" \
  "--disable-extensions-except=${EXT_DIR}"
