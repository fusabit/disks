#!/usr/bin/env bash
# Fast moves and "Recreate empty" through fusabit-helper, on a 24 GB
# sparse test disk image (no sudo; nothing but the image is touched).
#
# For each file system (HFS+, FAT32, exFAT, ext4, NTFS), a fresh image
# with 1 GiB of free space, one 22 GB partition, and free space after it:
#   1. the empty partition is reported without files (hasFiles false);
#   2. Recreate empty (delete, then create the same file system and name
#      256 MiB further left at the same size) is instant and gives the
#      planned start, size, file system and name;
#   3. with the test files on it (hasFiles true), it moves left and right
#      by 128 MiB: each move copies only what the file system uses
#      ("copied and verified only the"), takes seconds (well under a minute for 22 GB),
#      and leaves every file checksum and a clean volume.
#
#   scripts/test-fast-move.sh [hfsplus fat32 exfat ext4 ntfs]

source "$(dirname "$0")/test-disk-common.sh"
IMAGE="$SCRATCH_DIR/fusabit-fast-move-test.sparseimage"
source "$(dirname "$0")/test-move-common.sh"

detach_image() {
  local dev
  dev="$(attached_device)"
  if [[ -n "$dev" ]]; then
    assert_disk_image "$dev"
    hdiutil detach -quiet "$dev" 2>/dev/null || hdiutil detach -quiet -force "$dev"
  fi
  rm -f "$IMAGE"
}
trap 'detach_image >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT
GIB=$((1024 * MIB))

# "hasFiles volumeName" of the partition with this file-system key.
details() { # fs
  helper "{\"version\":1,\"task\":{\"kind\":\"inspect\"},\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[]}" |
    python3 -I -c '
import json, sys
for line in sys.stdin:
    ev = json.loads(line)
    if ev["type"] == "details":
        for p in ev["partitions"]:
            if p["fs"] == sys.argv[1]:
                print(json.dumps(p.get("hasFiles")), p.get("volumeName") or "")
                sys.exit(0)
sys.exit(1)' "$1"
}

make_disk() { # fs
  detach_image
  mkdir -p "$SCRATCH_DIR"
  hdiutil create -quiet -size 24g -type SPARSE -layout NONE "$IMAGE"
  hdiutil attach -quiet -nomount -noverify -noautofsck "$IMAGE"
  DEV="$(attached_device)"
  [[ -n "$DEV" ]] || die "the test image did not attach"
  assert_disk_image "$DEV"
  DISK="${DEV#/dev/}"
  local type name
  case "$1" in
    hfsplus) type="JHFS+" name="Fast HFS" ;;
    fat32) type="FAT32" name="FASTFAT" ;;
    exfat) type="ExFAT" name="Fast exFAT" ;;
  esac
  if [[ -n "${type:-}" ]]; then
    diskutil partitionDisk "$DEV" 3 GPT "Free Space" "%noformat%" 1G "$type" "$name" 22G "Free Space" "%noformat%" R >/dev/null
  else
    # ext4 and NTFS: made by the helper (diskutil would add an Apple_Boot
    # partition after a Linux or Windows one).
    diskutil partitionDisk "$DEV" 1 GPT "Free Space" "%noformat%" R >/dev/null
    local efi_end at
    efi_end="$(diskutil info -plist "${DEV}s1" | plutil -extract PartitionMapPartitionOffset raw -)"
    efi_end=$((efi_end + $(diskutil info -plist "${DEV}s1" | plutil -extract TotalSize raw -)))
    at=$(((efi_end + 1024 * MIB) / MIB * MIB))
    case "$1" in
      ext4) name="FAST-EXT4" ;;
      ntfs) name="Fast NTFS" ;;
    esac
    apply "{\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$at,\"size\":$((22000 * 1000 * 1000 / MIB * MIB)),\"fs\":\"$1\",\"name\":\"$name\",\"start\":$at}"
  fi
  diskutil mountDisk "$DEV" >/dev/null 2>&1 || true
  echo
  echo "== $1 on $DEV (24 GB sparse image) =="
}

