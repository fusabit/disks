#!/usr/bin/env bash
# The helper's mount blocking ends when its process ends, however it ends.
# On the test disk image only (no sudo): a process holds a MountGuard on
# the image (crates/platform/examples/mount_guard_check.rs, which refuses
# anything but a disk image); macOS must not mount the image's partitions
# while it lives. It is then killed (SIGKILL, and SIGTRAP as in a crash)
# and the partitions must mount again at once. DiskArbitration drops a
# client's approval callbacks when the client's session goes away, and the
# kernel ends the session when the process ends.
# Then a file is kept open on the FAT32 partition and a resize is sent to
# the helper: it must stop before writing anything (no command run, size
# unchanged, still mounted) and name the app ("tail") in an inUse event.
#
#   scripts/test-mount-guard.sh

source "$(dirname "$0")/test-disk-common.sh"

cargo build -q -p fusabit-platform --example mount_guard_check --manifest-path "$REPO_ROOT/Cargo.toml"
CHECK="$REPO_ROOT/target/debug/examples/mount_guard_check"
trap '"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true' EXIT

"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true
"$REPO_ROOT/scripts/make-test-disk.sh" >/dev/null
DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "the test disk did not attach"
assert_disk_image "$DEV"
DISK="${DEV#/dev/}"
FAT="$(diskutil list "$DEV" | awk '/TEST FAT32/ {print $NF; exit}')"
[[ "$FAT" =~ ^${DISK}s[0-9]+$ ]] || die "no FAT32 partition on $DEV"

mounted() { diskutil info -plist "$FAT" | plutil -extract MountPoint raw - 2>/dev/null || true; }

for sig in KILL TRAP; do
  diskutil unmountDisk "$DEV" >/dev/null
  "$CHECK" "$DISK" 600 >/dev/null 2>&1 &
  pid=$!
  sleep 1
  diskutil mount "$FAT" >/dev/null 2>&1 || true
  [[ -z "$(mounted)" ]] || die "$FAT was mounted while the guard held it"
  kill -"$sig" "$pid"
  wait "$pid" 2>/dev/null || true
  diskutil mount "$FAT" >/dev/null 2>&1 || die "$FAT does not mount after SIG$sig"
  [[ -n "$(mounted)" ]] || die "$FAT is not mounted after SIG$sig"
  echo "ok: blocking ended when the holder got SIG$sig"
done
echo "ok: mount blocking never outlives its process"

# A partition in use: Apply stops before unmounting or writing anything,
# names the app, and leaves the disk as it was.
cargo build -q -p fusabit-helper --manifest-path "$REPO_ROOT/Cargo.toml"
diskutil mount "$FAT" >/dev/null 2>&1 || true
mp="$(mounted)"
[[ -n "$mp" ]] || die "$FAT is not mounted"
echo hello >"$mp/open.txt"
tail -f "$mp/open.txt" >/dev/null &
holder=$!
at="$(diskutil info -plist "$FAT" | plutil -extract PartitionMapPartitionOffset raw -)"
size="$(diskutil info -plist "$FAT" | plutil -extract TotalSize raw -)"
W="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-inuse.XXXXXX")"
printf '{"version":1,"disks":["%s"],"imagesOnly":true,"operations":[{"kind":"resizePartition","disk":"%s","partition":"%s","offset":%s,"size":%s}]}' \
  "$DISK" "$DISK" "$FAT" "$at" $((size - 50 * 1048576)) >"$W/r.json"
status=0
FUSABIT_IMAGES_ONLY=1 "$REPO_ROOT/target/debug/fusabit-helper" --request "$W/r.json" --events "$W/e" >/dev/null 2>&1 || status=$?
kill "$holder"; wait "$holder" 2>/dev/null || true
out="$(cat "$W/e")"
rm -rf "$W"
[[ $status -eq 1 ]] || die "expected exit 1, got $status: $out"
grep -q '"type":"inUse"' <<<"$out" || die "no inUse event: $out"
grep -q '"apps":\["tail"\]' <<<"$out" || die "the app was not named: $out"
grep -q '"type":"command"' <<<"$out" && die "a command ran although the partition was in use: $out"
grep -q '"type":"changed"' <<<"$out" && die "something was changed: $out"
[[ -n "$(mounted)" ]] || die "$FAT is no longer mounted"
[[ "$(diskutil info -plist "$FAT" | plutil -extract TotalSize raw -)" == "$size" ]] || die "$FAT changed size"
echo "ok: a partition in use stops Apply before anything runs, naming the app"
