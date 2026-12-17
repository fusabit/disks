#!/usr/bin/env bash
# New partition tables and partitions that fill the disk, on the test disk
# image only (no sudo: attached images belong to the user). Needs the test
# disk from scripts/make-test-disk.sh; it erases that image's partitions,
# so make a fresh one afterwards if you need the original layout.
#
# For every file system we can create (APFS on GPT only):
#   1. one queue: new GPT (and MBR) table + one partition filling the disk.
#      The table must be empty (no EFI System partition), the partition
#      must start at 1 MiB with exactly the planned size, hold the file
#      system (its signature on disk), have a fitting partition type, and
#      be mounted and known to macOS (except ext2/3/4, which macOS can't
#      mount); FAT16 as large as it can be (core's FAT16_MAX_SIZE,
#      2,147,401,728 bytes: 65,524 clusters of 32 KiB);
#   2. the bug from a USB stick: `diskutil eraseDisk` leaves an EFI System
#      partition at 20 KB; one queue deletes it and creates one partition
#      filling the disk at 1 MiB. Same checks.
# Every helper run must end with every step done (the helper checks each
# step's real result against the plan).
#
# Every request sets imagesOnly and the helper runs with
# FUSABIT_IMAGES_ONLY=1.

source "$(dirname "$0")/test-disk-common.sh"

DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "the test disk is not attached; run scripts/make-test-disk.sh first"
assert_disk_image "$DEV"
DISK="${DEV#/dev/}"

cargo build -q -p fusabit-helper --manifest-path "$REPO_ROOT/Cargo.toml"
HELPER="$REPO_ROOT/target/debug/fusabit-helper"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-new-table-test.XXXXXX")"
chmod 700 "$WORK"
trap 'rm -rf "$WORK"' EXIT

MIB=1048576
# core::ops::FAT16_MAX_SIZE: 65,524 clusters of 32 KiB, the largest FAT16.
FAT16_MAX=2147401728
SIZE="$(plutil -extract TotalSize raw - <<<"$(diskutil info -plist "$DISK")")"

run_helper() {
  local name="$1" json="$2" status=0
  printf '%s' "$json" >"$WORK/$name.json"
  FUSABIT_IMAGES_ONLY=1 "$HELPER" --request "$WORK/$name.json" --events "$WORK/$name.events" \
    2>"$WORK/$name.err" >/dev/null || status=$?
  [[ $status -eq 0 ]] || die "$name: helper exit $status: $(cat "$WORK/$name.events")"
  grep -q '"type":"finished".*"error":null' "$WORK/$name.events" ||
    die "$name: did not finish cleanly: $(cat "$WORK/$name.events")"
}

info() { diskutil info -plist "$1"; }
field() { plutil -extract "$2" raw - <<<"$(info "$1")" 2>/dev/null || true; }

# The largest new partition the app offers in the free space of an empty
# table (ops::max_new_partition_size): GPT keeps 34 blocks in front and 33
# at the end, MBR one block in front.
fill_size() {
  local reserved=$((34 * 512 + 33 * 512))
  [[ "$1" == mbr ]] && reserved=512
  echo $(((SIZE - reserved - MIB) / MIB * MIB))
}

# The file system's own signature at the start of the partition (read-only).
signature_ok() {
  local part="$1" fs="$2" hex
  hex="$(dd if="/dev/r$part" bs=4096 count=1 2>/dev/null | xxd -p | tr -d '\n')"
  case "$fs" in
    ntfs) [[ "${hex:6:16}" == "$(printf 'NTFS    ' | xxd -p)" ]] ;;
    exfat) [[ "${hex:6:16}" == "$(printf 'EXFAT   ' | xxd -p)" ]] ;;
    fat32) [[ "${hex:164:16}" == "$(printf 'FAT32   ' | xxd -p)" ]] ;;
    fat16) [[ "${hex:108:16}" == "$(printf 'FAT16   ' | xxd -p)" ]] ;;
    hfsPlus) [[ "${hex:2048:4}" == "482b" || "${hex:2048:4}" == "4858" ]] ;;
    apfs) [[ "${hex:64:8}" == "$(printf 'NXSB' | xxd -p)" ]] ;;
    ext4) [[ "${hex:2160:4}" == "53ef" ]] && (( 0x${hex:2240:2} & 0x40 )) ;;
    ext3) [[ "${hex:2160:4}" == "53ef" ]] && (( 0x${hex:2232:2} & 0x4 )) && ! (( 0x${hex:2240:2} & 0x40 )) ;;
    ext2) [[ "${hex:2160:4}" == "53ef" ]] && ! (( 0x${hex:2232:2} & 0x4 )) && ! (( 0x${hex:2240:2} & 0x40 )) ;;
  esac
}

# macOS's name for the file system (FilesystemType), "" for ext4.
macos_fs() {
  case "$1" in
    ntfs) echo ntfs ;; exfat) echo exfat ;; fat32 | fat16) echo msdos ;;
    hfsPlus) echo hfs ;; apfs) echo apfs ;; ext*) echo "" ;;
  esac
}

