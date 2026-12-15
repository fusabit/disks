//! Windows: partition details only the device holds (read-only).

use fusabit_core::probe::{self, PROBE_LEN};
use fusabit_core::{partition_display_name, Disk, FsKind, Inventory, Partition};

/// What the first bytes (or, for APFS, the container) of an unmounted
/// partition say.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub fs: Option<FsKind>,
    pub name: Option<String>,
    /// Bytes in use, when the file system's own header says.
    pub used: Option<u64>,
}

/// Recognises the file system at the start of a partition by its own
/// signature (`probe::detect_fs`: ext2/3/4, NTFS, exFAT, FAT, HFS+, APFS)
/// and reads what its header gives without walking any structure: ext's
/// label and blocks in use (superblock), HFS+'s blocks in use (volume
/// header). `start`: the partition's first [`PROBE_LEN`] bytes.
pub fn identify(start: &[u8]) -> Found {
    if let Some(ext) = probe::parse_ext(start) {
        return Found {
            fs: Some(ext.kind),
            used: Some(ext.size().saturating_sub(ext.free())),
            name: ext.label,
        };
    }
    let fs = probe::detect_fs(start);
    let used = (fs == Some(FsKind::HfsPlus))
        .then(|| {
            let h = start.get(1024..1024 + 80)?;
            let be = |at: usize| u64::from(u32::from_be_bytes(h[at..at + 4].try_into().unwrap()));
            let (bs, total, free) = (be(40), be(44), be(48));
            Some(total.saturating_sub(free) * bs)
        })
        .flatten();
    Found {
        fs,
        name: None,
        used,
    }
}

