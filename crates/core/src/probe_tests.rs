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
    assert_eq!(limits(10, 100), ResizeLimits { min: 10, max: 100 });
    assert_eq!(limits(200, 100).min, 100);
    assert_eq!(
        parse_ntfs_label("Windows Data\n").as_deref(),
        Some("Windows Data")
    );
    assert_eq!(parse_ntfs_label(""), None);
}
