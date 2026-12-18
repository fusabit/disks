//! Our own partition-table writer: adds or changes one entry in a GPT or
//! MBR table where `diskutil` can't (see `fusabit_core::table`). The only code in
//! Fusabit Disks that writes to a raw device node.
//!
//! The caller (`tool::run`) has already checked the command against the
//! disk and the policy. The disk must be unmounted first (`diskutil
//! unmountDisk`), or macOS refuses to open it for writing (EBUSY).

use std::fs::File;
#[cfg(unix)]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::FileExt;

#[cfg(windows)]
use crate::win::FileExt;

use fusabit_core::commands::ToolCommand;
use fusabit_core::probe::PROBE_LEN;
use fusabit_core::table::{
    crc32, ebr_chain, gpt_add, gpt_check_layout, gpt_delete, gpt_edit, gpt_locate, gpt_move,
    mbr_add, mbr_delete, mbr_delete_logical, mbr_edit, mbr_edit_logical, mbr_extended, mbr_move,
    mbr_primary_at, new_table, EntryKind, NewScheme,
};
use fusabit_core::{Disk, PartitionScheme};

use crate::journal;
use crate::tool::{ToolError, ToolOutput};

/// A parsed table command.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TableOp<'a> {
    /// `new <disk> <GPT|MBR>`: a completely empty table (erases every
    /// partition entry; the data stays where it was).
    New,
    /// `add <disk> <GPT|MBR> <start> <size> <kind> <name>`
    Add {
        start: u64,
        size: u64,
        kind: EntryKind,
        name: &'a str,
    },
    /// `edit <disk> <GPT|MBR> <start> <new size|-> <kind|->`
    Edit {
        start: u64,
        size: Option<u64>,
        kind: Option<EntryKind>,
    },
    /// `delete <disk> <GPT|MBR> <start>`: removes exactly the entry that
    /// starts there (nothing next to it, unlike `diskutil eraseVolume
    /// free`, which also removes a helper partition such as Apple_Boot).
    Delete { start: u64 },
    /// `fat32 <disk> <GPT|MBR> <start> <length> <label>`: our own FAT32
    /// format (`fusabit_core::fat32`) of the partition that starts at
    /// `start`, writing only inside its first `length` bytes; for what
    /// Windows refuses (FAT32 over 32 GB).
    Fat32 {
        start: u64,
        len: u64,
        label: &'a str,
    },
    /// `move <disk> <GPT|MBR> <from> <to> <length> <fat|ntfs|exfat|->`:
    /// copy the blocks the file system uses within `length` bytes of the
    /// partition at `from` to `to` (verified), then
    /// move its entry there with that length. `resume` (same arguments)
    /// finishes a move a disconnection interrupted, from its progress
    /// record (`journal`).
    Move {
        from: u64,
        to: u64,
        len: u64,
        boot: Boot,
        resume: bool,
    },
}

/// Which boot sector stores the partition's start ("hidden sectors") and
/// is corrected after a move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Boot {
    Fat,
    Ntfs,
    /// exFAT's "PartitionOffset" (boot region checksum recomputed).
    Exfat,
    None,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TableCmd<'a> {
    pub scheme: &'a str,
    pub op: TableOp<'a>,
}

pub(crate) fn parse<'a>(cmd: &'a ToolCommand, disk: &Disk) -> Result<TableCmd<'a>, String> {
    let a: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
    if let ["new", target, scheme] = a[..] {
        if target != disk.id {
            return Err(format!("table command is for {target}, not {}", disk.id));
        }
        if !matches!(scheme, "GPT" | "MBR") {
            return Err(format!("unknown partition table type {scheme:?}"));
        }
        return Ok(TableCmd {
            scheme,
            op: TableOp::New,
        });
    }
    let (verb, target, scheme, rest) = match a[..] {
        [verb @ ("add" | "edit" | "delete" | "move" | "resume" | "fat32"), target, scheme, ref rest @ ..] => {
            (verb, target, scheme, rest)
        }
        _ => return Err(format!("unexpected table command: {}", cmd.display())),
    };
    if target != disk.id {
        return Err(format!("table command is for {target}, not {}", disk.id));
    }
    let expected = match disk.scheme {
        PartitionScheme::Gpt => "GPT",
        PartitionScheme::Mbr => "MBR",
        _ => return Err(format!("{} has no GPT or MBR partition table", disk.id)),
    };
    if scheme != expected {
        return Err(format!("{} has a {expected} table, not {scheme}", disk.id));
    }
    let num = |s: &str| s.parse::<u64>().map_err(|_| format!("bad number {s:?}"));
    let kind_of = |k: &str| EntryKind::from_arg(k).ok_or_else(|| format!("unknown kind {k:?}"));
    let block = block(disk);
    let check = |start: u64, size: u64| {
        if start == 0 || size == 0 || start % block != 0 || size % block != 0 {
            return Err("the partition is not aligned to the disk's blocks".to_string());
        }
        if !matches!(start.checked_add(size), Some(end) if end <= disk.size) {
            return Err("the partition does not fit on the disk".to_string());
        }
        Ok(())
    };
    let op = match (verb, rest) {
        ("add", [start, size, kind, name]) => {
            let (start, size) = (num(start)?, num(size)?);
            check(start, size)?;
            TableOp::Add {
                start,
                size,
                kind: kind_of(kind)?,
                name,
            }
        }
        ("fat32", [start, len, label]) => {
            let (start, len) = (num(start)?, num(len)?);
            check(start, len)?;
            // Exactly one existing partition, and only inside it.
            if !disk.partitions.iter().any(|p| {
                p.offset == Some(start)
                    && p.size >= len
                    && p.fs != fusabit_core::FsKind::Unallocated
            }) {
                return Err(format!(
                    "no partition of {} starts at byte {start} with {len} bytes",
                    disk.id
                ));
            }
            if fusabit_core::ops::NewFs::Fat32
                .normalise_name(label)
                .as_deref()
                != Ok(*label)
            {
                return Err(format!("{label:?} is not a FAT32 name"));
            }
            TableOp::Fat32 { start, len, label }
        }
        ("delete", [start]) => {
            let start = num(start)?;
            check(start, block)?;
            if !disk.partitions.iter().any(|p| p.offset == Some(start)) {
                return Err(format!(
                    "no partition of {} starts at byte {start}",
                    disk.id
                ));
            }
            TableOp::Delete { start }
        }
        ("edit", [start, size, kind]) => {
            let start = num(start)?;
            let size = match *size {
                "-" => None,
                s => Some(num(s)?),
            };
            check(start, size.unwrap_or(block))?;
            let kind = match *kind {
                "-" => None,
                k => Some(kind_of(k)?),
            };
            if size.is_none() && kind.is_none() {
                return Err("the table edit changes nothing".into());
            }
            TableOp::Edit { start, size, kind }
        }
        (verb @ ("move" | "resume"), [from, to, len, boot]) => {
            let (from, to, len) = (num(from)?, num(to)?, num(len)?);
            check(from, len)?;
            check(to, len)?;
            if from == to {
                return Err("the move changes nothing".into());
            }
            let boot = match *boot {
                "fat" => Boot::Fat,
                "ntfs" => Boot::Ntfs,
                "exfat" => Boot::Exfat,
                "-" => Boot::None,
                b => return Err(format!("unknown file system {b:?}")),
            };
            TableOp::Move {
                from,
                to,
                len,
                boot,
                resume: verb == "resume",
            }
        }
        _ => return Err(format!("unexpected table command: {}", cmd.display())),
    };
    Ok(TableCmd { scheme, op })
}

/// Whether a table entry may get `new` bytes: never fewer than the file
/// system at its start (`first`, its first bytes) covers.
pub(crate) fn shrink_allowed(first: &[u8], new: u64) -> Result<(), String> {
    match fusabit_core::probe::fs_size(first) {
        Some((kind, fs)) if fs > new => Err(format!(
            "the {} file system in this partition still covers {fs} bytes, more than the {new} bytes the partition would keep: the file system must be shrunk first. Nothing was changed.",
            kind.label()
        )),
        _ => Ok(()),
    }
}

pub(crate) fn block(disk: &Disk) -> u64 {
    disk.block_size.filter(|&b| b >= 512).unwrap_or(512)
}

fn io_error(e: std::io::Error, what: &str, cmd: &ToolCommand) -> ToolError {
    use std::io::ErrorKind;
    let output = format!("{what}: {e}");
    match e.kind() {
        ErrorKind::PermissionDenied => ToolError::NeedsAdmin {
            command: cmd.display(),
            output,
        },
        _ if e.raw_os_error() == Some(1) => ToolError::NeedsAdmin {
            command: cmd.display(),
            output,
        },
        _ if e.raw_os_error() == Some(16) => ToolError::Busy {
            command: cmd.display(),
            output,
        },
        _ => ToolError::Failed {
            command: cmd.display(),
            output,
        },
    }
}

