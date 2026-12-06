# Third-party software in Fusabit Disks

Fusabit Disks bundles the programs below inside the app
(`Contents/Helpers/fs-tools/`). They are separate executables that the app
starts as their own processes; they are not linked into Fusabit Disks.
Each one is built from the unmodified upstream source by
`scripts/build-fs-tools.sh`, which pins every source archive by version
and SHA-256.

## e2fsprogs 1.47.4

Programs: `mke2fs`, `e2fsck`, `resize2fs`, `tune2fs`.

- Source: https://mirrors.edge.kernel.org/pub/linux/kernel/people/tytso/e2fsprogs/v1.47.4/e2fsprogs-1.47.4.tar.gz
  (SHA-256 `da274408bebbfd13a5a2fc3cfc66e3ffff17c48534673aa67f88d49b99123b96`)
- Licence: GNU General Public License version 2; the `lib/ext2fs` and
  `lib/e2p` libraries under the GNU Library General Public License version
  2; `lib/uuid` under a BSD-style licence; `lib/et` and `lib/ss` under an
  MIT-style licence.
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

## Source code

The complete corresponding source of these programs is the archives
listed above; `scripts/build-fs-tools.sh` in the Fusabit Disks repository
(https://github.com/fusabit/disks) downloads them, checks them and builds
the exact binaries that ship in the app.
