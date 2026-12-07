#!/usr/bin/env bash
# A disk disconnected during Apply, end to end, on test disk images only
# (no sudo: attached images belong to the user). The image is detached
# (the process serving the image is killed, like pulling a USB cable) in the middle of a
# run:
#
# 1. Two resizes queued (NTFS, then ext4); detached as soon as the first
#    command runs. The helper must report the disconnection at the step
#    that was running (Disconnected event, step failed), say which steps
#    finished, and run nothing after it.
# 2. A FAT32 partition with files on it moved left by 100 MiB (old and new
#    places overlap); detached at about a third of the copy (development
#    builds slow the copy with FUSABIT_TEST_MOVE_DELAY_MS). The move's
#    progress record must stay on this Mac; the image is attached again
#    (under a new identifier); any other change to it is refused; Resume
#    interrupted move finishes the copy: FAT32 at its new start, clean,
#    every file unchanged, its boot sector holding the new start, the
#    record gone. "Stop after this step" is covered too: with the stop file
#    present before step 2, only step 1 runs.
#
#   scripts/test-interrupt.sh

source "$(dirname "$0")/test-disk-common.sh"

cargo build -q -p fusabit-helper --manifest-path "$REPO_ROOT/Cargo.toml"
HELPER="$REPO_ROOT/target/debug/fusabit-helper"
MOVES="$HOME/Library/Application Support/Fusabit Disks/Moves"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-interrupt-test.XXXXXX")"
trap '"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT
MIB=1048576

# Records of earlier runs of this test (same image file) are removed.
forget_records() {
  [[ -d "$MOVES" ]] || return 0
  python3 -I - "$MOVES" "$IMAGE" <<'EOF'
import json, os, sys
d, image = sys.argv[1], sys.argv[2]
for f in os.listdir(d):
    if f.endswith(".json"):
        try:
            rec = json.load(open(os.path.join(d, f)))
        except Exception:
            continue
        if rec.get("imagePath") == image:
            for ext in ("json", "log", "chunk"):
                try:
                    os.remove(os.path.join(d, f[:-5] + "." + ext))
                except FileNotFoundError:
                    pass
EOF
}

start_disk() {
  "$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true
  "$REPO_ROOT/scripts/make-test-disk.sh" "$@" >/dev/null
  use_attached
}

use_attached() {
  DEV="$(attached_device)"
  [[ -n "$DEV" ]] || die "the test disk is not attached"
  assert_disk_image "$DEV"
  DISK="${DEV#/dev/}"
}

# Runs the helper in the foreground; prints its events.
helper() { # request-json [stop]
  local status=0 r
  r="$(mktemp -d "$WORK/rXXXXXX")"
  chmod 700 "$r"
  printf '%s' "$1" >"$r/request.json"
  [[ "${2:-}" == stop ]] && touch "$r/stop"
  FUSABIT_IMAGES_ONLY=1 "$HELPER" --request "$r/request.json" --events "$r/events" >/dev/null 2>"$r/err" || status=$?
  cat "$r/events"
  return $status
}

# The pid of the diskimages-helper serving $IMAGE (from hdiutil, by the
# image file, so never another disk).
image_server_pid() {
  local plist count i
  plist="$(hdiutil info -plist)"
  count="$(plutil -extract images raw - <<<"$plist" 2>/dev/null || echo 0)"
  for ((i = 0; i < count; i++)); do
    [[ "$(plutil -extract "images.$i.image-path" raw - <<<"$plist" 2>/dev/null)" == "$IMAGE" ]] || continue
    plutil -extract "images.$i.hdid-pid" raw - <<<"$plist"
    return 0
  done
}

# Starts the helper in the background on $1, detaches the image (forced)
# once the events file contains $2 (a regular expression), waits for the
# helper and prints its events.
detach_when() { # request-json pattern
  local r pid status=0 n=0
  r="$(mktemp -d "$WORK/rXXXXXX")"
  chmod 700 "$r"
  printf '%s' "$1" >"$r/request.json"
  FUSABIT_IMAGES_ONLY=1 FUSABIT_TEST_MOVE_DELAY_MS=60 "$HELPER" \
    --request "$r/request.json" --events "$r/events" >/dev/null 2>"$r/err" &
  pid=$!
  until grep -Eq "$2" "$r/events" 2>/dev/null; do
    kill -0 "$pid" 2>/dev/null || die "the helper ended before the disk could be detached: $(cat "$r/events" "$r/err")"
    ((n++ < 1200)) || die "timed out waiting for $2"
    sleep 0.05
  done
  # Like pulling the cable: the process that serves this image (and only
  # it) is killed, so the disk disappears while the helper has it open.
  # (macOS refuses `diskutil eject force` on a disk that is open.)
  local served
  served="$(image_server_pid)"
  [[ "$served" =~ ^[0-9]+$ ]] || die "no process serves $IMAGE"
  kill -9 "$served"
  for ((n = 0; n < 100; n++)); do [[ -e "$DEV" ]] || break; sleep 0.1; done
  [[ -e "$DEV" ]] && die "$DEV did not disappear"
  wait "$pid" || status=$?
  cat "$r/events"
  return $status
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

mounted() { diskutil info -plist "$1" | plutil -extract MountPoint raw - 2>/dev/null || true; }

forget_records

# ---------------------------------------------------------------- 1. resize
start_disk
read -r ntfs nat nsize < <(inspect ntfs) || die "no NTFS partition"
read -r ext eat esize < <(inspect ext4) || die "no ext4 partition"
ops="{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$ntfs\",\"offset\":$nat,\"size\":$((nsize - 64 * MIB))},{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$ext\",\"offset\":$eat,\"size\":$((esize - 64 * MIB))}"
status=0
out="$(detach_when "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$ops]}" '"type":"command"')" || status=$?
[[ $status -eq 1 ]] || die "expected exit 1, got $status: $out"
step="$(python3 -I -c '
import json, sys
for line in sys.stdin:
    ev = json.loads(line)
    if ev["type"] == "disconnected":
        print(ev["step"]); sys.exit(0)