fn random_guid() -> Result<[u8; 16], std::io::Error> {
    let mut g = [0u8; 16];
    #[cfg(unix)]
    File::open("/dev/urandom")?.read_exact(&mut g)?;
    #[cfg(windows)]
    crate::win::random(&mut g)?;
    // RFC 4122 version 4, stored in GPT's mixed-endian order.
    g[7] = (g[7] & 0x0F) | 0x40;
    g[8] = (g[8] & 0x3F) | 0x80;
    Ok(g)
}

/// Adds, changes or moves the entry described by `cmd` in the table on
/// `disk`. `progress(done, total)` follows a move (bytes copied and
/// verified).
pub fn write_table(
    cmd: &ToolCommand,
    disk: &Disk,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<ToolOutput, ToolError> {
    let parsed = parse(cmd, disk).map_err(ToolError::Refused)?;
    let b = block(disk);
    // Windows: the volumes whose sectors this writes are locked and
    // dismounted for as long as `_held` lives (a whole move); a new table
    // locks every volume of the disk. Other table changes are made by
    // Windows itself there (`commands::windows`).
    #[cfg(windows)]
    let _held = {
        let n = crate::win::disk_number(disk)
            .ok_or_else(|| ToolError::Refused(format!("{} is not a Windows disk", disk.id)))?;
        let start = match parsed.op {
            TableOp::New => None,
            // What Windows mounted there (the old file system) is held off
            // while the new one is written.
            TableOp::Fat32 { start, .. } => Some(start),
            // A resumed move: the entry still names `from`, whatever
            // Windows mounted there meanwhile is held off too.
            TableOp::Move { from, .. } => Some(from),
            // An ext2/3/4 resize (Windows gives a Linux partition no
            // volume, so usually nothing is held).
            TableOp::Edit { start, .. } => Some(start),
            // A new entry, GPT or MBR (never New-Partition: it knows only
            // six MBR types, makes a fourth MBR partition extended and
            // refuses sizes it can't align to 1 MiB): in free space, so
            // nothing is there to hold.
            TableOp::Add { start, .. } => Some(start),
            _ => {
                return Err(ToolError::Refused(format!(
                    "not a table change made this way on Windows: {}",
                    cmd.display()
                )))
            }
        };
        crate::winbusy::lock_volumes_waiting(n, start).map_err(|e| match e {
            crate::win::LockError::InUse(v) => ToolError::Busy {
                command: cmd.display(),
                output: crate::winbusy::in_use_message(&v),
            },
            crate::win::LockError::Other(why) => ToolError::Failed {
                command: cmd.display(),
                output: why,
            },
        })?
    };
    #[cfg(unix)]
    let node = format!("/dev/r{}", disk.id);
    #[cfg(unix)]
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&node)
        .map_err(|e| io_error(e, &format!("open {node}"), cmd))?;
    #[cfg(windows)]
    let f = crate::win::open_disk(disk)
        .map_err(|e| io_error(e, &format!("open {}", disk.device_node), cmd))?;
    // The device just opened must be the disk the scan saw: the name could
    // have passed to another disk since (disconnected and replaced).
    same_device(device_geometry(&f), disk).map_err(ToolError::Refused)?;
    let failed = |why: String| ToolError::Failed {
        command: cmd.display(),
        output: why,
    };
    // Byte offset of a block, never wrapping around, never past the disk.
    let at = |lba: u64, len: u64| -> Result<u64, ToolError> {
        lba.checked_mul(b)
            .filter(|&o| o.checked_add(len).is_some_and(|e| e <= disk.size))
            .ok_or_else(|| failed(format!("block {lba} is outside the disk")))
    };
    let read = |lba: u64, len: u64| -> Result<Vec<u8>, ToolError> {
        let mut buf = vec![0u8; len as usize];
        f.read_exact_at(&mut buf, at(lba, len)?)
            .map_err(|e| io_error(e, "read", cmd))?;
        Ok(buf)
    };
    let write = |lba: u64, data: &[u8]| -> Result<(), ToolError> {
        f.write_all_at(data, at(lba, data.len() as u64)?)
            .map_err(|e| io_error(e, "write", cmd))
    };

    // A partition is never made smaller than the file system in it: the
    // file system is always shrunk first (fatresize, resize2fs,
    // ntfsresize). Anything else would cut off its end.
    if let TableOp::Edit {
        start,
        size: Some(new),
        ..
    } = parsed.op
    {
        let len = (PROBE_LEN as u64).div_ceil(b) * b;
        let first = read(start / b, len)?;
        shrink_allowed(&first, new).map_err(ToolError::Refused)?;
    }
    let done = match (parsed.scheme, &parsed.op) {
        (scheme, TableOp::New) => {
            let mut id = [0u8; 16];
            id.copy_from_slice(&random_guid().map_err(|e| io_error(e, "random GUID", cmd))?);
            let which = if scheme == "MBR" {
                NewScheme::Mbr
            } else {
                NewScheme::Gpt
            };
            for (lba, data) in new_table(which, disk.size / b, b, id).map_err(failed)? {
                write(lba, &data)?;
            }
            describe(&parsed, disk)
        }
        (
            scheme,
            &TableOp::Move {
                from,
                to,
                len,
                boot,
                resume,
            },
        ) => {
            // The progress record, on the Mac's disk: a move can be
            // finished after the disk was disconnected.
            let dir = journal::dir().ok_or_else(|| {
                ToolError::Refused("no place to keep the move's progress record".into())
            })?;
            let name = journal::name(disk.size, from, to, len);
            let header = journal::Header {
                from,
                to,
                len,
                chunk: CHUNK,
                table_id: table_id(&read(0, b)?, &read(1, b)?, scheme),
            };
            // The new table first, in memory: nothing is copied unless it
            // can be written afterwards.
            let table = if scheme == "MBR" {
                let sector0 = read(0, b)?;
                if !mbr_primary_at(&sector0[..512], from / b) {
                    return Err(ToolError::Refused(
                        "only primary MBR partitions can be moved".into(),
                    ));
                }
                match mbr_move(&sector0[..512], disk.size / b, from / b, to / b, len / b) {
                    Ok(new) => {
                        let mut out = sector0;
                        out[..512].copy_from_slice(&new);
                        NewTable::Mbr(out)
                    }
                    Err(_) if resume && moved_already(disk, to, len) => NewTable::Done,
                    Err(e) => return Err(failed(e)),
                }
            } else {
                let (primary, entries, backup) = read_gpt(&read, disk.size / b, b)?;
                match gpt_move(
                    &primary,
                    &entries,
                    &backup,
                    from / b,
                    to / b,
                    to / b + len / b - 1,
                ) {
                    Ok(up) => NewTable::Gpt(up),
                    Err(_) if resume && moved_already(disk, to, len) => NewTable::Done,
                    Err(e) => return Err(failed(e)),
                }
            };
            // Which chunks hold data the file system uses, read from its
            // own allocation data now (a resumed move has its map in the
            // record: the allocation data may already be overwritten).
            let (used, sparse) = if resume {
                (None, None)
            } else {
                let mut rd = area_reader(&f, from, len, b);
                match fusabit_core::alloc::used_ranges(len, &mut rd) {
                    Ok((kind, ranges)) => {
                        let used = fusabit_core::alloc::used_chunks(&ranges, len, CHUNK);
                        let n = used.iter().filter(|&&u| u).count() as u64;
                        let bytes = (n * CHUNK).min(len);
                        (
                            Some(used),
                            Some(format!(
                                "only the {} that {} uses, of {}",
                                fusabit_core::units::format_bytes(bytes),
                                kind.label(),
                                fusabit_core::units::format_bytes(len)
                            )),
                        )
                    }
                    Err(e) => (None, Some(format!("every block: {e}"))),
                }
            };
            let all = vec![true; header.chunks() as usize];
            let mut record = if resume {
                journal::Journal::open(&dir, &name, header).map_err(|e| {
                    ToolError::Refused(format!(
                        "{e}. The interrupted move can't be finished without its progress record."
                    ))
                })?
            } else {
                journal::Journal::create(&dir, &name, header, used.as_deref().unwrap_or(&all))
                    .map_err(|e| {
                        ToolError::Refused(if journal::exists(&dir, &name) {
                            "this partition has an interrupted move; resume it first".into()
                        } else {
                            e
                        })
                    })?
            };
            let mut wrote = resume;
            let copied = copy_verified(
                &f,
                from,
                to,
                len,
                None,
                Some(&mut record),
                &mut wrote,
                progress,
            );
            drop(record);
            if let Err(e) = copied {
                if !wrote {
                    // Nothing reached the disk: no record needed.
                    journal::remove(&dir, &name);
                }
                return Err(match e {
                    ToolError::Failed { command, output } => ToolError::Failed {
                        command,
                        output: format!(
                            "{output}\nThe partition table was not changed: it still points to the old start (byte {from}).{}",
                            if wrote && cfg!(windows) {
                                " Data in the area the old and new places share may already be overwritten. The move's progress is recorded on this computer: when the disk is connected again, Resume interrupted move finishes it."
                            } else if wrote {
                                " Data in the area the old and new places share may already be overwritten. The move's progress is recorded on this Mac: when the disk is connected again, Resume interrupted move finishes it."
                            } else {
                                " Nothing was written to the disk."
                            }
                        ),
                    },
                    other => other,
                });
            }
            match table {
                NewTable::Mbr(sector0) => write(0, &sector0)?,
                NewTable::Gpt(up) => {
                    write(up.backup_entries_lba, &up.entries)?;
                    write(up.backup_lba, &up.backup_header)?;
                    write(up.entries_lba, &up.entries)?;
                    write(1, &up.primary_header)?;
                }
                NewTable::Done => {}
            }
            let fixed = fix_hidden_sectors(&f, b, from, to, len, boot)?;
            journal::remove(&dir, &name);
            format!(
                "{} {len} bytes from byte {from} to byte {to} on {} (copied{}, read back and verified) and moved its {scheme} table entry{fixed}",
                if resume { "Finished moving" } else { "Moved" },
                disk.id,
                sparse.map_or(String::new(), |s| format!(" {s}"))
            )
        }
        (_, &TableOp::Fat32 { start, len, label }) => {
            let made = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let serial = u32::from_le_bytes(
                random_guid().map_err(|e| io_error(e, "random serial", cmd))?[..4]
                    .try_into()
                    .unwrap(),
            );
            let volume = fusabit_core::fat32::Volume {
                label,
                serial,
                hidden_sectors: start / b,
                made,
            };
            let (layout, writes) =
                fusabit_core::fat32::format(len, b, &volume).map_err(ToolError::Refused)?;
            let zeros = vec![0u8; 1 << 20];
            for w in &writes {
                // Never outside the partition (core promises it; checked).
                let end = w.offset.checked_add(w.data.len()).filter(|&e| e <= len);
                if end.is_none() || w.offset % b != 0 || w.data.len() % b != 0 {
                    return Err(failed(format!(
                        "a FAT32 write at byte {} is outside the partition",
                        w.offset
                    )));
                }
                match &w.data {
                    fusabit_core::fat32::Data::Bytes(data) => write((start + w.offset) / b, data)?,
                    fusabit_core::fat32::Data::Zeros(n) => {
                        let mut done = 0;
                        while done < *n {
                            let take = (*n - done).min(zeros.len() as u64);
                            write((start + w.offset + done) / b, &zeros[..take as usize])?;
                            done += take;
                        }
                    }
                }
            }
            format!(
                "Formatted the partition at byte {start} of {} as FAT32 ({} clusters of {} bytes)",
                disk.id,
                layout.clusters,
                layout.cluster_size()
            )
        }
        ("MBR", &TableOp::Delete { start }) if !mbr_primary_at(&read(0, b)?[..512], start / b) => {
            // A logical partition: unlinked from the chain of EBRs.
            let sector0 = read(0, b)?;
            let (_, ext_start, ext_sectors) = mbr_extended(&sector0[..512])
                .ok_or_else(|| failed("no partition starts at that position".into()))?;
            let mut read512 = |lba: u64| {
                read(lba, b)
                    .map(|mut v| {
                        v.truncate(512);
                        v
                    })
                    .map_err(|e| e.to_string())
            };
            let chain = ebr_chain(ext_start, ext_sectors, &mut read512).map_err(failed)?;
            let (lba, data) = mbr_delete_logical(&chain, start / b).map_err(failed)?;
            let mut block = read(lba, b)?;
            block[..512].copy_from_slice(&data);
            write(lba, &block)?;
            describe(&parsed, disk)
        }
        ("MBR", TableOp::Edit { start, size, kind })
            if !mbr_primary_at(&read(0, b)?[..512], start / b)
                && mbr_extended(&read(0, b)?[..512]).is_some() =>
        {
            // A logical partition: its record in the chain of extended
            // boot records (and the extended entry when it grows past it).
            let sector0 = read(0, b)?;
            let (_, ext_start, ext_sectors) = mbr_extended(&sector0[..512]).unwrap();
            let mut read512 = |lba: u64| {
                read(lba, b)
                    .map(|mut v| {
                        v.truncate(512);
                        v
                    })
                    .map_err(|e| e.to_string())
            };
            let chain = ebr_chain(ext_start, ext_sectors, &mut read512).map_err(failed)?;
            let writes = mbr_edit_logical(
                &sector0[..512],
                &chain,
                disk.size / b,
                start / b,
                size.map(|s| s / b),
                *kind,
            )
            .map_err(failed)?;
            for (lba, data) in writes {
                let mut block = read(lba, b)?;
                block[..512].copy_from_slice(&data);
                write(lba, &block)?;
            }
            describe(&parsed, disk)
        }
        ("MBR", op) => {
            let mut sector0 = read(0, b)?;
            let new = match *op {
                TableOp::Add {
                    start, size, kind, ..
                } => mbr_add(&sector0[..512], disk.size / b, start / b, size / b, kind),
                TableOp::Edit { start, size, kind } => mbr_edit(
                    &sector0[..512],
                    disk.size / b,
                    start / b,
                    size.map(|s| s / b),
                    kind,
                ),
                TableOp::Delete { start } => mbr_delete(&sector0[..512], start / b),
                TableOp::Move { .. } | TableOp::New | TableOp::Fat32 { .. } => {
                    unreachable!("handled above")
                }
            }
            .map_err(failed)?;
            sector0[..512].copy_from_slice(&new);
            write(0, &sector0)?;
            describe(&parsed, disk)
        }
        (_, op) => {
            let (primary, entries, backup) = read_gpt(&read, disk.size / b, b)?;
            let up = match *op {
                TableOp::Add {
                    start,
                    size,
                    kind,
                    name,
                } => {
                    let unique = random_guid().map_err(|e| io_error(e, "random GUID", cmd))?;
                    let first = start / b;
                    gpt_add(
                        &primary,
                        &entries,
                        &backup,
                        first,
                        first + size / b - 1,
                        kind,
                        unique,
                        name,
                    )
                }
                TableOp::Edit { start, size, kind } => {
                    let first = start / b;
                    gpt_edit(
                        &primary,
                        &entries,
                        &backup,
                        first,
                        size.map(|s| first + s / b - 1),
                        kind,
                    )
                }
                TableOp::Delete { start } => gpt_delete(&primary, &entries, &backup, start / b),
                TableOp::Move { .. } | TableOp::New | TableOp::Fat32 { .. } => {
                    unreachable!("handled above")
                }
            }
            .map_err(failed)?;
            // Backup copy first, so the primary stays valid until the last
            // write.
            write(up.backup_entries_lba, &up.entries)?;
            write(up.backup_lba, &up.backup_header)?;
            write(up.entries_lba, &up.entries)?;
            write(1, &up.primary_header)?;
            describe(&parsed, disk)
        }
    };
    // Writes to a raw device node are not cached by macOS, but the disk
    // may keep them in its own cache: ask it to write them to the medium
    // before the step is reported done (power loss, unplugging). macOS
    // answers fsync on a raw device with ENOTTY; anything else is a real
    // error.
    flush_device(&f);
    if let Err(e) = f.sync_all() {
        if e.raw_os_error() != Some(25) {
            return Err(io_error(e, "sync", cmd));
        }
    }
    // Windows reads the table again (and drops the volumes it no longer
    // lists) before the locks are let go; the step's verification rescans.
    #[cfg(windows)]
    let _ = crate::win::update_properties(&f);
    Ok(ToolOutput {
        success: true,
        code: Some(0),
        stdout: done,
        stderr: String::new(),
    })
}

