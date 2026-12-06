//! Our own partition-table writer: adds or changes one entry in a GPT or
//! MBR table where `diskutil` can't (see `fusabit_core::table`). The only code in
//! Fusabit Disks that writes to a raw device node.
//!
//! The caller (`tool::run`) has already checked the command against the
//! disk and the policy. The disk must be unmounted first (`diskutil
//! unmountDisk`), or macOS refuses to open it for writing (EBUSY).

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::FileExt;

use fusabit_core::commands::ToolCommand;
use fusabit_core::probe::PROBE_LEN;
use fusabit_core::table::{
    ebr_chain, gpt_add, gpt_edit, gpt_locate, mbr_add, mbr_edit, mbr_edit_logical, mbr_extended,
    mbr_primary_at, EntryKind,
};
use fusabit_core::{Disk, PartitionScheme};

use crate::tool::{ToolError, ToolOutput};

/// A parsed table command.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TableOp<'a> {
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
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TableCmd<'a> {
    pub scheme: &'a str,
    pub op: TableOp<'a>,
}

pub(crate) fn parse<'a>(cmd: &'a ToolCommand, disk: &Disk) -> Result<TableCmd<'a>, String> {
    let a: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
    let (verb, target, scheme, rest) = match a[..] {
        [verb @ ("add" | "edit"), target, scheme, ref rest @ ..] => (verb, target, scheme, rest),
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
        _ => return Err(format!("unexpected table command: {}", cmd.display())),
    };
    Ok(TableCmd { scheme, op })
}

fn block(disk: &Disk) -> u64 {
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
        _ if e.raw_os_error() == Some(16) => ToolError::Failed {
            command: cmd.display(),
            output: format!("{output} (a volume on the disk is still in use)"),
        },
        _ => ToolError::Failed {
            command: cmd.display(),
            output,
        },
    }
}

fn random_guid() -> Result<[u8; 16], std::io::Error> {
    let mut g = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut g)?;
    // RFC 4122 version 4, stored in GPT's mixed-endian order.
    g[7] = (g[7] & 0x0F) | 0x40;
    g[8] = (g[8] & 0x3F) | 0x80;
    Ok(g)
}

/// Adds or changes the entry described by `cmd` in the table on `disk`.
pub fn write_table(cmd: &ToolCommand, disk: &Disk) -> Result<ToolOutput, ToolError> {
    let parsed = parse(cmd, disk).map_err(ToolError::Refused)?;
    let b = block(disk);
    let node = format!("/dev/r{}", disk.id);
    let f = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&node)
        .map_err(|e| io_error(e, &format!("open {node}"), cmd))?;
    let read = |lba: u64, len: u64| -> Result<Vec<u8>, ToolError> {
        let mut buf = vec![0u8; len as usize];
        f.read_exact_at(&mut buf, lba * b)
            .map_err(|e| io_error(e, "read", cmd))?;
        Ok(buf)
    };
    let write = |lba: u64, data: &[u8]| -> Result<(), ToolError> {
        f.write_all_at(data, lba * b)
            .map_err(|e| io_error(e, "write", cmd))
    };
    let failed = |why: String| ToolError::Failed {
        command: cmd.display(),
        output: why,
    };

    let done = match (parsed.scheme, &parsed.op) {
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
            }
            .map_err(failed)?;
            sector0[..512].copy_from_slice(&new);
            write(0, &sector0)?;
            describe(&parsed, disk)
        }
        (_, op) => {
            let primary = read(1, b)?;
            let loc = gpt_locate(&primary, b).map_err(failed)?;
            if loc.backup_lba >= disk.size / b {
                return Err(failed(
                    "the backup GPT header is beyond the end of the disk".into(),
                ));
            }
            let entries = read(loc.entries_lba, loc.entries_len)?;
            let backup = read(loc.backup_lba, b)?;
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
    // Writes to a raw device node are not cached, and macOS answers fsync
    // on one with ENOTTY; anything else is a real error.
    if let Err(e) = f.sync_all() {
        if e.raw_os_error() != Some(25) {
            return Err(io_error(e, "sync", cmd));
        }
    }
    Ok(ToolOutput {
        success: true,
        code: Some(0),
        stdout: done,
        stderr: String::new(),
    })
}

fn describe(t: &TableCmd, disk: &Disk) -> String {
    match t.op {
        TableOp::Add {
            start, size, kind, ..
        } => format!(
            "Added a {} entry at byte {start} ({size} bytes) to the {} table of {}",
            kind.arg(),
            t.scheme,
            disk.id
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

/// Reads the first block of a whole disk (where the MBR lives), read-only,
/// for the partition-table structure check. Never writes.
pub fn read_first_block(disk: &Disk) -> std::io::Result<Vec<u8>> {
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
