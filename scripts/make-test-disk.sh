#!/usr/bin/env bash
# Creates and attaches a 2 GB GPT disk image for testing Fusabit Disks:
#   APFS  "Test APFS"   600 MB
#   exFAT "Test exFAT"  500 MB
#   FAT32 "TEST FAT32"  400 MB
#   the rest is left unallocated.
# The image lives in scratch/ (git-ignored). No sudo needed.
# Remove it with scripts/remove-test-disk.sh.

source "$(dirname "$0")/test-disk-common.sh"

mkdir -p "$SCRATCH_DIR"

if [[ -n "$(attached_device)" ]]; then
  die "the test disk is already attached ($(attached_device)); run scripts/remove-test-disk.sh first"
fi
if [[ -e "$IMAGE" ]]; then
  die "$IMAGE already exists; run scripts/remove-test-disk.sh first"
fi

echo "Creating $IMAGE (2 GB)…"
hdiutil create -quiet -size 2g -type UDIF -layout NONE "$IMAGE"

echo "Attaching it without mounting…"
hdiutil attach -quiet -nomount -noverify -noautofsck "$IMAGE"
DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "could not find the device for $IMAGE"
assert_disk_image "$DEV"

echo "Partitioning $DEV (the disk image only)…"
diskutil partitionDisk "$DEV" 4 GPT \
  APFS "Test APFS" 600M \
  ExFAT "Test exFAT" 500M \
  FAT32 "TEST FAT32" 400M \
  "Free Space" "%noformat%" R

echo
echo "Test disk ready: $DEV (image: $IMAGE)"
diskutil list "$DEV"
