//! Windows: partition details only the device holds (read-only).

use fusabit_core::identify::needs_reading;
use fusabit_core::probe::PROBE_LEN;
use fusabit_core::{Disk, FsKind, Inventory, Partition};

pub use fusabit_core::identify::{apply, identify, Found};

/// The reader service's only access to a disk: the first few KB of the
/// partition of disk `n` (`\\.\PhysicalDriveN`) that starts at byte
/// `start`, with that partition's length, both from the disk's own
/// partition table read now (`IOCTL_DISK_GET_DRIVE_LAYOUT_EX`). The disk
/// is opened for reading only (`GENERIC_READ`; a write through this
/// handle would fail), nothing is ever written, and nothing outside that
/// partition is read: [`fusabit_core::identify::head_len`] bytes (4 KiB,
/// whole sectors) from its first sector, or nothing at all when no entry
/// of the table starts exactly at `start`.
pub fn read_partition_head(n: u32, start: u64) -> Result<(u64, Vec<u8>), String> {
    use std::os::windows::fs::{FileExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    if n > fusabit_core::reader::MAX_DISK {
        return Err("no such disk".into());
    }
    let f = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(format!(r"\\.\PhysicalDrive{n}"))
        .map_err(|e| format!("could not open disk {n} for reading: {e}"))?;
    let (blocks, block) = crate::win::geometry(&f).ok_or("could not read the disk's size")?;
    let disk_bytes = blocks.saturating_mul(u64::from(block));
    let layout = crate::win::layout_entries(f.as_raw_handle() as _)
        .map_err(|e| format!("could not read the partition table of disk {n}: {e}"))?;
    let len = partition_at(&layout, start).ok_or("no partition starts there")?;
    let head = fusabit_core::identify::head_len(u64::from(block));
    let end = start.checked_add(head).ok_or("beyond the disk")?;
    if start % u64::from(block) != 0 || head > len || end > disk_bytes {
        return Err("the partition can't be read in whole sectors".into());
    }
    let mut buf = vec![0u8; head as usize];
    let mut done = 0usize;
    while done < buf.len() {
        match f.seek_read(&mut buf[done..], start + done as u64) {
            Ok(0) => return Err("the disk ended early".into()),
            Ok(k) => done += k,
            Err(e) => return Err(format!("could not read disk {n}: {e}")),
        }
    }
    buf.truncate(PROBE_LEN);
    Ok((len, buf))
}

/// The length of the entry of a drive layout (`(number, start, length)`)
/// that starts exactly at `start`: an entry in use (MBR's unused slots
/// have length 0).
pub fn partition_at(layout: &[(u32, u64, u64)], start: u64) -> Option<u64> {
    layout
        .iter()
        .find(|&&(_, s, len)| s == start && len > 0)
        .map(|&(_, _, len)| len)
}

/// Windows: what only the device can tell about partitions Windows does
/// not mount (it needs administrator rights, so only the helper gets it;
/// without them nothing changes): every file system core recognises by
/// its own bytes ([`identify`]), APFS with its container's name and space
/// in use (`fusabit_core::apfs`). Read-only, whole blocks of the disk,
/// inside the partition.
pub fn enrich_windows(inv: &mut Inventory) {
    enrich_where(inv, |_| true);
}

/// [`enrich_windows`] for the named disks only: the scans between and
/// after an Apply's steps, so a step's verification sees what the step
/// wrote (an ext label set by `tune2fs`, which Windows never reads).
pub fn enrich_windows_disks(inv: &mut Inventory, disks: &[String]) {
    enrich_where(inv, |d| disks.iter().any(|id| id == &d.id));
}

/// FAT16/FAT32 on the named disks (those a request changes): the real
/// resize limits from each boot sector and FAT (`raw::fat_limits_at`), in
/// place of what the scan estimated from Windows' figures. Read-only;
/// needs administrator rights (without them nothing changes). Only these
/// disks: a large FAT is megabytes to read.
pub fn enrich_fat(inv: &mut Inventory, disks: &[String]) {
    for d in inv.disks.iter_mut().filter(|d| disks.contains(&d.id)) {
        for i in 0..d.partitions.len() {
            let p = &d.partitions[i];
            if !matches!(p.fs, FsKind::Fat16 | FsKind::Fat32) || p.locked.is_some() {
                continue;
            }
            let (Some(start), size) = (p.offset, p.size) else {
                continue;
            };
            if let Some(l) = crate::raw::fat_limits_at(d, start, size) {
                d.partitions[i].resize_limits = Some(l);
            }
        }
    }
}

fn enrich_where(inv: &mut Inventory, wanted: impl Fn(&Disk) -> bool) {
    for d in inv.disks.iter_mut().filter(|d| wanted(d)) {
        let block = crate::raw::block(d);
        for i in 0..d.partitions.len() {
            let p = &d.partitions[i];
            let (Some(start), true) = (p.offset, needs_reading(p)) else {
                continue;
            };
            let (size, fs) = (p.size, p.fs);
            let disk: &Disk = d;
            let mut read = |off: u64, len: u64| -> Option<Vec<u8>> {
                let end = off.checked_add(len)?;
                if end > size || off % block != 0 || len % block != 0 {
                    return None;
                }
                crate::raw::read_blocks(disk, (start + off) / block, len).ok()
            };
            let len = (PROBE_LEN as u64).div_ceil(block) * block;
            let Some(head) = read(0, len) else { continue };
            let mut found = identify(&head);
            if found.fs == Some(FsKind::Apfs) || (found.fs.is_none() && fs == FsKind::Apfs) {
                let Some(c) = fusabit_core::apfs::read(&mut read) else {
                    continue;
                };
                found = Found {
                    fs: Some(FsKind::Apfs),
                    name: c.name(),
                    used: Some(c.used()),
                };
            }
            apply(&mut d.partitions[i], found);
        }
    }
}

/// Whether an unmounted partition holds files (`Partition::has_files`),
/// read from the device (administrator rights; read-only): FAT, exFAT,
/// NTFS, HFS+ and ext2/3/4. A mounted one was listed by the scan
/// (`fusabit_platform::files`); a locked one is never read.
pub fn has_files(d: &Disk, p: &Partition) -> Option<bool> {
    if p.has_files.is_some() || p.mount_point.is_some() || p.locked.is_some() {
        return p.has_files;
    }
    let readable = matches!(
        p.fs,
        FsKind::Ext2
            | FsKind::Ext3
            | FsKind::Ext4
            | FsKind::Ntfs
            | FsKind::Fat12
            | FsKind::Fat16
            | FsKind::Fat32
            | FsKind::Exfat
            | FsKind::HfsPlus
    );
    if !readable {
        return None;
    }
    crate::raw::has_files_at(d, p.offset?, p.size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_entry_that_starts_exactly_there_is_read() {
        let layout = [(0, 0, 0), (1, 1 << 20, 300 << 20), (2, 301 << 20, 1 << 20)];
        assert_eq!(partition_at(&layout, 1 << 20), Some(300 << 20));
        assert_eq!(partition_at(&layout, 301 << 20), Some(1 << 20));
        // Inside a partition, before it, or an unused MBR slot at 0.
        assert_eq!(partition_at(&layout, (1 << 20) + 512), None);
        assert_eq!(partition_at(&layout, 0), None);
        assert_eq!(partition_at(&[], 1 << 20), None);
    }
}