new_fs() { case "$1" in hfsplus) echo hfsPlus ;; *) echo "$1" ;; esac; }

seconds() { python3 -I -c 'import time; print(time.time())'; }

for fs in ${*:-hfsplus fat32 exfat ext4 ntfs}; do
  make_disk "$fs"
  read -r id at size < <(inspect "$fs") || die "no $fs partition"
  read -r files name < <(details "$fs") || die "no details for $fs"
  [[ "$files" == false ]] || die "the empty $fs partition is reported with files: $files"
  echo "ok: the empty $fs partition has no files ($((size / GIB)) GiB, named \"$name\")"

  # Recreate empty: delete, create again 256 MiB to the left.
  to=$(((at - 256 * MIB) / MIB * MIB))
  t0="$(seconds)"
  name_json="$(python3 -I -c 'import json, sys; print(json.dumps(sys.argv[1]))' "$name")"
  apply "{\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"$id\",\"offset\":$at},{\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$to,\"size\":$size,\"fs\":\"$(new_fs "$fs")\",\"name\":$name_json,\"start\":$to}"
  t1="$(seconds)"
  read -r id at2 size2 < <(inspect "$fs") || die "no $fs partition after Recreate empty"
  [[ "$at2" -eq "$to" ]] || die "recreated $fs starts at $at2, expected $to"
  ((size2 >= size - MIB && size2 <= size)) || die "recreated $fs is $size2 bytes, expected $size"
  read -r files name2 < <(details "$fs")
  [[ "$name2" == "$name" ]] || die "recreated $fs is named \"$name2\", expected \"$name\""
  [[ "$files" == false ]] || die "the recreated $fs partition has files: $files"
  python3 -I -c 'import sys; d = float(sys.argv[2]) - float(sys.argv[1]); print(f"ok: Recreate empty in {d:.1f} s"); sys.exit(d > 60)' "$t0" "$t1" ||
    die "Recreate empty took more than a minute"

  put_files "$fs" "$id"
  got_files "$fs" "$id" | diff - "$WORK/want" >/dev/null || die "could not put the test files on $fs"
  diskutil unmount "$id" >/dev/null 2>&1 || true
  read -r files _ < <(details "$fs")
  [[ "$files" == true ]] || die "the $fs partition with files is reported as $files"

  for by in -128 128; do
    read -r id at size < <(inspect "$fs")
    # macOS reports HFS+ limits only for a mounted volume.
    [[ "$fs" == hfsplus || "$fs" == fat32 || "$fs" == exfat ]] && { diskutil mount "$id" >/dev/null 2>&1 || true; }
    to=$((at + by * MIB))
    t0="$(seconds)"
    apply "{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$id\",\"offset\":$at,\"size\":$size,\"newStart\":$to}"
    t1="$(seconds)"
    grep -q 'copied and verified only the' <<<"$LAST_OUT" || die "the move copied every block: $LAST_OUT"
    copied="$(grep -o 'copied and verified only the [^,]*' <<<"$LAST_OUT" | head -1)"
    read -r id at size2 < <(inspect "$fs")
    [[ "$at" -eq "$to" ]] || die "$fs starts at $at, expected $to"
    [[ "$size2" -eq "$size" ]] || die "$fs is $size2 bytes, expected $size"
    got_files "$fs" "$id" | diff - "$WORK/want" >/dev/null || die "files on $fs ($id) changed"
    diskutil unmount "$id" >/dev/null 2>&1 || true
    is_clean "$fs" "$id"
    python3 -I -c 'import sys; d = float(sys.argv[2]) - float(sys.argv[1]); print(f"ok: moved {sys.argv[3]} MiB in {d:.1f} s ({sys.argv[4]}): files match, clean"); sys.exit(d > 60)' \
      "$t0" "$t1" "$by" "$copied" || die "the move took more than a minute"
  done
done
echo
echo "ok: nearly empty 22 GB partitions move in seconds; Recreate empty is instant"
