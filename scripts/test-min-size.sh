#!/usr/bin/env bash
# Partitions made by the app stay editable, on test disk images only (no
# sudo: attached images belong to the user). For every file system New
# Partition offers, on a fresh GPT test image:
#
#   1. create it at its smallest size (core's `NewFs::min_size`, printed by
#      helper/examples/limits.rs), 8 MiB after the start of the free space;
#   2. core offers Resize/Move for it, never below that size;
#   3. grow it by 64 MiB, shrink it back to its smallest size, and move it
#      right by 32 MiB (APFS: no move; exFAT: only the move);
#   4. after every step the helper has verified start and size, and the
#      file system is clean.
#
# Then a 239 MB FAT32 partition with 512-byte clusters (what diskutil makes
# up to 260 MiB; made directly with diskutil, as another tool would): core
# offers it as Move only, the helper moves it and refuses to resize it.
#
# Every request sets imagesOnly and the helper runs with
# FUSABIT_IMAGES_ONLY=1. The test disk is removed at the end.
#
#   scripts/test-min-size.sh [file systems…]

source "$(dirname "$0")/test-disk-common.sh"
source "$REPO_ROOT/scripts/test-move-common.sh"
cargo build -q -p fusabit-helper --example limits --manifest-path "$REPO_ROOT/Cargo.toml"
LIMITS="$REPO_ROOT/target/debug/examples/limits"
trap '"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true; rm -rf "$WORK"' EXIT

"$REPO_ROOT/scripts/remove-test-disk.sh" >/dev/null 2>&1 || true
"$REPO_ROOT/scripts/make-test-disk.sh" >/dev/null
DEV="$(attached_device)"
[[ -n "$DEV" ]] || die "the test disk is not attached"
assert_disk_image "$DEV"
DISK="${DEV#/dev/}"
LIMITS_OUT=""
limits() { LIMITS_OUT="$("$LIMITS" "$DISK")"; }

# core's smallest new partition for a file system key.
smallest() { limits; tr ' \t' '\n\n' <<<"$(head -1 <<<"$LIMITS_OUT")" | sed -n "s/^$1=//p"; }

# "id fs start current min max reason" of the partition starting at $1.
at() {
  limits
  awk -F'\t' -v s="$1" '$3 == s { print $1, $2, $3, $4, $5, $6 }' <<<"$LIMITS_OUT"
}
# Why it can't be resized at all, and why its size can't change ("-": none).
reason_at() { limits; awk -F'\t' -v s="$1" '$3 == s { print $9 }' <<<"$LIMITS_OUT"; }
size_reason_at() { limits; awk -F'\t' -v s="$1" '$3 == s { print $10 }' <<<"$LIMITS_OUT"; }

clean() { # fs partition
  case "$1" in
    fat16) diskutil verifyVolume "$2" >"$WORK/v" 2>&1 || die "verifyVolume failed on $2: $(cat "$WORK/v")" ;;
    ext2 | ext3) "$TOOLS/e2fsck" -f -n "/dev/r$2" >"$WORK/v" 2>&1 || die "e2fsck found problems on $2: $(cat "$WORK/v")" ;;
    apfs) ;; # diskutil resizeContainer checks it itself
    *) is_clean "$1" "$2" ;;
  esac
}

key_of() { case "$1" in hfsPlus) echo hfsplus ;; *) echo "$1" ;; esac; }

resize_op() { # id offset size [newStart]
  echo "{\"kind\":\"resizePartition\",\"disk\":\"$DISK\",\"partition\":\"$1\",\"offset\":$2,\"size\":$3${4:+,\"newStart\":$4}}"
}