/// Puts what was found into the partition: its file system (from its own
/// bytes, so "Unknown" or the type's guess gives way), its name when the
/// file system has one there, its space in use, and the resize limits core
/// estimates from them.
pub fn apply(p: &mut Partition, found: Found) {
    let Some(fs) = found.fs else { return };
    p.fs = fs;
    // ext's label is only ever known from its superblock: a label removed
    // (`tune2fs -L ''`) leaves no name. Other file systems keep the name
    // Windows gave.
    if found.name.is_some() || matches!(fs, FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4) {
        p.volume_name = found.name;
    }
    if let Some(used) = found.used {
        p.free_space = Some(p.size.saturating_sub(used));
    }
    if matches!(
        fs,
        FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4 | FsKind::Ntfs
    ) {
        p.resize_limits = probe::estimated_limits(p);
    }
    p.details_need_admin = false;
    p.display_name = partition_display_name(p);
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
            let (Some(start), true) = (
                p.offset,
                p.details_need_admin && p.fs != FsKind::Unallocated && p.locked.is_none(),
            ) else {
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

    fn ext_head(label: &str, incompat: u32, blocks: u32, free: u32) -> Vec<u8> {
        let mut b = vec![0u8; PROBE_LEN];
        let sb = 1024;
        b[sb + 0x04..sb + 0x08].copy_from_slice(&blocks.to_le_bytes());
        b[sb + 0x0C..sb + 0x10].copy_from_slice(&free.to_le_bytes());
        b[sb + 0x18..sb + 0x1C].copy_from_slice(&2u32.to_le_bytes()); // 4 KiB
        b[sb + 0x38..sb + 0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
        b[sb + 0x60..sb + 0x64].copy_from_slice(&incompat.to_le_bytes());
        b[sb + 0x78..sb + 0x78 + label.len()].copy_from_slice(label.as_bytes());
        b
    }

    fn unknown(size: u64) -> Partition {
        Partition {
            id: "Harddisk1Partition2".into(),
            offset: Some(1 << 20),
            size,
            type_name: Some("Linux Filesystem".into()),
            filesystem: None,
            fs: FsKind::Unknown,
            display_name: String::new(),
            volume_name: None,
            free_space: None,
            fs_block_size: None,
            mount_point: None,
            apfs_container: None,
            resize_limits: None,
            details_need_admin: true,
            has_files: None,
            locked: None,
        }
    }

    #[test]
    fn ext4_from_its_superblock() {
        let head = ext_head("LINUXDATA", 0x40 | 0x200, 262_144, 200_000);
        let f = identify(&head);
        assert_eq!(f.fs, Some(FsKind::Ext4));
        assert_eq!(f.name.as_deref(), Some("LINUXDATA"));
        assert_eq!(f.used, Some((262_144 - 200_000) * 4096));

        let mut p = unknown(1 << 30);
        apply(&mut p, f);
        assert_eq!(p.fs, FsKind::Ext4);
        assert_eq!(p.display_name, "LINUXDATA");
        assert_eq!(p.free_space, Some((1 << 30) - (262_144 - 200_000) * 4096));
        assert!(!p.details_need_admin);
        let l = p.resize_limits.expect("estimated limits");
        assert!(l.estimated);
        assert!(l.min >= (262_144 - 200_000) * 4096);
    }

    #[test]
    fn ext2_and_ext3_without_a_name() {
        let f = identify(&ext_head("", 0, 1000, 10));
        assert_eq!((f.fs, f.name), (Some(FsKind::Ext2), None));
        let mut head = ext_head("", 0, 1000, 10);
        head[1024 + 0x5C] = 0x4; // has_journal
        assert_eq!(identify(&head).fs, Some(FsKind::Ext3));
        let mut p = unknown(1 << 30);
        apply(&mut p, identify(&head));
        assert_eq!(p.display_name, "No name");
    }

    #[test]
    fn other_file_systems_by_their_signature() {
        let mut ntfs = vec![0u8; PROBE_LEN];
        ntfs[3..11].copy_from_slice(b"NTFS    ");
        ntfs[510] = 0x55;
        ntfs[511] = 0xAA;
        assert_eq!(identify(&ntfs).fs, Some(FsKind::Ntfs));
        let mut exfat = ntfs.clone();
        exfat[3..11].copy_from_slice(b"EXFAT   ");
        assert_eq!(identify(&exfat).fs, Some(FsKind::Exfat));

        let mut hfs = vec![0u8; PROBE_LEN];
        hfs[1024..1026].copy_from_slice(b"H+");
        hfs[1024 + 40..1024 + 44].copy_from_slice(&4096u32.to_be_bytes());
        hfs[1024 + 44..1024 + 48].copy_from_slice(&1000u32.to_be_bytes());
        hfs[1024 + 48..1024 + 52].copy_from_slice(&900u32.to_be_bytes());
        let f = identify(&hfs);
        assert_eq!((f.fs, f.used), (Some(FsKind::HfsPlus), Some(100 * 4096)));
    }

    #[test]
    fn a_new_ext_label_replaces_the_old_one_and_an_empty_one_removes_it() {
        // What a step's scan sees after `tune2fs -L`: the verification of
        // a rename compares this name.
        let mut p = unknown(1 << 30);
        apply(&mut p, identify(&ext_head("linux", 0x40, 1000, 10)));
        assert_eq!(p.volume_name.as_deref(), Some("linux"));
        apply(&mut p, identify(&ext_head("renamed", 0x40, 1000, 10)));
        assert_eq!(p.volume_name.as_deref(), Some("renamed"));
        assert_eq!(p.label(), Some("renamed"));
        apply(&mut p, identify(&ext_head("", 0x40, 1000, 10)));
        assert_eq!(p.volume_name, None);
        assert_eq!(p.display_name, "No name");
    }

    #[test]
    fn nothing_recognised_changes_nothing() {
        let f = identify(&vec![0u8; PROBE_LEN]);
        assert_eq!(f, Found::default());
        let mut p = unknown(1 << 30);
        apply(&mut p, f);
        assert_eq!(p.fs, FsKind::Unknown);
        assert!(p.details_need_admin);
    }
}
