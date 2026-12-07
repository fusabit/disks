#!/usr/bin/env bash
# Builds tools that only the tests use, never bundled with the app, from the
# same pinned and checksummed sources as scripts/build-fs-tools.sh:
#   e2fsprogs: debugfs          (write and read files on ext4 test images)
#   ntfs-3g:   ntfscp, ntfscat  (write and read files on NTFS test images)
# Output: target/test-tools/bin/ (git-ignored). Used by scripts/test-move.sh.
#
# Usage: scripts/build-test-tools.sh [--force]

set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
eval "$(grep -E '^(E2FS|NTFS)_(VERSION|URL|SHA256)=' "$ROOT/scripts/build-fs-tools.sh")"
OUT="$ROOT/target/test-tools"
WORK="$OUT/build"
STAMP="$OUT/VERSIONS"
WANT="e2fsprogs $E2FS_VERSION
ntfs-3g $NTFS_VERSION"
TOOLS=(debugfs ntfscp ntfscat)

die() { echo "build-test-tools: $*" >&2; exit 1; }
[[ "$(uname -s)" == Darwin ]] || die "run it on a Mac"

if [[ "${1:-}" != --force && -f "$STAMP" && "$(cat "$STAMP")" == "$WANT" ]]; then
  missing=0
  for t in "${TOOLS[@]}"; do [[ -x "$OUT/bin/$t" ]] || missing=1; done
  [[ $missing == 1 ]] || { echo "Test tools are up to date in $OUT/bin"; exit 0; }
fi

rm -rf "$WORK" "$OUT/bin" "$STAMP"
mkdir -p "$WORK/src" "$WORK/stub" "$OUT/bin"
fetch() { # url sha256 file
  local file="$WORK/src/$3" got
  curl -fsSL --retry 3 -o "$file" "$1"
  got="$(shasum -a 256 "$file" | cut -d' ' -f1)"
  [[ "$got" == "$2" ]] || die "checksum mismatch for $3: got $got, expected $2"
}
fetch "$E2FS_URL" "$E2FS_SHA256" e2fsprogs.tar.gz
fetch "$NTFS_URL" "$NTFS_SHA256" ntfs-3g.tgz
cat >"$WORK/stub/pkg-config" <<'STUB'
#!/bin/sh
case "$1" in --version) echo 0.29.2 ;; --atleast-pkgconfig-version) exit 0 ;; *) exit 1 ;; esac
STUB
chmod +x "$WORK/stub/pkg-config"
export PATH="$WORK/stub:/usr/bin:/bin:/usr/sbin:/sbin"
export CC=cc CFLAGS="-O2"
JOBS="$(sysctl -n hw.ncpu)"

echo "Building debugfs (e2fsprogs $E2FS_VERSION)…"
tar -xzf "$WORK/src/e2fsprogs.tar.gz" -C "$WORK"
(
  cd "$WORK/e2fsprogs-$E2FS_VERSION"
  ./configure --disable-shared --disable-nls --disable-fuse2fs --disable-uuidd \
    --enable-libuuid --enable-libblkid >"$WORK/e2fsprogs.log" 2>&1
  make -j"$JOBS" libs >>"$WORK/e2fsprogs.log" 2>&1 && make -C debugfs -j"$JOBS" debugfs >>"$WORK/e2fsprogs.log" 2>&1 \
    || { tail -30 "$WORK/e2fsprogs.log"; exit 1; }
  cp debugfs/debugfs "$OUT/bin/"
)

echo "Building ntfscp and ntfscat (ntfs-3g $NTFS_VERSION)…"
tar -xzf "$WORK/src/ntfs-3g.tgz" -C "$WORK"
(
  cd "$WORK/ntfs-3g-$NTFS_VERSION"
  ./configure --disable-shared --enable-static --disable-ntfs-3g --enable-ntfsprogs \
    --disable-crypto --disable-plugins --disable-mtab --disable-ldconfig >"$WORK/ntfs-3g.log" 2>&1
  make -j"$JOBS" >>"$WORK/ntfs-3g.log" 2>&1 || { tail -30 "$WORK/ntfs-3g.log"; exit 1; }
  cp ntfsprogs/ntfscp ntfsprogs/ntfscat "$OUT/bin/"
)
rm -rf "$WORK"
printf '%s' "$WANT" >"$STAMP"
echo "Done: $OUT/bin"
