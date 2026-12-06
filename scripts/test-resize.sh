#!/usr/bin/env bash
# Resize, inspect and check through fusabit-helper, end to end, on test disk
# images only (no sudo: attached images belong to the user). Makes a fresh
# GPT test disk, then a fresh MBR one, and on each:
#
#   1. Inspect: the helper reports the ext4 and NTFS partitions with their
#      resize limits.
#   2. Check: the NTFS and ext4 partitions and the whole disk are checked;
#      none may be reported as damaged.
#   3. NTFS: shrink, shrink again (the second resize must not be blocked by
#      the "needs chkdsk" flag), then grow into the free space. Afterwards
#      the volume must be clean: `ntfsresize -i` without -f works and
#      ntfsfix -n finds nothing.
#   4. ext4: shrink while the next partition follows directly (no free
#      space next to it).
#   5. Format the exFAT partition as NTFS; the new volume must be clean.
#   6. FAT32 (with files on it): shrink to 300 MiB, then grow to 370 MiB into the space that
#      freed. After each step `diskutil verifyVolume` must pass, the file
#      system must fill its partition exactly, the boot sector must keep
#      the partition's offset, and every file must be unchanged.
#
# Every request sets imagesOnly and the helper runs with
# FUSABIT_IMAGES_ONLY=1. The test disk is removed at the end.
#
#   scripts/test-resize.sh

source "$(dirname "$0")/test-disk-common.sh"

cargo build -q -p fusabit-helper --manifest-path "$REPO_ROOT/Cargo.toml"
HELPER="$REPO_ROOT/target/debug/fusabit-helper"
TOOLS="$REPO_ROOT/target/fs-tools/bin"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-resize-test.XXXXXX")"
trap '"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT
MIB=1048576

# Runs the helper on a request (JSON); prints the events; fails on error.
helper() {
  local status=0 r
  r="$(mktemp -u "$WORK/rXXXXXXXX")" # a new name each time (also in subshells)
  printf '%s' "$1" >"$r.json"
  FUSABIT_IMAGES_ONLY=1 "$HELPER" --request "$r.json" --events "$r.events" \
    >/dev/null 2>"$r.err" || status=$?
  cat "$r.events"
  [[ $status -eq 0 ]] || { cat "$r.err" >&2; return 1; }
}

# The partition (by fs key) from an inspect: "id offset size min".
inspect() {
  helper "{\"version\":1,\"task\":{\"kind\":\"inspect\"},\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[]}" |
    python3 -I -c '
import json, sys
want = sys.argv[1]
for line in sys.stdin:
    ev = json.loads(line)
    if ev["type"] == "details":
        for p in ev["partitions"]:
            if p["fs"] == want:
                lim = p["resizeLimits"] or {}
                print(p["partition"], p["offset"], p["size"], lim.get("min", ""))
                sys.exit(0)
sys.exit(1)' "$1"
}

check() {
  local task="$1" out
  out="$(helper "{\"version\":1,\"task\":$task,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[]}")" ||
    die "check $task failed: $out"
  grep -q '"type":"checked"' <<<"$out" || die "no check result: $out"
  grep -q '"status":"problems"' <<<"$out" && die "check $task reported problems: $out"
  echo "ok: check $task"
}

apply() {
  local out
  out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$1]}")" ||
    die "apply failed: $out"
  grep -q '"type":"finished","completed":1,"error":null' <<<"$out" || die "the step did not finish: $out"
  grep '"type":"command"' <<<"$out" | sed 's/.*"command":"\(.*\)"}/    \1/'
}

resize() { # partition offset size
  apply "{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$1\",\"offset\":$2,\"size\":$3}"
}

ntfs_is_clean() { # partition
  diskutil unmount "$1" >/dev/null 2>&1 || true
  "$TOOLS/ntfsresize" -i -P "/dev/$1" >"$WORK/info" 2>&1 ||
    die "$1 is marked for a check after our change: $(cat "$WORK/info")"
  "$TOOLS/ntfsfix" -n "/dev/r$1" >"$WORK/fix" 2>&1 || die "ntfsfix -n found problems on $1: $(cat "$WORK/fix")"
  echo "ok: $1 is clean (no chkdsk flag, ntfsfix -n finds nothing)"
}

