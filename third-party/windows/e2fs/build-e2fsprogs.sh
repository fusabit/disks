#!/bin/sh
# Fusabit Disks: builds e2fsprogs' mke2fs, e2fsck, resize2fs and tune2fs
# for Windows x64 with llvm-mingw, statically linked, with our device
# layer (../fusabit-dev.c, fusabit-e2fs.c) instead of e2fsprogs' own
# Windows I/O. Run by scripts/windows/build-fs-tools.ps1 through Git for
# Windows' sh; arguments (forward slashes):
#
#   build-e2fsprogs.sh <source dir, patched> <toolchain bin, /c/... form>
#       <layer dir, C:/... form> <output dir> <sh.exe, no spaces>
#       <dir with make.exe, /c/... form> [<test-tools dir>]
#
# With a test-tools dir, debugfs is built there too: test-only (test
# scripts put files on ext partitions and read them back), never bundled.
#
# Touches no disk: configure and make only compile.
set -e

SRC=$1
TC=$2
LAYER=$3
OUT=$4

# mingw32-make runs recipes with this shell; its path must have no spaces.
SH=$5
# Sub-makes call `make`: a copy of mingw32-make named so (first in PATH).
SHIM=$6
export PATH="$SHIM:$TC:$PATH"

FL="-O2 -g0 -D_FILE_OFFSET_BITS=64 -D__USE_MINGW_ANSI_STDIO=1 -Wno-everything -I$LAYER/e2fs/include -include $LAYER/e2fs/fusabit-e2fs.h"

BUILD="$SRC/build"
rm -rf "$BUILD"
mkdir -p "$BUILD/fus"
cd "$BUILD"

# The cache answers: our layer gives pread/pwrite/fsync; the 64-bit
# names would reach MinGW's own functions, which know nothing of our
# device descriptors (off_t is 64 bits already).
../configure --host=x86_64-w64-mingw32 CC=x86_64-w64-mingw32-clang AR=llvm-ar RANLIB=llvm-ranlib \
    --disable-nls --disable-fuse2fs --disable-uuidd --disable-defrag --disable-debugfs \
    --disable-imager --disable-e2initrd-helper --disable-tdb --disable-backtrace --disable-mmp \
    --disable-tls --disable-rpath --enable-libuuid --enable-libblkid \
    --without-pthread --without-libarchive \
    ac_cv_func_fstat64=no ac_cv_func_open64=no ac_cv_func_lseek64=no ac_cv_have_decl_lseek64=no \
    ac_cv_func_pread=yes ac_cv_func_pwrite=yes ac_cv_func_pread64=no ac_cv_func_pwrite64=no \
    ac_cv_func_fsync=yes > configure.log 2>&1 || { tail -40 configure.log; exit 1; }
grep -q '^#define HAVE_PREAD 1' lib/config.h
grep -q 'unix_io\.o' lib/ext2fs/Makefile

x86_64-w64-mingw32-clang $FL -c "$LAYER/fusabit-dev.c" -o fus/fusabit-dev.o
x86_64-w64-mingw32-clang $FL -c "$LAYER/e2fs/fusabit-e2fs.c" -o fus/fusabit-e2fs.o
LD="-static $(pwd -W)/fus/fusabit-dev.o $(pwd -W)/fus/fusabit-e2fs.o"

m() {
    mingw32-make SHELL="$SH" "CFLAGS=$FL" "CFLAGS_STLIB=$FL" "CFLAGS_SHLIB=$FL" \
        "LDFLAGS=$LD" "SYSLIBS=-lbcrypt" "$@" >> make.log 2>&1 || { tail -40 make.log; exit 1; }
}

# The libraries one by one (the top level would also build lib/ss, which
# needs fork), the error tables first.
m -C util
m -C lib/et
m -C lib/ext2fs ext2_err.h
for d in lib/uuid lib/e2p lib/ext2fs lib/blkid lib/support; do
    m -C "$d"
done
m -C misc mke2fs tune2fs
m -C e2fsck e2fsck
m -C resize resize2fs

mkdir -p "$OUT"
cp misc/mke2fs.exe misc/tune2fs.exe e2fsck/e2fsck.exe resize/resize2fs.exe "$OUT/"
# e2label is tune2fs under another name, as in e2fsprogs' own install.
cp misc/tune2fs.exe "$OUT/e2label.exe"

TEST_OUT=$7
if [ -n "$TEST_OUT" ]; then
    x86_64-w64-mingw32-clang $FL -I lib -I ../lib -c "$LAYER/e2fs/fusabit-debugfs.c" -o fus/fusabit-debugfs.o
    FL="$FL -include $LAYER/e2fs/fusabit-debugfs.h"
    LD="$LD $(pwd -W)/fus/fusabit-debugfs.o"
    m -C lib/ss
    m -C debugfs debugfs
    mkdir -p "$TEST_OUT"
    cp debugfs/debugfs.exe "$TEST_OUT/"
fi
