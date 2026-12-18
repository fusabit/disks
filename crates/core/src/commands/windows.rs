//! The commands for each operation on a Windows disk (`Disk::is_windows`).
//! Pure, like the rest of `commands`: only argument lists.
//!
//! Windows does most of it natively, through its Storage Management
//! cmdlets ([`Program::WinStorage`]: `disk-io` runs one fixed PowerShell
//! script per verb and passes the arguments as environment variables, so
//! no value is ever part of a script). A partition is named by its disk
//! number and where it starts: Windows renumbers partitions when the
//! table changes, but never moves them, so no placeholder is needed.
//! - new table: our own table writer (`fusabit-write-table new`), empty
//!   like on the Mac (`Initialize-Disk` adds a Microsoft Reserved
//!   partition on GPT); every volume of the disk released first;
//! - create: our own table writer (`fusabit-write-table add`, on GPT and
//!   MBR) at exactly the preview's start and size, any whole number of
//!   blocks (`New-Partition` refuses sizes it can't align to 1 MiB), then
//!   `Format-Volume`; no drive letter during the run (the helper's
//!   guard gives new partitions one at the end, and the old ones theirs
//!   back: `disk_io::winguard`);
//! - delete: the volume released, then `Remove-Partition`;
//! - format: the volume released, the partition type set to fit
//!   (`Set-Partition`), then `Format-Volume` (quick);
//! - rename: `Set-Volume -NewFileSystemLabel`;
//! - resize NTFS: `Resize-Partition` (online: Windows shrinks or grows
//!   the file system with the partition), always to a whole number of MiB
//!   (`ntfs_size`), which Windows can align;
//! - move NTFS: a read-only scan (`Repair-Volume -Scan`), shrink first if
//!   smaller, then our own block copy (`fusabit-write-table move`, the
//!   volume locked and dismounted for the whole copy), then grow if
//!   larger.
//!
//! - repair: the volume released, then `Repair-Volume -OfflineScanAndFix`
//!   (NTFS) or `chkdsk /f` (FAT, exFAT);
//! - check (`verify`, read-only, at once): `Repair-Volume -Scan` (NTFS)
//!   or `chkdsk` without changes (FAT, exFAT); the partition table is
//!   checked by the helper itself (`check::gpt_problems`, `mbr_problems`);
//! - mount / unmount (at once): a free drive letter given, or its letters
//!   and mount folders removed after a lock; eject: every volume released,
//!   then a disk image detached or a removable disk ejected;
//! - resume an interrupted move: `fusabit-write-table resume`, a scan,
//!   and the grow if the move grew it.
//! - ext2/3/4 with the bundled e2fsprogs, each tool given only the
//!   partition's bytes (`device_arg`): create and format (the entry typed
//!   Linux, `mke2fs`), rename (`tune2fs -L`), check (`e2fsck -f -n`),
//!   repair (`e2fsck -f -y`), resize (our table writer's `edit` and
//!   `resize2fs`: grow the entry first, shrink the file system first) and
//!   move (`e2fsck -f -n` before and after our copy, shrinking before and
//!   growing after it), as on the Mac. Windows gives a Linux partition no
//!   volume, so nothing has to be locked for them.
//!
//! "release" locks the volume (`FSCTL_LOCK_VOLUME`, which fails while any
//! app has a file open on it: never forced) and dismounts it, inside
//! `disk-io`.

use super::{Program, ToolCommand};
use crate::model::Disk;
use crate::ops::{DiskPreview, NewFs, Operation, RegionContent, SimScheme};
use crate::FsKind;

/// GPT "basic data" (Windows' type for NTFS, FAT and exFAT).
pub const GPT_BASIC_DATA: &str = "{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}";
/// GPT type of HFS+ (as macOS sets it), and its MBR type 0xAF.
pub const GPT_HFS: &str = "{48465300-0000-11aa-aa11-00306543ecac}";

/// GPT type of Linux file systems (ext2/3/4), and its MBR type 0x83.
pub const GPT_LINUX: &str = "{0fc63daf-8483-4772-8e79-3d69d8477de4}";

/// The one partition a bundled tool may use: the whole disk, limited to
/// the partition's bytes (`\\.\PhysicalDriveN@start+length`); the
/// tools' Windows layer never reads or writes outside that range.
pub fn device_arg(n: &str, start: u64, len: u64) -> String {
    format!(r"\\.\PhysicalDrive{n}@{start}+{len}")
}

/// The disk number, start and length a device argument names.
pub fn parse_device_arg(a: &str) -> Option<(u32, u64, u64)> {
    let rest = a.strip_prefix(r"\\.\PhysicalDrive")?;
    let (n, range) = rest.split_once('@')?;
    let (start, len) = range.split_once('+')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !(digits(n) && digits(start) && digits(len)) {
        return None;
    }
    Some((n.parse().ok()?, start.parse().ok()?, len.parse().ok()?))
}

fn bundled(disk: &str, tool: super::FsTool, writes: bool, args: &[&str]) -> ToolCommand {
    ToolCommand {
        program: Program::Bundled(tool),
        ..ToolCommand::new(disk, writes, args)
    }
}

/// `newfs_hfs`: journaled HFS+ ("Mac OS Extended (Journaled)", as
/// macOS makes it), named `name`.
fn newfs_hfs(disk: &str, dev: &str, name: &str) -> ToolCommand {
    bundled(
        disk,
        super::FsTool::NewfsHfs,
        true,
        &["-J", "-v", name, dev],
    )
}

