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
    crc32, ebr_chain, gpt_add, gpt_edit, gpt_locate, gpt_move, mbr_add, mbr_edit, mbr_edit_logical,
    mbr_extended, mbr_move, mbr_primary_at, EntryKind,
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
    /// `move <disk> <GPT|MBR> <from> <to> <length> <fat|ntfs|->`: copy
    /// `length` bytes of the partition at `from` to `to` (verified), then
    /// move its entry there with that length.
    Move {
        from: u64,
        to: u64,
        len: u64,
        boot: Boot,
    },
}

/// Which boot sector stores the partition's start ("hidden sectors") and
/// is corrected after a move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Boot {
    Fat,
    Ntfs,
    None,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TableCmd<'a> {
    pub scheme: &'a str,
    pub op: TableOp<'a>,
}

pub(crate) fn parse<'a>(cmd: &'a ToolCommand, disk: &Disk) -> Result<TableCmd<'a>, String> {
    let a: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
    let (verb, target, scheme, rest) = match a[..] {
        [verb @ ("add" | "edit" | "move"), target, scheme, ref rest @ ..] => {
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
        ("move", [from, to, len, boot]) => {
            let (from, to, len) = (num(from)?, num(to)?, num(len)?);
            check(from, len)?;
            check(to, len)?;
            if from == to {
                return Err("the move changes nothing".into());
            }
            let boot = match *boot {
                "fat" => Boot::Fat,
                "ntfs" => Boot::Ntfs,
                "-" => Boot::None,
                b => return Err(format!("unknown file system {b:?}")),
            };
            TableOp::Move {
                from,
                to,
                len,
                boot,
            }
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
    File::open("/dev/urandom")?.read_exact(&mut g)?;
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
        (
            scheme,
            &TableOp::Move {
                from,
                to,
                len,
                boot,
            },
        ) => {
            // The new table first, in memory: nothing is copied unless it
            // can be written afterwards.
            let table = if scheme == "MBR" {
                let sector0 = read(0, b)?;
                if !mbr_primary_at(&sector0[..512], from / b) {
                    return Err(ToolError::Refused(
                        "only primary MBR partitions can be moved".into(),
                    ));
                }
                let new = mbr_move(&sector0[..512], disk.size / b, from / b, to / b, len / b)
                    .map_err(failed)?;
                let mut out = sector0;
                out[..512].copy_from_slice(&new);
                NewTable::Mbr(out)
            } else {
                let primary = read(1, b)?;
                let loc = gpt_locate(&primary, b).map_err(failed)?;
                if loc.backup_lba >= disk.size / b {
                    return Err(failed(
                        "the backup GPT header is beyond the end of the disk".into(),
                    ));
                }
                let entries = read(loc.entries_lba, loc.entries_len)?;
                let backup = read(loc.backup_lba, b)?;
                NewTable::Gpt(
                    gpt_move(
                        &primary,
                        &entries,
                        &backup,
                        from / b,
                        to / b,
                        to / b + len / b - 1,
                    )
                    .map_err(failed)?,
                )
            };
            copy_verified(&f, from, to, len, progress).map_err(|e| match e {
                ToolError::Failed { command, output } => ToolError::Failed {
                    command,
                    output: format!(
                        "{output}\nThe partition table was not changed: it still points to the old start (byte {from}). Data in the area the old and new places share may already be overwritten."
                    ),
                },
                other => other,
            })?;
            match table {
                NewTable::Mbr(sector0) => write(0, &sector0)?,
                NewTable::Gpt(up) => {
                    write(up.backup_entries_lba, &up.entries)?;
                    write(up.backup_lba, &up.backup_header)?;
                    write(up.entries_lba, &up.entries)?;
                    write(1, &up.primary_header)?;
                }
            }
            let fixed = fix_hidden_sectors(&f, b, from, to, len, boot)?;
            format!(
                "Moved {len} bytes from byte {from} to byte {to} on {} (copied, read back and verified) and moved its {scheme} table entry{fixed}",
                disk.id
            )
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
                TableOp::Move { .. } => unreachable!("handled above"),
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
                TableOp::Move { .. } => unreachable!("handled above"),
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

enum NewTable {
    Mbr(Vec<u8>),
    Gpt(fusabit_core::table::GptUpdate),
}

/// Bytes copied at a time.
const CHUNK: u64 = 4 * 1024 * 1024;

/// Copies `len` bytes from `from` to `to` on the raw disk `f`, chunk by
/// chunk in the direction that never overwrites data not yet copied
/// (front first when moving left, back first when moving right). Every
/// chunk is read back and compared; at the end the whole copy is read
/// again and compared with checksums of what was read.
pub(crate) fn copy_verified(
    f: &File,
    from: u64,
    to: u64,
    len: u64,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), ToolError> {
    let fail = |output: String| ToolError::Failed {
        command: "move".into(),
        output,
    };
    let chunks = len.div_ceil(CHUNK);
    let total = len * 2;
    let mut sums = vec![0u32; chunks as usize];
    let mut buf = vec![0u8; CHUNK.min(len) as usize];
    let mut back = vec![0u8; buf.len()];
    let order: Box<dyn Iterator<Item = u64>> = if to < from {
        Box::new(0..chunks)
    } else {
        Box::new((0..chunks).rev())
    };
    let mut done = 0;
    for i in order {
        let at = i * CHUNK;
        let n = CHUNK.min(len - at) as usize;
        f.read_exact_at(&mut buf[..n], from + at)
            .map_err(|e| fail(format!("reading byte {} failed: {e}", from + at)))?;
        sums[i as usize] = crc32(&buf[..n]);
        f.write_all_at(&buf[..n], to + at)
            .map_err(|e| fail(format!("writing byte {} failed: {e}", to + at)))?;
        f.read_exact_at(&mut back[..n], to + at)
            .map_err(|e| fail(format!("reading back byte {} failed: {e}", to + at)))?;
        if back[..n] != buf[..n] {
            return Err(fail(format!(
                "the copy at byte {} does not match what was read",
                to + at
            )));
        }
        done += n as u64;
        progress(done, total);
    }
    for i in 0..chunks {
        let at = i * CHUNK;
        let n = CHUNK.min(len - at) as usize;
        f.read_exact_at(&mut back[..n], to + at)
            .map_err(|e| fail(format!("verifying byte {} failed: {e}", to + at)))?;
        if crc32(&back[..n]) != sums[i as usize] {
            return Err(fail(format!(
                "verification failed: the copy at byte {} differs from the original",
                to + at
            )));
        }
        done += n as u64;
        progress(done, total);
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
            let sectors = u64::from_le_bytes(first[40..48].try_into().unwrap());
            places.push(sectors * bps);
        }
        Boot::None => {}
    }
    let (old, new) = ((from / bps) as u32, (to / bps) as u32);
    let mut fixed = 0;
    for at in places {
        if at + 512 > len {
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

fn describe(t: &TableCmd, disk: &Disk) -> String {
    match t.op {
        TableOp::Move { .. } => String::new(),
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

#[cfg(test)]
mod tests {
    use super::*;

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
        copy_verified(&f, from, to, len, &mut |d, t| {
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
}