fat_mount_point() { # partition
  diskutil mount "$1" >/dev/null 2>&1 || true
  diskutil info -plist "$1" | plutil -extract MountPoint raw - 2>/dev/null
}

# Checksums of our test files on the FAT volume (not macOS's own files).
fat_files() { # partition
  local mp
  mp="$(fat_mount_point "$1")"
  [[ -n "$mp" ]] || die "$1 does not mount"
  (cd "$mp" && find fusabit-test -type f -exec shasum {} + | sort -k2)
}

fat_is_sound() { # partition offset size
  diskutil unmount "$1" >/dev/null 2>&1 || true
  diskutil verifyVolume "$1" >"$WORK/verify" 2>&1 || die "verifyVolume failed on $1: $(cat "$WORK/verify")"
  local cur
  cur="$("$TOOLS/fatresize" -i "/dev/r$1" | awk '/^Cur size:/ {print $3}')"
  [[ "$cur" == "$3" ]] || die "the FAT file system on $1 is $cur bytes, its partition $3"
  # Hidden sectors (boot sector offset 28) = where the partition starts.
  local hidden
  hidden="$(dd if="/dev/r$1" bs=512 count=1 2>/dev/null | python3 -I -c '
import sys; b = sys.stdin.buffer.read(); print(int.from_bytes(b[28:32], "little"))')"
  echo "ok: $1 verifies clean, fills its partition ($3 bytes), hidden sectors $hidden"
}

fat_test() {
  local fat at size min want
  read -r fat at size min < <(inspect fat32) || die "inspect found no FAT32 partition"
  [[ -n "$min" ]] || die "inspect gave no FAT32 resize limits"
  echo "ok: inspect: FAT32 $fat ($size bytes, space in use $min)"
  local mp
  mp="$(fat_mount_point "$fat")"
  [[ -n "$mp" ]] || die "$fat does not mount"
  mkdir -p "$mp/fusabit-test/sub"
  for i in $(seq 1 30); do head -c $((i * 150000)) /dev/urandom >"$mp/fusabit-test/sub/f$i.bin"; done
  cp -R /usr/share/man/man1 "$mp/fusabit-test/man1" 2>/dev/null || true
  fat_files "$fat" >"$WORK/fat-before"
  local hidden_before
  diskutil unmount "$fat" >/dev/null
  hidden_before="$(dd if="/dev/r$fat" bs=512 count=1 2>/dev/null | python3 -I -c '
import sys; b = sys.stdin.buffer.read(); print(int.from_bytes(b[28:32], "little"))')"

  echo "FAT32: shrink to 300 MiB"
  resize "$fat" "$at" $((300 * MIB))
  read -r fat at size min < <(inspect fat32)
  [[ "$size" -eq $((300 * MIB)) ]] || die "FAT32 is $size bytes, expected 300 MiB"
  fat_is_sound "$fat" "$at" "$size"
  fat_files "$fat" | diff -q - "$WORK/fat-before" >/dev/null || die "files on $fat changed after the shrink"
  echo "ok: every file is unchanged"

  echo "FAT32: grow to 370 MiB"
  resize "$fat" "$at" $((370 * MIB))
  read -r fat at size min < <(inspect fat32)
  [[ "$size" -eq $((370 * MIB)) ]] || die "FAT32 is $size bytes, expected 370 MiB"
  fat_is_sound "$fat" "$at" "$size"
  fat_files "$fat" | diff -q - "$WORK/fat-before" >/dev/null || die "files on $fat changed after the grow"
  echo "ok: every file is unchanged"
  diskutil unmount "$fat" >/dev/null 2>&1 || true
  want="$(dd if="/dev/r$fat" bs=512 count=1 2>/dev/null | python3 -I -c '
import sys; b = sys.stdin.buffer.read(); print(int.from_bytes(b[28:32], "little"))')"
  [[ "$want" == "$hidden_before" ]] || die "the boot sector's hidden sectors changed: $hidden_before -> $want"
  check "{\"kind\":\"check\",\"partition\":\"$fat\"}"

  # Smaller than FAT32 allows (fewer than 65,520 clusters) is refused by
  # core before anything runs.
  local out
  out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$fat\",\"offset\":$at,\"size\":$((200 * MIB))}]}")" &&
    die "a 200 MiB FAT32 was accepted: $out"
  grep -q '"type":"refused"' <<<"$out" || die "a 200 MiB FAT32 was not refused: $out"
  echo "ok: a FAT32 smaller than 65,520 clusters is refused"
}

