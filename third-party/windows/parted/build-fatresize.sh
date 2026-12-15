#!/bin/sh
# Fusabit Disks: builds fatresize 1.1.0 for Windows x64 with llvm-mingw,
# statically linked with GNU parted 3.6's libparted and
# libparted-fs-resize, using our Windows device backend
# (parted-windows.c, on the shared device layer ../fusabit-dev.c). Run by
# scripts/windows/build-fs-tools.ps1 through Git for Windows' sh;
# arguments (forward slashes):
#
#   build-fatresize.sh <parted source, patched> <fatresize source, patched>
#       <toolchain bin, /c/... form> <layer dir (third-party/windows), C:/...>
#       <output dir> <sh.exe, no spaces> <dir with make.exe, /c/... form>
#
# Touches no disk: configure and make only compile.
set -e

PARTED=$1
FATRESIZE=$2
TC=$3
LAYER=$4
OUT=$5
SH=$6
SHIM=$7
export PATH="$SHIM:$TC:$PATH"

FL="-O2 -g0 -Wno-everything -D__USE_MINGW_ANSI_STDIO=1"
# For libparted and fatresize only (in CFLAGS for gnulib too, libtool
# breaks on its rules): BSD type names libparted uses (u_short, ...), and
# GCC's bitfield layout, as on Linux and macOS. Windows' own layout
# (-mms-bitfields, mingw's default) makes libparted's packed bitfield
# structs larger than it assumes: FatClusterInfo is one byte per cluster
# there, and an array of them sized so overflowed the heap.
COMPAT="-include fusabit-parted-compat.h -mno-ms-bitfields"

cd "$PARTED"
cp "$LAYER/parted/parted-windows.c" libparted/arch/windows.c
# configure accepts only linux, gnu and beos: add mingw (arch/windows.c).
sed -i 's/^\tbeos\*)\tOS=beos ;;$/\tbeos*)\tOS=beos ;;\n\tmingw*) OS=windows ;;/' configure
grep -q 'mingw\*) OS=windows ;;' configure
# uuid_generate is ours (fusabit-parted.c); there is no libuuid.
./configure --host=x86_64-w64-mingw32 CC=x86_64-w64-mingw32-clang AR=llvm-ar RANLIB=llvm-ranlib \
    --disable-shared --enable-static --disable-nls --without-readline --disable-device-mapper \
    --disable-dependency-tracking --disable-debug --disable-largefile-check \
    ac_cv_lib_uuid_uuid_generate=yes \
    CPPFLAGS="-I$LAYER/parted/include -I$LAYER" CFLAGS="$FL" > configure.log 2>&1 \
    || { tail -40 configure.log; exit 1; }

m() {
    mingw32-make SHELL="$SH" "$@" >> make.log 2>&1 || { tail -60 make.log; exit 1; }
}
# gnulib's header recipes (unistd.h, ...) are sed commands longer than a
# Windows command line can carry to sh: mingw32-make prints them (-n) and
# sh runs them from a file.
BUILT=$(mingw32-make --no-print-directory -C lib \
    --eval='fusabit-built: ; @echo $(BUILT_SOURCES)' fusabit-built)
mingw32-make SHELL="$SH" --no-print-directory -C lib -n $BUILT > lib/gen-headers.sh
(cd lib && sh ./gen-headers.sh) >> make.log 2>&1 || { tail -60 make.log; exit 1; }
m -C lib
m -C libparted UUID_LIBS= CFLAGS="$FL $COMPAT"

# libparted-fs-resize and libparted share private names (fat_alloc, ...).
# The Mac build merges fs-resize into one object exporting only
# ped_file_system_*; COFF has no such merge, so every other name fs-resize
# defines gets an fsr_ prefix in its objects (consistently, so their own
# references still meet).
rm -rf fsr && mkdir fsr
(cd fsr && llvm-ar x ../libparted/fs/.libs/libparted-fs-resize.a)
llvm-nm --defined-only --extern-only fsr/*.o \
    | awk 'NF == 3 { print $3 }' | grep -v '^ped_file_system_' | sort -u \
    | awk '{ print $1 " fsr_" $1 }' > fsr.syms
for o in fsr/*.o; do
    llvm-objcopy --redefine-syms=fsr.syms "$o"
done

cd "$FATRESIZE"
cat > config.h <<CONFIG
#define PACKAGE_NAME "fatresize"
#define PACKAGE_STRING "fatresize 1.1.0 (Fusabit Disks build)"
#define PACKAGE_BUGREPORT "https://github.com/ya-mouse/fatresize/issues"
#define BUILD_DATE "GNU parted 3.6"
CONFIG
x86_64-w64-mingw32-clang $FL -I"$LAYER/parted/include" -c "$LAYER/fusabit-dev.c" -o fusabit-dev.o
x86_64-w64-mingw32-clang $FL -I"$LAYER/parted/include" -c "$LAYER/parted/fusabit-parted.c" -o fusabit-parted.o
x86_64-w64-mingw32-clang $FL -mno-ms-bitfields -I"$LAYER/parted/include" -I. -I"$PARTED/include" -c fatresize.c -o fatresize.o
mkdir -p "$OUT"
x86_64-w64-mingw32-clang -static -o "$OUT/fatresize.exe" fatresize.o "$PARTED"/fsr/*.o \
    "$PARTED/libparted/.libs/libparted.a" "$PARTED/lib/.libs/libgnulib.a" \
    fusabit-dev.o fusabit-parted.o -lbcrypt > link.log 2>&1 || { cat link.log; exit 1; }