# Exactly one partition, at 1 MiB, $2 bytes, holding $1; table $3.
check_result() {
  local fs="$1" size="$2" scheme="$3" what="$4" parts p content
  parts="$(diskutil list "$DISK" | grep -oE "${DISK}s[0-9]+$" || true)"
  [[ "$(wc -w <<<"$parts")" -eq 1 ]] || die "$what: expected one partition, found: $parts"
  p="$parts"
  [[ "$(field "$DISK" Content)" == "$scheme" ]] || die "$what: table is $(field "$DISK" Content)"
  [[ "$(field "$p" PartitionMapPartitionOffset)" == "$MIB" ]] ||
    die "$what: starts at $(field "$p" PartitionMapPartitionOffset), not 1 MiB"
  [[ "$(field "$p" Size)" == "$size" ]] || die "$what: size $(field "$p" Size), planned $size"
  signature_ok "$p" "$fs" || die "$what: no $fs signature on $p"
  if [[ "$fs" == ext* ]]; then
    content="$(field "$p" Content)"
    [[ "$content" == Linux* ]] || die "$what: partition type $content"
  elif [[ "$fs" == apfs ]]; then
    # The physical store: macOS names its container and mounts its volume.
    local c
    c="$(field "$p" APFSContainerReference)"
    [[ -n "$c" ]] || die "$what: $p is not an APFS physical store"
    diskutil list "$c" | grep -q "APFS Volume" || die "$what: $c has no volume"
  else
    [[ "$(field "$p" FilesystemType)" == "$(macos_fs "$fs")" ]] ||
      die "$what: macOS reports \"$(field "$p" FilesystemType)\", not $(macos_fs "$fs")"
    [[ "$(field "$p" MountPoint)" == /Volumes/* ]] || die "$what: $p is not mounted"
  fi
  grep -q "\"step\":1,\"state\":\"done\"" "$WORK/$what.events" || die "$what: step 2 not done"
  echo "ok: $what ($p, $(field "$p" Content))"
}

for scheme in gpt mbr; do
  SCHEME="$(tr a-z A-Z <<<"$scheme")"
  content=GUID_partition_scheme
  [[ $scheme == mbr ]] && content=FDisk_partition_scheme
  size="$(fill_size "$scheme")"
  for fs in apfs hfsPlus exfat fat32 fat16 ext4 ext3 ext2 ntfs; do
    [[ $scheme == mbr && $fs == apfs ]] && continue
    name="new-$scheme-$fs"
    size="$(fill_size "$scheme")"
    # FAT16 takes at most 2 GiB (core's limit): as large as it can be.
    [[ $fs == fat16 ]] && (( size > FAT16_MAX )) && size=$FAT16_MAX
    run_helper "$name" "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[
      {\"kind\":\"newPartitionTable\",\"disk\":\"$DISK\",\"scheme\":\"$scheme\"},
      {\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$MIB,\"size\":$size,\"fs\":\"$fs\",\"name\":\"\"}]}"
    grep -q "erased all partitions and wrote a new $SCHEME partition table" "$WORK/$name.events" ||
      die "$name: report text: $(grep changed "$WORK/$name.events" | head -1)"
    check_result "$fs" "$size" "$content" "$name"
  done
done

# An empty MBR on its own: macOS lists no partition table for it, so the
# next Apply finds it by reading sector 0.
name=mbr-alone
run_helper "$name" "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[
  {\"kind\":\"newPartitionTable\",\"disk\":\"$DISK\",\"scheme\":\"mbr\"}]}"
[[ -z "$(diskutil list "$DISK" | grep -oE "${DISK}s[0-9]+$" || true)" ]] || die "$name: partitions left"
grep -q '"emptyMbr":true' "$WORK/$name.events" || die "$name: the helper did not report the empty MBR"
name=mbr-then-create
size="$(fill_size mbr)"
run_helper "$name" "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[
  {\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":512,\"size\":$size,\"fs\":\"exfat\",\"name\":\"\"}]}"
cp "$WORK/$name.events" "$WORK/$name.events.0"
# check_result looks for step 2; this queue has one step.
sed -i '' 's/"step":0,"state":"done"/"step":1,"state":"done"/' "$WORK/$name.events"
check_result exfat "$size" FDisk_partition_scheme "$name"

# The USB stick: diskutil's EFI System partition deleted, one partition
# filling the disk in its place.
size="$(fill_size gpt)"
for fs in apfs hfsPlus exfat fat32 fat16 ext4 ext3 ext2 ntfs; do
  size="$(fill_size gpt)"
  [[ $fs == fat16 ]] && (( size > FAT16_MAX )) && size=$FAT16_MAX
  diskutil unmountDisk "$DISK" >/dev/null
  diskutil eraseDisk free none GPT "$DISK" >/dev/null
  efi="$(diskutil list "$DISK" | grep -oE "${DISK}s[0-9]+$" | head -1)"
  [[ "$(field "$efi" Content)" == EFI ]] || die "no EFI partition after eraseDisk"
  efi_at="$(field "$efi" PartitionMapPartitionOffset)"
  name="efi-$fs"
  run_helper "$name" "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[
    {\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"$efi\",\"offset\":$efi_at},
    {\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$MIB,\"size\":$size,\"fs\":\"$fs\",\"name\":\"\"}]}"
  check_result "$fs" "$size" GUID_partition_scheme "$name"
done

echo "All new-table tests passed."
