use super::*;

fn reader(img: &[u8]) -> impl FnMut(u64, usize) -> Result<Vec<u8>, String> + '_ {
    move |at, n| {
        img.get(at as usize..at as usize + n)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| "beyond the image".to_string())
    }
}

#[test]
fn bitmaps_become_merged_byte_ranges() {
    let mut r = Ranges::default();
    // Units 0-1, 9 and 16-23 (LSB first).
    r.bits(&[0b0000_0011, 0b0000_0010, 0xFF, 0], 32, false, 10, 1000);
    assert_eq!(
        r.finish(u64::MAX),
        vec![(1000, 1020), (1090, 1100), (1160, 1240)]
    );
    let mut r = Ranges::default();
    // MSB first (HFS+): bit 7 of byte 0 is unit 0.
    r.bits(&[0b1000_0001], 8, true, 1, 0);
    assert_eq!(r.finish(u64::MAX), vec![(0, 1), (7, 8)]);
    // Only `count` bits count; ranges are cut to the length.
    let mut r = Ranges::default();
    r.bits(&[0xFF, 0xFF], 12, false, 1, 0);
    assert_eq!(r.clone().finish(u64::MAX), vec![(0, 12)]);
    assert_eq!(r.finish(5), vec![(0, 5)]);
}

#[test]
fn first_and_last_chunk_always_count() {
    let c = used_chunks(&[(5 * 4096, 5 * 4096 + 1)], 10 * 4096 + 7, 4096);
    assert_eq!(c.len(), 11);
    let used: Vec<usize> = c
        .iter()
        .enumerate()
        .filter(|(_, u)| **u)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(used, vec![0, 5, 10]);
    // A range over a chunk boundary marks both.
    let c = used_chunks(&[(4095, 4097)], 4 * 4096, 4096);
    assert_eq!(c, vec![true, true, false, true]);
}

#[test]
fn ntfs_data_runs_and_fixups() {
    // 0x10 clusters at 0x1000, then 0x20 at 0x1000 - 0x100 (negative).
    let runs = ntfs_runlist(&[0x21, 0x10, 0x00, 0x10, 0x21, 0x20, 0x00, 0xFF, 0x00]).unwrap();
    assert_eq!(runs, vec![(0x1000, 0x10), (0x0F00, 0x20)]);
    assert!(ntfs_runlist(&[0x01, 0x10, 0x00]).is_err(), "sparse run");
    let mut rec = vec![0u8; 1024];
    rec[..4].copy_from_slice(b"FILE");
    rec[4] = 48; // update sequence at 48, 3 entries
    rec[6] = 3;
    rec[48..54].copy_from_slice(&[0xAB, 0xCD, 1, 2, 3, 4]);
    rec[510..512].copy_from_slice(&[0xAB, 0xCD]);
    rec[1022..1024].copy_from_slice(&[0xAB, 0xCD]);
    ntfs_fixup(&mut rec).unwrap();
    assert_eq!(&rec[510..512], &[1, 2]);
    assert_eq!(&rec[1022..1024], &[3, 4]);
    rec[510] = 0; // torn
    rec[1022..1024].copy_from_slice(&[0xAB, 0xCD]);
    assert!(ntfs_fixup(&mut rec).is_err());
}

#[test]
fn ext_superblock_copies_follow_sparse_super() {
    let e = Ext {
        bs: 4096,
        blocks: 1 << 20,
        first_data_block: 0,
        per_group: 32768,
        groups: 32,
        desc_size: 64,
        gdt: vec![],
        gdt_blocks: 1,
        reserved_gdt: 0,
        inodes_count: 0,
        inodes_per_group: 0,
        inode_size: 256,
        first_ino: 11,
        compat: 0,
        ro_compat: EXT_RO_SPARSE_SUPER,
        backup_bgs: [0, 0],
    };
    let with: Vec<u64> = (0..32).filter(|&g| e.has_super(g)).collect();
    assert_eq!(with, vec![0, 1, 3, 5, 7, 9, 25, 27]);
    let e2 = Ext {
        compat: EXT_COMPAT_SPARSE_SUPER2,
        backup_bgs: [1, 31],
        ..e
    };
    let with: Vec<u64> = (0..32).filter(|&g| e2.has_super(g)).collect();
    assert_eq!(with, vec![0, 1, 31]);
}

