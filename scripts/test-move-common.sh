# Shared by test-move.sh and test-fast-move.sh (sourced after
# test-disk-common.sh): the helper, the test files, and checks of a
# partition's files and file system. Test disk images only.

cargo build -q -p fusabit-helper --manifest-path "$REPO_ROOT/Cargo.toml"
"$REPO_ROOT/scripts/build-test-tools.sh" >/dev/null
HELPER="$REPO_ROOT/target/debug/fusabit-helper"
TOOLS="$REPO_ROOT/target/fs-tools/bin"
TEST_TOOLS="$REPO_ROOT/target/test-tools/bin"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/fusabit-move-test.XXXXXX")"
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

# The events of the last apply.
LAST_OUT=""
apply() { # one operation (JSON)
  local out
  out="$(helper "{\"version\":1,\"disks\":[\"$DISK\"],\"imagesOnly\":true,\"operations\":[$1]}")" ||
    die "apply failed: $out"
  LAST_OUT="$out"
  grep -q '"type":"finished","completed":[0-9]*,"error":null' <<<"$out" || die "the steps did not finish: $out"
  grep '"type":"changed"' <<<"$out" | sed 's/.*"change":"\(.*\)"}/    changed: \1/'
  grep -q '"type":"progress"' <<<"$out" || [[ "$1" != *newStart* ]] || die "a move reported no progress"
}

mounted() { diskutil info -plist "$1" | plutil -extract MountPoint raw - 2>/dev/null || true; }

# Puts the test files on a partition.
put_files() { # fs partition
  local mp f
  case "$1" in
    hfsplus | fat32 | exfat)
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
    hfsplus | fat32 | exfat)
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
    hfsplus | fat32 | exfat)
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
