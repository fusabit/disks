#!/usr/bin/env bash
# Rename, the "Mounted" state and shown names, end to end through
# fusabit-helper, on a fresh GPT test disk image only (no sudo: attached
# images belong to the user).
#
#   1. Adds HFS+, FAT16, ext3 and ext2 partitions (one queue), so every file
#      system Rename knows is on the disk: APFS, exFAT, FAT32, ext4, NTFS
#      from scripts/make-test-disk.sh, and these four.
#   2. "Mounted" and names: for every partition, what the app's scan shows
#      as mounted is exactly what the kernel's mount table (`mount`) says;
#      a partition without a name is shown as "No name" whatever its file
#      system.
#   3. Unmounts exFAT and HFS+, then renames all nine partitions in one
#      queue (commas where the file system allows them, FAT in capitals,
#      the ext2 name removed). Afterwards each has its new name, read from
#      the file system itself (diskutil for macOS's file systems, the
#      bundled tune2fs -l and ntfslabel for ext and NTFS), and every
#      partition is mounted exactly as before (renamed volumes at their new
#      mount points).
#   4. Refusals: a name with ":" and the name a partition already has.
#
# Every request sets imagesOnly and the helper runs with
# FUSABIT_IMAGES_ONLY=1. The test disk is removed at the end.
#
#   scripts/test-rename.sh

source "$(dirname "$0")/test-disk-common.sh"

cargo build -q -p fusabit-helper --manifest-path "$REPO_ROOT/Cargo.toml"
cargo build -q -p fusabit-helper --example scan --manifest-path "$REPO_ROOT/Cargo.toml"
HELPER="$REPO_ROOT/target/debug/fusabit-helper"
SCAN="$REPO_ROOT/target/debug/examples/scan"
TOOLS="$REPO_ROOT/target/fs-tools/bin"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-rename-test.XXXXXX")"
chmod 700 "$WORK"
trap '"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT
MIB=1048576

[[ -z "$(attached_device)" ]] || "$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null
"$REPO_ROOT/scripts/make-test-disk.sh" >/dev/null
DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "the test disk is not attached"
assert_disk_image "$DEV"
DISK="${DEV#/dev/}"

# Runs the helper on a request (JSON); prints the events; returns its exit code.
helper() {
  local status=0 r
  r="$(mktemp -u "$WORK/rXXXXXXXX")"
  printf '%s' "$1" >"$r.json"
  FUSABIT_IMAGES_ONLY=1 "$HELPER" --request "$r.json" --events "$r.events" \
    >/dev/null 2>"$r.err" || status=$?
  cat "$r.events"
  return $status
}
apply() { # operations (JSON) -> fails unless every step finished
  local events
  events="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$1]}")" ||
    die "apply failed: $events"
  grep -q '"type":"finished".*"error":null' <<<"$events" || die "did not finish cleanly: $events"
}
scan() { "$SCAN" "$DISK"; }
# Partition id by file-system key (the only one of its kind on the disk).
id_of() { scan | awk -F'\t' -v k="$1" '$2 == k { print $1 }'; }
offset_of() { plutil -extract PartitionMapPartitionOffset raw - <<<"$(diskutil info -plist "$1")"; }
# Where the kernel says $1 (or, for APFS, a volume of its container) is mounted.
kernel_mount() {
  local devs="$1"
  local c
  c="$(plutil -extract APFSContainerReference raw - <<<"$(diskutil info -plist "$1")" 2>/dev/null || true)"
  [[ -n "$c" ]] && devs="$c"
  mount | awk -v d="/dev/$devs" '$1 == d || index($1, d "s") == 1 { sub(/^[^ ]+ on /, ""); sub(/ \(.*$/, ""); print; exit }'
}

# ---------------------------------------------------------------- 1. every file system
free_at="$(scan >/dev/null; diskutil info -plist "$(id_of ntfs)" | plutil -extract PartitionMapPartitionOffset raw -)"
free_at=$((free_at + $(plutil -extract Size raw - <<<"$(diskutil info -plist "$(id_of ntfs)")")))
free_at=$(((free_at + MIB - 1) / MIB * MIB))
create() { # n fs name
  local at=$((free_at + $1 * 128 * MIB))
  echo "{\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$at,\"start\":$at,\"size\":$((100 * MIB)),\"fs\":\"$2\",\"name\":\"$3\"}"
}
apply "$(create 0 hfsPlus "Mac HD")$(printf ,)$(create 1 fat16 CARD)$(printf ,)$(create 2 ext3 "")$(printf ,)$(create 3 ext2 OLD2)"
for k in apfs exfat fat32 ext4 ntfs hfsplus fat16 ext3 ext2; do
  [[ -n "$(id_of "$k")" ]] || die "no $k partition: $(scan)"
