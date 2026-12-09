#!/usr/bin/env bash
# Builds the release app and the final .dmg for macOS (Apple Silicon).
#
#   scripts/build-mac.sh
#
# Result: target/release/bundle/dmg/Fusabit Disks_<version>_aarch64.dmg, a
# drag-to-Applications window with the app icon, holding "Fusabit Disks.app"
# with the helper (Contents/Helpers/fusabit-helper) and the file-system tools
# (Contents/Helpers/fs-tools/) inside. Then checks the result: the app,
# started from a copy outside this repository with an empty environment,
# must find the helper and every tool inside its own bundle.
#
# Needs Rust, Node and the Xcode command-line tools on the *build* machine
# only. Needs no sudo and touches no disk or disk image.
# (Tauri styles the .dmg window through Finder, so a build may flash a Finder
# window for a moment.)

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
cd "$ROOT"

die() { echo "error: $*" >&2; exit 1; }

[[ "$(uname -s)" == Darwin ]] || die "this script builds the macOS app"
[[ "$(uname -m)" == arm64 ]] || die "build on an Apple Silicon Mac (the tools are built for arm64)"
command -v cargo >/dev/null || die "Rust (cargo) is not installed"
command -v npm >/dev/null || die "Node (npm) is not installed"
[[ -f assets/app-icon.png ]] || die "assets/app-icon.png is missing"

cd app
[[ -d node_modules ]] || npm ci

# The icon formats are committed (made with `npx tauri icon
# assets/app-icon.png`); never the default Tauri icon.
[[ -f src-tauri/icons/icon.icns ]] || die "app/src-tauri/icons/icon.icns is missing"

echo "Building the release app and the .dmg (tools, helper, app)…"
MACOSX_DEPLOYMENT_TARGET=13.0 npm run tauri build -- --bundles app,dmg
cd "$ROOT"

BUNDLE="$ROOT/target/release/bundle"
APP="$BUNDLE/macos/Fusabit Disks.app"
DMG="$(ls -t "$BUNDLE"/dmg/*.dmg 2>/dev/null | head -1 || true)"
[[ -d "$APP" ]] || die "the app was not built: $APP"
[[ -n "$DMG" && -f "$DMG" ]] || die "the .dmg was not built"

echo
echo "Checking the bundle…"
for f in Contents/MacOS/fusabit-disks Contents/Helpers/fusabit-helper \
  Contents/Helpers/fs-tools/{mke2fs,e2fsck,resize2fs,tune2fs,mkntfs,ntfsresize,ntfsfix,ntfslabel,fatresize} \
  Contents/Resources/icon.icns Contents/Resources/LICENSE Contents/Resources/third-party/NOTICES.md \
  Contents/Resources/third-party/licenses/app-dependencies.txt; do
  [[ -e "$APP/$f" ]] || die "missing in the app: $f"
done
# Every licence text and patch NOTICES.md links to is in the app too.
for f in $(grep -oE '\((licenses|patches)/[^)]+\)' "$ROOT/third-party/NOTICES.md" | tr -d '()' | sort -u); do
  [[ -e "$APP/Contents/Resources/third-party/$f" ]] || die "missing in the app: third-party/$f (named in NOTICES.md)"
done
for f in Contents/MacOS/fusabit-disks Contents/Helpers/fusabit-helper "Contents/Helpers/fs-tools/"*; do
  [[ -x "$APP/$f" && ! -d "$APP/$f" ]] || continue
  [[ "$(lipo -archs "$APP/$f")" == arm64 ]] || die "$f is not arm64 only"
  # Only system libraries: nothing from Homebrew or this machine.
  if otool -L "$APP/$f" | tail -n +2 | awk '{print $1}' | grep -vE '^(/usr/lib/|/System/Library/)' | grep -q .; then
    die "$f links a library outside macOS: $(otool -L "$APP/$f" | tail -n +2 | awk '{print $1}' | grep -vE '^(/usr/lib/|/System/Library/)' | head -3)"
  fi
  minos="$(vtool -show-build "$APP/$f" 2>/dev/null | awk '/minos/ {print $2; exit}')"
  [[ -z "$minos" || "${minos%%.*}" -le 13 ]] || die "$f needs macOS $minos; the minimum is 13"
done
echo "ok: files present, arm64, system libraries only, macOS 13 or older"
[[ "$(plutil -extract LSApplicationCategoryType raw "$APP/Contents/Info.plist")" == public.app-category.utilities ]] \
  || die "Info.plist has no LSApplicationCategoryType public.app-category.utilities"
echo "ok: Info.plist lists the app under Utilities"

# The installed app must work alone: copy it where nothing of the repository
# is near, start it with an empty environment, and ask it where its helper
# and tools are. Release builds have no fallback to the repository or PATH.
CHECK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-appcheck.XXXXXX")"
trap 'rm -rf "$CHECK"' EXIT
ditto "$APP" "$CHECK/Fusabit Disks.app"
env -i "$CHECK/Fusabit Disks.app/Contents/MacOS/fusabit-disks" --self-check \
  || die "the app does not find its helper and tools inside its own bundle"

# The dmg: opens, holds the app and the Applications link, volume icon set.
MNT="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-dmg.XXXXXX")"
trap 'hdiutil detach -quiet "$MNT" >/dev/null 2>&1 || true; rm -rf "$CHECK" "$MNT"' EXIT
hdiutil attach -quiet -readonly -nobrowse -noverify -mountpoint "$MNT" "$DMG" >/dev/null
[[ -d "$MNT/Fusabit Disks.app" ]] || die "the .dmg does not hold Fusabit Disks.app"
[[ -L "$MNT/Applications" ]] || die "the .dmg has no Applications shortcut"
[[ -f "$MNT/.VolumeIcon.icns" ]] || die "the .dmg has no volume icon"
cmp -s "$MNT/.VolumeIcon.icns" "$ROOT/app/src-tauri/icons/icon.icns" \
  || die "the volume icon is not the Fusabit icon (app/src-tauri/icons/icon.icns)"
# Finder shows .VolumeIcon.icns only with the "custom icon" flag (0x0400 in
# the Finder flags, byte 8 of com.apple.FinderInfo) on the volume.
flags="$(xattr -px com.apple.FinderInfo "$MNT" 2>/dev/null | tr -d ' \n' | cut -c17-18)"
[[ -n "$flags" && $((0x$flags & 0x04)) -ne 0 ]] || die "the volume's custom-icon flag is not set"
[[ -f "$MNT/.background/dmg-background.tiff" ]] || die "the .dmg window has no background image"
echo "ok: .dmg holds the app, an Applications shortcut, the Fusabit volume icon and the background"

echo
echo "Done:"
echo "  $DMG"
echo "  $APP"