/// `mke2fs`: ext2/3/4, quick (inode tables and journal not zeroed now,
/// except ext2's inode tables: it has no flagged groups), as on the Mac;
/// no `-L` for an empty name.
fn mke2fs(disk: &str, dev: &str, fs: NewFs, name: &str) -> ToolCommand {
    let kind = match fs {
        NewFs::Ext2 => "ext2",
        NewFs::Ext3 => "ext3",
        _ => "ext4",
    };
    let lazy = if fs == NewFs::Ext2 {
        "lazy_itable_init=0"
    } else {
        "lazy_itable_init=1,lazy_journal_init=1"
    };
    let mut args = vec!["-F", "-q", "-t", kind, "-E", lazy];
    if !name.is_empty() {
        args.extend(["-L", name]);
    }
    args.push(dev);
    bundled(disk, super::FsTool::Mke2fs, true, &args)
}

/// `e2fsck -f`: read-only with `-n`; repairing with `-y` (exit 1: errors
/// were corrected).
pub fn e2fsck(disk: &str, dev: &str, repair: bool) -> ToolCommand {
    if repair {
        ToolCommand {
            ok_exit: &[0, 1],
            ..bundled(disk, super::FsTool::E2fsck, true, &["-f", "-y", dev])
        }
    } else {
        bundled(disk, super::FsTool::E2fsck, false, &["-f", "-n", dev])
    }
}

/// `resize2fs`: to `size` (whole KiB), or to fill its range.
fn resize2fs(disk: &str, dev: &str, size: Option<u64>) -> ToolCommand {
    match size {
        Some(s) => {
            let kib = format!("{}K", s / 1024);
            bundled(disk, super::FsTool::Resize2fs, true, &[dev, &kib])
        }
        None => bundled(disk, super::FsTool::Resize2fs, true, &[dev]),
    }
}

/// Grows an ext file system at `at` from `len` to `size` bytes: the
/// table entry first, then a repairing check and `resize2fs` on the new
/// range.
fn ext_grow(d: &Disk, n: &str, scheme: &str, at: u64, size: u64) -> Vec<ToolCommand> {
    let dev = device_arg(n, at, size);
    vec![
        super::table_edit(d, scheme, at, Some(size), None),
        e2fsck(&d.id, &dev, true),
        resize2fs(&d.id, &dev, None),
    ]
}

/// Shrinks an ext file system at `at` from `len` to `size` bytes: a
/// repairing check and `resize2fs` first, then the table entry.
fn ext_shrink(d: &Disk, n: &str, scheme: &str, at: u64, len: u64, size: u64) -> Vec<ToolCommand> {
    let dev = device_arg(n, at, len);
    vec![
        e2fsck(&d.id, &dev, true),
        resize2fs(&d.id, &dev, Some(size)),
        super::table_edit(d, scheme, at, Some(size), None),
    ]
}

/// `fatresize -f -s <bytes>`: resizes only the FAT file system on the one
/// partition it is given (the bundled build never touches a partition
/// table; `-n` is refused by `disk-io`), keeping its type and its hidden
/// sectors.
fn fatresize(disk: &str, dev: &str, size: u64) -> ToolCommand {
    bundled(
        disk,
        super::FsTool::Fatresize,
        true,
        &["-f", "-s", &size.to_string(), dev],
    )
}

/// Resize and/or move of a FAT16/FAT32 partition from `from` (listed
/// `listed` bytes) to `to`, `size` bytes, like on the Mac: chkdsk without
/// changes first (`scan`: a damaged FAT is never resized, the failure
/// stops the step before anything is written); shrink: fatresize, then
/// the table entry; move: our verified copy (hidden sectors set to the
/// new start), checked again; grow: the entry first, then fatresize fills
/// it; chkdsk again at the end.
fn fat_resize_move(
    d: &Disk,
    n: &str,
    listed: u64,
    from: u64,
    to: u64,
    size: u64,
) -> Result<Vec<ToolCommand>, String> {
    let id = d.id.as_str();
    let block = super::block_of(d);
    let current = listed / block * block;
    if size == current && to == from {
        return Ok(vec![]);
    }
    let scheme = super::disk_scheme(d)?;
    let scan = |at: u64| storage(id, false, &["scan", n, &at.to_string()]);
    let mut cmds = vec![scan(from)];
    let mut len = current;
    if size < current {
        cmds.push(fatresize(id, &device_arg(n, from, listed), size));
        cmds.push(super::table_edit(d, scheme, from, Some(size), None));
        len = size;
    }
    if to != from {
        let tag = super::move_tag(FsKind::Fat32)?;
        cmds.push(ToolCommand {
            program: Program::PartitionTable,
            ..ToolCommand::new(
                id,
                true,
                &[
                    "move",
                    id,
                    scheme,
                    &from.to_string(),
                    &to.to_string(),
                    &len.to_string(),
                    tag,
                ],
            )
        });
    }
    if to != from && size > len {
        // The copy is checked before it grows.
        cmds.push(scan(to));
    }
    if size > len {
        cmds.extend(fat_grow(d, n, scheme, to, size));
    }
    cmds.push(scan(to));
    Ok(cmds)
}

