#!/usr/bin/env bash
# Builds the file-system tools Fusabit Disks bundles inside the .app, from
# source, as arm64 macOS binaries (minimum macOS 13) that link only
# system libraries:
#   e2fsprogs: mke2fs, e2fsck, resize2fs, tune2fs
#   ntfs-3g:   mkntfs, ntfsresize, ntfsfix, ntfslabel  (no FUSE driver)
#
# Output: target/fs-tools/bin/ (git-ignored). The app bundle picks them up
# from there (tauri.conf.json, bundle.macOS.files). Re-running is cheap:
# nothing is rebuilt when the output matches the pinned versions.
#
# Reproducible: the source tarballs are pinned by version and SHA-256.
# Needs only the Xcode command-line tools (clang, make) and curl at build
# time; nothing from Homebrew, and nothing at run time.
#
# Usage: scripts/build-fs-tools.sh [--force]

set -euo pipefail

E2FS_VERSION=1.47.4
E2FS_URL="https://mirrors.edge.kernel.org/pub/linux/kernel/people/tytso/e2fsprogs/v${E2FS_VERSION}/e2fsprogs-${E2FS_VERSION}.tar.gz"
E2FS_SHA256=da274408bebbfd13a5a2fc3cfc66e3ffff17c48534673aa67f88d49b99123b96

NTFS_VERSION=2026.11.30
NTFS_URL="https://tuxera.com/opensource/ntfs-3g_ntfsprogs-${NTFS_VERSION}.tgz"
NTFS_SHA256=ef7162b8a94dc1a718d6e1e035345ae5ab96e8fa662b08ffccf06dd46baded43

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/target/fs-tools"
WORK="$OUT/build"
STAMP="$OUT/VERSIONS"
WANT="e2fsprogs $E2FS_VERSION
ntfs-3g $NTFS_VERSION"
TOOLS=(mke2fs e2fsck resize2fs tune2fs mkntfs ntfsresize ntfsfix ntfslabel)

die() { echo "build-fs-tools: $*" >&2; exit 1; }

[[ "$(uname -s)" == Darwin ]] || die "this script builds the macOS tools; run it on a Mac"

if [[ "${1:-}" != --force && -f "$STAMP" && "$(cat "$STAMP")" == "$WANT" ]]; then
  missing=0
  for t in "${TOOLS[@]}"; do [[ -x "$OUT/bin/$t" ]] || missing=1; done
  if [[ $missing == 0 ]]; then
    echo "File-system tools are up to date in $OUT/bin"
    exit 0
  fi
fi

command -v cc >/dev/null || die "the Xcode command-line tools are needed (xcode-select --install)"

rm -rf "$WORK" "$OUT/bin" "$STAMP"
mkdir -p "$WORK/src" "$WORK/stub" "$OUT/bin"

fetch() { # url sha256 file
  local file="$WORK/src/$3"
  echo "Downloading $1"
  curl -fsSL --retry 3 -o "$file" "$1"
  local got
  got="$(shasum -a 256 "$file" | cut -d' ' -f1)"
  [[ "$got" == "$2" ]] || die "checksum mismatch for $3: got $got, expected $2"
}
fetch "$E2FS_URL" "$E2FS_SHA256" e2fsprogs.tar.gz
fetch "$NTFS_URL" "$NTFS_SHA256" ntfs-3g.tgz

# ntfs-3g's configure insists on pkg-config, but with the FUSE driver and
# crypto turned off it needs no package from it.
cat > "$WORK/stub/pkg-config" <<'EOF'
#!/bin/sh
case "$1" in --version) echo 0.29.2 ;; --atleast-pkgconfig-version) exit 0 ;; *) exit 1 ;; esac
EOF
chmod +x "$WORK/stub/pkg-config"

export PATH="$WORK/stub:/usr/bin:/bin:/usr/sbin:/sbin"
export MACOSX_DEPLOYMENT_TARGET=13.0
export CC=cc
export CFLAGS="-arch arm64 -O2"
export LDFLAGS="-arch arm64"
JOBS="$(sysctl -n hw.ncpu)"

echo "Building e2fsprogs $E2FS_VERSION…"
tar -xzf "$WORK/src/e2fsprogs.tar.gz" -C "$WORK"
(
  cd "$WORK/e2fsprogs-$E2FS_VERSION"
  ./configure --host=aarch64-apple-darwin --disable-shared --disable-nls \
    --disable-fuse2fs --disable-uuidd --disable-defrag --disable-debugfs \
    --disable-imager --disable-e2initrd-helper --disable-tdb \
    --enable-libuuid --enable-libblkid >"$WORK/e2fsprogs.log" 2>&1
  make -j"$JOBS" libs progs >>"$WORK/e2fsprogs.log" 2>&1 \
    || { tail -30 "$WORK/e2fsprogs.log"; exit 1; }
  cp misc/mke2fs misc/tune2fs e2fsck/e2fsck resize/resize2fs "$OUT/bin/"
)

echo "Building ntfs-3g $NTFS_VERSION (ntfsprogs only, no FUSE driver)…"
tar -xzf "$WORK/src/ntfs-3g.tgz" -C "$WORK"
(
  cd "$WORK/ntfs-3g-$NTFS_VERSION"
  ./configure --host=aarch64-apple-darwin --disable-shared --enable-static \
    --disable-ntfs-3g --enable-ntfsprogs --disable-crypto --disable-plugins \
    --disable-extras --disable-mtab --disable-ldconfig >"$WORK/ntfs-3g.log" 2>&1
  make -j"$JOBS" >>"$WORK/ntfs-3g.log" 2>&1 \
    || { tail -30 "$WORK/ntfs-3g.log"; exit 1; }
  cp ntfsprogs/mkntfs ntfsprogs/ntfsresize ntfsprogs/ntfsfix ntfsprogs/ntfslabel "$OUT/bin/"
)

echo "Checking the binaries…"
for t in "${TOOLS[@]}"; do
  f="$OUT/bin/$t"
  strip -x "$f"
  file "$f" | grep -q "Mach-O 64-bit executable arm64" || die "$t is not an arm64 executable"
  # Only system libraries: nothing from Homebrew or /usr/local.
  if otool -L "$f" | tail -n +2 | grep -vE '^\s+(/usr/lib/|/System/Library/)'; then
    die "$t links a library that is not part of macOS"
  fi
  codesign --force --sign - "$f" 2>/dev/null
done

printf '%s' "$WANT" > "$STAMP"
rm -rf "$WORK"
echo "Done: $OUT/bin"
ls -l "$OUT/bin"
