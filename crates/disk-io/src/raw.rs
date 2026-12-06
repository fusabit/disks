//! Our own partition-table writer: adds one entry to a GPT or MBR table
//! where `diskutil` can't (see `fusabit_core::table`). The only code in
//! Fusabit Disks that writes to a raw device node.
//!
//! The caller (`tool::run`) has already checked the command against the
//! disk and the policy. The disk must be unmounted first (`diskutil
//! unmountDisk`), or macOS refuses to open it for writing (EBUSY).

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::FileExt;

use fusabit_core::commands::ToolCommand;
use fusabit_core::table::{gpt_add, gpt_locate, mbr_add, EntryKind};
use fusabit_core::{Disk, PartitionScheme};

use crate::tool::{ToolError, ToolOutput};

/// Parsed `add <disk> <GPT|MBR> <start> <size> <kind> <name>`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct AddEntry<'a> {
    pub scheme: &'a str,
    pub start: u64,
    pub size: u64,
    pub kind: EntryKind,
    pub name: &'a str,
}

pub(crate) fn parse<'a>(cmd: &'a ToolCommand, disk: &Disk) -> Result<AddEntry<'a>, String> {
    let a: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
    let ["add", target, scheme, start, size, kind, name] = a[..] else {
        return Err(format!("unexpected table command: {}", cmd.display()));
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
    let (start, size) = (num(start)?, num(size)?);
    let block = block(disk);
    if start == 0 || size == 0 || start % block != 0 || size % block != 0 {
        return Err("the new partition is not aligned to the disk's blocks".into());
    }
    if !matches!(start.checked_add(size), Some(end) if end <= disk.size) {
        return Err("the new partition does not fit on the disk".into());
    }
    let kind = EntryKind::from_arg(kind).ok_or_else(|| format!("unknown kind {kind:?}"))?;
    Ok(AddEntry {
        scheme,
        start,
        size,
        kind,
        name,
    })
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

/// Adds the entry described by `cmd` to the table on `disk`.
pub fn write_table(cmd: &ToolCommand, disk: &Disk) -> Result<ToolOutput, ToolError> {
    let entry = parse(cmd, disk).map_err(ToolError::Refused)?;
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

    let (first, sectors) = (entry.start / b, entry.size / b);
    match entry.scheme {
        "MBR" => {
            let mut sector0 = read(0, b)?;
            let new = mbr_add(&sector0[..512], disk.size / b, first, sectors, entry.kind)
                .map_err(failed)?;
            sector0[..512].copy_from_slice(&new);
            write(0, &sector0)?;
        }
        _ => {
            let primary = read(1, b)?;
            let loc = gpt_locate(&primary, b).map_err(failed)?;
            if loc.backup_lba >= disk.size / b {
                return Err(failed(
                    "the backup GPT header is beyond the end of the disk".into(),
                ));
            }
            let entries = read(loc.entries_lba, loc.entries_len)?;
            let backup = read(loc.backup_lba, b)?;
            let unique = random_guid().map_err(|e| io_error(e, "random GUID", cmd))?;
            let up = gpt_add(
                &primary,
                &entries,
                &backup,
                first,
                first + sectors - 1,
                entry.kind,
                unique,
                entry.name,
            )
            .map_err(failed)?;
            // Backup copy first, so the primary stays valid until the last
            // write.
            write(up.backup_entries_lba, &up.entries)?;
            write(up.backup_lba, &up.backup_header)?;
            write(up.entries_lba, &up.entries)?;
            write(1, &up.primary_header)?;
        }
    }
    // Writes to a raw device node are not cached, and macOS answers fsync
    // on one with ENOTTY; anything else is a real error.
    if let Err(e) = f.sync_all() {
        if e.raw_os_error() != Some(25) {
            return Err(io_error(e, "sync", cmd));
        }
    }
    Ok(ToolOutput {
        success: true,
        stdout: format!(
            "Added a {} entry at byte {} ({} bytes) to the {} table of {}",
            entry.kind.arg(),
            entry.start,
            entry.size,
            entry.scheme,
            disk.id
        ),
        stderr: String::new(),
    })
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