/// Grows a FAT file system at `at` to `size` bytes: the table entry
/// first, then fatresize fills it. The entry keeps its type: never a
/// temporary one, which a failed step would leave behind. After the
/// `edit`, with automount off, Windows makes the volume offline; `disk-io`
/// finds it through the partition's own device, brings it online, locks
/// and dismounts it before fatresize writes (`win::lock_volumes`).
fn fat_grow(d: &Disk, n: &str, scheme: &str, at: u64, size: u64) -> Vec<ToolCommand> {
    vec![
        super::table_edit(d, scheme, at, Some(size), None),
        fatresize(&d.id, &device_arg(n, at, size), size),
    ]
}

/// `fsck_hfs -f`: read-only with `-n`, repairing with `-y`.
pub fn fsck_hfs(disk: &str, dev: &str, repair: bool) -> ToolCommand {
    let mode = if repair { "-y" } else { "-n" };
    bundled(disk, super::FsTool::FsckHfs, repair, &[mode, "-f", dev])
}

fn size_of(d: &Disk, partition: &str) -> Result<u64, String> {
    d.partitions
        .iter()
        .find(|p| p.id == partition)
        .map(|p| p.size)
        .ok_or_else(|| format!("{partition} is not on this disk."))
}

/// The verbs `disk-io` runs (one fixed script each), with how many
/// arguments each takes after the verb. The first two arguments are
/// always the disk number and the partition's start in bytes ("all" for
/// `release` of every volume on the disk).
pub const VERBS: [(&str, usize); 10] = [
    // format <disk> <start> <NTFS|FAT32|exFAT|FAT> <label> <type>
    ("format", 5),
    // delete <disk> <start>
    ("delete", 2),
    // label <disk> <start> <label>
    ("label", 3),
    // resize <disk> <start> <size>
    ("resize", 3),
    // release <disk> <start|all>
    ("release", 2),
    // scan <disk> <start> (read-only)
    ("scan", 2),
    // repair <disk> <start> (chkdsk /f, Repair-Volume -OfflineScanAndFix)
    ("repair", 2),
    // mount <disk> <start>: a free drive letter (no data changes)
    ("mount", 2),
    // unmount <disk> <start>: its drive letters and mount folders removed
    ("unmount", 2),
    // eject <disk> all: every volume released, then the disk detached
    ("eject", 2),
];

/// The disk number in `PhysicalDriveN`.
pub fn disk_number(id: &str) -> Option<u32> {
    id.strip_prefix("PhysicalDrive")?.parse().ok()
}

/// The file system name `Format-Volume -FileSystem` takes.
pub fn format_name(fs: NewFs) -> Option<&'static str> {
    Some(match fs {
        NewFs::Ntfs => "NTFS",
        NewFs::Fat32 => "FAT32",
        NewFs::Exfat => "exFAT",
        // FAT16 (Windows' "FAT" up to 4 GB; our limit is 2 GiB).
        NewFs::Fat16 => "FAT",
        _ => return None,
    })
}

/// A new table entry at `start` of `len` bytes for `fs`: always our own
/// table writer (`fusabit-write-table add`), on GPT as on MBR, exactly
/// where the preview puts it and with exactly the file system's type.
/// Never `New-Partition`: it knows only six MBR types, turns a fourth MBR
/// partition into an extended one, and refuses ("Not enough available
/// capacity") any size it can't align to its own 1 MiB boundary, such as
/// a partition up to the last usable sector.
fn add_entry(
    d: &Disk,
    mbr: bool,
    start: u64,
    len: u64,
    fs: NewFs,
    name: &str,
) -> Result<ToolCommand, String> {
    type_arg(fs, mbr)?;
    Ok(add_table_entry(&d.id, mbr, start, len, fs, name))
}

fn add_table_entry(
    id: &str,
    mbr: bool,
    start: u64,
    len: u64,
    fs: NewFs,
    name: &str,
) -> ToolCommand {
    ToolCommand::table(
        id,
        &[
            "add",
            id,
            if mbr { "MBR" } else { "GPT" },
            &start.to_string(),
            &len.to_string(),
            super::entry_kind(fs).arg(),
            name,
        ],
    )
}

/// The partition type for `fs`: the GPT type GUID, or the MBR type byte
/// (as a number) Windows uses for it.
pub fn type_arg(fs: NewFs, mbr: bool) -> Result<String, String> {
    if fs == NewFs::HfsPlus {
        return Ok(if mbr { "175".into() } else { GPT_HFS.into() });
    }
    if super::is_ext(fs.kind()) {
        return Ok(if mbr { "131".into() } else { GPT_LINUX.into() });
    }
    if !mbr {
        return Ok(GPT_BASIC_DATA.into());
    }
    Ok(match fs {
        NewFs::Ntfs | NewFs::Exfat => "7",
        NewFs::Fat32 => "12",
        // 0x0E (FAT16, LBA), what our table writer writes (EntryKind::Fat16).
        NewFs::Fat16 => "14",
        _ => return Err(format!("{} can't be made on Windows.", fs.kind().label())),
    }
    .into())
}

fn storage(disk: &str, writes: bool, args: &[&str]) -> ToolCommand {
    ToolCommand {
        program: Program::WinStorage,
        ..ToolCommand::new(disk, writes, args)
    }
}