/// Primary header, entry array, backup header.
type GptBlocks = (Vec<u8>, Vec<u8>, Vec<u8>);

/// Reads the primary GPT header, its entry array and the backup header,
/// after checking that every place they name is a sane place on a disk of
/// `blocks` blocks (`gpt_check_layout`), so the writes that follow never
/// land on partition data.
fn read_gpt(
    read: &dyn Fn(u64, u64) -> Result<Vec<u8>, ToolError>,
    blocks: u64,
    b: u64,
) -> Result<GptBlocks, ToolError> {
    let refuse = |e: String| ToolError::Refused(e);
    let primary = read(1, b)?;
    let backup_lba = gpt_locate(&primary, b).map_err(refuse)?.backup_lba;
    if backup_lba >= blocks {
        return Err(refuse(
            "the backup GPT header is beyond the end of the disk; repair the disk first".into(),
        ));
    }
    let backup = read(backup_lba, b)?;
    let loc = gpt_check_layout(&primary, &backup, blocks, b).map_err(refuse)?;
    let entries = read(loc.entries_lba, loc.entries_len)?;
    Ok((primary, entries, backup))
}

/// The opened device's block count and block size (DKIOCGETBLOCKCOUNT,
/// DKIOCGETBLOCKSIZE); `None` where the OS can't say (not a disk).
fn device_geometry(f: &File) -> Option<(u64, u32)> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        extern "C" {
            fn ioctl(fd: i32, request: u64, ...) -> i32;
        }
        const DKIOCGETBLOCKSIZE: u64 = 0x4004_6418;
        const DKIOCGETBLOCKCOUNT: u64 = 0x4008_6419;
        let (mut size, mut count) = (0u32, 0u64);
        // SAFETY: both ioctls write one integer of the type given.
        let ok = unsafe {
            ioctl(f.as_raw_fd(), DKIOCGETBLOCKSIZE, &mut size as *mut u32) == 0
                && ioctl(f.as_raw_fd(), DKIOCGETBLOCKCOUNT, &mut count as *mut u64) == 0
        };
        ok.then_some((count, size))
    }
    #[cfg(windows)]
    {
        crate::win::geometry(f)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = f;
        None
    }
}