sys.exit(1)' <<<"$out")" || die "no disconnected event: $out"
grep -q "\"type\":\"step\",\"step\":$step,\"state\":\"failed\"" <<<"$out" || die "step $step is not marked failed: $out"
grep -q "\"type\":\"finished\",\"completed\":$step," <<<"$out" || die "finished does not say $step step(s) completed: $out"
grep -q "\"type\":\"step\",\"step\":$((step + 1))," <<<"$out" && die "a step after the disconnection ran: $out"
grep -q 'was disconnected during this step' <<<"$out" || die "the error does not say the disk was disconnected: $out"
echo "ok: disconnected during resize step $((step + 1)) of 2: reported, nothing after it ran"

# ---------------------------------------------------------------- 2. move
start_disk
mkdir -p "$WORK/files/sub"
for i in $(seq 1 12); do head -c $((i * 371111)) /dev/urandom >"$WORK/files/f$i.bin"; done
head -c 9000000 /dev/urandom >"$WORK/files/sub/big.bin"
# A move copies only what FAT32 uses: enough of it that the copy takes a
# few seconds with the test delay.
head -c 200000000 /dev/urandom >"$WORK/files/sub/large.bin"
(cd "$WORK/files" && find . -type f -exec shasum {} + | sed 's# \./# #' | sort -k2) >"$WORK/want"
read -r fat at size < <(inspect fat32) || die "no FAT32 partition"
diskutil mount "$fat" >/dev/null
cp -RX "$WORK/files" "$(mounted "$fat")/fusabit-test"
diskutil unmount "$fat" >/dev/null
exfat="$(diskutil list "$DEV" | awk '/ exFAT / {print $NF; exit}')"
[[ "$exfat" =~ ^${DISK}s[0-9]+$ ]] || die "unexpected layout"

# "Stop after this step": the stop file is there from the start, so only
# the first step (deleting exFAT) runs; the move stays in the queue.
to=$((at - 100 * MIB))
move="{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$fat\",\"offset\":$at,\"size\":$size,\"newStart\":$to}"
out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[{\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"$exfat\"},$move]}" stop)" ||
  die "stop after step 1 failed: $out"
grep -q '"type":"stopped","completed":1' <<<"$out" || die "no stopped event after step 1: $out"
grep -q '"type":"finished","completed":1,"error":null' <<<"$out" || die "unexpected end: $out"
grep -q '"type":"step","step":1,' <<<"$out" && die "step 2 ran after Stop: $out"
echo "ok: Stop after this step: step 1 ran, step 2 did not"

status=0
out="$(detach_when "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$move]}" \
  "\"type\":\"progress\",\"step\":0,\"done\":([0-9]{8,}),\"total\":[0-9]+")" || status=$?
[[ $status -eq 1 ]] || die "expected exit 1, got $status: $out"
grep -q '"type":"disconnected","step":0,"disk":"'"$DISK"'","resumable":true' <<<"$out" ||
  die "the move is not reported as resumable: $out"
ls "$MOVES"/move-*-"$at"-"$to"-*.log >/dev/null 2>&1 || die "no progress record in $MOVES"
echo "ok: disconnected during the move; its progress is recorded on this Mac"

hdiutil attach -nomount "$IMAGE" >/dev/null
use_attached
echo "   attached again as $DEV"
out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[{\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"${DISK}s1\"}]}")" &&
  die "a change to a disk with an interrupted move was accepted: $out"
grep -q 'interrupted move' <<<"$out" || die "unexpected refusal: $out"
echo "ok: any other change to that disk is refused"

out="$(helper "{\"version\":1,\"task\":{\"kind\":\"resumeMove\"},\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[]}")" ||
  die "resume failed: $out"
grep -q '"type":"finished","completed":1,"error":null' <<<"$out" || die "resume did not finish: $out"
grep -q 'finished the interrupted move' <<<"$out" || die "no change reported: $out"
ls "$MOVES"/move-*-"$at"-"$to"-* >/dev/null 2>&1 && die "the record is still there after resuming"
read -r fat2 at2 size2 < <(inspect fat32) || die "no FAT32 partition after resuming"
[[ "$at2" -eq "$to" ]] || die "FAT32 starts at $at2, expected $to"
diskutil unmount "$fat2" >/dev/null 2>&1 || true
diskutil verifyVolume "$fat2" >"$WORK/v" 2>&1 || die "verifyVolume failed: $(cat "$WORK/v")"
h="$(dd if="/dev/r$fat2" bs=512 count=1 2>/dev/null | python3 -I -c 'import sys; b = sys.stdin.buffer.read(); print(int.from_bytes(b[28:32], "little"))')"
[[ "$h" -eq $((to / 512)) ]] || die "the boot sector says sector $h, not $((to / 512))"
diskutil mount "$fat2" >/dev/null 2>&1 || true
mp="$(mounted "$fat2")"
[[ -n "$mp" ]] || die "$fat2 does not mount"
(cd "$mp/fusabit-test" && find . -type f ! -name "._*" -exec shasum {} + | sed 's# \./# #' | sort -k2) |
  diff - "$WORK/want" >/dev/null || die "files changed after the resumed move"
echo "ok: the move was resumed: FAT32 at its new start, clean, every file unchanged"
echo
echo "ok: disconnections are reported, and an interrupted move is finished after reconnecting"
