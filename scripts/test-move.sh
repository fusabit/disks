#!/usr/bin/env bash
# Move/Resize through fusabit-helper, end to end, on test disk images only
# (no sudo: attached images belong to the user). With files on every file
# system; after every step the volume must be clean, every file checksum
# must match, the partition must start and end where asked, and FAT/NTFS
# boot sectors must hold the new start ("hidden sectors").
#
# GPT image: the exFAT partition is formatted as HFS+ and the APFS
#   partition deleted (free space before HFS+). Then HFS+, FAT32, ext4 and
#   NTFS in turn, each into the free space the previous one left:
#     a. left by 100 MiB, same size (overlapping, copied front first);
#     b. right by 64 MiB, shrinking by 64 MiB (end kept; shrink first, then
#        copied back first);
#     c. left by 64 MiB, growing by 64 MiB (end kept; copy, then grow).
# A second GPT image: exFAT (moved at its size: left, right, left; a
#   resize is refused).
# MBR image: the exFAT partition is deleted, then ext4 does a–c; FAT32 (the
#   first partition) moves right 64 MiB, then left 32 MiB growing 16 MiB,
#   then back to its start shrinking 16 MiB. The NTFS partition is a logical
#   one (inside an extended partition): moving it is refused.
#
# Every move must copy only what the file system uses ("copied and verified only the").
# HFS+, FAT32 and exFAT are mounted before each step and must be mounted again
# after it (the helper keeps them unmounted during the step).
#
#   scripts/test-move.sh

source "$(dirname "$0")/test-disk-common.sh"

source "$(dirname "$0")/test-move-common.sh"
trap '"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT

# Moves/resizes the partition with this fs to (start, size) and checks
# everything afterwards.
move() { # fs new-start new-size what
  local fs="$1" to="$2" size="$3" id at cur
  read -r id at cur < <(inspect "$fs") || die "no $fs partition"
  local was=""
  [[ "$fs" == hfsplus || "$fs" == fat32 || "$fs" == exfat ]] && { diskutil mount "$id" >/dev/null 2>&1 || true; was="$(mounted "$id")"; }
  echo "$fs: $4 ($at → $to, $cur → $size bytes)"
  apply "{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$id\",\"offset\":$at,\"size\":$size,\"newStart\":$to}"
  # Only what the file system uses is copied.
  [[ "$at" -eq "$to" ]] || grep -q 'copied and verified only the' <<<"$LAST_OUT" || die "the move copied every block: $LAST_OUT"
  read -r id at cur < <(inspect "$fs") || die "no $fs partition after the move"
  [[ "$at" -eq "$to" ]] || die "$fs starts at $at, expected $to"
  ((cur >= size - MIB && cur <= size + MIB)) || die "$fs is $cur bytes, expected $size"
  if [[ -n "$was" ]]; then
    sleep 1
    [[ -n "$(mounted "$id")" ]] || die "$id was mounted before and is not mounted again"
  fi
  got_files "$fs" "$id" | diff - "$WORK/want" >/dev/null || die "files on $fs ($id) changed"
  diskutil unmount "$id" >/dev/null 2>&1 || true
  is_clean "$fs" "$id"
  if [[ "$fs" == exfat ]]; then
    local o
    o="$(dd if="/dev/r$id" bs=512 count=1 2>/dev/null | python3 -I -c '
import sys; b = sys.stdin.buffer.read(); print(int.from_bytes(b[64:72], "little"))')"
    [[ "$o" -eq 0 || "$o" -eq $((to / 512)) ]] || die "the exFAT boot sector of $id says it starts at sector $o, not $((to / 512))"
  fi
  if [[ "$fs" == fat32 || "$fs" == ntfs ]]; then
    local h
    h="$(hidden_sectors "$id")"
    [[ "$h" -eq $((to / 512)) ]] || die "the boot sector of $id says it starts at sector $h, not $((to / 512))"
  fi
  echo "ok: $fs at $to, $cur bytes: clean, every file matches${was:+, mounted again}"
}

# a–c: left, right with shrink, left with grow (needs 100 MiB free before).
left_right_left() { # fs
  local id at size
  read -r id at size < <(inspect "$1")
  move "$1" $((at - 100 * MIB)) "$size" "left by 100 MiB"
  move "$1" $((at - 36 * MIB)) $((size - 64 * MIB)) "right by 64 MiB, shrinking (end kept)"
  move "$1" $((at - 100 * MIB)) "$size" "left by 64 MiB, growing (end kept)"
}

