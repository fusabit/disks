# Third-party software in Fusabit Disks

Fusabit Disks bundles the programs below inside the app
(`Contents/Helpers/fs-tools/`). They are separate executables that the app
starts as their own processes; they are not linked into Fusabit Disks.
Each one is built from the upstream source by `scripts/build-fs-tools.sh`,
which pins every source archive by version and SHA-256. e2fsprogs and
ntfs-3g are unmodified; GNU parted and fatresize are built with the
changes in [patches/](patches/) (listed below).

## e2fsprogs 1.47.4

Programs: `mke2fs`, `e2fsck`, `resize2fs`, `tune2fs`.

- Source: https://mirrors.edge.kernel.org/pub/linux/kernel/people/tytso/e2fsprogs/v1.47.4/e2fsprogs-1.47.4.tar.gz
  (SHA-256 `da274408bebbfd13a5a2fc3cfc66e3ffff17c48534673aa67f88d49b99123b96`)
- Licence: GNU General Public License version 2; the `lib/ext2fs`,
  `lib/e2p` and `lib/blkid` libraries under the GNU Library General Public
  License version 2; `lib/uuid` under a BSD-style licence; `lib/et` and
  `lib/ss` under an MIT-style licence.
- Texts: [licenses/e2fsprogs-NOTICE.txt](licenses/e2fsprogs-NOTICE.txt)
  (with the full GPL v2),
  [licenses/e2fsprogs-libuuid-COPYING.txt](licenses/e2fsprogs-libuuid-COPYING.txt),
  [licenses/e2fsprogs-libet-MIT.txt](licenses/e2fsprogs-libet-MIT.txt),
  and the LGPL v2 in [licenses/ntfs-3g-COPYING.LIB.txt](licenses/ntfs-3g-COPYING.LIB.txt).

## ntfs-3g / ntfsprogs 2026.11.30

Programs: `mkntfs`, `ntfsresize`, `ntfsfix`, `ntfslabel` (the ntfs-3g FUSE
driver is not built; no macFUSE or other system extension is used).

- Source: https://tuxera.com/opensource/ntfs-3g_ntfsprogs-2026.11.30.tgz
  (SHA-256 `ef7162b8a94dc1a718d6e1e035345ae5ab96e8fa662b08ffccf06dd46baded43`)
- Licence: GNU General Public License version 2 or later; libntfs-3g under
  the GNU Lesser General Public License version 2 or later.
- Texts: [licenses/ntfs-3g-COPYING.txt](licenses/ntfs-3g-COPYING.txt),
  [licenses/ntfs-3g-COPYING.LIB.txt](licenses/ntfs-3g-COPYING.LIB.txt),
  authors in [licenses/ntfs-3g-AUTHORS.txt](licenses/ntfs-3g-AUTHORS.txt).

## fatresize 1.1.0, with GNU parted 3.6 (libparted, libparted-fs-resize)

Program: `fatresize` (FAT16/FAT32 resize). libparted and
libparted-fs-resize are linked into it statically; the `parted` program
itself is not built.

- Sources:
  - https://ftp.gnu.org/gnu/parted/parted-3.6.tar.xz
    (SHA-256 `3b43dbe33cca0f9a18601ebab56b7852b128ec1a3df3a9b30ccde5e73359e612`)
  - https://github.com/ya-mouse/fatresize/archive/refs/tags/v1.1.0.tar.gz
    (SHA-256 `9232bc354b6c49a9e695e071bfd2d62ec79cdf4bc84928fcf1967fa39b75c33e`)