fn mbr(before: &DiskPreview) -> Result<bool, String> {
    match before.scheme {
        SimScheme::Gpt => Ok(false),
        SimScheme::Mbr => Ok(true),
        _ => Err("This disk has no GPT or MBR partition table.".into()),
    }
}

fn start_of(d: &Disk, partition: &str) -> Result<u64, String> {
    d.partitions
        .iter()
        .find(|p| p.id == partition)
        .ok_or_else(|| format!("{partition} is not on this disk."))?
        .offset
        .ok_or_else(|| format!("Windows did not report where {partition} starts."))
}

/// Commands for one operation on a Windows disk.
pub fn for_operation(
    op: &Operation,
    d: &Disk,
    before: &DiskPreview,
) -> Result<Vec<ToolCommand>, String> {
    let id = d.id.as_str();
    let n = disk_number(id)
        .ok_or_else(|| format!("{id} is not a Windows disk."))?
        .to_string();
    let n = n.as_str();
    match op {
        Operation::NewPartitionTable { scheme, .. } => Ok(vec![
            storage(id, true, &["release", n, "all"]),
            ToolCommand {
                program: Program::PartitionTable,
                ..ToolCommand::new(
                    id,
                    true,
                    &[
                        "new",
                        id,
                        match scheme {
                            crate::ops::TableScheme::Gpt => "GPT",
                            crate::ops::TableScheme::Mbr => "MBR",
                        },
                    ],
                )
            },
        ]),

        Operation::CreatePartition {
            offset,
            size,
            fs,
            name,
            start,
            ..
        } => {
            let name = fs.normalise_name(name)?;
            let mbr = mbr(before)?;
            let region = before
                .regions
                .iter()
                .find(|r| {
                    matches!(r.content, RegionContent::Free)
                        && *offset >= r.offset.saturating_sub(16 * crate::units::MIB)
                        && *offset < r.offset + r.size
                })
                .ok_or("no free space at that position")?;
            let (start, len) =
                crate::ops::created_extent(region, *start, *size, super::block_of(d))
                    .ok_or("no room for the partition after alignment")?;
            let s = start.to_string();
            let ty = type_arg(*fs, mbr)?;
            let add = add_entry(d, mbr, start, len, *fs, &name)?;
            if *fs == NewFs::HfsPlus {
                return Ok(vec![add, newfs_hfs(id, &device_arg(n, start, len), &name)]);
            }
            if super::is_ext(fs.kind()) {
                return Ok(vec![
                    add,
                    mke2fs(id, &device_arg(n, start, len), *fs, &name),
                ]);
            }
            if our_fat32(*fs, len) {
                return Ok(big_fat32(d, n, mbr, start, len, &name, vec![]));
            }
            let fs_name = format_name(*fs)
                .ok_or_else(|| format!("{} can't be made on Windows.", fs.kind().label()))?;
            Ok(vec![
                add,
                storage(id, true, &["format", n, &s, fs_name, &name, &ty]),
            ])
        }

        Operation::DeletePartition { partition, .. } => {
            let s = start_of(d, partition)?.to_string();
            Ok(vec![
                storage(id, true, &["release", n, &s]),
                storage(id, true, &["delete", n, &s]),
            ])
        }

        Operation::FormatPartition {
            partition,
            fs,
            name,
            ..
        } => {
            let name = fs.normalise_name(name)?;
            let start = start_of(d, partition)?;
            let s = start.to_string();
            let ty = type_arg(*fs, mbr(before)?)?;
            if *fs == NewFs::HfsPlus || super::is_ext(fs.kind()) {
                // Windows gives a partition of an Apple or Linux type no
                // volume, so after only a type change the old file
                // system's volume could no longer be locked, yet still
                // claimed the sectors (newfs_hfs: "write (sector 0):
                // Permission denied"). The entry is made again instead,
                // exactly where it was and typed for the new file system
                // from the start, like a new partition.
                let len = size_of(d, partition)?;
                let dev = device_arg(n, start, len);
                let make = if *fs == NewFs::HfsPlus {
                    newfs_hfs(id, &dev, &name)
                } else {
                    mke2fs(id, &dev, *fs, &name)
                };
                return Ok(vec![
                    storage(id, true, &["release", n, &s]),
                    storage(id, true, &["delete", n, &s]),
                    add_entry(d, mbr(before)?, start, len, *fs, &name)?,
                    make,
                ]);
            }
            let len = size_of(d, partition)?;
            if our_fat32(*fs, len) {
                // Made again where it was, like HFS+ and ext above.
                let first = vec![
                    storage(id, true, &["release", n, &s]),
                    storage(id, true, &["delete", n, &s]),
                ];
                return Ok(big_fat32(d, n, mbr(before)?, start, len, &name, first));
            }
            let fs_name = format_name(*fs)
                .ok_or_else(|| format!("{} can't be made on Windows.", fs.kind().label()))?;
            Ok(vec![
                storage(id, true, &["release", n, &s]),
                storage(id, true, &["format", n, &s, fs_name, &name, &ty]),
            ])
        }

        Operation::RenamePartition {
            partition, name, ..
        } => {
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == *partition)
                .ok_or_else(|| format!("{partition} is not on this disk."))?;
            let fs = if p.fs == FsKind::Fat12 {
                FsKind::Fat16
            } else {
                p.fs
            };
            let kind = NewFs::of_kind(fs)
                .filter(|k| NewFs::WINDOWS.contains(k))
                .ok_or_else(|| {
                    format!("{} partitions can't be renamed on Windows.", p.fs.label())
                })?;
            let name = kind.normalise_name(name)?;
            let start = start_of(d, partition)?;
            if super::is_ext(p.fs) {
                let dev = device_arg(n, start, p.size);
                return Ok(vec![bundled(
                    id,
                    super::FsTool::Tune2fs,
                    true,
                    &["-L", &name, &dev],
                )]);
            }
            let s = start.to_string();
            Ok(vec![storage(id, true, &["label", n, &s, &name])])
        }

        Operation::ResizePartition {
            partition,
            size,
            new_start,
            ..
        } => {
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == *partition)
                .ok_or_else(|| format!("{partition} is not on this disk."))?;
            let fixed = moves_at_its_size(p.fs);
            let ext = super::is_ext(p.fs);
            let fat = super::is_resizable_fat(p.fs);
            if p.fs != FsKind::Ntfs && !ext && !fat && fixed.is_none() {
                return Err(format!(
                    "{} partitions can't be resized on Windows yet: only NTFS, ext2/3/4, FAT16 and FAT32 can.",
                    p.fs.label()
                ));
            }
            let from = start_of(d, partition)?;
            let block = super::block_of(d);
            let size = *size / block * block;
            let current = p.size / block * block;
            if let Some(why) = fixed {
                // HFS+, FAT and exFAT move at their own size (nothing on
                // Windows resizes them): checked before and after the copy
                // (fsck_hfs, chkdsk), the copy itself verified block by
                // block, FAT's hidden sectors and exFAT's partition offset
                // set to the new start.
                let to = new_start.unwrap_or(from);
                if size != current {
                    return Err(why.into());
                }
                if to == from {
                    return Ok(vec![]);
                }
                let scheme = if mbr(before)? { "MBR" } else { "GPT" };
                let tag = super::move_tag(p.fs)?;
                let check = |at: u64| read_only_check(id, n, p.fs, at, p.size);
                return Ok(vec![
                    check(from),
                    ToolCommand {
                        program: Program::PartitionTable,
                        ..ToolCommand::new(
                            id,
                            true,
                            &[
                                "move",
                                id,
                                scheme,
                                &from.to_string(),
                                &to.to_string(),
                                &current.to_string(),
                                tag,
                            ],
                        )
                    },
                    check(to),
                ]);
            }
            let to = new_start.unwrap_or(from);
            if fat {
                return fat_resize_move(d, n, p.size, from, to, size);
            }
            if ext {
                // ext2/3/4 like on the Mac: resized in place with our table
                // writer and resize2fs; a move checks (read-only), shrinks
                // first, copies, checks the copy and grows last.
                let scheme = super::disk_scheme(d)?;
                let mut cmds = Vec::new();
                if to != from {
                    cmds.push(e2fsck(id, &device_arg(n, from, p.size), false));
                }
                let mut len = current;
                if size < current {
                    cmds.extend(ext_shrink(d, n, scheme, from, p.size, size));
                    len = size;
                }
                if to != from {
                    cmds.push(ToolCommand {
                        program: Program::PartitionTable,
                        ..ToolCommand::new(
                            id,
                            true,
                            &[
                                "move",
                                id,
                                scheme,
                                &from.to_string(),
                                &to.to_string(),
                                &len.to_string(),
                                "-",
                            ],
                        )
                    });
                    cmds.push(e2fsck(id, &device_arg(n, to, len), false));
                }
                if size > len {
                    cmds.extend(ext_grow(d, n, scheme, to, size));
                }
                return Ok(cmds);
            }
            // NTFS: Windows' Resize-Partition, only ever to whole MiB.
            let size = ntfs_size(size, current);
            let resize = |at: u64, to: u64| {
                storage(id, true, &["resize", n, &at.to_string(), &to.to_string()])
            };
            if to == from {
                return Ok(if size == current {
                    vec![]
                } else {
                    vec![resize(from, size)]
                });
            }
            // Move: shrink first, copy, grow last.
            let scheme = if mbr(before)? { "MBR" } else { "GPT" };
            let mut cmds = vec![storage(id, false, &["scan", n, &from.to_string()])];
            let mut len = current;
            if size < current {
                cmds.push(resize(from, size));
                len = size;
            }
            cmds.push(ToolCommand {
                program: Program::PartitionTable,
                ..ToolCommand::new(
                    id,
                    true,
                    &[
                        "move",
                        id,
                        scheme,
                        &from.to_string(),
                        &to.to_string(),
                        &len.to_string(),
                        "ntfs",
                    ],
                )
            });
            cmds.push(storage(id, false, &["scan", n, &to.to_string()]));
            if size > len {
                cmds.push(resize(to, size));
            }
            Ok(cmds)
        }

        Operation::Repair {
            partition: Some(partition),
            ..
        } => {
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == *partition)
                .ok_or_else(|| format!("{partition} is not on this disk."))?;
            if !crate::check::can_verify_on_windows(p.fs) {
                return Err(format!(
                    "{} partitions can't be repaired on Windows.",
                    p.fs.label()
                ));
            }
            let start = start_of(d, partition)?;
            let s = start.to_string();
            let fix = if p.fs == FsKind::HfsPlus {
                fsck_hfs(id, &device_arg(n, start, p.size), true)
            } else if super::is_ext(p.fs) {
                e2fsck(id, &device_arg(n, start, p.size), true)
            } else {
                storage(id, true, &["repair", n, &s])
            };
            Ok(vec![storage(id, true, &["release", n, &s]), fix])
        }
        Operation::Repair {
            partition: None, ..
        } => Err(REPAIR_TABLE.into()),
    }
}

