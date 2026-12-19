# Fusabit Disks 0.2.2 — preview

A Windows update to 0.2.1. Version 0.2.2 means the same code on Windows
and macOS; this release carries the Windows setup, and **the macOS 0.2.2
build will follow** on the same release page.

> **Back up your data first.** This is a preview. Before you apply a
> change to a disk, copy everything you care about on it somewhere else.

## Faster on Windows

- **Fewer, larger writes when formatting and resizing.** On a USB stick
  every separate write can take a second or more, however small. Every
  bundled tool (e2fsprogs, fatresize, the HFS+ tools) now holds its
  writes in memory until it finishes, then writes them in disk order,
  nearby ones together, and has the stick commit its cache once.
  Growing a partition from 238 MB to 1.1 GB takes 143 writes instead of
  270 for ext2 and 33 instead of 186 for ext4. Growing ext2 and ext3
  stays slow on some sticks: their data is spread over the whole
  partition. A failure to write or commit still fails the step, so
  nothing is reported done before it is on the disk.
- The helper's log (`%ProgramData%\Fusabit Disks\Logs\helper.log`) now
  has an `io:` line after every bundled tool: how many writes, their
  sizes, how long they took, and how often the disk's cache was
  committed.

# Fusabit Disks 0.2.1 — preview

A Windows update to 0.2.0. Version 0.2.1 means the same code on Windows
and macOS; this release carries the Windows setup, and **the macOS 0.2.1
build will follow** on the same release page.

> **Back up your data first.** This is a preview. Before you apply a
> change to a disk, copy everything you care about on it somewhere else.

## New on Windows

- **Partitions Windows can't read are recognised at every start.** ext2,
  ext3, ext4, HFS+ and APFS partitions used to show as "Unknown" after
  every restart, because the app runs without administrator rights. A
  small Windows service, **Fusabit Disks Partition Reader**, now tells the
  app their file system, name and space in use, with no UAC prompt. It
  only reads: it opens a disk read-only, reads the first 4 KB of the
  partition it is asked about and writes nothing anywhere. Only users
  signed in at the computer can ask it, never the network; it runs with
  a restricted token and one privilege. Details: `reader/SECURITY.md`.
- **"Identify partition types"** (Disk menu, and a link on an Unknown
  partition): reads those partitions once with administrator rights (one
  UAC prompt) when the service is stopped, disabled or missing. The app
  says so once in a quiet note.
- **Installed for all users, with one UAC prompt at install time.** The
  setup installs to `Program Files` and registers the service; it asks
  for administrator rights once, while installing. Applying a change
  still asks every time, as before. Uninstalling removes the service.
- **A per-user 0.2.0 is removed automatically.** 0.2.0 installed for one
  user (in `%LOCALAPPDATA%`). The 0.2.1 setup finds that copy, runs its
  own uninstaller (it asks first if the app is open) and then installs,
  so you never end up with two copies. Your settings are kept.

## Fixes since 0.2.0

- **Changes that cancel out leave the queue.** Dragging a partition's
  edge and then back, or moving it and moving it back, now leaves nothing
  in the queue, and several resizes and moves of one partition become one
  change from where it is to where it ends up, whether its limits are
  exact or estimated. This also works when another partition's change
  sits between them, for example a neighbour moving into the space the
  first one freed: the merged change takes the place of the first one, as
  long as everything between still fits. Before, every later edit was
  added as a new step, NTFS on Windows kept every step (sizes rounded to
  whole MiB), and the map could not snap back exactly to where a
  partition started. Changes that can't be combined without changing the
  result stay as they are, in order; Undo brings back what was removed.