- Changes (by Fusabit Disks, under the same licence):
  - [patches/parted-darwin.c](patches/parted-darwin.c): a macOS device
    backend for libparted (GNU parted has none). It reads and writes whole
    sectors of the one device it is given, lists no disks and never writes
    a partition table.
  - [patches/parted-3.6-darwin.patch](patches/parted-3.6-darwin.patch):
    selects that backend on macOS; a FAT file system on its own partition
    device keeps the partition offset in its boot sector ("hidden
    sectors"). The build script also adds `darwin` to parted's
    `configure` and supplies `<endian.h>` for its file-system probes.
  - [patches/fatresize-1.1.0-fs-only.patch](patches/fatresize-1.1.0-fs-only.patch):
    fatresize resizes only the file system on the device given (Fusabit
    Disks writes the partition table itself), refuses `-n`, refuses a
    mounted device, and in `-f` mode never converts between FAT16 and
    FAT32.
- Licence: GNU General Public License version 3 or later (GNU parted,
  including its gnulib parts, and fatresize).
- Texts: [licenses/parted-COPYING.txt](licenses/parted-COPYING.txt) (the
  GPL v3, also fatresize's licence), authors in
  [licenses/parted-AUTHORS.txt](licenses/parted-AUTHORS.txt) and
  [licenses/fatresize-AUTHORS.txt](licenses/fatresize-AUTHORS.txt).

## Fonts: Inter and Space Grotesk

The app's text is set in Inter and its headings in Space Grotesk, bundled
inside the app (from the `@fontsource/inter` and `@fontsource/space-grotesk`
packages), so nothing depends on fonts installed on the Mac.

- Licence: SIL Open Font License, Version 1.1.
- Texts: in [licenses/app-dependencies.txt](licenses/app-dependencies.txt)
  (with the fonts' copyright notices).

## Libraries compiled into the app

The app and `fusabit-helper` are built with Rust crates and, for the window's
user interface, JavaScript packages, under permissive licences (MIT,
Apache-2.0, BSD, Zlib, Unicode, MPL-2.0 and similar, all compatible with
Fusabit Disks' GPL-3.0). Every package, its licence and its licence and
notice texts: [licenses/app-dependencies.txt](licenses/app-dependencies.txt),
made by `scripts/collect-licenses.py`.

## Source code

The complete corresponding source of these programs is the archives
listed above together with the files in `patches/` (also in the app's
`Resources/third-party/patches/`); `scripts/build-fs-tools.sh` in the Fusabit Disks repository
(https://github.com/fusabit/disks) downloads them, checks them and builds
the exact binaries that ship in the app.

## Windows: HFS+ tools from Apple's diskdev_cmds (hfsprogs 540.1.linux3)

Programs (Windows only, `fs-tools\` in the install folder): `newfs_hfs.exe`
(makes a journaled HFS+ volume) and `fsck_hfs.exe` (checks and repairs
HFS+). They are separate executables, started as their own processes,
never linked into Fusabit Disks. Built by
`scripts\windows\build-fs-tools.ps1` with llvm-mingw 20261202 (UCRT,
x86_64), statically linked.

- Source: Debian's hfsprogs, Apple's diskdev_cmds 540.1 ported to Linux:
  https://deb.debian.org/debian/pool/main/h/hfsprogs/hfsprogs_540.1.linux3.orig.tar.gz
  (SHA-256 `b01b203a97f9a3bf36a027c13ddfc59292730552e62722d690d33bd5c24f5497`)
- Changes: [patches/hfsprogs-540.1-windows.patch](patches/hfsprogs-540.1-windows.patch)
  (pointer-sized integers on 64-bit Windows; a device given as a path is
  used as given), our shared device layer
  [windows/fusabit-dev.c](windows/fusabit-dev.c) (the device is a disk or
  file limited to one partition's byte range,
  `\\.\PhysicalDriveN@start+length`, every read and write checked
  against that range, with a write-back cache of 1 MiB blocks) and
  [windows/hfs/](windows/hfs/) (`fusabit-win.c`, `fusabit-win.h` and
  stand-in headers for what POSIX calls Windows lacks).
- Licence: Apple Public Source License 2.0, in
  [licenses/APSL-2.0.txt](licenses/APSL-2.0.txt). The source of these
  programs and of our changes is available from the places above and in
  this repository.
- BlocksRuntime (in hfsprogs, from LLVM compiler-rt): MIT or the
  University of Illinois licence,
  [licenses/BlocksRuntime-LICENSE.txt](licenses/BlocksRuntime-LICENSE.txt).
- Runtime linked into them: mingw-w64 runtime and winpthreads
  ([licenses/mingw-w64-runtime-COPYING.txt](licenses/mingw-w64-runtime-COPYING.txt),
  [licenses/winpthreads-COPYING.txt](licenses/winpthreads-COPYING.txt)),
  LLVM's compiler-rt (Apache 2.0 with LLVM Exceptions,
  [licenses/llvm-mingw-LLVM-LICENSE.txt](licenses/llvm-mingw-LLVM-LICENSE.txt)).

## Windows: e2fsprogs 1.47.4

Programs (Windows only, `fs-tools\` in the install folder): `mke2fs.exe`,
`e2fsck.exe`, `resize2fs.exe`, `tune2fs.exe` and `e2label.exe` (tune2fs
under e2fsprogs' own second name). Separate executables, started as their
own processes, never linked into Fusabit Disks. Built by
`scripts\windows\build-fs-tools.ps1` (configure and make through
[windows/e2fs/build-e2fsprogs.sh](windows/e2fs/build-e2fsprogs.sh)) with
llvm-mingw 20261202 (UCRT, x86_64), statically linked.

- Source: the same archive as above (SHA-256
  `da274408bebbfd13a5a2fc3cfc66e3ffff17c48534673aa67f88d49b99123b96`).
- Changes: [patches/e2fsprogs-1.47.4-windows.patch](patches/e2fsprogs-1.47.4-windows.patch)
  (e2fsprogs' POSIX I/O instead of its Windows I/O, device sizes through
  our layer, `e2label.exe` recognised by name), our shared device layer
  [windows/fusabit-dev.c](windows/fusabit-dev.c) (every read and write
  limited to one partition's byte range, `\\.\PhysicalDriveN@start+length`,
  with a write-back cache of 1 MiB blocks) and
  [windows/e2fs/](windows/e2fs/) (`fusabit-e2fs.c`, `fusabit-e2fs.h` and
  stand-in headers for what POSIX calls Windows lacks).
- Licences: as for e2fsprogs above:
  [licenses/e2fsprogs-NOTICE.txt](licenses/e2fsprogs-NOTICE.txt) (with the
  full GPL v2),
  [licenses/e2fsprogs-libuuid-COPYING.txt](licenses/e2fsprogs-libuuid-COPYING.txt),
  [licenses/e2fsprogs-libet-MIT.txt](licenses/e2fsprogs-libet-MIT.txt), and
  the LGPL v2 in [licenses/ntfs-3g-COPYING.LIB.txt](licenses/ntfs-3g-COPYING.LIB.txt).
  Runtime linked into them: as for the HFS+ tools above.

## Windows: fatresize 1.1.0 with GNU parted 3.6

Program (Windows only, `fs-tools\` in the install folder):
`fatresize.exe` (FAT16/FAT32 resize), with libparted and
libparted-fs-resize linked in statically, as on the Mac. A separate
executable, started as its own process, never linked into Fusabit Disks.
Built by `scripts\windows\build-fs-tools.ps1` (configure and make through
[windows/parted/build-fatresize.sh](windows/parted/build-fatresize.sh))
with llvm-mingw 20261202 (UCRT, x86_64), statically linked.

- Sources: the same archives as above (SHA-256 as listed there).
- Changes: [patches/parted-3.6-windows.patch](patches/parted-3.6-windows.patch)
  (selects our Windows device backend, keeps a FAT's hidden sectors as on
  the Mac, the UCRT's names for the locale calls of the Atari label code),
  [patches/fatresize-1.1.0-fs-only.patch](patches/fatresize-1.1.0-fs-only.patch)
  (as on the Mac), our device backend
  [windows/parted/parted-windows.c](windows/parted/parted-windows.c) (on
  the shared device layer [windows/fusabit-dev.c](windows/fusabit-dev.c):
  every read and write limited to one partition's byte range,
  `\\.\PhysicalDriveN@start+length`; lists no disks, never writes a
  partition table), [windows/parted/](windows/parted/) (`fusabit-parted.c`:
  random GUIDs, `getline`, `getpagesize`; stand-in headers), and
  libparted built with GCC's bitfield layout (`-mno-ms-bitfields`), as on
  Linux and macOS.
- Licence: GNU General Public License version 3 or later:
  [licenses/parted-COPYING.txt](licenses/parted-COPYING.txt), authors in
  [licenses/parted-AUTHORS.txt](licenses/parted-AUTHORS.txt) and
  [licenses/fatresize-AUTHORS.txt](licenses/fatresize-AUTHORS.txt).
  Runtime linked into it: as for the HFS+ tools above.
