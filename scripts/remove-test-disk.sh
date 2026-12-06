#!/usr/bin/env bash
# Detaches and deletes the disk image made by scripts/make-test-disk.sh.

source "$(dirname "$0")/test-disk-common.sh"

DEV="$(attached_device)"
if [[ -n "$DEV" ]]; then
  assert_disk_image "$DEV"
  echo "Detaching $DEV…"
  hdiutil detach -quiet "$DEV" || hdiutil detach -quiet -force "$DEV"
else
  echo "The test disk is not attached."
fi

if [[ -e "$IMAGE" ]]; then
  echo "Deleting $IMAGE…"
  rm -f "$IMAGE"
fi
echo "Done."