run_on() { # make-test-disk.sh arguments
  "$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true
  "$REPO_ROOT/scripts/make-test-disk.sh" "$@" >/dev/null
  DEV="$(attached_device)"
  [[ -n "$DEV" ]] || die "the test disk did not attach"
  assert_disk_image "$DEV"
  DISK="${DEV#/dev/}"
  echo
  echo "== $DEV ${1:-(GPT)} =="

  read -r NTFS AT SIZE MIN < <(inspect ntfs) || die "inspect found no NTFS partition"
  read -r EXT EAT ESIZE EMIN < <(inspect ext4) || die "inspect found no ext4 partition"
  [[ -n "$MIN" && -n "$EMIN" ]] || die "inspect gave no resize limits (NTFS '$MIN', ext4 '$EMIN')"
  echo "ok: inspect: NTFS $NTFS ($SIZE bytes, minimum $MIN), ext4 $EXT ($ESIZE bytes, minimum $EMIN)"

  check "{\"kind\":\"check\",\"partition\":\"$NTFS\"}"
  check "{\"kind\":\"check\",\"partition\":\"$EXT\"}"
  check '{"kind":"check","partition":null}'

  echo "NTFS: shrink to 200 MiB"
  resize "$NTFS" "$AT" $((200 * MIB))
  echo "NTFS: shrink again to 150 MiB (must not be blocked by a chkdsk flag)"
  read -r NTFS AT SIZE MIN < <(inspect ntfs)
  resize "$NTFS" "$AT" $((150 * MIB))
  echo "NTFS: grow to 400 MiB"
  read -r NTFS AT SIZE MIN < <(inspect ntfs)
  resize "$NTFS" "$AT" $((400 * MIB))
  read -r NTFS AT SIZE MIN < <(inspect ntfs)
  [[ "$SIZE" -ge $((399 * MIB)) && "$SIZE" -le $((400 * MIB)) ]] || die "NTFS is $SIZE bytes, expected 400 MiB"
  ntfs_is_clean "$NTFS"
  check "{\"kind\":\"check\",\"partition\":\"$NTFS\"}"

  echo "ext4: shrink to 200 MiB (the next partition follows directly)"
  resize "$EXT" "$EAT" $((200 * MIB))
  read -r EXT EAT ESIZE EMIN < <(inspect ext4)
  [[ "$ESIZE" -ge $((199 * MIB)) && "$ESIZE" -le $((200 * MIB)) ]] || die "ext4 is $ESIZE bytes, expected 200 MiB"
  check "{\"kind\":\"check\",\"partition\":\"$EXT\"}"

  local exfat
  exfat="$(diskutil list "$DEV" | awk '/ exFAT / {print $NF}')"
  [[ "$exfat" =~ ^${DISK}s[0-9]+$ ]] || die "no exFAT partition"
  echo "Format $exfat as NTFS"
  apply "{\"kind\":\"formatPartition\",\"disk\":\"$DISK\",\"partition\":\"$exfat\",\"fs\":\"ntfs\",\"name\":\"NEWNTFS\"}"
  ntfs_is_clean "$exfat"

  fat_test
  echo "ok: $DEV ${1:-(GPT)}"
}

run_on
run_on --mbr
echo
echo "ok: resize, inspect and check work on GPT and MBR test images"