/// The device opened has the size and block size the scan reported for
/// `disk`; otherwise it is not the disk the step was planned for.
pub(crate) fn same_device(geometry: Option<(u64, u32)>, disk: &Disk) -> Result<(), String> {
    let Some((count, size)) = geometry else {
        return Err(format!(
            "could not read the size of {}; nothing was written",
            disk.id
        ));
    };
    let bytes = count.checked_mul(size as u64);
    let block_ok = !matches!(disk.block_size, Some(b) if b != size as u64);
    if bytes != Some(disk.size) || !block_ok {
        return Err(format!(
            "{} is no longer the disk that was checked (its size changed: was it disconnected and another disk connected?); nothing was written",
            disk.id
        ));
    }
    Ok(())
}

enum NewTable {
    Mbr(Vec<u8>),
    Gpt(fusabit_core::table::GptUpdate),
    /// Resuming: the entry was already moved before the interruption.
    Done,
}

/// The partition is listed at `to` with `len` bytes already.
fn moved_already(disk: &Disk, to: u64, len: u64) -> bool {
    disk.partitions
        .iter()
        .any(|p| p.offset == Some(to) && p.size >= len)
}

/// The partition table's identity: the GPT disk GUID (header at LBA 1,
/// bytes 56..72), or the MBR disk signature (bytes 440..444).
fn table_id(sector0: &[u8], sector1: &[u8], scheme: &str) -> [u8; 16] {
    let mut id = [0u8; 16];
    if scheme == "GPT" && sector1.len() >= 72 {
        id.copy_from_slice(&sector1[56..72]);
    } else if sector0.len() >= 444 {
        id[..4].copy_from_slice(&sector0[440..444]);
    }
    id
}

/// Asks the disk to write its cache to the medium (DKIOCSYNCHRONIZECACHE),
/// so a chunk the record calls done is really on the disk. Disks that
/// don't support it are not asked again; a disk that went away fails the
/// read-back right after.
///
/// Windows: the disk is opened write-through, which reaches the device but
/// not past its own write cache (a USB stick set to "Better performance",
/// or any disk with write caching on). FlushFileBuffers on the disk's
/// handle sends it SYNCHRONIZE CACHE, so the read-back that follows
/// compares what is on the medium.
#[cfg(windows)]
fn flush_device(f: &File) {
    if let Err(e) = f.sync_all() {
        eprintln!("fusabit-helper: the disk did not confirm its cache was written: {e}");
    }
}

#[cfg(unix)]
fn flush_device(f: &File) {
    use std::os::fd::AsRawFd;
    extern "C" {
        fn ioctl(fd: i32, request: u64, ...) -> i32;
    }
    #[cfg(target_os = "macos")]
    const DKIOCSYNCHRONIZECACHE: u64 = 0x2000_6416;
    #[cfg(target_os = "macos")]
    // SAFETY: an ioctl without arguments on a file descriptor we own.
    unsafe {
        ioctl(f.as_raw_fd(), DKIOCSYNCHRONIZECACHE);
    }
    #[cfg(not(target_os = "macos"))]
    let _ = f.as_raw_fd();
}

