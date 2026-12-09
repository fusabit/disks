#!/usr/bin/env bash
# Create and delete partitions of every file system, on GPT and MBR, on the
# test disk image only (no sudo: attached images belong to the user), and
# compare the real partition table after every Apply with the app's own
# preview (`core::ops::plan`, printed by helper/examples/preview.rs before
# the Apply): the same partitions, each at exactly the planned start with
# exactly the planned size, holding the planned file system (read from its
# first bytes), and nothing else: no Apple_Boot or other partition that
# diskutil adds or removes on its own.
#
# On GPT a small Apple_Boot partition (made here by diskutil, as macOS
# does next to some partitions) follows the FAT32 partition: deleting
# FAT32 must leave it (`diskutil eraseVolume free` removed it too).
#
# It erases the test image's partitions; make a fresh test disk afterwards
# if you need the original layout. Every request sets imagesOnly and the
# helper runs with FUSABIT_IMAGES_ONLY=1.

source "$(dirname "$0")/test-disk-common.sh"

DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "the test disk is not attached; run scripts/make-test-disk.sh first"
assert_disk_image "$DEV"
DISK="${DEV#/dev/}"

cargo build -q -p fusabit-helper --example preview --manifest-path "$REPO_ROOT/Cargo.toml"
cargo build -q -p fusabit-helper --manifest-path "$REPO_ROOT/Cargo.toml"
HELPER="$REPO_ROOT/target/debug/fusabit-helper"
PREVIEW="$REPO_ROOT/target/debug/examples/preview"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-create-delete.XXXXXX")"
chmod 700 "$WORK"
trap 'rm -rf "$WORK"' EXIT

MIB=1048576
PART=$((272 * MIB)) # FAT32 needs 261 MiB (core's smallest size)

field() { plutil -extract "$2" raw - <<<"$(diskutil info -plist "$1")" 2>/dev/null || true; }
slices() { diskutil list "$DISK" | grep -oE "${DISK}s[0-9]+$" || true; }
slice_at() { # the slice that starts at byte $1
  local p
  for p in $(slices); do
    [[ "$(field "$p" PartitionMapPartitionOffset)" == "$1" ]] && { echo "$p"; return; }
  done
  die "no partition at byte $1"
}

# The file system on a slice, from its own first bytes (read-only).
fs_on() {
  local hex
  hex="$(dd if="/dev/r$1" bs=4096 count=1 2>/dev/null | xxd -p | tr -d '\n')"
  if [[ "${hex:6:16}" == "$(printf 'NTFS    ' | xxd -p)" ]]; then echo ntfs
  elif [[ "${hex:6:16}" == "$(printf 'EXFAT   ' | xxd -p)" ]]; then echo exfat
  elif [[ "${hex:164:16}" == "$(printf 'FAT32   ' | xxd -p)" ]]; then echo fat32
  elif [[ "${hex:108:16}" == "$(printf 'FAT16   ' | xxd -p)" ]]; then echo fat16
  elif [[ "${hex:2048:4}" == "482b" || "${hex:2048:4}" == "4858" ]]; then echo hfsplus
  elif [[ "${hex:64:8}" == "$(printf 'NXSB' | xxd -p)" ]]; then echo apfs
  elif [[ "${hex:2160:4}" == "53ef" ]]; then
    # ext4: extents (incompatible feature 0x40); ext3: a journal
    # (compatible feature 0x4); ext2: neither.
    if (( 0x${hex:2240:2} & 0x40 )); then echo ext4
    elif (( 0x${hex:2232:2} & 0x4 )); then echo ext3
    else echo ext2
    fi
  else echo none
  fi
}

# The real table: "<start> <size> <file system>", by start.
actual() {
  local p
  for p in $(slices); do
    echo "$(field "$p" PartitionMapPartitionOffset) $(field "$p" Size) $(fs_on "$p")"
  done | sort -n
}

# Previews the queue $2 (JSON operations), applies it, and compares.
apply_and_compare() {
  local name="$1" json status=0
  json="{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$2]}"
  printf '%s' "$json" >"$WORK/$name.json"
  "$PREVIEW" "$WORK/$name.json" | sort -n >"$WORK/$name.preview" || die "$name: no preview"
  FUSABIT_IMAGES_ONLY=1 "$HELPER" --request "$WORK/$name.json" --events "$WORK/$name.events" \
    >/dev/null 2>"$WORK/$name.err" || status=$?
  [[ $status -eq 0 ]] || die "$name: helper exit $status: $(cat "$WORK/$name.events")"
  grep -q '"type":"finished".*"error":null' "$WORK/$name.events" ||
    die "$name: did not finish cleanly: $(tail -1 "$WORK/$name.events")"
  actual >"$WORK/$name.actual"
  local want got
  want="$(wc -l <"$WORK/$name.preview" | tr -d ' ')"
  got="$(wc -l <"$WORK/$name.actual" | tr -d ' ')"
  [[ "$want" == "$got" ]] ||
    die "$name: $got partitions instead of the $want previewed:
preview:
$(cat "$WORK/$name.preview")
real:
$(cat "$WORK/$name.actual")"
  paste -d ' ' "$WORK/$name.preview" "$WORK/$name.actual" |
    while read -r ps psz pfs as asz afs; do
      [[ "$ps" == "$as" && "$psz" == "$asz" ]] ||
        die "$name: partition at $as ($asz bytes), previewed at $ps ($psz bytes)"
      [[ "$pfs" == "-" || "$pfs" == "$afs" ]] ||
        die "$name: the partition at $as holds $afs, previewed $pfs"
    done
  echo "ok: $name ($got partitions, as previewed)"
}