AT=$((9 * MIB))
for fs in ${*:-apfs hfsPlus exfat fat32 fat16 ntfs ext4 ext3 ext2}; do
  key="$(key_of "$fs")"
  min="$(smallest "$key")"
  [[ -n "$min" ]] || die "$fs: no smallest size from core"
  echo "$fs: smallest new partition $((min / MIB)) MiB"
  helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[
    {\"kind\":\"newPartitionTable\",\"disk\":\"$DISK\",\"scheme\":\"gpt\"}]}" >/dev/null
  apply "{\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$MIB,\"start\":$AT,\"size\":$min,\"fs\":\"$fs\",\"name\":\"\"}"
  # One MiB less is refused by core (the same rule as the dialog's).
  out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[{\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$((AT + min)),\"size\":$((min - MIB)),\"fs\":\"$fs\",\"name\":\"\"}]}")" &&
    die "$fs: a partition below the smallest size was created" || true
  grep -q "so that it can be resized later" <<<"$out" || die "$fs: unexpected refusal: $out"

  read -r id k start cur lo hi < <(at "$AT") || die "$fs: no partition at $AT"
  [[ "$k" == "$key" && "$cur" == "$min" ]] || die "$fs: made $k of $cur bytes, planned $key of $min"
  [[ "$(reason_at "$AT")" == - ]] || die "$fs: can't be resized: $(reason_at "$AT")"
  clean "$key" "$id"
  if [[ $fs == exfat ]]; then
    (( lo == cur && hi == cur )) || die "exFAT: size should be fixed, got $lo..$hi"
  else
    (( lo <= cur )) || die "$fs: smallest size $lo above the size it was made with ($cur)"
    (( hi >= cur + 64 * MIB )) || die "$fs: can't grow by 64 MiB (largest $hi)"
    apply "$(resize_op "$id" "$AT" $((min + 64 * MIB)))"
    read -r id k start cur lo hi < <(at "$AT")
    [[ "$cur" == $((min + 64 * MIB)) ]] || die "$fs: grown to $cur"
    clean "$key" "$id"
    (( lo <= min )) || die "$fs: grown, its smallest size is $lo, more than $min"
    apply "$(resize_op "$id" "$AT" "$min")"
    read -r id k start cur lo hi < <(at "$AT")
    [[ "$cur" == "$min" ]] || die "$fs: shrunk back to $cur, not $min"
    clean "$key" "$id"
    # FAT's own smallest size, from its boot sector, may be a little
    # lower (FAT32 257 MiB): fatresize must accept exactly that.
    if (( lo < cur )); then
      apply "$(resize_op "$id" "$AT" "$lo")"
      read -r id k start cur lo2 hi < <(at "$AT")
      [[ "$cur" == "$lo" ]] || die "$fs: shrunk to $cur, not its smallest size $lo"
      clean "$key" "$id"
      min="$cur"
      echo "ok: $fs shrunk to its own smallest size, $((lo / MIB)) MiB"
    fi
  fi
  if [[ $fs != apfs ]]; then
    apply "$(resize_op "$id" "$AT" "$min" $((AT + 32 * MIB)))"
    read -r id k start cur lo hi < <(at $((AT + 32 * MIB))) || die "$fs: not found after the move"
    [[ "$cur" == "$min" ]] || die "$fs: moved, size $cur"
    clean "$key" "$id"
  fi
  case $fs in
    apfs) echo "ok: $fs made at its smallest size, grown and shrunk back (APFS can't move)" ;;
    exfat) echo "ok: $fs made at its smallest size and moved (exFAT can't be resized)" ;;
    *) echo "ok: $fs made at its smallest size, grown, shrunk back and moved" ;;
  esac
done

# A 239 MB FAT32 partition with 512-byte clusters, made by diskutil.
helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[
  {\"kind\":\"newPartitionTable\",\"disk\":\"$DISK\",\"scheme\":\"gpt\"}]}" >/dev/null
apply "{\"kind\":\"createPartition\",\"disk\":\"$DISK\",\"offset\":$MIB,\"start\":$AT,\"size\":238026752,\"fs\":\"exfat\",\"name\":\"\"}"
read -r id k start cur lo hi < <(at "$AT")
assert_disk_image "$DEV"
diskutil eraseVolume FAT32 TINY "$id" >/dev/null
read -r id k start cur lo hi < <(at "$AT")
[[ "$k" == fat32 && "$lo" == "$cur" && "$hi" == "$cur" ]] || die "tiny FAT32: $k $lo..$hi of $cur"
size_reason_at "$AT" | grep -q "uses 512-byte clusters, so it can only be moved, not resized" || die "tiny FAT32: no reason: $(size_reason_at "$AT")"
out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$(resize_op "$id" "$AT" $((cur + 64 * MIB)))]}")" &&
  die "tiny FAT32 was resized" || true
grep -q "uses 512-byte clusters, so it can only be moved, not resized" <<<"$out" || die "tiny FAT32: unexpected refusal: $out"
apply "$(resize_op "$id" "$AT" "$cur" $((AT + 32 * MIB)))"
read -r id k start cur lo hi < <(at $((AT + 32 * MIB))) || die "tiny FAT32: not found after the move"
clean fat32 "$id"
echo "ok: a 239 MB FAT32 with 512-byte clusters moves, and is not resized"
echo "All minimum-size tests passed."