/// Development builds only: slows the copy down (milliseconds per chunk)
/// so a test can disconnect the test disk image in the middle of a move.
fn test_delay() {
    if cfg!(debug_assertions) {
        if let Some(ms) = std::env::var("FUSABIT_TEST_MOVE_DELAY_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
        {
            std::thread::sleep(std::time::Duration::from_millis(ms.min(2000)));
        }
    }
}

/// Bytes copied at a time.
const CHUNK: u64 = 4 * 1024 * 1024;

/// Copies `len` bytes from `from` to `to` on the raw disk `f`, chunk by
/// chunk in the direction that never overwrites data not yet copied
/// (front first when moving left, back first when moving right). Only the
/// chunks marked in `used` are copied (the rest holds nothing the file
/// system uses); `None` copies all. Every chunk is read back and
/// compared; at the end the whole copy is read again and compared with
/// checksums of what was read.
///
/// With a progress record (`journal`), each chunk is kept there before it
/// is written and logged once it is verified, and a record of an
/// interrupted move continues where it stopped (with the record's own
/// map of chunks). `wrote` is set once anything was written to the disk.
#[allow(clippy::too_many_arguments)]
pub(crate) fn copy_verified(
    f: &File,
    from: u64,
    to: u64,
    len: u64,
    used: Option<&[bool]>,
    mut record: Option<&mut journal::Journal>,
    wrote: &mut bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), ToolError> {
    let fail = |output: String| ToolError::Failed {
        command: "move".into(),
        output,
    };
    let keep = |e: String| fail(format!("{e}; nothing more was written"));
    let header = journal::Header {
        from,
        to,
        len,
        chunk: CHUNK,
        table_id: [0; 16],
    };
    let chunks = header.chunks();
    let plan = match (record.as_deref(), used) {
        (Some(j), _) => j.plan.clone(),
        (None, Some(u)) => header.plan(u),
        (None, None) => header.plan(&[]),
    };
    let size_of = |i: u64| CHUNK.min(len - i * CHUNK) as usize;
    let total = 2 * plan.iter().map(|&i| size_of(i) as u64).sum::<u64>();
    let mut sums: Vec<Option<u32>> = vec![None; chunks as usize];
    let mut first = 0;
    let mut done = 0u64;
    let mut back = vec![0u8; CHUNK.min(len) as usize];
    // Writes chunk `i` (its data in `data`) and reads it back.
    let put = |i: u64, data: &[u8], back: &mut [u8], wrote: &mut bool| {
        let at = to + i * CHUNK;
        test_delay();
        *wrote = true;
        f.write_all_at(data, at)
            .map_err(|e| fail(format!("writing byte {at} failed: {e}")))?;
        flush_device(f);
        f.read_exact_at(&mut back[..data.len()], at)
            .map_err(|e| fail(format!("reading back byte {at} failed: {e}")))?;
        if back[..data.len()] != *data {
            return Err(fail(format!(
                "the copy at byte {at} does not match what was read"
            )));
        }
        Ok(())
    };
    if let Some(j) = record.as_deref_mut() {
        sums.clone_from(&j.sums);
        first = j.done;
        done = plan[..j.done as usize]
            .iter()
            .map(|&i| size_of(i) as u64)
            .sum();
        if j.done > 0 {
            check_untouched(f, &header, j, &mut back)?;
        }
        if let Some((i, data)) = j.staged.take() {
            // Staged but not logged: its source may be overwritten, so it
            // is written again from the record.
            put(i, &data, &mut back, wrote)?;
            let sum = crc32(&data);
            j.commit(i, sum).map_err(keep)?;
            sums[i as usize] = Some(sum);
            first += 1;
            done += data.len() as u64;
        }
        progress(done, total);
    }
    let mut buf = vec![0u8; CHUNK.min(len) as usize];
    for &i in &plan[first as usize..] {
        let n = size_of(i);
        let at = from + i * CHUNK;
        f.read_exact_at(&mut buf[..n], at)
            .map_err(|e| fail(format!("reading byte {at} failed: {e}")))?;
        let sum = crc32(&buf[..n]);
        if let Some(j) = record.as_deref_mut() {
            j.stage(i, &buf[..n]).map_err(keep)?;
        }
        put(i, &buf[..n], &mut back, wrote)?;
        if let Some(j) = record.as_deref_mut() {
            j.commit(i, sum).map_err(keep)?;
        }
        sums[i as usize] = Some(sum);
        done += n as u64;
        progress(done, total);
    }
    for &i in &plan {
        let at = to + i * CHUNK;
        let n = size_of(i);
        f.read_exact_at(&mut back[..n], at)
            .map_err(|e| fail(format!("verifying byte {at} failed: {e}")))?;
        if Some(crc32(&back[..n])) != sums[i as usize] {
            return Err(fail(format!(
                "verification failed: the copy at byte {at} differs from the original"
            )));
        }
        done += n as u64;
        progress(done, total);
    }
    Ok(())
}

/// Before an interrupted move goes on: the chunks it already copied must
/// be exactly as they were (their copies, and their sources where no copy
/// was written over them). A disk mounted or changed elsewhere in the
/// meantime would otherwise end up with a mix of old and new data.
fn check_untouched(
    f: &File,
    header: &journal::Header,
    j: &journal::Journal,
    buf: &mut [u8],
) -> Result<(), ToolError> {
    let (from, to, len) = (header.from, header.to, header.len);
    let size_of = |i: u64| CHUNK.min(len - i * CHUNK) as usize;
    // Where copies were (or may have been) written: the chunks done, and
    // the one after them.
    let written = j.plan[..(j.done as usize + 1).min(j.plan.len())]
        .iter()
        .map(|&i| (to + i * CHUNK, to + i * CHUNK + size_of(i) as u64));
    let (lo, hi) = written.fold((u64::MAX, 0), |(lo, hi), (a, b)| (lo.min(a), hi.max(b)));
    let changed = |at: u64| {
        ToolError::Failed {
        command: "resume".into(),
        output: format!(
            "the data at byte {at} changed after the move was interrupted (was the partition opened or the disk used elsewhere?). Nothing more was written; the move can't be finished safely."
        ),
    }
    };
    for (i, sum) in j.sums.iter().enumerate() {
        let Some(sum) = *sum else { continue };
        let i = i as u64;
        let n = size_of(i);
        let copy = to + i * CHUNK;
        f.read_exact_at(&mut buf[..n], copy)
            .map_err(|e| ToolError::Failed {
                command: "resume".into(),
                output: format!("reading byte {copy} failed: {e}"),
            })?;
        if crc32(&buf[..n]) != sum {
            return Err(changed(copy));
        }
        let source = from + i * CHUNK;
        if source + n as u64 <= lo || source >= hi {
            f.read_exact_at(&mut buf[..n], source)
                .map_err(|e| ToolError::Failed {
                    command: "resume".into(),
                    output: format!("reading byte {source} failed: {e}"),
                })?;
            if crc32(&buf[..n]) != sum {
                return Err(changed(source));
            }
        }
    }
    Ok(())
}

/// FAT and NTFS boot sectors store where their partition starts ("hidden
/// sectors", offset 28). After a move it is set to the new start, in the
/// boot sector and its backup (FAT32: the sector named at offset 50; NTFS:
/// the sector after the volume), but only where it held the old start.
fn fix_hidden_sectors(
    f: &File,
    block: u64,
    from: u64,
    to: u64,
    len: u64,
    boot: Boot,
) -> Result<String, ToolError> {
    if boot == Boot::None {
        return Ok(String::new());
    }
    if boot == Boot::Exfat {
        return fix_exfat_offset(f, block, from, to, len);
    }
    let fail = |e: std::io::Error| ToolError::Failed {
        command: "move".into(),
        output: format!("correcting the boot sector failed: {e}"),
    };
    let read_block = |at: u64| -> Result<Vec<u8>, ToolError> {
        let mut v = vec![0u8; block as usize];
        f.read_exact_at(&mut v, at).map_err(fail)?;
        Ok(v)
    };
    let first = read_block(to)?;
    let bps = u16::from_le_bytes([first[11], first[12]]) as u64;
    let signed = first[510] == 0x55 && first[511] == 0xAA;
    if !signed || !matches!(bps, 512 | 1024 | 2048 | 4096) || from % bps != 0 {
        return Ok(String::new());
    }
    let mut places = vec![0u64];
    match boot {
        Boot::Fat => {
            let fat16_size = u16::from_le_bytes([first[22], first[23]]);
            let backup = u16::from_le_bytes([first[50], first[51]]) as u64;
            if fat16_size == 0 && (1..16).contains(&backup) {
                places.push(backup * bps);
            }
        }
        Boot::Ntfs => {
            if &first[3..11] != b"NTFS    " {
                return Ok(String::new());
            }
            // From the volume itself: never trusted to stay in range.
            let sectors = u64::from_le_bytes(first[40..48].try_into().unwrap());
            if let Some(at) = sectors.checked_mul(bps) {
                places.push(at);
            }
        }
        Boot::None | Boot::Exfat => {}
    }
    let (old, new) = ((from / bps) as u32, (to / bps) as u32);
    let mut fixed = 0;
    for at in places {
        if !matches!(at.checked_add(512), Some(end) if end <= len) {
            continue;
        }
        let abs = to + at;
        let base = abs / block * block;
        let mut v = read_block(base)?;
        let o = (abs - base) as usize;
        if o + 512 > v.len() || v[o + 510] != 0x55 || v[o + 511] != 0xAA {
            continue;
        }
        if u32::from_le_bytes(v[o + 28..o + 32].try_into().unwrap()) != old {
            continue;
        }
        v[o + 28..o + 32].copy_from_slice(&new.to_le_bytes());
        f.write_all_at(&v, base).map_err(fail)?;
        fixed += 1;
    }
    Ok(match fixed {
        0 => String::new(),
        n => format!("; set the partition start in {n} boot sector(s)"),
    })
}

/// exFAT's boot region (sectors 0-11, and its backup at 12-23) stores the
/// partition's start in sectors ("PartitionOffset", offset 64). After a
/// move it is set to the new start where it held the old one, and the
/// region's checksum (sector 11) is computed again.
fn fix_exfat_offset(
    f: &File,
    block: u64,
    from: u64,
    to: u64,
    len: u64,
) -> Result<String, ToolError> {
    let fail = |e: std::io::Error| ToolError::Failed {
        command: "move".into(),
        output: format!("correcting the boot sector failed: {e}"),
    };
    let mut first = vec![0u8; block.max(512) as usize];
    f.read_exact_at(&mut first, to).map_err(fail)?;
    let shift = first[108] as u32;
    if &first[3..11] != b"EXFAT   " || !(9..=12).contains(&shift) {
        return Ok(String::new());
    }
    let bps = 1u64 << shift;
    if from % bps != 0 || to % bps != 0 || 24 * bps > len || bps % 512 != 0 {
        return Ok(String::new());
    }
    let (old, new) = (from / bps, to / bps);
    let mut fixed = 0;
    for region in [0u64, 12] {
        let at = to + region * bps;
        let mut r = vec![0u8; 12 * bps as usize];
        // Whole blocks: the raw device reads nothing smaller.
        let base = at / block * block;
        let mut buf = vec![0u8; (at - base + 12 * bps).div_ceil(block) as usize * block as usize];
        f.read_exact_at(&mut buf, base).map_err(fail)?;
        let o = (at - base) as usize;
        r.copy_from_slice(&buf[o..o + 12 * bps as usize]);
        if &r[3..11] != b"EXFAT   " || u64::from_le_bytes(r[64..72].try_into().unwrap()) != old {
            continue;
        }
        r[64..72].copy_from_slice(&new.to_le_bytes());
        let sum = exfat_boot_checksum(&r[..11 * bps as usize]);
        for c in r[11 * bps as usize..].chunks_exact_mut(4) {
            c.copy_from_slice(&sum.to_le_bytes());
        }
        buf[o..o + 12 * bps as usize].copy_from_slice(&r);
        f.write_all_at(&buf, base).map_err(fail)?;
        fixed += 1;
    }
    Ok(match fixed {
        0 => String::new(),
        n => format!("; set the partition start in {n} exFAT boot region(s)"),
    })
}

/// The exFAT boot checksum of sectors 0-10 (VolumeFlags and PercentInUse
/// left out).
fn exfat_boot_checksum(b: &[u8]) -> u32 {
    let mut sum: u32 = 0;
    for (i, &x) in b.iter().enumerate() {
        if matches!(i, 106 | 107 | 112) {
            continue;
        }
        sum = (if sum & 1 == 1 { 0x8000_0000u32 } else { 0 })
            .wrapping_add(sum >> 1)
            .wrapping_add(x as u32);
    }
    sum
}

fn describe(t: &TableCmd, disk: &Disk) -> String {
    match t.op {
        TableOp::Move { .. } | TableOp::Fat32 { .. } => String::new(),
        TableOp::New => format!(
            "Wrote a new, empty {} partition table on {}",
            t.scheme, disk.id
        ),
        TableOp::Add {
            start, size, kind, ..
        } => format!(
            "Added a {} entry at byte {start} ({size} bytes) to the {} table of {}",
            kind.arg(),
            t.scheme,
            disk.id
        ),
        TableOp::Delete { start } => format!(
            "Removed the entry at byte {start} from the {} table of {}",
            t.scheme, disk.id
        ),
        TableOp::Edit { start, size, kind } => format!(
            "Changed the entry at byte {start} in the {} table of {}:{}{}",
            t.scheme,
            disk.id,
            size.map_or(String::new(), |s| format!(" size {s} bytes")),
            kind.map_or(String::new(), |k| format!(" type {}", k.arg())),
        ),
    }
}

/// Reads the first [`PROBE_LEN`] bytes of a partition, read-only, to
/// recognise ext and NTFS file systems. Never writes.
#[cfg(unix)]
pub fn read_partition_start(disk: &Disk, partition: &str) -> std::io::Result<Vec<u8>> {
    let ok = partition
        .strip_prefix(disk.id.as_str())
        .and_then(|r| r.strip_prefix('s'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        && disk.partitions.iter().any(|p| p.id == partition);
    if !ok {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{partition} is not a partition of {}", disk.id),
        ));
    }
    let f = File::open(format!("/dev/r{partition}"))?;
    let mut buf = vec![0u8; PROBE_LEN];
    f.read_exact_at(&mut buf, 0)?;
    Ok(buf)
}

/// The most `area_reader` reads at once (an NTFS $Bitmap of a 16 TiB
/// volume with 4 KiB clusters is 512 MiB).
const MAX_AREA_READ: u64 = 512 << 20;

/// Reads any bytes of the area `[base, base + limit)` of the raw device
/// `f` (which only reads whole blocks), for `fusabit_core::alloc`; offsets
/// are from `base`. Small reads go through a 1 MiB window, so scattered
/// structures (ext group bitmaps, directory clusters) cost few reads.
/// Read-only.
pub(crate) fn area_reader(
    f: &File,
    base: u64,
    limit: u64,
    block: u64,
) -> impl FnMut(u64, usize) -> Result<Vec<u8>, String> + '_ {
    const WINDOW: u64 = 1 << 20;
    let mut cache: (u64, Vec<u8>) = (0, Vec::new());
    move |at, n| {
        // Sizes come from the file system's own (untrusted) structures:
        // refuse absurd ones rather than run out of memory.
        if n as u64 > MAX_AREA_READ {
            return Err(format!(
                "{n} bytes at byte {at} is more than is ever read at once"
            ));
        }
        let end = at
            .checked_add(n as u64)
            .filter(|&e| e <= limit)
            .ok_or_else(|| format!("byte {at} is beyond the partition"))?;
        let have = cache.0 + cache.1.len() as u64;
        if at >= cache.0 && end <= have {
            return Ok(cache.1[(at - cache.0) as usize..(end - cache.0) as usize].to_vec());
        }
        let small = (n as u64) <= WINDOW / 2;
        let lo = if small {
            at / WINDOW * WINDOW
        } else {
            at / block * block
        };
        let hi = if small { lo + WINDOW } else { end };
        let hi = hi.max(end).div_ceil(block) * block;
        let hi = hi.min(limit.div_ceil(block) * block);
        let mut buf = vec![0u8; (hi - lo) as usize];
        f.read_exact_at(&mut buf, base + lo)
            .map_err(|e| format!("reading byte {} failed: {e}", base + lo))?;
        let out = buf[(at - lo) as usize..(end - lo) as usize].to_vec();
        if small {
            cache = (lo, buf);
        }
        Ok(out)
    }
}

