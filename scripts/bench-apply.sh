#!/usr/bin/env bash
# Times a typical queue on a fresh GPT test disk image (no sudo; the image
# only): delete the NTFS partition, format TEST FAT32 as exFAT, grow the
# ext4 partition into the freed space, then create an ext4 and an NTFS
# partition in the free space at the end. Prints the wall time and the
# helper's own timings ("time:" lines of its log). It changes the image:
# make a fresh one (scripts/remove-test-disk.sh, make-test-disk.sh) first.

source "$(dirname "$0")/test-disk-common.sh"

DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "the test disk is not attached; run scripts/make-test-disk.sh first"
assert_disk_image "$DEV"
DISK="${DEV#/dev/}"

cargo build -q -p fusabit-helper --manifest-path "$REPO_ROOT/Cargo.toml"
HELPER="$REPO_ROOT/target/debug/fusabit-helper"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-bench.XXXXXX")"
chmod 700 "$WORK"
trap 'rm -rf "$WORK"' EXIT
LOG="$HOME/Library/Logs/Fusabit Disks/helper.log"

field() { plutil -extract "$2" raw - <<<"$(diskutil info -plist "$1")" 2>/dev/null || true; }
slice() { # slice whose Content is $1 and (optional) volume name $2
  local p
  for p in $(diskutil list "$DISK" | grep -oE "${DISK}s[0-9]+$"); do
    [[ "$(field "$p" Content)" == "$1" ]] || continue
    [[ -z "${2:-}" || "$(field "$p" VolumeName)" == "$2" ]] || continue
    echo "$p"
    return
  done
}
FAT="$(slice "Microsoft Basic Data" "TEST FAT32")"
EXT="$(slice "Linux Filesystem")"
NTFS="$(slice "Microsoft Basic Data" "Test NTFS")"
[[ -n "$FAT" && -n "$EXT" && -n "$NTFS" ]] || die "make a fresh GPT test disk first"
at() { field "$1" PartitionMapPartitionOffset; }
FREE=$(($(at "$NTFS") + $(field "$NTFS" Size)))
MB300=314572800

cat >"$WORK/r.json" <<JSON
{"version":1,"disks":["$DISK"],"imagesOnly":true,"operations":[
 {"kind":"deletePartition","disk":"$DISK","partition":"$NTFS","offset":$(at "$NTFS")},
 {"kind":"formatPartition","disk":"$DISK","partition":"$FAT","offset":$(at "$FAT"),"fs":"exfat","name":"Bench"},
 {"kind":"resizePartition","disk":"$DISK","partition":"$EXT","offset":$(at "$EXT"),"size":524288000},
 {"kind":"createPartition","disk":"$DISK","offset":$FREE,"size":$MB300,"fs":"ext4","name":""},
 {"kind":"createPartition","disk":"$DISK","offset":$((FREE + MB300)),"size":$MB300,"fs":"ntfs","name":""}]}
JSON
t0=$(python3 -c 'import time;print(time.time())')
status=0
FUSABIT_IMAGES_ONLY=1 "$HELPER" --request "$WORK/r.json" --events "$WORK/e.jsonl" >"$WORK/out" 2>&1 || status=$?
t1=$(python3 -c 'import time;print(time.time())')
[[ $status -eq 0 ]] || die "helper exit $status: $(cat "$WORK/e.jsonl")"
grep -q '"type":"finished","completed":5,"error":null' "$WORK/e.jsonl" || die "not all steps done: $(tail -2 "$WORK/e.jsonl")"
# The helper's process id: its last run in the log.
pid="$(grep -E '\] start: ' "$LOG" | tail -1 | sed -E 's/.*\[([0-9]+)\].*/\1/')"
grep -E "\[$pid\] (time|run):" "$LOG" | sed -E 's/^[^]]*\] //'
python3 -c "print(f'wall time: {float(\"$t1\") - float(\"$t0\"):.1f} s')"
diskutil list "$DISK"
