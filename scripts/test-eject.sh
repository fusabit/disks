#!/usr/bin/env bash
# Disk → Eject, end to end, on a fresh GPT test disk image only (no sudo).
#
#   1. A process keeps a file open on the exFAT volume: Eject is refused,
#      names that process, and leaves the image attached and its volumes
#      mounted (nothing forced).
#   2. The process ends: Eject unmounts every volume (the APFS container
#      too) and detaches the image, so hdiutil no longer lists it.
#   3. A disk that is not a disk image is refused with
#      FUSABIT_IMAGES_ONLY=1 (checked by the unit tests in disk-io; this
#      script only ever ejects the test image).
#
# Runs helper/examples/eject.rs (the app's `eject_disk` logic). The image
# file is removed at the end.
#
#   scripts/test-eject.sh

source "$(dirname "$0")/test-disk-common.sh"

cargo build -q -p fusabit-helper --example eject --manifest-path "$REPO_ROOT/Cargo.toml"
EJECT="$REPO_ROOT/target/debug/examples/eject"
HOLDER=""
trap '[[ -n "$HOLDER" ]] && kill "$HOLDER" 2>/dev/null; "$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true' EXIT

[[ -z "$(attached_device)" ]] || "$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null
"$REPO_ROOT/scripts/make-test-disk.sh" >/dev/null
DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "the test disk is not attached"
assert_disk_image "$DEV"
DISK="${DEV#/dev/}"
EXFAT="$(diskutil info -plist "${DISK}s3" | plutil -extract MountPoint raw - 2>/dev/null || true)"
[[ -n "$EXFAT" ]] || die "the exFAT volume is not mounted"

echo "1. A file open on $EXFAT: Eject is refused and names the app"
( exec 3<>"$EXFAT/held-open.txt"; exec sleep 600 ) &
HOLDER=$!
sleep 1
OUT="$("$EJECT" "$DISK" || true)"
echo "   $OUT"
[[ "$OUT" == "in use:"*sleep* ]] || die "expected the busy volume and the app holding it, got: $OUT"
[[ -n "$(attached_device)" ]] || die "the image was detached although it was in use"
mount | grep -q " on $EXFAT " || die "$EXFAT was unmounted (an unmount must never be forced)"

echo "2. The app quits: Eject detaches the image"
kill "$HOLDER"
wait "$HOLDER" 2>/dev/null || true
HOLDER=""
OUT="$("$EJECT" "$DISK")"
echo "   $OUT"
[[ "$OUT" == "ejected" ]] || die "expected ejected, got: $OUT"
[[ -z "$(attached_device)" ]] || die "the image is still attached"
! diskutil list | grep -q "Physical Store ${DISK}s" || die "an APFS container of $DISK is still listed"

echo "OK: Eject names the app that keeps a volume busy, forces nothing, and detaches the image."