/// A small FAT16 volume: 512-byte sectors, 4 per cluster, 1 reserved, 2
/// FATs of 40 sectors, 512 root entries, 40,000 sectors.
fn fat16() -> Vec<u8> {
    let mut img = vec![0u8; 40_000 * 512];
    let b = &mut img[..512];
    b[0] = 0xEB;
    b[11..13].copy_from_slice(&512u16.to_le_bytes());
    b[13] = 4;
    b[14..16].copy_from_slice(&1u16.to_le_bytes());
    b[16] = 2;
    b[17..19].copy_from_slice(&512u16.to_le_bytes());
    b[19..21].copy_from_slice(&40_000u16.to_le_bytes());
    b[22..24].copy_from_slice(&40u16.to_le_bytes());
    b[510] = 0x55;
    b[511] = 0xAA;
    // FAT entries 0 and 1 are reserved.
    img[512..516].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF]);
    img
}

const FAT_ROOT: usize = (1 + 2 * 40) * 512;
const FAT_DATA: u64 = FAT_ROOT as u64 + 512 * 32;

fn fat_set(img: &mut [u8], cluster: usize, value: u16) {
    for fat in 0..2 {
        let at = 512 + fat * 40 * 512 + cluster * 2;
        img[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }
}

/// A short-name entry in the root directory (slot `i`).
fn fat_entry(img: &mut [u8], at: usize, name: &[u8; 11], attr: u8, cluster: u16) {
    let e = &mut img[at..at + 32];
    e[..11].copy_from_slice(name);
    e[11] = attr;
    e[26..28].copy_from_slice(&cluster.to_le_bytes());
}

/// A one-part long name before a short entry.
fn fat_long(img: &mut [u8], at: usize, name: &str) {
    let e = &mut img[at..at + 32];
    e[0] = 0x41;
    e[11] = 0x0F;
    let mut units: Vec<u16> = name.encode_utf16().collect();
    units.push(0);
    units.resize(13, 0xFFFF);
    let slots = (1..11)
        .step_by(2)
        .chain((14..26).step_by(2))
        .chain((28..32).step_by(2));
    for (u, s) in units.iter().zip(slots) {
        e[s..s + 2].copy_from_slice(&u.to_le_bytes());
    }
}

#[test]
fn fat16_uses_its_fat_and_knows_an_empty_volume() {
    let mut img = fat16();
    let (kind, used) = used_ranges(img.len() as u64, &mut reader(&img)).unwrap();
    assert_eq!(kind, FsKind::Fat16);
    assert_eq!(used, vec![(0, FAT_DATA)]);
    assert_eq!(has_files(&mut reader(&img)), Some(false));

    // Volume label, .fseventsd (cluster 2), an empty .Trashes (cluster 3).
    fat_entry(&mut img, FAT_ROOT, b"TEST       ", 0x08, 0);
    fat_long(&mut img, FAT_ROOT + 32, ".fseventsd");
    fat_entry(&mut img, FAT_ROOT + 64, b"FSEVEN~1   ", 0x10, 2);
    fat_long(&mut img, FAT_ROOT + 96, ".Trashes");
    fat_entry(&mut img, FAT_ROOT + 128, b"TRASHE~1   ", 0x10, 3);
    fat_set(&mut img, 2, 0xFFFF);
    fat_set(&mut img, 3, 0xFFFF);
    let trash = FAT_DATA as usize + 2048;
    fat_entry(&mut img, trash, b".          ", 0x10, 3);
    fat_entry(&mut img, trash + 32, b"..         ", 0x10, 0);
    let (_, used) = used_ranges(img.len() as u64, &mut reader(&img)).unwrap();
    assert_eq!(used, vec![(0, FAT_DATA + 2 * 2048)]);
    assert_eq!(has_files(&mut reader(&img)), Some(false));

    // A file in the trash counts.
    fat_entry(&mut img, trash + 64, b"OLD     TXT", 0x20, 0);
    assert_eq!(has_files(&mut reader(&img)), Some(true));
    img[trash + 64] = 0xE5; // deleted again
    assert_eq!(has_files(&mut reader(&img)), Some(false));

    // A file far out (cluster 100, two clusters long).
    fat_entry(&mut img, FAT_ROOT + 160, b"DATA    BIN", 0x20, 100);
    fat_set(&mut img, 100, 101);
    fat_set(&mut img, 101, 0xFFFF);
    let (_, used) = used_ranges(img.len() as u64, &mut reader(&img)).unwrap();
    let file = FAT_DATA + 98 * 2048;
    assert_eq!(
        used,
        vec![(0, FAT_DATA + 2 * 2048), (file, file + 2 * 2048)]
    );
    assert_eq!(has_files(&mut reader(&img)), Some(true));
}

#[test]
fn unreadable_structures_are_errors_not_empty() {
    let mut img = fat16();
    // A root entry pointing to a folder outside the volume.
    fat_long(&mut img, FAT_ROOT, ".Trashes");
    fat_entry(&mut img, FAT_ROOT + 32, b"TRASHE~1   ", 0x10, 60_000);
    assert_eq!(has_files(&mut reader(&img)), None);
    // Zeros: no file system.
    let zeros = vec![0u8; 1 << 20];
    assert!(used_ranges(zeros.len() as u64, &mut reader(&zeros)).is_err());
    assert_eq!(has_files(&mut reader(&zeros)), None);
}

/// A small exFAT volume: 512-byte sectors, 8 per cluster (4 KiB), FAT
/// at sector 128 (8 sectors), heap at sector 256, 1,000 clusters.
/// Cluster 2: the bitmap; 3: the root directory.
fn exfat() -> Vec<u8> {
    let heap = 256 * 512;
    let mut img = vec![0u8; heap + 1000 * 4096];
    let b = &mut img[..512];
    b[0] = 0xEB;
    b[3..11].copy_from_slice(b"EXFAT   ");
    b[80..84].copy_from_slice(&128u32.to_le_bytes());
    b[84..88].copy_from_slice(&8u32.to_le_bytes());
    b[88..92].copy_from_slice(&256u32.to_le_bytes());
    b[92..96].copy_from_slice(&1000u32.to_le_bytes());
    b[96..100].copy_from_slice(&3u32.to_le_bytes());
    b[108] = 9;
    b[109] = 3;
    b[110] = 1;
    b[510] = 0x55;
    b[511] = 0xAA;
    let fat = 128 * 512;
    for (c, v) in [(2u32, 0xFFFF_FFFFu32), (3, 0xFFFF_FFFF)] {
        let at = fat + c as usize * 4;
        img[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    // Bitmap: clusters 2 and 3 in use.
    img[heap] = 0b11;
    let root = heap + 4096;
    img[root] = 0x81;
    img[root + 20..root + 24].copy_from_slice(&2u32.to_le_bytes());
    img[root + 24..root + 32].copy_from_slice(&125u64.to_le_bytes());
    img
}

/// A file entry set named `name` in the root (at entry slot `slot`).
fn exfat_file(img: &mut [u8], slot: usize, name: &str, dir: bool, first: u32) {
    let at = 256 * 512 + 4096 + slot * 32;
    let units: Vec<u16> = name.encode_utf16().collect();
    let e = &mut img[at..at + 96];
    e[0] = 0x85;
    e[1] = 2;
    e[4] = if dir { 0x10 } else { 0x20 };
    e[32] = 0xC0;
    e[33] = 3; // allocation possible, no FAT chain
    e[35] = units.len() as u8;
    e[52..56].copy_from_slice(&first.to_le_bytes());
    e[56..64].copy_from_slice(&4096u64.to_le_bytes());
    e[64] = 0xC1;
    for (i, u) in units.iter().enumerate() {
        e[66 + 2 * i..68 + 2 * i].copy_from_slice(&u.to_le_bytes());
    }
}

#[test]
fn exfat_uses_its_bitmap_and_knows_an_empty_volume() {
    let mut img = exfat();
    let heap: u64 = 256 * 512;
    let (kind, used) = used_ranges(img.len() as u64, &mut reader(&img)).unwrap();
    assert_eq!(kind, FsKind::Exfat);
    assert_eq!(used, vec![(0, heap + 2 * 4096)]);
    assert_eq!(has_files(&mut reader(&img)), Some(false));
    // System folders don't count; an empty trash folder (cluster 10)
    // neither.
    exfat_file(&mut img, 1, ".fseventsd", true, 9);
    exfat_file(&mut img, 4, ".Trashes", true, 10);
    // Clusters 9 and 10: bits 7 and 8.
    img[heap as usize] |= 0x80;
    img[heap as usize + 1] = 1;
    let (_, used) = used_ranges(img.len() as u64, &mut reader(&img)).unwrap();
    assert_eq!(
        used,
        vec![(0, heap + 2 * 4096), (heap + 7 * 4096, heap + 9 * 4096)]
    );
    assert_eq!(has_files(&mut reader(&img)), Some(false));
    // A file does.
    exfat_file(&mut img, 7, "notes.txt", false, 20);
    assert_eq!(has_files(&mut reader(&img)), Some(true));
}
