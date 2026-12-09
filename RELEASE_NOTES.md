# Fusabit Disks 0.1.0 — public preview

The first public release of Fusabit Disks, a visual partition editor for
external disks on Apple Silicon Macs (macOS 13 Ventura or newer).

> **Back up your data first.** This is a preview. Before you apply a
> change to a disk, copy everything you care about on it somewhere else.

## Features

- **Disk map.** Every disk as a bar of its partitions, coloured by file
  system, with size, space in use and mount state. A details panel shows
  the file system, size, free space, mount point and what it suits best.
- **Create and delete partitions** anywhere in free space, on GPT and MBR
  disks (up to four primary partitions on MBR).
- **Format** as APFS, HFS+, exFAT, FAT32, FAT16, NTFS, ext4, ext3 or ext2.
- **Resize** APFS, HFS+, NTFS, ext2/3/4, FAT16 and FAT32: drag a
  partition's edge on the map, or type a size. Each file system's smallest
  and largest size is shown and checked live.
- **Move** HFS+, NTFS, ext2/3/4, FAT16/32 and exFAT partitions. Only the
  blocks the file system uses are copied; every block is read back and
  compared, then the whole copy is checked again.
- **Resume an interrupted move.** If the disk is disconnected during a
  move, its progress is kept on the Mac; connect the disk again and the
  move finishes where it stopped.
- **"Recreate empty"** for partitions without files: an instant new
  partition in the chosen place instead of a move.
- **Rename** partitions (all nine file systems), with each file system's
  naming rules checked as you type.
- **New partition table**: a completely empty GPT or MBR.
- **Check for errors** and **queue a repair**; **mount**, **unmount** and
  **eject**.
- **Operation queue** with Undo and Discard. Changes that cancel each other
  out are dropped. **Apply** shows every change in plain words, an
  estimated time and the exact commands, and asks once.
- **Safe by design.** The startup disk, internal disks and disks with a
  mounted system volume are locked. Every step is planned again against
  the disk as it is now before it runs and verified after it; the run stops
  at the first problem and the report says exactly what was changed.
  Partitions in use by an app are never unmounted by force. "Stop after
  this step" is always available.
- **No extra installs.** ext2/3/4, NTFS and FAT tools (e2fsprogs, ntfs-3g's
  ntfsprogs, fatresize) are built into the app. No macFUSE, no kernel or
  system extension, no Homebrew.
- Dark and light themes (or follow the system), the same look everywhere.

## Known limitations

- **Unsigned.** The app is not signed or notarized by Apple. macOS blocks
  it the first time; allow it in **System Settings → Privacy & Security →
  Open Anyway** (see the README).
- **No Touch ID for Apply yet.** Changes to a physical disk ask for an
  administrator password through the standard macOS prompt (macOS may
  offer Touch ID there on some Macs). Touch ID everywhere comes with a
  signed helper in a later release.
- **exFAT can't be resized.** No tool can resize exFAT; exFAT partitions
  can be moved at their current size, or recreated empty.
- **Small FAT32 partitions made by macOS can only be moved.** macOS formats
  FAT32 below about 270 MB with 512-byte clusters, which fatresize can't
  resize. Partitions Fusabit Disks creates can always be resized later.
- **APFS containers can be resized, not moved.** MBR logical partitions
  can't be moved either.
- **External disks only.** Internal disks are shown but locked.
- **macOS can't mount ext2/3/4**: those partitions are created, resized and
  checked, but not opened in Finder.
- **Tested mainly on USB sticks and disk images.** Large hard disks, SSDs
  in enclosures, hubs and docks have seen less testing. Connect the disk
  directly to the Mac for resizes and moves.
- **Apple Silicon only.** No Intel build; Windows and Linux versions are
  planned.

## Checksum

`Fusabit Disks_0.1.0_aarch64.dmg` — SHA-256 on the release page.
