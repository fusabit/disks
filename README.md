<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/fusabit-logo-color-fundal-inchis.png">
    <img src="assets/fusabit-logo-color.png" alt="Fusabit" width="280">
  </picture>
</p>

<h1 align="center">Fusabit Disks</h1>

<p align="center">
  A visual, open-source partition editor for macOS, Windows and Linux.
</p>

<p align="center">
  🚧 <b>Early development — not ready for use on real disks.</b>
</p>

---

## What it is

Fusabit Disks lets you see the layout of your disks and change it safely:
create, delete, format and resize partitions. Every change goes into a
queue that you review first — nothing touches the disk until you press
**Apply**.

On macOS there is no free, native tool that does this for Linux file
systems such as ext4. Fusabit Disks aims to fill that gap, and to work the
same way on Windows and Linux.

## Planned features

**First release (macOS, external disks)**
- Visual map of every disk and partition
- Create, delete and format partitions: APFS, exFAT, FAT32, ext4, NTFS
- Resize APFS, HFS+ and ext4
- Operation queue with a full preview before anything is written

**Later**
- Linux and Windows versions
- Moving partitions, NTFS resize, more file systems

## Safety

Partition editing can destroy data. Fusabit Disks is designed to be careful:

- The startup disk and internal system disks are protected.
- All changes are queued and shown before they are applied.
- Always back up important data before changing partitions.

## Platforms

| Platform | Status |
|---|---|
| macOS (Apple Silicon and Intel) | 🚧 In development |
| Linux | Planned |
| Windows | Planned |

## License

Fusabit Disks is free software, released under the
[GNU General Public License v3.0](LICENSE).

## About

Fusabit Disks is made by [Fusabit](https://fusabit.com), a project of
FUSA Management. It is an independent project and is not affiliated with
GParted or the GNOME Project.