done
echo "ok: the disk holds APFS, exFAT, FAT32, ext4, NTFS, HFS+, FAT16, ext3 and ext2"

# ---------------------------------------------------------------- 2. Mounted and names
check_mounted() {
  local id fs name mounted real
  while IFS=$'\t' read -r id fs name mounted; do
    real="$(kernel_mount "$id")"
    [[ "${real:--}" == "$mounted" ]] ||
      die "$id ($fs): the app shows mounted at '$mounted', the kernel says '${real:--}'"
  done < <(scan)
}
check_mounted
[[ "$(scan | awk -F'\t' '$2 == "ext3" { print $3 }')" == "No name" ]] || die "ext3 without a name is not shown as No name: $(scan)"
for k in exfat fat32 ntfs hfsplus fat16; do
  [[ "$(scan | awk -F'\t' -v k=$k '$2 == k { print $4 }')" != "-" ]] || die "$k is not shown as mounted: $(scan)"
done
echo "ok: \"Mounted\" matches the kernel for every partition (exFAT, FAT, NTFS, HFS+ included); no name shows \"No name\""

# ---------------------------------------------------------------- 3. rename all
diskutil unmount "$(id_of exfat)" >/dev/null
diskutil unmount "$(id_of hfsplus)" >/dev/null
check_mounted
mounted_states() { scan | awk -F'\t' '{ print $2, ($4 == "-" ? "no" : "yes") }' | sort; }
BEFORE="$(mounted_states)"
rename() { # fs-key name
  local id
  id="$(id_of "$1")"
  echo "{\"kind\":\"renamePartition\",\"disk\":\"$DISK\",\"partition\":\"$id\",\"offset\":$(offset_of "$id"),\"name\":\"$2\"}"
}
ops="$(rename apfs "Renamed, APFS"),$(rename exfat "Ex, two"),$(rename fat32 photos),$(rename ext4 "linux, four")"
ops+=",$(rename ntfs "Win, data"),$(rename hfsplus "Mac, old"),$(rename fat16 card2),$(rename ext3 logs),$(rename ext2 "")"
apply "$ops"

label_of() { # fs-key -> the name read from the file system itself
  local id
  id="$(id_of "$1")"
  case "$1" in
    ext*) "$TOOLS/tune2fs" -l "/dev/r$id" | awk -F': *' '/^Filesystem volume name/ { print $2 }' | sed 's/^<none>$//' ;;
    ntfs) "$TOOLS/ntfslabel" "/dev/r$id" ;;
    apfs)
      local c
      c="$(plutil -extract APFSContainerReference raw - <<<"$(diskutil info -plist "$id")")"
      diskutil list "$c" | awk '/APFS Volume/ { sub(/^ *[0-9]+: +APFS Volume +/, ""); sub(/ +[0-9.]+ [KMGT]?B +disk.*$/, ""); print; exit }'
      ;;
    *) plutil -extract VolumeName raw - <<<"$(diskutil info -plist "$id")" ;;
  esac
}
expect() { # fs-key name
  local got
  got="$(label_of "$1")"
  [[ "$got" == "$2" ]] || die "$1: the name is '$got', not '$2'"
  local shown
  shown="$(scan | awk -F'\t' -v k="$1" '$2 == k { print $3 }')"
  [[ "$shown" == "${2:-No name}" ]] || die "$1: shown as '$shown', not '${2:-No name}'"
}
expect apfs "Renamed, APFS"
expect exfat "Ex, two"
expect fat32 PHOTOS
expect ext4 "linux, four"
expect ntfs "Win, data"
expect hfsplus "Mac, old"
expect fat16 CARD2
expect ext3 logs
expect ext2 ""
echo "ok: all nine renamed, read back from each file system (FAT in capitals, the ext2 name removed)"

[[ "$(mounted_states)" == "$BEFORE" ]] ||
  die "mounted after the rename:
$(mounted_states)
before:
$BEFORE"
check_mounted
[[ "$(kernel_mount "$(id_of fat32)")" == "/Volumes/PHOTOS" ]] || die "FAT32 is not mounted under its new name"
echo "ok: every partition is mounted exactly as before (mounted ones under their new names)"

# ---------------------------------------------------------------- 4. refusals
status=0
out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$(rename exfat "a:b")]}")" || status=$?
[[ $status -eq 2 ]] || die "a name with ':' was not refused (exit $status): $out"
grep -q "cause problems" <<<"$out" || die "no reason for refusing ':': $out"
status=0
out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$(rename fat32 photos)]}")" || status=$?
[[ $status -eq 2 ]] || die "renaming to the same name was not refused (exit $status): $out"
expect fat32 PHOTOS
echo "ok: \":\" and the same name are refused, nothing changed"

echo "All rename tests passed."
