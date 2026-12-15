//! The FAT32 formatter, checked against an image kept in memory (sparse:
//! only written sectors are stored): the layout follows the FAT
//! specification, and core's own readers (`probe::parse_fat`,
//! `alloc::has_files`, `alloc::used_ranges`) see an empty FAT32 volume.

use std::collections::BTreeMap;

use super::*;
use crate::probe;
use crate::FsKind;

/// A partition image in memory: sectors never written read as zeros.
struct Image {
    sector: u64,
    size: u64,
    data: BTreeMap<u64, Vec<u8>>,
}

impl Image {
    fn new(size: u64, sector: u64) -> Image {
        Image {
            sector,
            size,
            data: BTreeMap::new(),
        }
    }

    fn apply(&mut self, writes: &[Write]) {
        for w in writes {
            assert!(w.offset + w.data.len() <= self.size, "write past the end");
            assert_eq!(w.offset % self.sector, 0, "unaligned write");
            assert_eq!(w.data.len() % self.sector, 0, "partial sector");
            let first = w.offset / self.sector;
            let n = w.data.len() / self.sector;
            match &w.data {
                Data::Zeros(_) => {
                    let keys: Vec<u64> =
                        self.data.range(first..first + n).map(|(k, _)| *k).collect();
                    for k in keys {
                        self.data.remove(&k);
                    }
                }
                Data::Bytes(b) => {
                    for i in 0..n {
                        let s = self.sector as usize;
                        self.data
                            .insert(first + i, b[i as usize * s..(i as usize + 1) * s].to_vec());
                    }
                }
            }
        }
    }

    fn read(&self, at: u64, n: usize) -> Result<Vec<u8>, String> {
        if at + n as u64 > self.size {
            return Err("beyond the partition".into());
        }
        let mut out = vec![0u8; n];
        let s = self.sector;
        let mut pos = at;
        while pos < at + n as u64 {
            let idx = pos / s;
            let within = (pos % s) as usize;
            let take = ((s as usize - within) as u64).min(at + n as u64 - pos) as usize;
            if let Some(sec) = self.data.get(&idx) {
                let o = (pos - at) as usize;
                out[o..o + take].copy_from_slice(&sec[within..within + take]);
            }
            pos += take as u64;
        }
        Ok(out)
    }

    fn u32_at(&self, at: u64) -> u32 {
        u32::from_le_bytes(self.read(at, 4).unwrap().try_into().unwrap())
    }
}

fn volume(label: &str) -> Volume<'_> {
    Volume {
        label,
        serial: 0x1234_ABCD,
        hidden_sectors: 2048,
        made: 1_797_338_096, // 2026-12-15 12:34:56 UTC
    }
}

const GIB: u64 = 1024 * MIB;

/// Formats `size` bytes and checks everything the specification and
/// Windows need.
fn check_volume(size: u64, sector: u64, label: &str, cluster: u64) -> Image {
    let (l, writes) = format(size, sector, &volume(label)).unwrap();
    assert_eq!(l.cluster_size(), cluster, "cluster size for {size}");
    let mut img = Image::new(size, sector);
    img.apply(&writes);
    // The boot sector is written last.
    assert_eq!(writes.last().unwrap().offset, 0);

    // Layout rules.
    assert!(l.reserved >= 32);
    assert_eq!(
        l.data_start() % l.sectors_per_cluster,
        0,
        "data on a cluster boundary"
    );
    assert!(l.clusters >= MIN_CLUSTERS && l.clusters <= MAX_CLUSTERS);
    assert!(
        l.fat_sectors * sector >= (l.clusters + 2) * 4,
        "the FAT covers every cluster"
    );
    // Slightly larger is allowed (the specification's own formula
    // overestimates too): a few sectors, never more.
    assert!(
        l.fat_sectors * sector - (l.clusters + 2) * 4 < 8 * sector,
        "the FAT is no larger than needed"
    );
    assert!(l.data_start() + l.clusters * l.sectors_per_cluster <= l.total_sectors);
    assert!(l.total_sectors <= u64::from(u32::MAX));

    // Boot sector fields.
    let boot = img.read(0, sector as usize).unwrap();
    assert_eq!(&boot[0..3], &[0xEB, 0x58, 0x90]);
    assert_eq!(u16::from_le_bytes([boot[11], boot[12]]) as u64, sector);
    assert_eq!(boot[13] as u64, l.sectors_per_cluster);
    assert_eq!(u16::from_le_bytes([boot[14], boot[15]]) as u64, l.reserved);
    assert_eq!(boot[16], 2);
    assert_eq!(
        u16::from_le_bytes([boot[17], boot[18]]),
        0,
        "no fixed root on FAT32"
    );
    assert_eq!(u16::from_le_bytes([boot[19], boot[20]]), 0);
    assert_eq!(u16::from_le_bytes([boot[22], boot[23]]), 0);
    assert_eq!(img.u32_at(28), 2048, "hidden sectors");
    assert_eq!(u64::from(img.u32_at(32)), l.total_sectors);
    assert_eq!(u64::from(img.u32_at(36)), l.fat_sectors);
    assert_eq!(img.u32_at(44), 2, "root cluster");
    assert_eq!(u16::from_le_bytes([boot[48], boot[49]]), 1, "FSInfo");
    assert_eq!(u16::from_le_bytes([boot[50], boot[51]]), 6, "backup boot");
    assert_eq!(boot[66], 0x29);
    assert_eq!(img.u32_at(67), 0x1234_ABCD);
    let want = if label.is_empty() {
        "NO NAME    ".to_string()
    } else {
        format!("{label:<11}")
    };
    assert_eq!(&boot[71..82], want.as_bytes());
    assert_eq!(&boot[82..90], b"FAT32   ");
    assert_eq!(&boot[510..512], &[0x55, 0xAA]);
    // The backup is the same.
    assert_eq!(img.read(6 * sector, sector as usize).unwrap(), boot);

    // FSInfo and its backup.
    for at in [1, 7] {
        let base = at * sector;
        assert_eq!(img.u32_at(base), 0x4161_5252);
        assert_eq!(img.u32_at(base + 484), 0x6141_7272);
        assert_eq!(
            u64::from(img.u32_at(base + 488)),
            l.clusters - 1,
            "free clusters"
        );
        assert_eq!(img.u32_at(base + 492), 3, "next free");
        assert_eq!(img.u32_at(base + 508), 0xAA55_0000);
    }

    // Both FATs: media, clean, root directory one cluster; nothing else.
    for f in 0..2 {
        let fat = (l.reserved + f * l.fat_sectors) * sector;
        assert_eq!(img.u32_at(fat), 0x0FFF_FFF8);
        assert_eq!(img.u32_at(fat + 4), 0x0FFF_FFFF);
        assert_eq!(img.u32_at(fat + 8), 0x0FFF_FFFF);
        assert_eq!(img.u32_at(fat + 12), 0);
        assert_eq!(img.u32_at(fat + l.fat_sectors * sector - 4), 0);
    }

    // The root directory: only the label.
    let root = img
        .read(l.data_start() * sector, l.cluster_size() as usize)
        .unwrap();
    if label.is_empty() {
        assert!(root.iter().all(|&b| b == 0));
    } else {
        assert_eq!(&root[0..11], want.as_bytes());
        assert_eq!(root[11], 0x08);
        assert!(root[32..].iter().all(|&b| b == 0));
    }

    // Core's own readers see an empty FAT32 volume.
    let head = img.read(0, probe::PROBE_LEN).unwrap();
    let info = probe::parse_fat(&head).expect("a FAT boot sector");
    assert_eq!(info.kind, FsKind::Fat32);
    assert_eq!(info.cluster_size, cluster);
    assert_eq!(info.size, l.total_sectors * sector);
    assert_eq!(probe::detect_fs(&head), Some(FsKind::Fat32));
    let mut rd = |at: u64, n: usize| img.read(at, n);
    assert_eq!(crate::alloc::has_files(&mut rd), Some(false));
    let (kind, used) = crate::alloc::used_ranges(size, &mut rd).unwrap();
    assert_eq!(kind, FsKind::Fat32);
    let used_bytes: u64 = used.iter().map(|(_, n)| n).sum();
    assert!(used_bytes <= (l.data_start() + l.sectors_per_cluster) * sector + 8 * MIB);
    img
}