/// FAT32 over what Windows formats (32 GB) is made by our own formatter
/// (`crate::fat32`, `fusabit-write-table fat32`), then checked with
/// chkdsk (`scan`, read-only).
fn our_fat32(fs: NewFs, len: u64) -> bool {
    fs == NewFs::Fat32 && len > crate::ops::WINDOWS_FAT32_MAX
}

/// A FAT32 partition of `len` bytes at `start` made by our formatter,
/// after `first`. While Windows' automount is off (the helper's guard), a
/// new basic-data partition gets an offline volume: it can't be locked
/// (its extents can't even be read), yet Windows refuses writes to its
/// sectors through the disk ("The device is not ready", os error 21). So
/// the entry is made with the Linux type, for which Windows makes no
/// volume (as for ext and HFS+), the file system is written, and only then
/// does our table writer give the entry its FAT32 type (basic data, MBR
/// 0x0C); then chkdsk checks it (`scan`, read-only).
fn big_fat32(
    d: &Disk,
    n: &str,
    mbr: bool,
    start: u64,
    len: u64,
    name: &str,
    first: Vec<ToolCommand>,
) -> Vec<ToolCommand> {
    let id = d.id.as_str();
    let len = len / super::block_of(d) * super::block_of(d);
    let s = start.to_string();
    let scheme = if mbr { "MBR" } else { "GPT" };
    let linux = add_table_entry(id, mbr, start, len, NewFs::Ext4, name);
    let mut cmds = first;
    cmds.extend([
        linux,
        fat32(id, mbr, start, len, name),
        super::table_edit(d, scheme, start, None, Some(crate::table::EntryKind::Fat32)),
        storage(id, false, &["scan", n, &s]),
    ]);
    cmds
}