create() { # offset fs
  echo "{\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$1,\"start\":$1,\"size\":$PART,\"fs\":\"$2\",\"name\":\"\"}"
}
delete() { # offset
  echo "{\"kind\":\"deletePartition\",\"disk\":\"$DISK\",\"partition\":\"$(slice_at "$1")\",\"offset\":$1}"
}
at() { echo $((MIB + $1 * (PART + 64 * MIB))); } # n-th place, 64 MiB apart

# ---------------------------------------------------------------- GPT
apply_and_compare gpt-new "{\"kind\":\"newPartitionTable\",\"disk\":\"$DISK\",\"scheme\":\"gpt\"}"
FS=(apfs hfsPlus exfat fat32 ext4 ntfs fat16 ext3 ext2)
ops=""
for i in "${!FS[@]}"; do ops+="${ops:+,}$(create "$(at "$i")" "${FS[$i]}")"; done
apply_and_compare gpt-create-all "$ops"

# An Apple_Boot partition right after FAT32, as diskutil makes them.
fat="$(slice_at "$(at 3)")"
diskutil addPartition "$fat" "%Apple_Boot%" "%noformat%" 32M >/dev/null
boot=""
for p in $(slices); do [[ "$(field "$p" Content)" == Apple_Boot ]] && boot+="$p"; done
[[ -n "$boot" ]] || die "could not make the Apple_Boot partition"
boot_at="$(field "$boot" PartitionMapPartitionOffset)"
(( boot_at > $(at 3) && boot_at < $(at 4) )) || die "Apple_Boot is not after FAT32 ($boot_at)"

# Delete every file system (FAT32 with the Apple_Boot after it), in one
# queue; then make each again where another one was, and delete the rest.
ops=""
for i in "${!FS[@]}"; do ops+="${ops:+,}$(delete "$(at "$i")")"; done
apply_and_compare gpt-delete-all "$ops"
# (macOS may list it under another identifier now.)
boot="$(slices)"
[[ "$(field "$boot" Content)" == Apple_Boot ]] || die "gpt-delete-all: the Apple_Boot partition is gone"
[[ "$(field "$boot" PartitionMapPartitionOffset)" == "$boot_at" ]] || die "Apple_Boot moved"
echo "ok: the Apple_Boot partition after FAT32 is still there"

ops=""
for i in 0 1 2; do ops+="${ops:+,}$(create "$(at "$i")" "${FS[$((5 - i))]}")"; done
apply_and_compare gpt-create-again "$ops"
ops="$(delete "$(at 1)"),$(create "$(at 4)" apfs),$(delete "$(at 0)")"
apply_and_compare gpt-mixed "$ops"

# ---------------------------------------------------------------- MBR
apply_and_compare mbr-new "{\"kind\":\"newPartitionTable\",\"disk\":\"$DISK\",\"scheme\":\"mbr\"}"
MFS=(hfsPlus exfat fat32 ext4)
ops=""
for i in "${!MFS[@]}"; do ops+="${ops:+,}$(create "$(at "$i")" "${MFS[$i]}")"; done
apply_and_compare mbr-create-four "$ops"
ops="$(delete "$(at 0)"),$(delete "$(at 2)"),$(create "$(at 0)" ntfs),$(create "$(at 4)" fat32)"
apply_and_compare mbr-delete-and-create "$ops"
ops=""
for i in 0 1 3 4; do ops+="${ops:+,}$(delete "$(at "$i")")"; done
apply_and_compare mbr-delete-all "$ops"
[[ -z "$(slices)" ]] || die "mbr-delete-all: partitions left: $(slices)"
MFS=(fat16 ext3 ext2 ntfs)
ops=""
for i in "${!MFS[@]}"; do ops+="${ops:+,}$(create "$(at "$i")" "${MFS[$i]}")"; done
apply_and_compare mbr-create-fat16-ext3-ext2 "$ops"
ops=""
for i in "${!MFS[@]}"; do ops+="${ops:+,}$(delete "$(at "$i")")"; done
apply_and_compare mbr-delete-fat16-ext3-ext2 "$ops"
[[ -z "$(slices)" ]] || die "mbr-delete-fat16-ext3-ext2: partitions left: $(slices)"

echo "All create/delete tests passed: the real tables match the previews."
