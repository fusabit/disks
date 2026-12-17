use super::*;

/// The first 4 KiB of a partition holding an ext superblock.
fn ext(
    log_block: u32,
    blocks: u64,
    free: u64,
    compat: u32,
    incompat: u32,
    ro: u32,
    label: &str,
) -> Vec<u8> {
    let mut b = vec![0u8; PROBE_LEN];
    let sb = &mut b[1024..2048];
    sb[0x04..0x08].copy_from_slice(&(blocks as u32).to_le_bytes());
    sb[0x0C..0x10].copy_from_slice(&(free as u32).to_le_bytes());
    sb[0x18..0x1C].copy_from_slice(&log_block.to_le_bytes());
    sb[0x38..0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
    sb[0x5C..0x60].copy_from_slice(&compat.to_le_bytes());
    sb[0x60..0x64].copy_from_slice(&incompat.to_le_bytes());
    sb[0x64..0x68].copy_from_slice(&ro.to_le_bytes());
    sb[0x150..0x154].copy_from_slice(&((blocks >> 32) as u32).to_le_bytes());
    sb[0x158..0x15C].copy_from_slice(&((free >> 32) as u32).to_le_bytes());
    sb[0x78..0x78 + label.len()].copy_from_slice(label.as_bytes());
    b
}

#[test]
fn ext4_superblock_as_mke2fs_writes_it() {
    // Values from `mke2fs -t ext4 -L LINUX` on a 256 MiB image: 4 KiB
    // blocks; has_journal, extents|64bit|flex_bg, metadata_csum...
    let b = ext(2, 65_536, 59_134, 0x3C, 0x2C2, 0x46B, "LINUX");
    let info = parse_ext(&b).unwrap();
    assert_eq!(info.kind, FsKind::Ext4);
    assert_eq!(info.label.as_deref(), Some("LINUX"));
    assert_eq!(info.block_size, 4096);
    assert_eq!(info.size(), 256 * 1024 * 1024);
    assert_eq!(info.free(), 59_134 * 4096);
}

#[test]
fn ext2_and_ext3_are_told_apart_by_journal_and_features() {
    let ext2 = parse_ext(&ext(0, 65_536, 1000, 0x38, 0x2, 0x3, "")).unwrap();
    assert_eq!(ext2.kind, FsKind::Ext2);
    assert_eq!(ext2.label, None);
    assert_eq!(ext2.block_size, 1024);
    let ext3 = parse_ext(&ext(0, 65_536, 1000, 0x3C, 0x2, 0x3, "J")).unwrap();
    assert_eq!(ext3.kind, FsKind::Ext3);
}

#[test]
fn large_ext4_uses_the_high_halves() {
    let blocks = (1u64 << 32) + 5;
    let info = parse_ext(&ext(2, blocks, 7, 0x3C, 0x2C2, 0x46B, "")).unwrap();
    assert_eq!(info.blocks, blocks);
    // Without the 64bit feature the high halves are ignored.
    let narrow = parse_ext(&ext(2, blocks, 7, 0x3C, 0x42, 0x46B, "")).unwrap();
    assert_eq!(narrow.blocks, 5);
}

#[test]
fn not_ext() {
    assert!(parse_ext(&vec![0u8; PROBE_LEN]).is_none());
    assert!(parse_ext(&[0u8; 100]).is_none());
    let mut bad = ext(9, 100, 1, 0, 0, 0, "");
    assert!(parse_ext(&bad).is_none(), "absurd block size");
    bad = ext(2, 0, 0, 0, 0, 0, "");
    assert!(parse_ext(&bad).is_none(), "no blocks");
}

#[test]
fn ntfs_boot_sector() {
    let mut b = vec![0u8; PROBE_LEN];
    b[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    b[3..11].copy_from_slice(b"NTFS    ");
    b[510] = 0x55;
    b[511] = 0xAA;
    assert!(is_ntfs(&b));
    b[510] = 0;
    assert!(!is_ntfs(&b));
    assert!(!is_ntfs(&[0u8; 10]));
}

#[test]
fn resize2fs_minimum_in_bytes() {
    let out = "resize2fs 1.47.4 (6-Mar-2025)\nEstimated minimum size of the filesystem: 27308\n";
    assert_eq!(resize2fs_minimum(out, 4096), Some(27_308 * 4096));
    assert_eq!(resize2fs_minimum("resize2fs: Bad magic number", 4096), None);
}

#[test]
fn ntfsresize_info() {
    let out = "ntfsresize v2026.11.30 (libntfs-3g)\n\
Device name        : /dev/rdisk5s4\n\
NTFS volume version: 3.1\n\
Cluster size       : 4096 bytes\n\
Current volume size: 268431872 bytes (269 MB)\n\
Current device size: 268435456 bytes (269 MB)\n\
Checking filesystem consistency ...\n\
Accounting clusters ...\n\
Space in use       : 2 MB (0.7%)\n\
Collecting resizing constraints ...\n\
You might resize at 1810432 bytes or 2 MB (freeing 267 MB).\n\
Please make a test run using both the -n and -s options before real resizing!\n";
    assert_eq!(
        parse_ntfsresize_info(out),
        Some(NtfsInfo {
            size: Some(268_431_872),
            minimum: 1_810_432
        })
    );
    assert_eq!(parse_ntfsresize_info("ERROR: not NTFS"), None);
}

#[test]
fn limits_and_labels() {
    assert_eq!(
        limits(10, 100),
        ResizeLimits {
            min: 10,
            max: 100,
            ..Default::default()
        }
    );
    assert_eq!(limits(200, 100).min, 100);
    assert_eq!(
        parse_ntfs_label("Windows Data\n").as_deref(),
        Some("Windows Data")
    );
    assert_eq!(parse_ntfs_label(""), None);
}

/// A FAT boot sector (BPB) as newfs_msdos writes it.
fn fat(
    sector: u16,
    per_cluster: u8,
    reserved: u16,
    root: u16,
    total: u32,
    fat_size: u32,
    fat32: bool,
) -> Vec<u8> {
    let mut b = vec![0u8; PROBE_LEN];
    b[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    b[3..11].copy_from_slice(b"BSD  4.4");
    b[11..13].copy_from_slice(&sector.to_le_bytes());
    b[13] = per_cluster;
    b[14..16].copy_from_slice(&reserved.to_le_bytes());
    b[16] = 2;
    b[17..19].copy_from_slice(&root.to_le_bytes());
    if total <= 0xffff && !fat32 {
        b[19..21].copy_from_slice(&(total as u16).to_le_bytes());
    } else {
        b[32..36].copy_from_slice(&total.to_le_bytes());
    }
    if fat32 {
        b[36..40].copy_from_slice(&fat_size.to_le_bytes());
    } else {
        b[22..24].copy_from_slice(&(fat_size as u16).to_le_bytes());
    }
    b[510] = 0x55;
    b[511] = 0xAA;
    b
}

#[test]
fn fat_type_comes_from_the_cluster_count() {
    // The test disk's FAT32 partition: 399,507,456 bytes, 4 KiB clusters.
    let f32 = parse_fat(&fat(512, 8, 32, 0, 780_288, 762, true)).unwrap();
    assert_eq!(
        f32,
        FatInfo {
            kind: FsKind::Fat32,
            cluster_size: 4096,
            size: 399_507_456,
            sector_size: 512,
            reserved_sectors: 32,
            fats: 2,
            root_entries: 0,
        }
    );
    // 1 GiB FAT16 with 16 KiB clusters (65,504 clusters).
    let f16 = parse_fat(&fat(512, 32, 1, 512, 2_097_152, 256, false)).unwrap();
    assert_eq!((f16.kind, f16.cluster_size), (FsKind::Fat16, 16384));
    // A floppy-sized one is FAT12.
    let f12 = parse_fat(&fat(512, 1, 1, 224, 2880, 9, false)).unwrap();
    assert_eq!(f12.kind, FsKind::Fat12);

    // exFAT (zero BPB), NTFS, an empty partition and nonsense are not FAT.
    let mut exfat = vec![0u8; PROBE_LEN];
    exfat[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    exfat[3..11].copy_from_slice(b"EXFAT   ");
    exfat[510] = 0x55;
    exfat[511] = 0xAA;
    assert_eq!(parse_fat(&exfat), None);
    let mut ntfs = fat(512, 8, 0, 0, 0, 0, false);
    ntfs[3..11].copy_from_slice(b"NTFS    ");
    assert_eq!(parse_fat(&ntfs), None);
    assert_eq!(parse_fat(&vec![0u8; PROBE_LEN]), None);
    assert_eq!(parse_fat(&fat(500, 8, 32, 0, 780_288, 762, true)), None);
    assert_eq!(parse_fat(&fat(512, 3, 32, 0, 780_288, 762, true)), None);
    assert_eq!(parse_fat(&fat(512, 8, 32, 0, 100, 762, true)), None);
    assert_eq!(parse_fat(&[0u8; 100]), None);
}

#[test]
fn fat_limits_keep_the_fat_type() {
    let f32 = FatInfo {
        kind: FsKind::Fat32,
        cluster_size: 4096,
        size: 400 * MIB,
        sector_size: 512,
        reserved_sectors: 32,
        fats: 2,
        root_entries: 0,
    };
    // FAT32 can't go below 65,520 clusters of 4 KiB (FAT16 would be
    // needed), plus its reserved sectors and two FATs for them: 256.5 MiB.
    assert_eq!(fat_smallest(&f32), Some(257 * MIB));
    // Larger clusters are halved down to 4 KiB: the same smallest size.
    let big = FatInfo {
        cluster_size: 32768,
        ..f32
    };
    assert_eq!(fat_smallest(&big), Some(257 * MIB));
    // The space in use is the minimum; the type and cluster size the
    // maximum (FAT32: 2 TiB at most).
    assert_eq!(
        fat_limits(&f32, 111 * MIB),
        Some(ResizeLimits {
            min: 111 * MIB,
            max: 0x0fff_fff0 * 4096,
            smallest: Some(257 * MIB),
            move_only: false,
            cluster_size: Some(4096),
            estimated: false,
        })
    );
    assert_eq!(fat_limits(&big, 0).unwrap().max, 2 * 1024 * 1024 * MIB);
    // FAT16: not below 32,760 clusters of 1 KiB, its root directory and
    // FATs: 32.1 MiB.
    let f16 = FatInfo {
        kind: FsKind::Fat16,
        cluster_size: 16384,
        size: 512 * MIB,
        sector_size: 512,
        reserved_sectors: 1,
        fats: 2,
        root_entries: 512,
    };
    assert_eq!(fat_limits(&f16, 5 * MIB).unwrap().max, 0xfff0 * 16384);
    assert_eq!(fat_smallest(&f16), Some(33 * MIB));
    // libparted can't resize FAT32 with clusters under 4 KiB: moved at
    // its size only.
    let small = FatInfo {
        cluster_size: 512,
        size: 239 * MIB,
        ..f32
    };
    assert!(!fat_resizable(&small));
    assert_eq!(
        fat_limits(&small, 0),
        Some(ResizeLimits {
            min: 239 * MIB,
            max: 239 * MIB,
            smallest: None,
            move_only: true,
            cluster_size: Some(512),
            estimated: false,
        })
    );
    // FAT12 is never resized.
    let f12 = FatInfo {
        kind: FsKind::Fat12,
        cluster_size: 512,
        size: MIB,
        ..f16
    };
    assert_eq!(fat_limits(&f12, 0), None);
    assert_eq!(fat_smallest(&f12), None);
}

#[test]
fn new_fat_is_made_resizable() {
    // What diskutil writes (measured on disk images): FAT32 with 4 KiB
    // clusters only above 260 MiB, so a new FAT32 is never smaller.
    let f32 = fat_as_diskutil_makes(FsKind::Fat32).unwrap();
    assert!(fat_resizable(&f32));
    assert_eq!(fat_smallest(&f32), Some(257 * MIB));
    let f16 = fat_as_diskutil_makes(FsKind::Fat16).unwrap();
    assert!(fat_resizable(&f16));
    assert_eq!(fat_smallest(&f16), Some(33 * MIB));
    assert_eq!(fat_as_diskutil_makes(FsKind::Exfat), None);
}

#[test]
fn fatresize_info_minimum() {
    let out = "fatresize 1.1.0 (Fusabit Disks build) (parted 3.6)\n\
               part(start=0, end=780287, length=780288)\n\
               FAT: fat32\nCur size: 399507456\nMin size: 111478272\n\
               Max size: 399507456\n";
    assert_eq!(parse_fatresize_minimum(out), Some(111_478_272));
    assert_eq!(
        parse_fatresize_minimum("Error: Could not detect file system."),
        None
    );
}

#[test]
fn detects_every_file_system_we_make_by_its_own_signature() {
    assert_eq!(detect_fs(&vec![0u8; PROBE_LEN]), None);
    assert_eq!(detect_fs(&[0u8; 10]), None);
    assert_eq!(
        detect_fs(&ext(2, 1000, 10, 0x3C, 0x2C2, 0x46B, "")),
        Some(FsKind::Ext4)
    );
    let mut ntfs = vec![0u8; PROBE_LEN];
    ntfs[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    ntfs[3..11].copy_from_slice(b"NTFS    ");
    ntfs[11..13].copy_from_slice(&512u16.to_le_bytes());
    ntfs[13] = 8;
    ntfs[510] = 0x55;
    ntfs[511] = 0xAA;
    assert_eq!(detect_fs(&ntfs), Some(FsKind::Ntfs));
    let mut exfat = vec![0u8; PROBE_LEN];
    exfat[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
    exfat[3..11].copy_from_slice(b"EXFAT   ");
    exfat[510] = 0x55;
    exfat[511] = 0xAA;
    assert_eq!(detect_fs(&exfat), Some(FsKind::Exfat));
    let mut apfs = vec![0u8; PROBE_LEN];
    apfs[32..36].copy_from_slice(b"NXSB");
    assert_eq!(detect_fs(&apfs), Some(FsKind::Apfs));
    for sig in [b"H+", b"HX"] {
        let mut hfs = vec![0u8; PROBE_LEN];
        hfs[1024..1026].copy_from_slice(sig);
        assert_eq!(detect_fs(&hfs), Some(FsKind::HfsPlus));
    }
    // FAT32 by its cluster count.
    assert_eq!(
        detect_fs(&fat(512, 8, 32, 0, 4_000_000, 3900, true)),
        Some(FsKind::Fat32)
    );
}

#[test]
fn estimated_limits_use_what_macos_reports_without_root() {
    let mut p = crate::ops::tests::test_image().partitions[2].clone();
    p.details_need_admin = true;
    p.fs_block_size = Some(512);
    p.free_space = Some(100 * MIB);
    let l = estimated_limits(&p).unwrap();
    assert!(l.estimated && l.move_only);
    assert_eq!(l.cluster_size, Some(512));
    p.fs_block_size = None;
    let l = estimated_limits(&p).unwrap();
    assert!(l.estimated && !l.move_only && l.cluster_size.is_none());
    assert_eq!(l.min, p.size - 100 * MIB);
    p.fs = FsKind::Unknown;
    p.free_space = None;
    let l = estimated_limits(&p).unwrap();
    assert_eq!((l.min, l.smallest), (0, Some(UNREAD_SMALLEST)));
    p.fs = FsKind::Apfs;
    assert_eq!(estimated_limits(&p), None);
}

/// What each file system says it covers of its partition: the table
/// writer never makes a partition smaller than this (a file system is
/// shrunk before its table entry).
#[test]
fn every_file_system_says_how_much_of_its_partition_it_covers() {
    // ext4: 65,536 blocks of 4 KiB.
    let e = ext(2, 65_536, 1000, 0x3C, 0x2C2, 0x46B, "");
    assert_eq!(fs_size(&e), Some((FsKind::Ext4, 256 * 1024 * 1024)));
    // NTFS: sectors of the volume plus the backup boot sector after it.
    let mut ntfs = vec![0u8; PROBE_LEN];
    ntfs[3..11].copy_from_slice(b"NTFS    ");
    ntfs[11..13].copy_from_slice(&512u16.to_le_bytes());
    ntfs[0x28..0x30].copy_from_slice(&(2_097_151u64).to_le_bytes());
    ntfs[510] = 0x55;
    ntfs[511] = 0xAA;
    assert_eq!(fs_size(&ntfs), Some((FsKind::Ntfs, 1024 * 1024 * 1024)));
    // exFAT: VolumeLength sectors of 2^BytesPerSectorShift bytes.
    let mut exfat = vec![0u8; PROBE_LEN];
    exfat[3..11].copy_from_slice(b"EXFAT   ");
    exfat[0x48..0x50].copy_from_slice(&(614_400u64).to_le_bytes());
    exfat[0x6C] = 9;
    exfat[510] = 0x55;
    exfat[511] = 0xAA;
    assert_eq!(fs_size(&exfat), Some((FsKind::Exfat, 300 * 1024 * 1024)));
    exfat[0x6C] = 30;
    assert_eq!(fs_size(&exfat), None, "absurd sector size");
    // HFS+: total blocks of the block size (big-endian, header at 1024).
    let mut hfs = vec![0u8; PROBE_LEN];
    hfs[1024..1026].copy_from_slice(b"H+");
    hfs[1024 + 0x28..1024 + 0x2C].copy_from_slice(&4096u32.to_be_bytes());
    hfs[1024 + 0x2C..1024 + 0x30].copy_from_slice(&25_600u32.to_be_bytes());
    assert_eq!(fs_size(&hfs), Some((FsKind::HfsPlus, 100 * 1024 * 1024)));
    // FAT32 as fatresize left it: total sectors of its boot sector.
    let f = fat(512, 8, 32, 0, 573_440, 560, true);
    assert_eq!(fs_size(&f), Some((FsKind::Fat32, 280 * 1024 * 1024)));
    // Nothing we know (APFS, zeros).
    let mut apfs = vec![0u8; PROBE_LEN];
    apfs[32..36].copy_from_slice(b"NXSB");
    assert_eq!(fs_size(&apfs), None);
    assert_eq!(fs_size(&vec![0u8; PROBE_LEN]), None);
}