/// Whether a partition's file system holds files of its own
/// (`fusabit_core::alloc::has_files`). `None`: unknown or unreadable.
/// Read-only.
pub fn has_files(disk: &Disk, partition: &str, size: u64) -> Option<bool> {
    read_partition_start(disk, partition).ok()?;
    let f = File::open(format!("/dev/r{partition}")).ok()?;
    let mut rd = area_reader(&f, 0, size / block(disk) * block(disk), block(disk));
    fusabit_core::alloc::has_files(&mut rd)
}

/// Windows: whether the file system of the partition at `start` (`size`
/// bytes) holds files of its own (`fusabit_core::alloc::has_files`),
/// read from the whole disk, inside that partition only. `None`: unknown
/// or unreadable (needs administrator rights). Read-only.
#[cfg(windows)]
pub fn has_files_at(disk: &Disk, start: u64, size: u64) -> Option<bool> {
    let b = block(disk);
    let end = start.checked_add(size)?;
    if start % b != 0 || end > disk.size || size < b {
        return None;
    }
    let f = crate::win::open_disk_read(disk).ok()?;
    same_device(device_geometry(&f), disk).ok()?;
    let mut rd = area_reader(&f, start, size / b * b, b);
    fusabit_core::alloc::has_files(&mut rd)
}

/// Windows: a FAT16/FAT32 file system's real resize limits
/// (`fusabit_core::probe::fat_limits`): its type and clusters from its boot
/// sector, the space in use from its FAT (`fusabit_core::alloc`), read
/// from the whole disk inside the partition at `start` (`size` bytes).
/// `None`: not FAT16/FAT32, or unreadable (needs administrator rights).
/// Read-only.
#[cfg(windows)]
pub fn fat_limits_at(disk: &Disk, start: u64, size: u64) -> Option<fusabit_core::ResizeLimits> {
    let b = block(disk);
    let end = start.checked_add(size)?;
    if start % b != 0 || end > disk.size || size < b {
        return None;
    }
    let f = crate::win::open_disk_read(disk).ok()?;
    same_device(device_geometry(&f), disk).ok()?;
    let len = size / b * b;
    let mut rd = area_reader(&f, start, len, b);
    let info = fusabit_core::probe::parse_fat(&rd(0, 512).ok()?)?;
    if !matches!(
        info.kind,
        fusabit_core::FsKind::Fat16 | fusabit_core::FsKind::Fat32
    ) {
        return None;
    }
    let (_, ranges) = fusabit_core::alloc::used_ranges(len, &mut rd).ok()?;
    let used: u64 = ranges.iter().map(|(a, z)| z.saturating_sub(*a)).sum();
    fusabit_core::probe::fat_limits(&info, used.min(size))
}

/// Reads the first block of a whole disk (where the MBR lives), read-only,
/// for the partition-table structure check. Never writes.
pub fn read_first_block(disk: &Disk) -> std::io::Result<Vec<u8>> {
    #[cfg(windows)]
    {
        return read_blocks(disk, 0, block(disk).max(512));
    }
    #[allow(unreachable_code)]
    let id = disk.id.as_str();
    let whole_disk = id
        .strip_prefix("disk")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
    if !whole_disk {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{id} is not a whole disk"),
        ));
    }
    let f = File::open(format!("/dev/r{id}"))?;
    let mut buf = vec![0u8; block(disk).max(512) as usize];
    f.read_exact_at(&mut buf, 0)?;
    Ok(buf)
}

/// Windows: the first [`PROBE_LEN`] bytes of a partition (named by its
/// identifier, at the start this scan lists for it), read-only through
/// the whole disk: Apply's verification reads the file system from the
/// partition itself, also while the guard keeps its volume dismounted
/// (then Windows lists no file system). Never writes.
#[cfg(windows)]
pub fn read_partition_start(disk: &Disk, partition: &str) -> std::io::Result<Vec<u8>> {
    let bad = |why: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, why);
    let (lba, len) = partition_probe_range(disk, partition).map_err(bad)?;
    let mut buf = read_blocks(disk, lba, len)?;
    buf.truncate(PROBE_LEN);
    Ok(buf)
}

/// Where [`read_partition_start`] reads on Windows: (first block, length
/// in whole blocks covering [`PROBE_LEN`]), inside the partition.
#[cfg_attr(not(windows), allow(dead_code))]
fn partition_probe_range(disk: &Disk, partition: &str) -> Result<(u64, u64), String> {
    let p = disk
        .partitions
        .iter()
        .find(|p| p.id == partition)
        .ok_or_else(|| format!("{partition} is not a partition of {}", disk.id))?;
    let at = p
        .offset
        .ok_or_else(|| format!("{partition} has no known start"))?;
    let b = block(disk);
    let len = (PROBE_LEN as u64).div_ceil(b) * b;
    if at % b != 0 || len > p.size {
        return Err(format!("{partition} can't be read whole blocks at a time"));
    }
    Ok((at / b, len))
}