- Windows: when the app was started with **Run as administrator**,
  Apply, Check for errors and Identify failed ("The helper ended without a
  report (exit code 64)"): the helper refused the app's request folder as
  not private. It is now made so that the helper accepts it.
- Windows: the app logs every question to the reader service and why an
  answer was not used to `%LOCALAPPDATA%\Fusabit Disks\Logs\reader.log`;
  `fusabit-disks.exe --ask-reader <disk number>` asks the service from
  the command line, for troubleshooting.

## Known limitations

As in 0.2.0, below. In addition: the 0.2.0 copy is found only when the
setup runs under the same account that installed it (when Windows asks for
another account's administrator password, uninstall 0.2.0 from
**Settings → Apps** first).

## Download

- Windows: `Fusabit.Disks_0.2.1_x64-setup.exe` — SHA-256 at the top of
  the release page.
- macOS: `Fusabit Disks_0.2.1_aarch64.dmg` — follows.

---

# Fusabit Disks 0.2.0 — public preview

The first release for **Windows 10 and 11 (x64)**, and everything that is
new since 0.1.0 on both platforms. Version 0.2.0 means the same code on
Windows and macOS. This release carries the Windows setup; **the macOS
0.2.0 build will follow** on the same release page.

> **Back up your data first.** This is a preview. Before you apply a
> change to a disk, copy everything you care about on it somewhere else.

## New: Fusabit Disks for Windows

The same app as on the Mac: the same look, disk map, themes, operation
queue, Apply dialog and safety checks.

- **Install** with one setup `.exe`, per user, without administrator
  rights. The WebView2 runtime is installed by the setup if it is missing.
- **Partitions are locked, not whole disks.** The partition Windows runs
  from, the EFI System, Microsoft Reserved and recovery partitions on its
  disk, the partition Windows was started from and any volume with a page,
  swap or hibernation file can't be changed, and nothing may overlap them.
  Every other partition, on internal and external disks, can be changed.
  A disk with a locked partition never gets a new partition table.
- **Create and format** NTFS, exFAT, FAT32, FAT16, HFS+, ext4, ext3 and
  ext2. FAT32 over 32 GB (up to 2 TiB) with our own formatter, since
  Windows' own tools refuse it.
- **Resize** NTFS, ext2/3/4, FAT16 and FAT32 (bundled fatresize).
- **Move** NTFS, ext2/3/4, FAT16/32, and HFS+ and exFAT at their size,
  copying only the blocks in use, verified and resumable after an
  interruption. **Recreate empty** for partitions without files.
- **Rename** NTFS, exFAT, FAT and ext2/3/4; **check for errors** and
  **repair** NTFS, exFAT, FAT, ext2/3/4 and HFS+; check the partition
  table; **mount, unmount and eject** (USB disks and VHDs).
- **New partition table** (empty GPT or MBR). Every partition entry is
  written by our own table writer, exactly where the preview shows it.
- **One UAC prompt per Apply.** A small helper does the work and checks
  everything again for itself. During Apply the changed disk's volumes
  lose their drive letters and Explorer opens nothing half made; they get
  their letters back at the end, also after a crash.
- **USB sticks and SD cards** handled carefully: checks run on a volume
  nothing else has open, no temporary drive letters during Apply, the
  device's write cache flushed during moves.
- Apps holding files open on a partition are named; nothing is ever
  unmounted by force.
- A menu bar inside the window, with Ctrl shortcuts; automatic refresh
  when disks or volumes change.
- Bundled tools: e2fsprogs, fatresize with GNU parted, and Apple's HFS+
  tools (newfs_hfs, fsck_hfs), built from pinned, checksummed sources.

## New on both platforms

- **Partitions fill free space exactly.** A new, grown or moved partition
  can end exactly where the next one starts, or at the disk's last usable
  sector; no MiB is left free there any more.
- **FAT16's largest size is exact**: 2,147,401,728 bytes (65,524 clusters
  of 32 KiB). A larger "FAT16" was read as FAT32 by every system.
- **Shrinking is safer.** The table writer refuses to make a partition
  entry smaller than the file system in it, so a file system is always
  shrunk first.
- **Clearer Apply dialog.** Errors and notes are plain sentences; the
  full tool output is under "Show details". Long texts wrap.

## Known limitations

### Windows

- **Not code-signed.** SmartScreen warns on first start: click **More
  info**, then **Run anyway** (see the README).
- **x64 only.** No Windows on Arm build yet.
- **APFS** partitions are shown and can be deleted, nothing else.
- **HFS+** can be created, formatted, checked, repaired and moved, but
  not resized or renamed.
- **No partition table repair**; partition repair runs chkdsk (NTFS, FAT,
  exFAT), e2fsck or fsck_hfs.
- ext2/3/4 and HFS+ partitions get no drive letter: Windows can't open
  them in Explorer.
- Changing a disk turns Windows' automount off while Apply runs; it is
  turned on again at the end (and by the next run after a crash).

### macOS

- **The 0.2.0 build is not in this release yet**; it will follow.
- **Unsigned.** macOS blocks it the first time; allow it in **System
  Settings → Privacy & Security → Open Anyway**.
- **No Touch ID for Apply yet**: changes to a physical disk ask for an
  administrator password (macOS may offer Touch ID there on some Macs).
- **External disks only.** Internal disks are shown but locked.
- **APFS containers** can be resized, not moved. **macOS can't mount
  ext2/3/4.**
- **Apple Silicon only.** No Intel build.

### Both

- **exFAT can't be resized** (no tool can); it moves at its size or is
  recreated empty.
- **Small FAT32 partitions with 512-byte clusters** (made by macOS below
  about 270 MB, or by other tools) can only be moved. Partitions Fusabit
  Disks creates can always be resized later.
- **MBR logical partitions** can't be moved.
- **Tested mainly on USB sticks and disk images.** Large hard disks, SSDs
  in enclosures, hubs and docks have seen less testing. Connect the disk
  directly to the computer for resizes and moves.
- Linux is planned.

## Download

- Windows: `Fusabit.Disks_0.2.0_x64-setup.exe` — SHA-256 at the top of
  the release page.
- macOS: `Fusabit Disks_0.2.0_aarch64.dmg` — follows.
