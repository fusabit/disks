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
//! - create: `New-Partition` at exactly the preview's start and size,
//!   then `Format-Volume`; no drive letter during the run (the helper's
//!   guard gives new partitions one at the end, and the old ones theirs
//!   back: `disk_io::winguard`);
//! - delete: the volume released, then `Remove-Partition`;
//! - format: the volume released, the partition type set to fit
//!   (`Set-Partition`), then `Format-Volume` (quick);
//! - rename: `Set-Volume -NewFileSystemLabel`;
//! - resize NTFS: `Resize-Partition` (online: Windows shrinks or grows
//!   the file system with the partition);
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
pub const VERBS: [(&str, usize); 12] = [
    // add <disk> <start> <size> <GPT type|MBR type>
    ("add", 4),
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
    // settype <disk> <start> <GPT type|MBR type> (before a bundled format)
    ("settype", 3),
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

/// The partition type for `fs`: the GPT type GUID, or the MBR type byte
/// (as a number) Windows uses for it.
pub fn type_arg(fs: NewFs, mbr: bool) -> Result<String, String> {
    if fs == NewFs::HfsPlus {
        return Ok(if mbr { "175".into() } else { GPT_HFS.into() });
    }
    if !mbr {
        return Ok(GPT_BASIC_DATA.into());
    }
    Ok(match fs {
        NewFs::Ntfs | NewFs::Exfat => "7",
        NewFs::Fat32 => "12",
        // 0x06 (FAT16 over 32 MB): New-Partition's -MbrType takes no 0x0E.
        NewFs::Fat16 => "6",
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
            let (s, l) = (start.to_string(), len.to_string());
            let ty = type_arg(*fs, mbr)?;
            let add = storage(id, true, &["add", n, &s, &l, &ty]);
            if *fs == NewFs::HfsPlus {
                return Ok(vec![add, newfs_hfs(id, &device_arg(n, start, len), &name)]);
            }
            if our_fat32(*fs, len) {
                return Ok(vec![
                    add,
                    fat32(id, mbr, start, len, &name),
                    storage(id, false, &["scan", n, &s]),
                ]);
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
            if *fs == NewFs::HfsPlus {
                // Windows gives a partition of an Apple type no volume, so
                // after only a type change the old file system's volume
                // could no longer be locked, yet still claimed the sectors
                // (newfs_hfs: "write (sector 0): Permission denied"). The
                // entry is made again instead, exactly where it was and
                // typed HFS+ from the start, like a new HFS+ partition.
                let len = size_of(d, partition)?;
                let (l, dev) = (len.to_string(), device_arg(n, start, len));
                return Ok(vec![
                    storage(id, true, &["release", n, &s]),
                    storage(id, true, &["delete", n, &s]),
                    storage(id, true, &["add", n, &s, &l, &ty]),
                    newfs_hfs(id, &dev, &name),
                ]);
            }
            let len = size_of(d, partition)?;
            if our_fat32(*fs, len) {
                let len = len / super::block_of(d) * super::block_of(d);
                return Ok(vec![
                    storage(id, true, &["release", n, &s]),
                    storage(id, true, &["settype", n, &s, &ty]),
                    fat32(id, mbr(before)?, start, len, &name),
                    storage(id, false, &["scan", n, &s]),
                ]);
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
            let s = start_of(d, partition)?.to_string();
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
            if p.fs != FsKind::Ntfs && fixed.is_none() {
                return Err(format!(
                    "{} partitions can't be resized on Windows yet: only NTFS can.",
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
                let check = |at: u64| fixed_check(id, n, p.fs, at, p.size);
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
            let resize = |at: u64, to: u64| {
                storage(id, true, &["resize", n, &at.to_string(), &to.to_string()])
            };
            let to = new_start.unwrap_or(from);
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

/// Why an HFS+ partition keeps its size on Windows.
pub const HFS_FIXED_SIZE: &str =
    "HFS+ partitions can't be resized on Windows (no tool there can); they can be moved at their size.";

/// Why a FAT partition keeps its size on Windows.
pub const FAT_FIXED_SIZE: &str =
    "FAT partitions can't be resized on Windows yet (Windows can't, and the resizer isn't bundled there); they can be moved at their size.";

/// Why an exFAT partition keeps its size (everywhere).
pub const EXFAT_FIXED_SIZE: &str =
    "exFAT partitions can be moved but not resized: no tool can resize exFAT.";

/// File systems that move on Windows but keep their size, with the
/// reason; `None` for the others (NTFS resizes and moves).
pub fn moves_at_its_size(fs: FsKind) -> Option<&'static str> {
    match fs {
        FsKind::HfsPlus => Some(HFS_FIXED_SIZE),
        FsKind::Fat16 | FsKind::Fat32 => Some(FAT_FIXED_SIZE),
        FsKind::Exfat => Some(EXFAT_FIXED_SIZE),
        _ => None,
    }
}

/// The read-only check before and after a move (and of a resumed one's
/// copy): `fsck_hfs -n` for HFS+, `scan` (chkdsk without changes, its
/// exit code read; NTFS: `Repair-Volume -Scan`) for the others.
fn fixed_check(id: &str, n: &str, fs: FsKind, at: u64, len: u64) -> ToolCommand {
    if fs == FsKind::HfsPlus {
        fsck_hfs(id, &device_arg(n, at, len), false)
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
/// grew an NTFS partition, grown. NTFS, FAT16/32, exFAT and HFS+ move on
/// Windows.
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
    if fs != FsKind::Ntfs && moves_at_its_size(fs).is_none() {
        return Err(format!(
            "A move of {} can't be finished on Windows.",
            fs.label()
        ));
    }
    let tag = super::move_tag(fs)?;
    if len == 0 || len % block != 0 || size < len || (fs != FsKind::Ntfs && size != len) {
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
    cmds.push(fixed_check(id, &n, fs, to, len));
    if size > len {
        cmds.push(storage(
            id,
            true,
            &["resize", &n, &to.to_string(), &size.to_string()],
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
        Some("add" | "eject") | None => None,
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
        let (_, start, _) = a.iter().find_map(|x| parse_device_arg(x))?;
        let at = d_label(&start.to_string());
        return match tool {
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
            super::FsTool::FsckHfs => {
                Some(format!("repaired the file system of the partition at {at}"))
            }
            _ => None,
        };
    }
    Some(match a.as_slice() {
        ["add", _, s, len, _] => format!("added a partition of {} at {}", size(len), d_label(s)),
        ["format", _, s, fs, "", _] => {
            format!("formatted {} as {fs}, no name", at(s))
        }
        ["format", _, s, fs, name, _] => format!("formatted {} as {fs}, named “{name}”", at(s)),
        ["delete", _, s] => format!("deleted {}", at(s)),
        ["label", _, s, ""] => format!("removed the name of {}", at(s)),
        ["label", _, s, name] => format!("renamed {} to “{name}”", at(s)),
        ["resize", _, s, len] => format!("resized {} to {}", at(s), size(len)),
        ["settype", ..] => return None,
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
