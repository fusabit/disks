<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/fusabit-logo-color-fundal-inchis.png">
    <img src="assets/fusabit-logo-color.png" alt="Fusabit" width="280">
  </picture>
</p>

<h1 align="center">Fusabit Disks</h1>

<p align="center">
  A visual, open-source partition editor. macOS first; Windows and Linux later.
</p>

<p align="center">
  <b>Version 0.1.0 — public preview.</b> See the <a href="RELEASE_NOTES.md">release notes</a>.
</p>

---

> [!WARNING]
> **Back up your data first.** Fusabit Disks changes partition tables and
> file systems directly. A power cut, a disk pulled out during a change, a
> failing disk or a bug can make data unreadable. Before you apply any
> change, copy everything you care about on that disk somewhere else.
> This is a preview release: use it on disks whose data you have backed up.

## What it does

Fusabit Disks shows every disk as a map of its partitions and lets you
change the layout of **external disks**:

- **Create** partitions anywhere in free space, and **delete** them.
- **Format** as APFS, HFS+, exFAT, FAT32, FAT16, NTFS, ext4, ext3 or ext2.
- **Resize** APFS, HFS+, NTFS, ext2/3/4, FAT16 and FAT32, by dragging a
  partition's edge on the map or typing a size.
- **Move** HFS+, NTFS, ext2/3/4, FAT and exFAT partitions. Only the space
  the file system uses is copied, every block is read back and checked, and
  a move interrupted by a disconnected disk can be resumed.
- **Rename** partitions, **check** them for errors and **repair** them.
- Write a new, empty **GPT or MBR** partition table.
- **Mount, unmount and eject** disks and partitions.

Nothing is written until you say so. Every change goes into a queue; the
map shows what the disk will look like. **Apply** shows a plain-language
summary, the estimated time and the exact commands, and asks once more.
Each step is checked against the disk again before it runs and verified
after it.

The startup disk, internal disks and disks holding a mounted system volume
are shown but locked: Fusabit Disks never changes them.

ext2/3/4 and NTFS work without macFUSE or any other system extension: the
app carries its own builds of e2fsprogs, ntfs-3g's ntfsprogs and
fatresize.

## Requirements

- A Mac with **Apple Silicon** (M1 or newer).
- **macOS 13 Ventura** or newer.
- An administrator account: macOS asks for its password when you apply a
  change to a physical disk.

Nothing else needs to be installed.

## Install

1. Download `Fusabit Disks_0.1.0_aarch64.dmg` from the
   [releases page](https://github.com/fusabit/disks/releases).
2. Open it and drag **Fusabit Disks** to **Applications**.
3. Open Fusabit Disks from Applications.

### Opening an unsigned app

This preview is not signed or notarized by Apple, so the first time you
open it macOS says it can't check the app and offers only to move it to
the Bin or cancel. Choose **Done** (or **Cancel**), then:

1. Open **System Settings → Privacy & Security**.
2. Scroll down to the **Security** section. It names "Fusabit Disks" as
   blocked; click **Open Anyway**.
3. Confirm with your password or Touch ID, then click **Open Anyway** again.

macOS remembers this; later launches open normally. You can compare the
download with the SHA-256 checksum on the releases page first:

```bash
shasum -a 256 "Fusabit Disks_0.1.0_aarch64.dmg"
```

## Build from source

On an Apple Silicon Mac with:

- [Rust](https://rustup.rs) 1.80 or newer,
- [Node.js](https://nodejs.org) 20 or newer with npm,
- the Xcode command-line tools (`xcode-select --install`).

```bash
git clone https://github.com/fusabit/disks.git
```

```bash
cd disks && scripts/build-mac.sh
```

The script downloads the pinned, checksummed sources of the file-system
tools, builds them for arm64, builds the app and writes the `.dmg` to
`target/release/bundle/dmg/`. It then checks the bundle: arm64 only,
system libraries only, macOS 13 or newer, and an app that finds every tool
inside itself.

For development, `npm run tauri dev` in `app/` runs the app from the
source tree. Unit tests: `cargo test --workspace`. Tests that change disks
run only on disk images that `scripts/make-test-disk.sh` creates (see the
`scripts/test-*.sh` scripts); set `FUSABIT_IMAGES_ONLY=1` to make the app
refuse every write to anything that is not a disk image.

See [ARCHITECTURE.md](ARCHITECTURE.md) for how the code is organised.

## Platforms

| Platform | Status |
|---|---|
| macOS 13+ on Apple Silicon | 0.1.0 preview |
| Windows | In development: lists disks and partitions (read-only) |
| Linux (.deb for Ubuntu and Debian) | Planned |

## Licence

Fusabit Disks is free software, released under the
[GNU General Public License v3.0](LICENSE).

The bundled file-system tools (e2fsprogs, ntfs-3g's ntfsprogs, fatresize
with GNU parted) are separate programs under their own licences, with the
changes we made to them; the fonts and libraries compiled into the app
are listed with their licences too. See
[third-party/NOTICES.md](third-party/NOTICES.md). The same notices are inside
the app, in `Fusabit Disks.app/Contents/Resources/`.

## About

Fusabit Disks is made by [Fusabit](https://fusabit.com), a project of
FUSA Management. It is an independent project and is not affiliated with
GParted or the GNOME Project.