fn fat32(id: &str, mbr: bool, start: u64, len: u64, name: &str) -> ToolCommand {
    ToolCommand {
        program: Program::PartitionTable,
        ..ToolCommand::new(
            id,
            true,
            &[
                "fat32",
                id,
                if mbr { "MBR" } else { "GPT" },
                &start.to_string(),
                &len.to_string(),
                name,
            ],
        )
    }
}

/// The size an NTFS partition is resized to on Windows: a whole number of
/// MiB. `Resize-Partition` (like `New-Partition`) aligns sizes to 1 MiB
/// itself and refuses one it can't ("Not enough available capacity"), or
/// would end somewhere else than the preview; so a new size is rounded
/// down to a whole MiB, in the preview (`ops`) and here alike. A size
/// that does not change stays as it is.
pub fn ntfs_size(size: u64, current: u64) -> u64 {
    if size == current {
        size
    } else {
        size / crate::units::MIB * crate::units::MIB
    }
}

/// Why an HFS+ partition keeps its size on Windows.
pub const HFS_FIXED_SIZE: &str =
    "HFS+ partitions can't be resized on Windows (no tool there can); they can be moved at their size.";

/// Why an exFAT partition keeps its size (everywhere).
pub const EXFAT_FIXED_SIZE: &str =
    "exFAT partitions can be moved but not resized: no tool can resize exFAT.";

/// File systems that move on Windows but keep their size, with the
/// reason; `None` for the others (NTFS, ext2/3/4 and FAT16/32 resize and
/// move; a FAT with clusters too small for fatresize moves only, like on
/// the Mac: `ResizeLimits::move_only`).
pub fn moves_at_its_size(fs: FsKind) -> Option<&'static str> {
    match fs {
        FsKind::HfsPlus => Some(HFS_FIXED_SIZE),
        FsKind::Exfat => Some(EXFAT_FIXED_SIZE),
        _ => None,
    }
}

/// The read-only check before and after a move (and of a resumed one's
/// copy): `fsck_hfs -n` for HFS+, `e2fsck -f -n` for ext2/3/4, `scan`
/// (chkdsk without changes, its exit code read; NTFS: `Repair-Volume
/// -Scan`) for the others.
fn read_only_check(id: &str, n: &str, fs: FsKind, at: u64, len: u64) -> ToolCommand {
    if fs == FsKind::HfsPlus {
        fsck_hfs(id, &device_arg(n, at, len), false)
    } else if super::is_ext(fs) {
        e2fsck(id, &device_arg(n, at, len), false)
    } else {
        storage(id, false, &["scan", n, &at.to_string()])
    }
}

/// Windows has no tool that repairs a partition table.
pub const REPAIR_TABLE: &str = "Repairing the partition table is not available on Windows.";

fn number_of(d: &Disk) -> Result<String, String> {
    disk_number(&d.id)
        .map(|n| n.to_string())
        .ok_or_else(|| format!("{} is not a Windows disk.", d.id))
}