start_disk() { # make-test-disk.sh arguments
  "$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true
  "$REPO_ROOT/scripts/make-test-disk.sh" "$@" >/dev/null
  DEV="$(attached_device)"
  [[ -n "$DEV" ]] || die "the test disk did not attach"
  assert_disk_image "$DEV"
  DISK="${DEV#/dev/}"
  echo
  echo "== $DEV ${1:-(GPT)} =="
}

by_type() { diskutil list "$DEV" | awk -v t=" $1 " 'index($0, t) {print $NF; exit}'; }

# ---------------------------------------------------------------- GPT
start_disk
exfat="$(by_type exFAT)"
apfs="$(diskutil list "$DEV" | awk '/Apple_APFS/ {print $NF; exit}')"
[[ "$exfat" =~ ^${DISK}s[0-9]+$ && "$apfs" =~ ^${DISK}s[0-9]+$ ]] || die "unexpected layout"
apply "{\"kind\":\"formatPartition\",\"disk\":\"$DISK\",\"partition\":\"$exfat\",\"fs\":\"hfsPlus\",\"name\":\"Move HFS\"}"
for fs in hfsplus fat32 ext4 ntfs; do
  read -r id at size < <(inspect "$fs") || die "no $fs partition"
  put_files "$fs" "$id"
  got_files "$fs" "$id" | diff - "$WORK/want" >/dev/null || die "could not put the test files on $fs"
done
echo "ok: test files on HFS+, FAT32, ext4 and NTFS"
apply "{\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"$apfs\"}"
for fs in hfsplus fat32 ext4 ntfs; do left_right_left "$fs"; done
echo "ok: moves on GPT"

# ---------------------------------------------------------------- exFAT
# exFAT can't be resized, but it moves at its size.
start_disk
apfs="$(diskutil list "$DEV" | awk '/Apple_APFS/ {print $NF; exit}')"
read -r id at size < <(inspect exfat) || die "no exFAT partition"
put_files exfat "$id"
got_files exfat "$id" | diff - "$WORK/want" >/dev/null || die "could not put the test files on exFAT"
apply "{\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"$apfs\"}"
move exfat $((at - 100 * MIB)) "$size" "left by 100 MiB"
move exfat $((at - 36 * MIB)) "$size" "right by 64 MiB"
move exfat $((at - 100 * MIB)) "$size" "left by 64 MiB"
read -r id at size < <(inspect exfat)
out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$id\",\"offset\":$at,\"size\":$((size + 64 * MIB)),\"newStart\":$((at + 64 * MIB))}]}")" &&
  die "resizing exFAT was accepted: $out"
grep -q 'not resized' <<<"$out" || die "unexpected answer: $out"
echo "ok: exFAT moves at its size and is never resized"

# ---------------------------------------------------------------- MBR
start_disk --mbr
for fs in fat32 ext4 ntfs; do
  read -r id at size < <(inspect "$fs") || die "no $fs partition"
  put_files "$fs" "$id"
  got_files "$fs" "$id" | diff - "$WORK/want" >/dev/null || die "could not put the test files on $fs"
done
echo "ok: test files on FAT32, ext4 and NTFS"
exfat="$(by_type exFAT)"
apply "{\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"$exfat\"}"
left_right_left ext4
read -r id at size < <(inspect fat32)
move fat32 $((at + 64 * MIB)) "$size" "right by 64 MiB"
move fat32 $((at + 32 * MIB)) $((size + 16 * MIB)) "left by 32 MiB, growing by 16 MiB"
move fat32 "$at" "$size" "left by 32 MiB to where it started, shrinking by 16 MiB"
# The logical NTFS partition can't move: refused before anything runs.
read -r id at size < <(inspect ntfs)
out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$id\",\"offset\":$at,\"size\":$size,\"newStart\":$((at - 64 * MIB))}]}")" &&
  die "moving a logical partition was accepted: $out"
grep -q 'extended partition' <<<"$out" || die "unexpected answer: $out"
echo "ok: a logical MBR partition is not moved"
got_files ntfs "$id" | diff - "$WORK/want" >/dev/null || die "files on the logical NTFS changed"
echo "ok: moves on MBR"
echo
echo "ok: Move/Resize keeps every file and leaves every volume clean, on GPT and MBR"
