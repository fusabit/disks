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
# MBR image: the exFAT partition is deleted, then ext4 does a–c; FAT32 (the
#   first partition) moves right 64 MiB, then left 32 MiB growing 16 MiB,
#   then back to its start shrinking 16 MiB. The NTFS partition is a logical
#   one (inside an extended partition): moving it is refused.
#
# HFS+ and FAT32 are mounted before each step and must be mounted again
# after it (the helper keeps them unmounted during the step).
#
#   scripts/test-move.sh

source "$(dirname "$0")/test-disk-common.sh"

cargo build -q -p fusabit-helper --manifest-path "$REPO_ROOT/Cargo.toml"
"$REPO_ROOT/scripts/build-test-tools.sh" >/dev/null
HELPER="$REPO_ROOT/target/debug/fusabit-helper"
TOOLS="$REPO_ROOT/target/fs-tools/bin"
TEST_TOOLS="$REPO_ROOT/target/test-tools/bin"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-move-test.XXXXXX")"
trap '"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT
MIB=1048576

# The test files: different sizes, one in a folder.
mkdir -p "$WORK/files/sub"
for i in $(seq 1 12); do head -c $((i * 371111)) /dev/urandom >"$WORK/files/f$i.bin"; done
head -c 9000000 /dev/urandom >"$WORK/files/sub/big.bin"
(cd "$WORK/files" && find . -type f -exec shasum {} + | sed 's# \./# #' | sort -k2) >"$WORK/want"

helper() {
  local status=0 r
  r="$(mktemp -u "$WORK/rXXXXXXXX")"
  printf '%s' "$1" >"$r.json"
  FUSABIT_IMAGES_ONLY=1 "$HELPER" --request "$r.json" --events "$r.events" \
    >/dev/null 2>"$r.err" || status=$?
  cat "$r.events"
  [[ $status -eq 0 ]] || { cat "$r.err" >&2; return 1; }
}

# "id offset size" of the partition with this file-system key.
inspect() {
  helper "{\"version\":1,\"task\":{\"kind\":\"inspect\"},\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[]}" |
    python3 -I -c '
import json, sys
for line in sys.stdin:
    ev = json.loads(line)
    if ev["type"] == "details":
        for p in ev["partitions"]:
            if p["fs"] == sys.argv[1]:
                print(p["partition"], p["offset"], p["size"])
                sys.exit(0)
sys.exit(1)' "$1"
}

apply() { # one operation (JSON)
  local out
  out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$1]}")" ||
    die "apply failed: $out"
  grep -q '"type":"finished","completed":1,"error":null' <<<"$out" || die "the step did not finish: $out"
  grep '"type":"changed"' <<<"$out" | sed 's/.*"change":"\(.*\)"}/    changed: \1/'
  grep -q '"type":"progress"' <<<"$out" || [[ "$1" != *newStart* ]] || die "a move reported no progress"
}

mounted() { diskutil info -plist "$1" | plutil -extract MountPoint raw - 2>/dev/null || true; }

# Puts the test files on a partition.
put_files() { # fs partition
  local mp f
  case "$1" in
    hfsplus | fat32)
      diskutil mount "$2" >/dev/null
      mp="$(mounted "$2")"
      cp -RX "$WORK/files" "$mp/fusabit-test"
      ;;
    ext4)
      {
        echo "mkdir fusabit-test"
        echo "mkdir fusabit-test/sub"
        (cd "$WORK/files" && find . -type f | sed 's#^\./##') | while read -r f; do
          echo "write $WORK/files/$f fusabit-test/$f"
        done
      } >"$WORK/debugfs.cmd"
      "$TEST_TOOLS/debugfs" -w -f "$WORK/debugfs.cmd" "/dev/$2" >/dev/null 2>&1
      ;;
    ntfs)
      diskutil unmount "$2" >/dev/null 2>&1 || true
      (cd "$WORK/files" && find . -type f | sed 's#^\./##') | while read -r f; do
        "$TEST_TOOLS/ntfscp" -f "/dev/$2" "$WORK/files/$f" "/${f//\//_}" >/dev/null
      done
      ;;
  esac
}

# Checksums of the test files as they are on the partition.
got_files() { # fs partition
  local mp f
  case "$1" in
    hfsplus | fat32)
      diskutil mount "$2" >/dev/null 2>&1 || true
      mp="$(mounted "$2")"
      [[ -n "$mp" ]] || die "$2 does not mount"
      (cd "$mp/fusabit-test" && find . -type f ! -name "._*" -exec shasum {} + | sed 's# \./# #' | sort -k2)
      ;;
    ext4)
      rm -rf "$WORK/out" && mkdir "$WORK/out"
      "$TEST_TOOLS/debugfs" -R "rdump fusabit-test $WORK/out" "/dev/r$2" >/dev/null 2>&1
      (cd "$WORK/out/fusabit-test" && find . -type f -exec shasum {} + | sed 's# \./# #' | sort -k2)
      ;;
    ntfs)
      # The block device: ntfscat reads pieces smaller than a sector.
      diskutil unmount "$2" >/dev/null 2>&1 || true
      (cd "$WORK/files" && find . -type f | sed 's#^\./##' | sort) | while read -r f; do
        echo "$("$TEST_TOOLS/ntfscat" "/dev/$2" "/${f//\//_}" | shasum | cut -d' ' -f1)  $f"
      done | sort -k2
      ;;
  esac
}

hidden_sectors() { # partition
  dd if="/dev/r$1" bs=512 count=1 2>/dev/null | python3 -I -c '
import sys; b = sys.stdin.buffer.read(); print(int.from_bytes(b[28:32], "little"))'
}

is_clean() { # fs partition
  case "$1" in
    hfsplus | fat32)
      diskutil verifyVolume "$2" >"$WORK/v" 2>&1 || die "verifyVolume failed on $2: $(cat "$WORK/v")"
      ;;
    ext4)
      "$TOOLS/e2fsck" -f -n "/dev/r$2" >"$WORK/v" 2>&1 || die "e2fsck found problems on $2: $(cat "$WORK/v")"
      ;;
    ntfs)
      diskutil unmount "$2" >/dev/null 2>&1 || true
      "$TOOLS/ntfsresize" -i -P "/dev/$2" >"$WORK/v" 2>&1 || die "$2 is marked for a check: $(cat "$WORK/v")"
      "$TOOLS/ntfsfix" -n "/dev/r$2" >"$WORK/v" 2>&1 || die "ntfsfix -n found problems on $2: $(cat "$WORK/v")"
      ;;
  esac
}

# Moves/resizes the partition with this fs to (start, size) and checks
# everything afterwards.
move() { # fs new-start new-size what
  local fs="$1" to="$2" size="$3" id at cur
  read -r id at cur < <(inspect "$fs") || die "no $fs partition"
  local was=""
  [[ "$fs" == hfsplus || "$fs" == fat32 ]] && { diskutil mount "$id" >/dev/null 2>&1 || true; was="$(mounted "$id")"; }
  echo "$fs: $4 ($at → $to, $cur → $size bytes)"
  apply "{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$id\",\"offset\":$at,\"size\":$size,\"newStart\":$to}"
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
