#!/usr/bin/env bash
# TTL Smart Companion — Linux Portable Release Packager (x86_64)
# Usage: ./scripts/package-release.sh [2.1.0]
set -euo pipefail

VERSION="${1:-2.1.0}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

echo "Building release binaries (ttl-app + 5 Rust starter addons)..."
cargo build --release \
  -p ttl-app \
  -p vrchat-osc \
  -p stream-control \
  -p local-economy \
  -p spotify-queue \
  -p live-buddies

DIST_ROOT="$REPO_ROOT/dist"
STAGE_NAME="ttl-smart-companion-v${VERSION}-linux-x86_64"
STAGE_DIR="$DIST_ROOT/$STAGE_NAME"
rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR/data/addons"

cp "target/release/ttl-app" "$STAGE_DIR/ttl-app"
chmod +x "$STAGE_DIR/ttl-app"
cp "LICENSE" "$STAGE_DIR/LICENSE"
[[ -f "README.md" ]] && cp "README.md" "$STAGE_DIR/README.md"

BINARY_ADDONS=(vrchat-osc stream-control local-economy spotify-queue live-buddies)
for id in "${BINARY_ADDONS[@]}"; do
  DST="$STAGE_DIR/data/addons/$id"
  mkdir -p "$DST"
  cp "addons/$id/manifest.json" "$DST/manifest.json"
  cp "target/release/$id" "$DST/$id"
  chmod +x "$DST/$id"
  if [[ -d "addons/$id/overlays" ]]; then
    cp -r "addons/$id/overlays" "$DST/overlays"
  fi
done

LOCALE_DST="$STAGE_DIR/data/addons/ja-zh-locales"
mkdir -p "$LOCALE_DST"
cp "addons/ja-zh-locales/manifest.json" "$LOCALE_DST/manifest.json"
cp -r "addons/ja-zh-locales/locales" "$LOCALE_DST/locales"

# Lightweight Chromium MV3 Live Center Browser Bridge extension v2.0.0 (clean bundle, no _metadata)
EXT_DST="$STAGE_DIR/data/addons/browser-bridge-ext"
mkdir -p "$EXT_DST"
for f in manifest.json background.js content.js popup.html popup.js rules.json; do
  cp "addons/browser-bridge-ext/$f" "$EXT_DST/$f"
done

# Optional Python bridge & Browser Bridge launcher scripts (./data/scripts/)
mkdir -p "$STAGE_DIR/data/scripts"
cp "scripts/tiktok_bridge.py" "$STAGE_DIR/data/scripts/tiktok_bridge.py"
cp "scripts/launch-browser-bridge.ps1" "$STAGE_DIR/data/scripts/launch-browser-bridge.ps1"
cp "scripts/launch-browser-bridge.sh" "$STAGE_DIR/data/scripts/launch-browser-bridge.sh"
chmod +x "$STAGE_DIR/data/scripts/launch-browser-bridge.sh"

ARCHIVE="$DIST_ROOT/${STAGE_NAME}.tar.gz"
tar -C "$DIST_ROOT" -czf "$ARCHIVE" "$STAGE_NAME"
sha256sum "$ARCHIVE" > "${ARCHIVE}.sha256"

echo "Packaged portable release: $ARCHIVE"
cat "${ARCHIVE}.sha256"
