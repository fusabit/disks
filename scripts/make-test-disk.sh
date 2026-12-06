#!/usr/bin/env bash
# Creates and attaches a 3 GB disk image for testing Fusabit Disks.
#
# Default (GPT):
#   APFS  "Test APFS"   600 MB
#   exFAT "Test exFAT"  500 MB
#   FAT32 "TEST FAT32"  400 MB
#   ext4  "TEST-EXT4"   300 MB   (bundled mke2fs)
#   NTFS  "Test NTFS"   300 MB   (bundled mkntfs)
#   the rest is left unallocated.
#
# With --mbr (an MBR disk, e.g. for "Check Disk for Errors"):
#   FAT32 "MBR FAT32"   400 MB
#   exFAT "MBR exFAT"   400 MB
#   ext4  "MBR-EXT4"    300 MB
#   NTFS  "MBR NTFS"    300 MB
#   the rest is left unallocated.
#
# ext4 and NTFS are made with the tools from scripts/build-fs-tools.sh
# (built first if needed). The image lives in scratch/ (git-ignored). No
# sudo needed. Remove it with scripts/remove-test-disk.sh.

source "$(dirname "$0")/test-disk-common.sh"

SCHEME=GPT
case "${1:-}" in
  "") ;;
  --mbr) SCHEME=MBR ;;
  *) die "usage: $0 [--mbr]" ;;
esac

mkdir -p "$SCRATCH_DIR"

if [[ -n "$(attached_device)" ]]; then
  die "the test disk is already attached ($(attached_device)); run scripts/remove-test-disk.sh first"
fi
if [[ -e "$IMAGE" ]]; then
  die "$IMAGE already exists; run scripts/remove-test-disk.sh first"
fi

"$REPO_ROOT/scripts/build-fs-tools.sh" >/dev/null
TOOLS="$REPO_ROOT/target/fs-tools/bin"

echo "Creating $IMAGE (3 GB)…"
hdiutil create -quiet -size 3g -type UDIF -layout NONE "$IMAGE"

echo "Attaching it without mounting…"
hdiutil attach -quiet -nomount -noverify -noautofsck "$IMAGE"
DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "could not find the device for $IMAGE"
assert_disk_image "$DEV"

echo "Partitioning $DEV (the disk image only, $SCHEME)…"
if [[ "$SCHEME" == GPT ]]; then
  diskutil partitionDisk "$DEV" 6 GPT \
    APFS "Test APFS" 600M \
    ExFAT "Test exFAT" 500M \
    FAT32 "TEST FAT32" 400M \
    "%Linux Filesystem%" "%noformat%" 300M \
    "%Microsoft Basic Data%" "%noformat%" 300M \
    "Free Space" "%noformat%" R
  EXT_NAME="TEST-EXT4"
  NTFS_NAME="Test NTFS"
else
  diskutil partitionDisk "$DEV" 5 MBR \
    FAT32 "MBR FAT32" 400M \
    ExFAT "MBR exFAT" 400M \
    "%Linux%" "%noformat%" 300M \
    "%Windows_NTFS%" "%noformat%" 300M \
    "Free Space" "%noformat%" R
  EXT_NAME="MBR-EXT4"
  NTFS_NAME="MBR NTFS"
fi

# Find the two unformatted partitions by type (macOS may add an EFI
# partition first, so their numbers vary).
EXT="" NTFS=""
for p in $(diskutil list "$DEV" | grep -oE "${DEV#/dev/}s[0-9]+$"); do
  info="$(diskutil info -plist "$p")"
  content="$(plutil -extract Content raw - <<<"$info" 2>/dev/null || true)"
  # The %noformat% partitions are the ones without a volume name.
  name="$(plutil -extract VolumeName raw - <<<"$info" 2>/dev/null || true)"
  [[ -n "$name" ]] && continue
  case "$content" in
    "Linux Filesystem" | Linux) EXT="/dev/$p" ;;
    "Microsoft Basic Data" | Windows_NTFS) NTFS="/dev/$p" ;;
  esac
done
[[ -n "$EXT" && -n "$NTFS" ]] || die "could not find the ext4 and NTFS partitions"

# Only slices of the disk image itself.
for p in "$EXT" "$NTFS"; do
  [[ "$p" =~ ^${DEV}s[0-9]+$ ]] || die "unexpected partition $p"
done

echo "Making ext4 on $EXT and NTFS on $NTFS…"
diskutil unmountDisk quiet "$DEV" >/dev/null 2>&1 || true
"$TOOLS/mke2fs" -F -q -t ext4 -L "$EXT_NAME" "/dev/r${EXT#/dev/}"
start=$(plutil -extract PartitionMapPartitionOffset raw - <<<"$(diskutil info -plist "$NTFS")")
"$TOOLS/mkntfs" -Q -F -s 512 -p $((start / 512)) -H 255 -S 63 -L "$NTFS_NAME" "$NTFS" >/dev/null
diskutil mountDisk "$DEV" >/dev/null 2>&1 || true

echo
echo "Test disk ready: $DEV (image: $IMAGE)"
diskutil list "$DEV"
