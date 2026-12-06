# Shared by make-test-disk.sh and remove-test-disk.sh. Not run directly.
#
# Safety: these scripts only ever touch the disk image they create in
# scratch/, and the device macOS attaches *from that image file*. They never
# take a device name from the user, never use sudo, and refuse to continue
# if the device does not look like a disk image.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
SCRATCH_DIR="$REPO_ROOT/scratch"
IMAGE="$SCRATCH_DIR/fusabit-test-disk.dmg"

die() {
  echo "error: $*" >&2
  exit 1
}

# Prints the whole-disk device (e.g. /dev/disk7) attached from $IMAGE, or
# nothing if it is not attached. Asks hdiutil, not a state file, so a stale
# record can never point at another disk.
attached_device() {
  local plist count i path entities j dev
  plist="$(hdiutil info -plist)"
  count="$(plutil -extract images raw - <<<"$plist" 2>/dev/null || echo 0)"
  for ((i = 0; i < count; i++)); do
    path="$(plutil -extract "images.$i.image-path" raw - <<<"$plist" 2>/dev/null || true)"
    [[ "$path" == "$IMAGE" ]] || continue
    entities="$(plutil -extract "images.$i.system-entities" raw - <<<"$plist" 2>/dev/null || echo 0)"
    for ((j = 0; j < entities; j++)); do
      dev="$(plutil -extract "images.$i.system-entities.$j.dev-entry" raw - <<<"$plist")"
      # The whole disk is the entry without a slice suffix.
      if [[ "$dev" =~ ^/dev/disk[0-9]+$ ]]; then
        echo "$dev"
        return 0
      fi
    done
  done
}

# Refuses anything that macOS does not report as a disk image.
assert_disk_image() {
  local dev="$1" info
  [[ "$dev" =~ ^/dev/disk[0-9]+$ ]] || die "unexpected device name: $dev"
  info="$(diskutil info -plist "$dev")"
  [[ "$(plutil -extract BusProtocol raw - <<<"$info" 2>/dev/null)" == "Disk Image" ]] ||
    die "$dev is not a disk image; refusing to touch it"
  [[ "$(plutil -extract VirtualOrPhysical raw - <<<"$info" 2>/dev/null)" == "Virtual" ]] ||
    die "$dev is not a virtual device; refusing to touch it"
}