/// Windows: reads `len` bytes at block `lba` of a whole disk, read-only
/// (whole blocks), for the partition-table structure check. Never writes.
#[cfg(windows)]
pub fn read_blocks(disk: &Disk, lba: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let b = block(disk);
    let bad = |why: &str| std::io::Error::new(std::io::ErrorKind::InvalidInput, why.to_string());
    if len == 0 || len % b != 0 || len > MAX_AREA_READ {
        return Err(bad("not whole blocks"));
    }
    let at = lba
        .checked_mul(b)
        .filter(|&o| o.checked_add(len).is_some_and(|e| e <= disk.size))
        .ok_or_else(|| bad("beyond the disk"))?;
    let f = crate::win::open_disk_read(disk)?;
    same_device(device_geometry(&f), disk).map_err(|e| bad(&e))?;
    let mut buf = vec![0u8; len as usize];
    f.read_exact_at(&mut buf, at)?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;

    /// A table entry is never made smaller than the file system in it:
    /// the shrink order (file system first) is enforced where the table
    /// is written, for every file system that says its size.
    #[test]
    fn an_entry_is_never_shrunk_below_its_file_system() {
        // FAT32: 280 MiB in 512-byte sectors (as fatresize leaves it).
        let mut fat = vec![0u8; PROBE_LEN];
        fat[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
        fat[11..13].copy_from_slice(&512u16.to_le_bytes());
        fat[13] = 8;
        fat[14..16].copy_from_slice(&32u16.to_le_bytes());
        fat[16] = 2;
        fat[32..36].copy_from_slice(&573_440u32.to_le_bytes());
        fat[36..40].copy_from_slice(&560u32.to_le_bytes());
        fat[510] = 0x55;
        fat[511] = 0xAA;
        let fs = 280 * 1024 * 1024;
        shrink_allowed(&fat, fs).unwrap();
        shrink_allowed(&fat, fs + 512).unwrap();
        let e = shrink_allowed(&fat, fs - 512).unwrap_err();
        assert!(
            e.contains("FAT32") && e.contains("must be shrunk first"),
            "{e}"
        );
        // Nothing we can read: allowed (a new or unknown partition).
        shrink_allowed(&vec![0u8; PROBE_LEN], 1).unwrap();
    }

    /// A scratch file standing in for a disk (never a device).
    fn scratch(name: &str, len: usize) -> (std::path::PathBuf, File) {
        let path = std::env::temp_dir().join(format!("fusabit-move-{name}-{}", std::process::id()));
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        f.set_len(len as u64).unwrap();
        (path, f)
    }

    fn pattern(len: usize, seed: u32) -> Vec<u8> {
        let mut x = seed;
        (0..len)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect()
    }

    fn moved_correctly(from: u64, to: u64, len: u64) {
        let (path, f) = scratch(&format!("{from}-{to}"), 40 << 20);
        let data = pattern(len as usize, from as u32 ^ to as u32);
        f.write_all_at(&data, from).unwrap();
        let mut calls = 0;
        let mut last = (0, 0);
        let mut wrote = false;
        copy_verified(&f, from, to, len, None, None, &mut wrote, &mut |d, t| {
            calls += 1;
            last = (d, t);
        })
        .unwrap();
        let mut out = vec![0u8; len as usize];
        f.read_exact_at(&mut out, to).unwrap();
        assert!(out == data, "copy from {from} to {to} differs");
        assert_eq!(last, (2 * len, 2 * len));
        assert!(calls >= 2);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn moves_left_and_right_even_when_the_areas_overlap() {
        let mib = 1 << 20;
        // Not overlapping, overlapping by a lot and by less than a chunk,
        // and a length that is not a whole chunk.
        moved_correctly(20 * mib, mib, 9 * mib);
        moved_correctly(5 * mib, mib, 13 * mib + 512);
        moved_correctly(mib, 3 * mib, 13 * mib + 512);
        moved_correctly(2 * mib, 2 * mib + 4096, 9 * mib);
        moved_correctly(2 * mib + 4096, 2 * mib, 9 * mib);
    }

    /// Only the chunks marked as used are copied (and verified); the rest
    /// of the new place is left as it was.
    #[test]
    fn copies_only_the_chunks_in_use() {
        let mib = 1u64 << 20;
        for (from, to) in [(20 * mib, mib), (mib, 5 * mib)] {
            let len = 4 * CHUNK + 512;
            let (path, f) = scratch(&format!("sparse-{from}-{to}"), 40 << 20);
            let data = pattern(len as usize, 7);
            f.write_all_at(&data, from).unwrap();
            let used = [true, false, true, false, true];
            let mut last = (0, 0);
            let mut wrote = false;
            copy_verified(
                &f,
                from,
                to,
                len,
                Some(&used),
                None,
                &mut wrote,
                &mut |d, t| last = (d, t),
            )
            .unwrap();
            assert_eq!(last, (2 * (2 * CHUNK + 512), 2 * (2 * CHUNK + 512)));
            let mut out = vec![0u8; len as usize];
            f.read_exact_at(&mut out, to).unwrap();
            for (i, &u) in used.iter().enumerate() {
                let r = i * CHUNK as usize..((i + 1) * CHUNK as usize).min(len as usize);
                if u {
                    assert!(out[r.clone()] == data[r], "chunk {i} not copied");
                } else if to + (i as u64 + 1) * CHUNK <= from || to >= from + len {
                    assert!(out[r].iter().all(|&b| b == 0), "chunk {i} copied");
                }
            }
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn exfat_boot_checksum_leaves_out_flags_and_percent() {
        let mut b = vec![0u8; 11 * 512];
        b[0] = 1;
        let base = exfat_boot_checksum(&b);
        b[106] = 9;
        b[107] = 9;
        b[112] = 9;
        assert_eq!(exfat_boot_checksum(&b), base);
        b[64] = 1;
        assert_ne!(exfat_boot_checksum(&b), base);
    }

    /// A move interrupted after two chunks, with the third staged in the
    /// record and its source already overwritten (old and new places
    /// overlap), is finished from the record.
    #[test]
    fn an_interrupted_move_is_finished_from_its_record() {
        let mib = 1u64 << 20;
        for (from, to) in [(5 * mib, mib), (mib, 3 * mib), (25 * mib, mib)] {
            let len = 13 * mib + 512;
            let (path, f) = scratch(&format!("resume-{from}-{to}"), 40 << 20);
            let data = pattern(len as usize, 99);
            f.write_all_at(&data, from).unwrap();
            let dir =
                std::env::temp_dir().join(format!("fusabit-resume-{}-{from}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let header = journal::Header {
                from,
                to,
                len,
                chunk: CHUNK,
                table_id: [1; 16],
            };
            let all = vec![true; header.chunks() as usize];
            let mut j = journal::Journal::create(&dir, "m", header, &all).unwrap();
            let mut wrote = false;
            let mut chunks_done = 0;
            let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                copy_verified(
                    &f,
                    from,
                    to,
                    len,
                    None,
                    Some(&mut j),
                    &mut wrote,
                    &mut |_, _| {
                        chunks_done += 1;
                        assert!(chunks_done < 3, "disconnected"); // the first call is before any chunk
                    },
                )
            }));
            assert!(stopped.is_err());
            assert!(wrote);
            drop(j);
            let mut j = journal::Journal::open(&dir, "m", header).unwrap();
            assert_eq!(j.done, 2);
            // The third chunk: staged, half written, its source damaged.
            let i = j.plan[2];
            let n = CHUNK.min(len - i * CHUNK) as usize;
            let src = &data[(i * CHUNK) as usize..(i * CHUNK) as usize + n];
            j.stage(i, src).unwrap();
            drop(j);
            f.write_all_at(&vec![0xEE; n / 2], to + i * CHUNK).unwrap();
            f.write_all_at(&vec![0xDD; 4096], from + i * CHUNK).unwrap();
            let mut j = journal::Journal::open(&dir, "m", header).unwrap();
            assert_eq!(j.staged.as_ref().map(|s| s.0), Some(i));
            // A source changed while the disk was away (mounted): refused.
            let done0 = j.plan[0];
            let src0 = from + done0 * CHUNK;
            let overlapped = src0 < to + len && src0 + CHUNK > to;
            if !overlapped {
                let mut keep = vec![0u8; 512];
                f.read_exact_at(&mut keep, src0).unwrap();
                f.write_all_at(&[0x42; 512], src0).unwrap();
                let mut w = true;
                let mut j2 = journal::Journal::open(&dir, "m", header).unwrap();
                assert!(copy_verified(
                    &f,
                    from,
                    to,
                    len,
                    None,
                    Some(&mut j2),
                    &mut w,
                    &mut |_, _| {}
                )
                .is_err());
                f.write_all_at(&keep, src0).unwrap();
            }
            let mut wrote = true;
            copy_verified(
                &f,
                from,
                to,
                len,
                None,
                Some(&mut j),
                &mut wrote,
                &mut |_, _| {},
            )
            .unwrap();
            let mut out = vec![0u8; len as usize];
            f.read_exact_at(&mut out, to).unwrap();
            assert!(out == data, "resumed copy from {from} to {to} differs");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::remove_file(path).unwrap();
        }
    }

    fn boot_sector(hidden: u32, fat32_backup: bool, ntfs_sectors: Option<u64>) -> Vec<u8> {
        let mut s = vec![0u8; 512];
        s[11..13].copy_from_slice(&512u16.to_le_bytes());
        s[28..32].copy_from_slice(&hidden.to_le_bytes());
        if fat32_backup {
            s[50..52].copy_from_slice(&6u16.to_le_bytes());
        }
        if let Some(n) = ntfs_sectors {
            s[3..11].copy_from_slice(b"NTFS    ");
            s[40..48].copy_from_slice(&n.to_le_bytes());
        }
        s[510] = 0x55;
        s[511] = 0xAA;
        s
    }

    fn hidden_at(f: &File, at: u64) -> u32 {
        let mut b = [0u8; 4];
        f.read_exact_at(&mut b, at + 28).unwrap();
        u32::from_le_bytes(b)
    }

    #[test]
    fn hidden_sectors_follow_the_partition() {
        let (from, to, len) = (4u64 << 20, 1u64 << 20, 2u64 << 20);
        // FAT32: boot sector and its backup in sector 6.
        let (path, f) = scratch("fat", 8 << 20);
        let s = boot_sector((from / 512) as u32, true, None);
        f.write_all_at(&s, to).unwrap();
        f.write_all_at(&s, to + 6 * 512).unwrap();
        let note = fix_hidden_sectors(&f, 512, from, to, len, Boot::Fat).unwrap();
        assert!(note.contains("2 boot sector"), "{note}");
        assert_eq!(hidden_at(&f, to), (to / 512) as u32);
        assert_eq!(hidden_at(&f, to + 6 * 512), (to / 512) as u32);
        // A value that was not the old start is left alone.
        let s = boot_sector(0, false, None);
        f.write_all_at(&s, to).unwrap();
        assert_eq!(
            fix_hidden_sectors(&f, 512, from, to, len, Boot::Fat).unwrap(),
            ""
        );
        assert_eq!(hidden_at(&f, to), 0);
        std::fs::remove_file(path).unwrap();

        // NTFS: the backup is the sector after the volume.
        let (path, f) = scratch("ntfs", 8 << 20);
        let sectors = len / 512 - 1;
        let s = boot_sector((from / 512) as u32, false, Some(sectors));
        f.write_all_at(&s, to).unwrap();
        f.write_all_at(&s, to + sectors * 512).unwrap();
        fix_hidden_sectors(&f, 512, from, to, len, Boot::Ntfs).unwrap();
        assert_eq!(hidden_at(&f, to), (to / 512) as u32);
        assert_eq!(hidden_at(&f, to + sectors * 512), (to / 512) as u32);
        std::fs::remove_file(path).unwrap();
    }

    fn disk(size: u64, block: Option<u64>) -> Disk {
        Disk {
            id: "disk5".into(),
            device_node: "/dev/disk5".into(),
            size,
            media_name: None,
            scheme: PartitionScheme::Gpt,
            bus: Some("Disk Image".into()),
            location: fusabit_core::Location::External,
            is_virtual: true,
            image_path: None,
            removable: false,
            ejectable: true,
            block_size: block,
            partitions: vec![],
            protection: fusabit_core::Protection::default(),
            table_locked: None,
        }
    }

    /// `fat32` formats exactly one listed partition, only inside it, with
    /// a name FAT32 accepts as it is.
    #[test]
    fn fat32_format_is_validated() {
        let mut d = disk(64 << 30, Some(512));
        d.partitions.push(fusabit_core::Partition {
            id: "disk5s1".into(),
            offset: Some(1 << 20),
            size: 40 << 30,
            type_name: None,
            filesystem: None,
            fs: fusabit_core::FsKind::Ntfs,
            display_name: String::new(),
            volume_name: None,
            free_space: None,
            fs_block_size: None,
            mount_point: None,
            apfs_container: None,
            resize_limits: None,
            details_need_admin: false,
            has_files: None,
            locked: None,
        });
        let cmd = |args: &[&str]| ToolCommand {
            program: fusabit_core::commands::Program::PartitionTable,
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: None,
            disk: "disk5".into(),
            writes: true,
            optional: false,
            ok_exit: &[0],
        };
        let p = |args: &[&str]| {
            parse(&cmd(args), &d).map(|t| {
                t.op == TableOp::Fat32 {
                    start: 1 << 20,
                    len: 40 << 30,
                    label: "BIG",
                }
            })
        };
        assert_eq!(
            p(&["fat32", "disk5", "GPT", "1048576", "42949672960", "BIG"]),
            Ok(true)
        );
        // Not a partition's start, longer than it, a name FAT32 would change.
        assert!(p(&["fat32", "disk5", "GPT", "2097152", "42949672960", "BIG"]).is_err());
        assert!(p(&["fat32", "disk5", "GPT", "1048576", "42949673472", "BIG"]).is_err());
        assert!(p(&["fat32", "disk5", "GPT", "1048576", "42949672960", "big"]).is_err());
        assert!(p(&["fat32", "disk5", "MBR", "1048576", "42949672960", "BIG"]).is_err());
        assert!(p(&["fat32", "disk6", "GPT", "1048576", "42949672960", "BIG"]).is_err());
    }

    /// Windows reads a partition's first bytes (Apply's verification) in
    /// whole blocks from its listed start, never outside it.
    #[test]
    fn a_partition_start_is_read_in_whole_blocks_inside_the_partition() {
        let part = |id: &str, offset: Option<u64>, size: u64| fusabit_core::Partition {
            id: id.into(),
            offset,
            size,
            type_name: None,
            filesystem: None,
            fs: fusabit_core::FsKind::Ntfs,
            display_name: String::new(),
            volume_name: None,
            mount_point: None,
            free_space: None,
            fs_block_size: None,
            apfs_container: None,
            resize_limits: None,
            details_need_admin: false,
            has_files: None,
            locked: None,
        };
        let mut d = disk(1 << 30, Some(512));
        d.partitions = vec![
            part("p1", Some(1 << 20), 300 << 20),
            part("p2", Some((1 << 20) + 100), 1 << 20),
            part("p3", None, 1 << 20),
            part("p4", Some(400 << 20), 2048),
        ];
        assert_eq!(
            partition_probe_range(&d, "p1"),
            Ok((2048, PROBE_LEN as u64))
        );
        assert!(partition_probe_range(&d, "p2").is_err(), "not on a block");
        assert!(partition_probe_range(&d, "p3").is_err(), "no start");
        assert!(
            partition_probe_range(&d, "p4").is_err(),
            "smaller than the probe"
        );
        assert!(partition_probe_range(&d, "p9").is_err(), "not listed");
        d.block_size = Some(4096);
        assert_eq!(partition_probe_range(&d, "p1"), Ok((256, 4096)));
    }

    /// A table write opens `/dev/rdiskN` by name; if that name now belongs
    /// to another disk (the scanned one was replaced), nothing is written.
    #[test]
    fn a_table_write_refuses_a_device_that_is_not_the_scanned_disk() {
        let d = disk(1 << 30, Some(512));
        same_device(Some((1 << 21, 512)), &d).unwrap();
        assert!(same_device(Some((1 << 22, 512)), &d)
            .unwrap_err()
            .contains("no longer the disk"));
        assert!(same_device(Some((1 << 18, 4096)), &d).is_err());
        assert!(same_device(None, &d).is_err());
        assert!(same_device(Some((u64::MAX, 4096)), &d).is_err());
        same_device(Some((1 << 21, 512)), &disk(1 << 30, None)).unwrap();
    }

    /// The NTFS sector count comes from the volume; one that overflows
    /// when turned into bytes must not make the fix write elsewhere.
    #[test]
    fn hidden_sectors_fix_ignores_an_overflowing_sector_count() {
        let mib = 1u64 << 20;
        let (from, to, len) = (8 * mib, mib, 4 * mib);
        let (path, f) = scratch("ntfs-overflow", 16 << 20);
        let old = (from / 512) as u32;
        let mut boot = vec![0u8; 512];
        boot[3..11].copy_from_slice(b"NTFS    ");
        boot[11..13].copy_from_slice(&512u16.to_le_bytes());
        boot[28..32].copy_from_slice(&old.to_le_bytes());
        // 2^55 + 2 sectors: × 512 wraps around to byte 1024.
        boot[40..48].copy_from_slice(&((1u64 << 55) + 2).to_le_bytes());
        boot[510] = 0x55;
        boot[511] = 0xAA;
        f.write_all_at(&boot, to).unwrap();
        let mut decoy = vec![0u8; 512];
        decoy[28..32].copy_from_slice(&old.to_le_bytes());
        decoy[510] = 0x55;
        decoy[511] = 0xAA;
        f.write_all_at(&decoy, to + 1024).unwrap();
        let said = fix_hidden_sectors(&f, 512, from, to, len, Boot::Ntfs).unwrap();
        assert!(said.contains("1 boot sector"), "{said}");
        let mut back = vec![0u8; 512];
        f.read_exact_at(&mut back, to + 1024).unwrap();
        assert_eq!(back, decoy, "nothing written at the wrapped-around place");
        f.read_exact_at(&mut back, to).unwrap();
        assert_eq!(&back[28..32], &((to / 512) as u32).to_le_bytes());
        std::fs::remove_file(path).unwrap();
    }

    /// File-system structures name the sizes `area_reader` reads; an
    /// absurd one is refused instead of exhausting memory.
    #[test]
    fn area_reader_refuses_absurd_sizes() {
        let (path, f) = scratch("area-cap", 1 << 20);
        let mut rd = area_reader(&f, 0, u64::MAX / 2, 512);
        assert!(rd(0, (MAX_AREA_READ + 1) as usize)
            .unwrap_err()
            .contains("more than"));
        assert_eq!(rd(0, 512).unwrap().len(), 512);
        std::fs::remove_file(path).unwrap();
    }
}
