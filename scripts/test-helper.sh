#!/usr/bin/env bash
# Runs fusabit-helper end to end on the test disk image (no sudo: attached
# images belong to the user). Needs the GPT test disk from
# scripts/make-test-disk.sh; it changes that image, so make a fresh one
# afterwards if you need the original layout.
#
#   1. The helper must refuse, without writing anything: the internal boot
#      disk (disk0), a request naming a disk no operation needs, and a
#      physical disk while images-only.
#   2. Then it applies, on the image only: format TEST FAT32 as exFAT,
#      delete the NTFS partition, and create a new exFAT partition in the
#      space that frees (our own table write plus eraseVolume).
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
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-helper-test.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# Runs the helper on $1 (request JSON); prints the events; returns its exit status.
run_helper() {
  local name="$1" json="$2" status=0
  printf '%s' "$json" >"$WORK/$name.json"
  FUSABIT_IMAGES_ONLY=1 "$HELPER" --request "$WORK/$name.json" --events "$WORK/$name.events" \
    2>"$WORK/$name.err" || status=$?
  cat "$WORK/$name.events"
  return "$status"
}

expect_refused() {
  local name="$1" json="$2" want="$3" status=0 out
  out="$(run_helper "$name" "$json")" || status=$?
  [[ $status -eq 2 ]] || die "$name: expected exit 2 (refused), got $status: $out"
  grep -q '"type":"refused"' <<<"$out" || die "$name: no refused event: $out"
  grep -q "$want" <<<"$out" || die "$name: expected \"$want\" in: $out"
  grep -q '"type":"started"' <<<"$out" && die "$name: the helper started running"
  echo "ok: refused $name"
}

# Slice of the image whose file system is $1 (diskutil's FilesystemType)
# and, if given, whose volume name is $2.
slice_with_fs() {
  local p info
  for p in $(diskutil list "$DEV" | grep -oE "${DISK}s[0-9]+$"); do
    info="$(diskutil info -plist "$p")"
    [[ "$(plutil -extract FilesystemType raw - <<<"$info" 2>/dev/null || true)" == "$1" ]] || continue
    [[ -z "${2:-}" || "$(plutil -extract VolumeName raw - <<<"$info" 2>/dev/null || true)" == "$2" ]] || continue
    echo "$p"
    return 0
  done
}
offset_of() {
  plutil -extract PartitionMapPartitionOffset raw - <<<"$(diskutil info -plist "$1")"
}

FAT="$(slice_with_fs msdos "TEST FAT32")"
NTFS="$(slice_with_fs ntfs)"
[[ -n "$FAT" && -n "$NTFS" ]] || die "could not find the FAT32 and NTFS partitions (make a fresh test disk)"
for p in "$FAT" "$NTFS"; do
  [[ "$p" =~ ^${DISK}s[0-9]+$ ]] || die "unexpected partition $p"
done
NTFS_AT="$(offset_of "$NTFS")"

echo "Refusals (nothing may run):"
expect_refused internal \
  '{"version":1,"disks":["disk0"],"imagesOnly":true,"operations":[{"kind":"repair","disk":"disk0","partition":null}]}' \
  'disk0 is protected'
expect_refused extra-disk \
  "{\"version\":1,\"disks\":[\"$DISK\",\"disk0\"],\"imagesOnly\":true,\"operations\":[{\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"$NTFS\"}]}" \
  'no operation changes it'
expect_refused not-in-request \
  "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[{\"kind\":\"deletePartition\",\"disk\":\"disk0\",\"partition\":\"disk0s1\"}]}" \
  'not one of the disks in the request'
expect_refused shell-string \
  "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[],\"commands\":[\"diskutil eraseDisk\"]}" \
  'not valid'

echo
echo "Full run on $DEV (the disk image):"
out="$(run_helper apply "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[
  {\"kind\":\"formatPartition\",\"disk\":\"$DISK\",\"partition\":\"$FAT\",\"fs\":\"exfat\",\"name\":\"HELPERFMT\"},
  {\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"$NTFS\"},
  {\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$NTFS_AT,\"size\":200000000,\"fs\":\"exfat\",\"name\":\"\"}
]}")" || die "the helper failed: $out $(cat "$WORK/apply.err")"
echo "$out"
grep -q '"type":"finished","completed":3,"error":null' <<<"$out" || die "not all 3 steps finished"

list="$(diskutil list "$DEV")"
echo "$list"
grep -q "HELPERFMT" <<<"$list" || die "the formatted partition is missing"
grep -q "Untitled" <<<"$list" || die "the new partition (empty name -> Untitled) is missing"
[[ -z "$(slice_with_fs ntfs)" ]] || die "the NTFS partition is still there"
echo
echo "ok: the helper applied all 3 steps to $DEV"