#[test]
fn small_volumes_get_4_kib_clusters_and_stay_resizable() {
    let img = check_volume(300 * MIB, 512, "DATA", 4096);
    let head = img.read(0, probe::PROBE_LEN).unwrap();
    assert!(probe::fat_resizable(&probe::parse_fat(&head).unwrap()));
}

#[test]
fn cluster_sizes_follow_windows_table() {
    assert_eq!(cluster_size_for(200 * MIB), 512);
    assert_eq!(cluster_size_for(260 * MIB), 512);
    assert_eq!(cluster_size_for(261 * MIB), 4096);
    assert_eq!(cluster_size_for(8 * GIB), 4096);
    assert_eq!(cluster_size_for(8 * GIB + MIB), 8192);
    assert_eq!(cluster_size_for(16 * GIB + MIB), 16384);
    assert_eq!(cluster_size_for(32 * GIB), 16384);
    assert_eq!(cluster_size_for(32 * GIB + MIB), 32768);
    assert_eq!(cluster_size_for(2048 * GIB), 32768);
}

#[test]
fn volumes_over_32_gb_as_windows_refuses_them() {
    check_volume(40 * GIB, 512, "BIG FAT", 32768);
    check_volume(100 * GIB + 7 * MIB, 512, "", 32768);
}

#[test]
fn the_largest_fat32_is_2_tib_with_512_byte_sectors() {
    check_volume(MAX_SIZE, 512, "MAX", 32768);
    let e = layout(2 * 1024 * GIB, 512).unwrap_err();
    assert!(e.contains("at most"), "{e}");
    assert_eq!(MAX_SIZE, crate::ops::NewFs::Fat32.max_size());
    assert!(MAX_SIZE / 512 <= u64::from(u32::MAX));
}

#[test]
fn four_kib_sectors() {
    check_volume(40 * GIB, 4096, "AF", 32768);
    check_volume(300 * MIB, 4096, "", 4096);
}

#[test]
fn too_few_clusters_is_not_fat32() {
    let e = layout(30 * MIB, 512).unwrap_err();
    assert!(e.contains("too small"), "{e}");
}

#[test]
fn labels_are_checked() {
    assert!(format(40 * GIB, 512, &volume("TWELVE CHARS")).is_err());
    assert!(format(40 * GIB, 512, &volume("ÄPFEL")).is_err());
}

#[test]
fn every_write_stays_inside_the_partition() {
    for size in [300 * MIB, 40 * GIB + 512, MAX_SIZE] {
        let (_, w) = format(size, 512, &volume("X")).unwrap();
        for x in &w {
            assert!(x.offset + x.data.len() <= size);
        }
    }
}

#[test]
fn dos_dates() {
    // 2026-12-15 12:34:56 UTC.
    let (date, time) = dos_stamp(1_797_338_096);
    assert_eq!(date, ((2026 - 1980) << 9) | (12 << 5) | 15);
    assert_eq!(time, (12 << 11) | (34 << 5) | (56 / 2));
    // Before 1980: 1980-01-01.
    assert_eq!(dos_stamp(0).0, (1 << 5) | 1);
}
