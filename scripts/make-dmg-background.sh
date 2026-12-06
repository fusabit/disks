#!/usr/bin/env bash
# Makes app/src-tauri/dmg-background.tiff, the background of the .dmg
# window (1× and 2× in one TIFF), with scripts/make-dmg-background.swift.
# Run it when the design changes and commit the result; release builds
# only use the committed file.
#
#   scripts/make-dmg-background.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FONTS="$ROOT/app/node_modules/@fontsource"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-dmg-bg.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

swift "$ROOT/scripts/make-dmg-background.swift" "$TMP" \
  "$FONTS/space-grotesk/files/space-grotesk-latin-700-normal.woff" \
  "$FONTS/inter/files/inter-latin-500-normal.woff"
tiffutil -cathidpicheck "$TMP/dmg-background.png" "$TMP/dmg-background@2x.png" \
  -out "$ROOT/app/src-tauri/dmg-background.tiff"
echo "wrote app/src-tauri/dmg-background.tiff"