/// Read-only check of a partition's file system (`scan`: `Repair-Volume
/// -Scan` for NTFS, `chkdsk` without changes for FAT and exFAT). Runs at
/// once; never queued. `None` for file systems Windows can't check.
pub fn verify(d: &Disk, partition: &str) -> Result<Option<ToolCommand>, String> {
    let p = d
        .partitions
        .iter()
        .find(|p| p.id == partition)
        .ok_or_else(|| format!("{partition} is not on this disk."))?;
    if !crate::check::can_verify_on_windows(p.fs) {
        return Ok(None);
    }
    let n = number_of(d)?;
    let start = start_of(d, partition)?;
    if p.fs == FsKind::HfsPlus {
        return Ok(Some(fsck_hfs(&d.id, &device_arg(&n, start, p.size), false)));
    }
    if super::is_ext(p.fs) {
        return Ok(Some(e2fsck(&d.id, &device_arg(&n, start, p.size), false)));
    }
    Ok(Some(storage(
        &d.id,
        false,
        &["scan", &n, &start.to_string()],
    )))
}

/// Mount (a free drive letter) or unmount (its drive letters and mount
/// folders removed, after a lock that fails while an app has a file open
/// on it: never forced) a partition now, outside the queue.
pub fn mount_toggle(d: &Disk, partition: &str, mount: bool) -> Result<ToolCommand, String> {
    let p = d
        .partitions
        .iter()
        .find(|p| p.id == partition)
        .ok_or_else(|| format!("{partition} is not on {}.", d.id))?;
    if p.fs == FsKind::Unallocated {
        return Err("Free space can't be mounted.".into());
    }
    if mount && p.mount_point.is_none() && !mountable_on_windows(p.fs) {
        return Err(format!("Windows can't mount {} partitions.", p.fs.label()));
    }
    let n = number_of(d)?;
    let s = start_of(d, partition)?.to_string();
    let verb = if mount { "mount" } else { "unmount" };
    Ok(storage(&d.id, true, &[verb, &n, &s]))
}

/// What Windows mounts itself: NTFS, exFAT and FAT.
pub fn mountable_on_windows(fs: FsKind) -> bool {
    matches!(
        fs,
        FsKind::Ntfs | FsKind::Exfat | FsKind::Fat32 | FsKind::Fat16 | FsKind::Fat12
    )
}

/// Eject a whole disk now, outside the queue: every volume locked and
/// dismounted (fails while an app has a file open: never forced), then a
/// disk image detached from its file, or a removable disk ejected like
/// "Safely remove". Refused for internal disks.
pub fn eject_disk(d: &Disk) -> Result<ToolCommand, String> {
    if d.location == crate::Location::Internal && !d.is_virtual && d.image_path.is_none() {
        return Err("An internal disk can't be ejected.".into());
    }
    let n = number_of(d)?;
    Ok(storage(&d.id, true, &["eject", &n, "all"]))
}

/// Finishes a move a disconnection interrupted (Windows): the partition
/// is still listed at `from` (its table entry is moved last). The copy
/// goes on from its progress record (`fusabit-write-table resume`, the
/// volume at `from` locked for the whole copy), then the copy is checked
/// (chkdsk, `Repair-Volume -Scan` or `fsck_hfs`) and, when the move also
/// grew an NTFS, ext or FAT partition, grown. NTFS, ext2/3/4, FAT16/32, exFAT
/// and HFS+ move on Windows.
pub fn resume_move(
    d: &Disk,
    from: u64,
    to: u64,
    len: u64,
    size: u64,
    fs: FsKind,
) -> Result<Vec<ToolCommand>, String> {
    let id = d.id.as_str();
    let n = number_of(d)?;
    let block = super::block_of(d);
    let grows = fs == FsKind::Ntfs || super::is_ext(fs) || super::is_resizable_fat(fs);
    if !grows && moves_at_its_size(fs).is_none() {
        return Err(format!(
            "A move of {} can't be finished on Windows.",
            fs.label()
        ));
    }
    let tag = super::move_tag(fs)?;
    if len == 0 || len % block != 0 || size < len || (!grows && size != len) {
        return Err("The interrupted move's record is not valid.".into());
    }
    if !d
        .partitions
        .iter()
        .any(|p| p.offset == Some(from) && p.size >= len)
    {
        return Err(format!(
            "{id} has no partition at byte {from} any more: this is not the disk the move was interrupted on, or it was changed since."
        ));
    }
    let scheme = match d.scheme {
        crate::PartitionScheme::Gpt => "GPT",
        crate::PartitionScheme::Mbr => "MBR",
        _ => return Err("This disk has no GPT or MBR partition table.".into()),
    };
    let mut cmds = vec![ToolCommand {
        program: Program::PartitionTable,
        ..ToolCommand::new(
            id,
            true,
            &[
                "resume",
                id,
                scheme,
                &from.to_string(),
                &to.to_string(),
                &len.to_string(),
                tag,
            ],
        )
    }];
    cmds.push(read_only_check(id, &n, fs, to, len));
    if size > len && super::is_ext(fs) {
        cmds.extend(ext_grow(d, &n, scheme, to, size));
    } else if size > len && super::is_resizable_fat(fs) {
        cmds.extend(fat_grow(d, &n, scheme, to, size));
        cmds.push(read_only_check(id, &n, fs, to, size));
    } else if ntfs_size(size, len) > len {
        cmds.push(storage(
            id,
            true,
            &[
                "resize",
                &n,
                &to.to_string(),
                &ntfs_size(size, len).to_string(),
            ],
        ));
    }
    Ok(cmds)
}

