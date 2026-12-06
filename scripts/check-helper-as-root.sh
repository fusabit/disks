#!/usr/bin/env bash
# For maintainers only (it uses sudo): runs the helper bundled in
# the installed app as root on a fresh test disk image, to confirm the
# helper itself works as root, apart from the authorization prompt.
#
#   scripts/check-helper-as-root.sh ["/Applications/Fusabit Disks.app"]
#
# 1. Creates the 3 GB test disk image (scripts/make-test-disk.sh, no sudo).
# 2. Writes a request: format "TEST FAT32" on the image as exFAT "ROOTCHECK".
# 3. Runs `sudo env FUSABIT_IMAGES_ONLY=1 <app>/Contents/Helpers/fusabit-helper
#    --request … --events …` (sudo asks for your password in Terminal). The
#    request and FUSABIT_IMAGES_ONLY=1 both limit it to disk images.
# 4. Shows the events, the exit code and the end of the helper's log, then
#    removes the test image.

source "$(dirname "$0")/test-disk-common.sh"

APP="${1:-/Applications/Fusabit Disks.app}"
HELPER="$APP/Contents/Helpers/fusabit-helper"
[[ -x "$HELPER" ]] || die "no helper at $HELPER"

[[ -z "$(attached_device)" ]] || die "the test disk is attached; run scripts/remove-test-disk.sh first"
"$REPO_ROOT/scripts/make-test-disk.sh" >/dev/null
trap '"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT
DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "the test disk did not attach"
assert_disk_image "$DEV"
DISK="${DEV#/dev/}"

FAT=""
for p in $(diskutil list "$DEV" | grep -oE "${DISK}s[0-9]+$"); do
  [[ "$(plutil -extract VolumeName raw - <<<"$(diskutil info -plist "$p")" 2>/dev/null || true)" == "TEST FAT32" ]] && FAT="$p"
done
[[ "$FAT" =~ ^${DISK}s[0-9]+$ ]] || die "could not find TEST FAT32 on $DEV"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-rootcheck.XXXXXX")" # mode 0700
umask 077
printf '{"version":1,"disks":["%s"],"imagesOnly":true,"operations":[{"kind":"formatPartition","disk":"%s","partition":"%s","fs":"exfat","name":"ROOTCHECK"}]}' \
  "$DISK" "$DISK" "$FAT" >"$WORK/request.json"

echo "Running $HELPER as root on $DEV (the test disk image) — sudo asks for your password:"
status=0
sudo env FUSABIT_IMAGES_ONLY=1 "$HELPER" --request "$WORK/request.json" --events "$WORK/events.jsonl" || status=$?

echo
echo "Exit code: $status"
echo "Events:"
cat "$WORK/events.jsonl" 2>/dev/null || echo "(none)"
echo
echo "Log (/Library/Logs/Fusabit Disks/helper.log, last lines):"
tail -n 12 "/Library/Logs/Fusabit Disks/helper.log" 2>/dev/null || echo "(no log)"
echo
diskutil list "$DEV"
if [[ $status -eq 0 ]] && diskutil list "$DEV" | grep -q ROOTCHECK; then
  echo "OK: the helper works as root (TEST FAT32 is now exFAT ROOTCHECK on the image)."
else
  echo "FAILED: see the exit code, events and log above."
  exit 1
fi
