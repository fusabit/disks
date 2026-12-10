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
//! "release" locks the volume (`FSCTL_LOCK_VOLUME`, which fails while any
//! app has a file open on it: never forced) and dismounts it, inside
//! `disk-io`.

use super::{Program, ToolCommand};
use crate::model::Disk;
use crate::ops::{DiskPreview, NewFs, Operation, RegionContent, SimScheme};
use crate::FsKind;

/// GPT "basic data" (Windows' type for NTFS, FAT and exFAT).
pub const GPT_BASIC_DATA: &str = "{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}";

/// The verbs `disk-io` runs (one fixed script each), with how many
/// arguments each takes after the verb. The first two arguments are
/// always the disk number and the partition's start in bytes ("all" for
/// `release` of every volume on the disk).
pub const VERBS: [(&str, usize); 7] = [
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
            let fs_name = format_name(*fs)
                .ok_or_else(|| format!("{} can't be made on Windows.", fs.kind().label()))?;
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
            Ok(vec![
                storage(id, true, &["add", n, &s, &l, &ty]),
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
            let fs_name = format_name(*fs)
                .ok_or_else(|| format!("{} can't be made on Windows.", fs.kind().label()))?;
            let s = start_of(d, partition)?.to_string();
            let ty = type_arg(*fs, mbr(before)?)?;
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
            if p.fs != FsKind::Ntfs {
                return Err(format!(
                    "{} partitions can't be resized on Windows yet: only NTFS can.",
                    p.fs.label()
                ));
            }
            let from = start_of(d, partition)?;
            let block = super::block_of(d);
            let size = *size / block * block;
            let current = p.size / block * block;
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

        Operation::Repair { .. } => Err("Repairing is not available on Windows yet.".into()),
    }
}

/// The start of the existing partition a Windows command names (every
/// verb but `add`, and `release all`). A partition an earlier command of
/// the same step made or moved is not in the scan the step started from:
/// the helper scans again before such a command, so `disk-io` checks it
/// against the disk as it is then.
pub fn named_start(cmd: &ToolCommand) -> Option<u64> {
    if cmd.program != Program::WinStorage {
        return None;
    }
    match cmd.args.first().map(String::as_str) {
        Some("add") | None => None,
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
        _ => return None,
    })
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
