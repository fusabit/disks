<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/fusabit-logo-color-fundal-inchis.png">
    <img src="assets/fusabit-logo-color.png" alt="Fusabit" width="280">
  </picture>
</p>

<h1 align="center">Fusabit Disks</h1>

<p align="center">
  A visual, open-source partition editor for macOS and Windows. Linux later.
</p>

<p align="center">
  <b>Version 0.2.1 — public preview for Windows and macOS.</b> See the <a href="RELEASE_NOTES.md">release notes</a>.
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
change its layout:

- **Create** partitions anywhere in free space, and **delete** them.
- **Format** as APFS, HFS+, exFAT, FAT32, FAT16, NTFS, ext4, ext3 or ext2
  (which ones depends on the platform, see below).
- **Resize** partitions by dragging a partition's edge on the map or typing
  a size.
- **Move** partitions. Only the space the file system uses is copied,
  every block is read back and checked, and a move interrupted by a
  disconnected disk can be resumed.
- **Rename** partitions, **check** them for errors and **repair** them.
- Write a new, empty **GPT or MBR** partition table.
- **Mount, unmount and eject** disks and partitions.

Nothing is written until you say so. Every change goes into a queue; the
map shows what the disk will look like. **Apply** shows a plain-language
summary, the estimated time and the exact commands, and asks once more.
Each step is checked against the disk again before it runs and verified
after it.

What the system runs from is never changed:

- **macOS:** the startup disk, internal disks and disks holding a mounted
  system volume are shown but locked.
- **Windows:** the partition Windows runs from, the EFI System, Microsoft
  Reserved and recovery partitions on its disk, the partition Windows was
  started from, and any volume with a page, swap or hibernation file are
  locked. Every other partition, on any disk, can be changed; a disk with
  a locked partition never gets a new partition table.

ext2/3/4, NTFS, FAT and HFS+ work without drivers or system extensions
(no macFUSE): the app carries its own builds of e2fsprogs, ntfs-3g's
ntfsprogs (macOS), Apple's HFS+ tools (Windows) and fatresize.

## What each platform supports

| | macOS | Windows |
|---|---|---|
| Create and format | APFS, HFS+, exFAT, FAT32, FAT16, NTFS, ext2/3/4 | HFS+, exFAT, FAT32, FAT16, NTFS, ext2/3/4 |
| FAT32 over 32 GB (up to 2 TiB) | Yes | Yes (our own formatter; Windows' own tools stop at 32 GB) |
| Resize | APFS, HFS+, NTFS, ext2/3/4, FAT16/32 | NTFS, ext2/3/4, FAT16/32 |
| Move | HFS+, NTFS, ext2/3/4, FAT16/32; exFAT at its size | NTFS, ext2/3/4, FAT16/32; HFS+ and exFAT at their size |
| Rename | All nine file systems | NTFS, exFAT, FAT, ext2/3/4 |
| APFS | Create, format, resize, rename, check | Shown and deleted only |
| Check / repair | Every file system macOS or the bundled tools can check | NTFS, exFAT, FAT, ext2/3/4, HFS+ |
| Mount | APFS, HFS+, NTFS, exFAT, FAT | NTFS, exFAT, FAT |
| Disks that can be changed | External disks and disk images | Every disk; system partitions locked |
| Administrator rights | Password prompt at Apply (physical disks) | UAC prompt at each Apply, Check or Mount |

exFAT can't be resized on either platform (no tool can); it can be moved
at its size, or recreated empty.

## Requirements

**macOS**

- A Mac with **Apple Silicon** (M1 or newer).
- **macOS 13 Ventura** or newer.
- An administrator account: macOS asks for its password when you apply a
  change to a physical disk.

**Windows**

- **Windows 10 or Windows 11, x64** (64-bit Intel or AMD).
- An administrator account, or an administrator's password: Windows asks
  (UAC) once when you install, and when you apply a change.
- Microsoft Edge WebView2, which Windows 11 and current Windows 10 already
  have; if it is missing, the setup installs it (internet needed).

Nothing else needs to be installed.

## Install on Windows

1. Download `Fusabit.Disks_0.2.1_x64-setup.exe` from the
   [releases page](https://github.com/fusabit/disks/releases).
2. Run it and allow it to make changes (one UAC prompt). It installs for
   all users in `C:\Program Files\Fusabit Disks`, adds Fusabit Disks to
   the Start menu and registers the **Fusabit Disks Partition Reader**
   service, which lets the app recognise ext4, HFS+ and APFS partitions
   without asking for administrator rights (it only reads).
   If Fusabit Disks 0.2.0 is installed for your user account, the setup
   removes it first, so there is only one copy.
3. Start Fusabit Disks from the Start menu.

To uninstall, use **Settings → Apps → Installed apps → Fusabit Disks →
Uninstall**; this also removes the service.

### Getting past SmartScreen

This preview is not code-signed, so the first time you run the setup
Windows SmartScreen says "Windows protected your PC" and offers only
**Don't run**. Click **More info**, check that the app is
"Fusabit.Disks_0.2.1_x64-setup.exe", then click **Run anyway**.

You can compare the download with the SHA-256 checksum on the releases
page first, in PowerShell:

```powershell
Get-FileHash .\Fusabit.Disks_0.2.1_x64-setup.exe -Algorithm SHA256
```

## Install on macOS

The macOS 0.2.1 build will follow on the
[releases page](https://github.com/fusabit/disks/releases).

1. Download `Fusabit Disks_0.2.1_aarch64.dmg`.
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
shasum -a 256 "Fusabit Disks_0.2.1_aarch64.dmg"
```

## Build from source

**macOS**, on an Apple Silicon Mac with:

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

**Windows**, on Windows 10 or 11 x64 with Rust (MSVC toolchain, with the
Visual Studio Build Tools), Node.js 20 or newer and Git for Windows:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\windows\build-windows.ps1
```

It builds the file-system tools from pinned, checksummed sources
(downloading the llvm-mingw compiler once), the helper and the app, writes
the setup to `target\release\bundle\nsis\`, checks that everything
imports only Windows' own DLLs and finds its tools, and prints the setup's
SHA-256. It needs no administrator rights and installs nothing.

For development, `npm run tauri dev` in `app/` runs the app from the
source tree. Unit tests: `cargo test --workspace`. Tests that change disks
run only on disk images (`scripts/make-test-disk.sh` on macOS,
`scripts/windows/make-test-vhd.ps1` on Windows); set
`FUSABIT_IMAGES_ONLY=1` to make the app refuse every write to anything
that is not a disk image.

See [ARCHITECTURE.md](ARCHITECTURE.md) for how the code is organised.

## Platforms

| Platform | Status |
|---|---|
| macOS 13+ on Apple Silicon | 0.2.1 preview (build follows; 0.1.0 before) |
| Windows 10/11 x64 | 0.2.1 preview |
| Linux (.deb for Ubuntu and Debian) | Planned |

## Licence

Fusabit Disks is free software, released under the
[GNU General Public License v3.0](LICENSE).

The bundled file-system tools (e2fsprogs, ntfs-3g's ntfsprogs, fatresize
with GNU parted, and on Windows Apple's HFS+ tools) are separate programs under their own licences, with the
changes we made to them; the fonts and libraries compiled into the app
are listed with their licences too. See
[third-party/NOTICES.md](third-party/NOTICES.md). The same notices are inside
the app: in `Fusabit Disks.app/Contents/Resources/` on macOS, in the
install folder's `third-party\` on Windows.

## About

Fusabit Disks is made by [Fusabit](https://fusabit.com), a project of
FUSA Management. It is an independent project and is not affiliated with
GParted or the GNOME Project.