/// The start of the existing partition a Windows command names (every
/// verb but `add`, and `release all`). A partition an earlier command of
/// the same step made or moved is not in the scan the step started from:
/// the helper scans again before such a command, so `disk-io` checks it
/// against the disk as it is then.
pub fn named_start(cmd: &ToolCommand) -> Option<u64> {
    if cmd.program == Program::PartitionTable {
        // Our FAT32 format of a partition an `add` of the step just made.
        return match cmd.args.first().map(String::as_str) {
            Some("fat32") => cmd.args.get(3).and_then(|a| a.parse().ok()),
            // An ext grow after a move: the entry at its new start.
            Some("edit") if disk_number(&cmd.disk).is_some() => {
                cmd.args.get(3).and_then(|a| a.parse().ok())
            }
            _ => None,
        };
    }
    if let Program::Bundled(_) = cmd.program {
        return cmd
            .args
            .iter()
            .find_map(|a| parse_device_arg(a))
            .map(|(_, start, _)| start);
    }
    if cmd.program != Program::WinStorage {
        return None;
    }
    match cmd.args.first().map(String::as_str) {
        Some("eject") | None => None,
        Some(_) => cmd.args.get(2).and_then(|a| a.parse().ok()),
    }
}

/// What a Windows command changed, in plain words (the report after
/// Apply); `None` for releasing and scanning.
pub fn change(cmd: &ToolCommand, d_label: impl Fn(&str) -> String) -> Option<String> {
    let a: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
    let size = |s: &str| {
        s.parse::<u64>()
            .map_or(s.to_string(), crate::units::format_bytes)
    };
    let at = |s: &str| format!("the partition at {}", d_label(s));
    // A bundled tool on one partition (`device_arg`).
    if let Program::Bundled(tool) = cmd.program {
        let (_, start, len) = a.iter().find_map(|x| parse_device_arg(x))?;
        let at = d_label(&start.to_string());
        return match tool {
            // fatresize -f -s <bytes> on the partition's current range: a
            // shrink comes before the table entry shrinks (its range is
            // still the larger one), a grow after it grew.
            super::FsTool::Fatresize => {
                let to: u64 = a
                    .iter()
                    .position(|x| *x == "-s")
                    .and_then(|i| a.get(i + 1))
                    .and_then(|v| v.parse().ok())?;
                Some(if to < len {
                    format!(
                        "shrank the FAT file system of the partition at {at} from {} to {} (before its partition)",
                        size(&len.to_string()),
                        size(&to.to_string())
                    )
                } else {
                    format!(
                        "grew the FAT file system of the partition at {at} to {}",
                        size(&to.to_string())
                    )
                })
            }
            super::FsTool::NewfsHfs => {
                let name = a
                    .iter()
                    .position(|x| *x == "-v")
                    .and_then(|i| a.get(i + 1))
                    .copied()
                    .unwrap_or("");
                Some(format!(
                    "formatted the partition at {at} as HFS+, named \u{201c}{name}\u{201d}"
                ))
            }
            super::FsTool::FsckHfs | super::FsTool::E2fsck => {
                Some(format!("repaired the file system of the partition at {at}"))
            }
            super::FsTool::Mke2fs => {
                let kind = a
                    .iter()
                    .position(|x| *x == "-t")
                    .and_then(|i| a.get(i + 1))
                    .copied()
                    .unwrap_or("ext4");
                Some(
                    match a.iter().position(|x| *x == "-L").and_then(|i| a.get(i + 1)) {
                        Some(name) => format!(
                        "formatted the partition at {at} as {kind}, named \u{201c}{name}\u{201d}"
                    ),
                        None => format!("formatted the partition at {at} as {kind}, no name"),
                    },
                )
            }
            super::FsTool::Tune2fs => Some(match a.as_slice() {
                ["-L", "", _] => format!("removed the name of the partition at {at}"),
                ["-L", name, _] => {
                    format!("renamed the partition at {at} to \u{201c}{name}\u{201d}")
                }
                _ => return None,
            }),
            super::FsTool::Resize2fs => Some(match a.as_slice() {
                [_, kib] => format!(
                    "resized the ext file system of the partition at {at} to {}",
                    size(
                        &(kib.trim_end_matches('K').parse::<u64>().unwrap_or(0) * 1024).to_string()
                    )
                ),
                _ => format!("grew the ext file system of the partition at {at} to fill it"),
            }),
            _ => None,
        };
    }
    Some(match a.as_slice() {
        ["format", _, s, fs, "", _] => {
            format!("formatted {} as {fs}, no name", at(s))
        }
        ["format", _, s, fs, name, _] => format!("formatted {} as {fs}, named “{name}”", at(s)),
        ["delete", _, s] => format!("deleted {}", at(s)),
        ["label", _, s, ""] => format!("removed the name of {}", at(s)),
        ["label", _, s, name] => format!("renamed {} to “{name}”", at(s)),
        ["resize", _, s, len] => format!("resized {} to {}", at(s), size(len)),
        ["repair", _, s] => format!("repaired the file system of {}", at(s)),
        ["mount", _, s] => format!("gave {} a drive letter", at(s)),
        ["unmount", _, s] => format!("removed the drive letter of {}", at(s)),
        ["eject", n, "all"] => format!("ejected disk {n}"),
        _ => return None,
    })
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
