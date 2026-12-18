use super::*;

pub(crate) fn ext_head(label: &str, incompat: u32, blocks: u32, free: u32) -> Vec<u8> {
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

pub(crate) fn unknown(size: u64) -> Partition {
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

#[test]
fn space_in_use_larger_than_the_partition_never_underflows() {
    let mut p = unknown(1 << 20);
    apply(
        &mut p,
        Found {
            fs: Some(FsKind::HfsPlus),
            name: None,
            used: Some(u64::MAX),
        },
    );
    assert_eq!(p.free_space, Some(0));
}

#[test]
fn only_unread_unlocked_partitions_with_a_start_are_read() {
    let p = unknown(1 << 30);
    assert!(needs_reading(&p));
    let mut read = p.clone();
    read.details_need_admin = false;
    assert!(!needs_reading(&read));
    let mut locked = p.clone();
    locked.locked = Some("Windows runs from this partition.".into());
    assert!(!needs_reading(&locked));
    let mut free = p.clone();
    free.fs = FsKind::Unallocated;
    assert!(!needs_reading(&free));
    let mut nowhere = p;
    nowhere.offset = None;
    assert!(!needs_reading(&nowhere));
}

#[test]
fn the_head_is_whole_blocks_covering_the_probe() {
    assert_eq!(head_len(512), 4096);
    assert_eq!(head_len(4096), 4096);
    assert_eq!(head_len(3000), 6000);
    assert_eq!(head_len(0), 4096);
}
