//! Our own FAT32 formatter, for what Windows refuses: `Format-Volume`
//! makes FAT32 only up to 32 GB, while FAT32 itself goes up to 2 TiB with
//! 512-byte sectors. Pure: [`format`] returns the writes, each inside the
//! partition (offsets from its first byte); `disk-io` writes them
//! (`fusabit-write-table fat32`), and nothing else.
//!
//! Follows Microsoft's FAT specification (fatgen103, "FAT: General
//! Overview of On-Disk Format" 1.03): cluster size by volume size as
//! Windows' format chooses it (`DskTableFAT32`), 32 reserved sectors
//! (more only to start the data area on a cluster boundary), two FATs,
//! the FSInfo sector at 1 and the backup boot sector at 6 (its FSInfo
//! at 7), root directory in cluster 2, and the FAT size computed so the
//! FATs exactly cover every cluster. A quick format: the reserved area,
//! both FATs and the root directory cluster are written; data clusters
//! are not.

use crate::units::MIB;

const GIB: u64 = 1024 * MIB;

/// The most sectors a FAT32 volume can count (32-bit total sectors).
const MAX_SECTORS: u64 = u32::MAX as u64;
/// FAT32 needs at least this many clusters (fewer is FAT16).
pub const MIN_CLUSTERS: u64 = 65_525;
/// The most clusters a FAT32 FAT can address (28-bit entries, minus the
/// reserved values at the top).
pub const MAX_CLUSTERS: u64 = 0x0FFF_FFF5 - 2;
const RESERVED: u64 = 32;
const FATS: u64 = 2;
const FSINFO: u64 = 1;
const BACKUP: u64 = 6;
const ROOT_CLUSTER: u32 = 2;

/// Where everything goes, in sectors from the partition's start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub sector: u64,
    pub sectors_per_cluster: u64,
    pub reserved: u64,
    pub fat_sectors: u64,
    pub total_sectors: u64,
    pub clusters: u64,
}

impl Layout {
    pub fn cluster_size(&self) -> u64 {
        self.sector * self.sectors_per_cluster
    }
    /// First sector of the data area (cluster 2).
    pub fn data_start(&self) -> u64 {
        self.reserved + FATS * self.fat_sectors
    }
}

/// The cluster size Windows' format chooses for a FAT32 volume of `size`
/// bytes (fatgen103 `DskTableFAT32`, in bytes rather than 512-byte
/// sectors): 512 bytes up to 260 MB, 4 KiB up to 8 GiB, 8 KiB up to
/// 16 GiB, 16 KiB up to 32 GiB, 32 KiB above.
pub fn cluster_size_for(size: u64) -> u64 {
    match size {
        s if s <= 532_480 * 512 => 512,
        s if s <= 8 * GIB => 4096,
        s if s <= 16 * GIB => 8192,
        s if s <= 32 * GIB => 16384,
        _ => 32768,
    }
}

/// The layout for a partition of `size` bytes on a disk with `sector`-byte
/// sectors. Refuses what FAT32 can't be: fewer than [`MIN_CLUSTERS`]
/// clusters, more than 2^32 - 1 sectors (2 TiB with 512-byte sectors), or
/// more than [`MAX_CLUSTERS`].
pub fn layout(size: u64, sector: u64) -> Result<Layout, String> {
    if !(512..=4096).contains(&sector) || !sector.is_power_of_two() {
        return Err(format!(
            "{sector}-byte sectors are not supported for FAT32."
        ));
    }
    let total = size / sector;
    if total > MAX_SECTORS {
        return Err(format!(
            "FAT32 can be at most {} on this disk (2^32 - 1 sectors of {sector} bytes); this partition has {}.",
            crate::units::format_bytes(MAX_SECTORS * sector),
            crate::units::format_bytes(size)
        ));
    }
    let spc = (cluster_size_for(size) / sector).max(1);
    // The FAT must hold an entry for clusters 0 and 1 and every cluster;
    // more FAT means fewer clusters, so grow it until it fits.
    let clusters_with = |reserved: u64, fat: u64| total.saturating_sub(reserved + FATS * fat) / spc;
    let fits = |fat: u64| ((clusters_with(RESERVED, fat) + 2) * 4).div_ceil(sector) <= fat;
    // The smallest FAT that fits: fitting only gets easier as it grows
    // (fewer clusters), so a binary search finds it.
    let (mut lo, mut hi) = (1u64, ((total / spc + 2) * 4).div_ceil(sector).max(1));
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if fits(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let fat = lo;
    // The data area starts on a cluster boundary (the partition itself
    // starts on a whole MiB): more reserved sectors, never fewer.
    let mut reserved = RESERVED;
    let rem = (reserved + FATS * fat) % spc;
    if rem != 0 {
        reserved += spc - rem;
    }
    let clusters = clusters_with(reserved, fat);
    if clusters < MIN_CLUSTERS {
        return Err(format!(
            "This partition is too small for FAT32: {} would give {clusters} clusters of {} (FAT32 needs at least {MIN_CLUSTERS}).",
            crate::units::format_bytes(size),
            crate::units::format_bytes(spc * sector)
        ));
    }
    if clusters > MAX_CLUSTERS {
        return Err("This partition is too large for FAT32.".into());
    }
    Ok(Layout {
        sector,
        sectors_per_cluster: spc,
        reserved,
        fat_sectors: fat,
        total_sectors: total,
        clusters,
    })
}

/// One write of the format: bytes, or that many zero bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Data {
    Bytes(Vec<u8>),
    Zeros(u64),
}

impl Data {
    pub fn len(&self) -> u64 {
        match self {
            Data::Bytes(b) => b.len() as u64,
            Data::Zeros(n) => *n,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A write at `offset` bytes from the partition's start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Write {
    pub offset: u64,
    pub data: Data,
}

/// What the new volume is called and when it was made.
#[derive(Debug, Clone)]
pub struct Volume<'a> {
    /// Already checked and normalised (`NewFs::Fat32.normalise_name`):
    /// capitals, at most 11 characters; empty for no name.
    pub label: &'a str,
    /// The volume serial number.
    pub serial: u32,
    /// The partition's start in sectors ("hidden sectors"); larger than
    /// 32 bits is stored as its low 32 bits, which nothing reads.
    pub hidden_sectors: u64,
    /// Seconds since 1970 (UTC), for the label's directory entry.
    pub made: u64,
}

/// The 11 bytes of a FAT label, padded with spaces; "NO NAME" for none.
fn label_bytes(label: &str) -> Result<[u8; 11], String> {
    let mut out = [b' '; 11];
    let src = if label.is_empty() { "NO NAME" } else { label };
    if src.len() > 11 || !src.is_ascii() {
        return Err(format!(
            "“{label}” is not a FAT label (at most 11 ASCII characters)."
        ));
    }
    out[..src.len()].copy_from_slice(src.as_bytes());
    Ok(out)
}

/// A DOS date and time (local time is unknown here: UTC).
pub fn dos_stamp(unix: u64) -> (u16, u16) {
    let days = unix / 86_400;
    let secs = unix % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let y = y.clamp(1980, 2107);
    let date = (((y - 1980) as u16) << 9) | ((m as u16) << 5) | d as u16;
    let time = (((secs / 3600) as u16) << 11)
        | ((((secs / 60) % 60) as u16) << 5)
        | ((secs % 60) / 2) as u16;
    (date, time)
}

fn put16(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 2].copy_from_slice(&(v as u16).to_le_bytes());
}
fn put32(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
}

/// The boot sector (and its backup).
fn boot_sector(l: &Layout, v: &Volume, label: &[u8; 11]) -> Vec<u8> {
    let mut b = vec![0u8; l.sector as usize];
    // Jump over the BPB to the boot code at 0x5A.
    b[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    b[3..11].copy_from_slice(b"MSWIN4.1");
    put16(&mut b, 11, l.sector);
    b[13] = l.sectors_per_cluster as u8;
    put16(&mut b, 14, l.reserved);
    b[16] = FATS as u8;
    // Root entries and 16-bit sizes: 0 on FAT32.
    b[21] = 0xF8; // fixed disk
    put16(&mut b, 24, 63); // sectors per track (CHS, unused)
    put16(&mut b, 26, 255); // heads (CHS, unused)
    put32(&mut b, 28, v.hidden_sectors & 0xFFFF_FFFF);
    put32(&mut b, 32, l.total_sectors);
    put32(&mut b, 36, l.fat_sectors);
    put16(&mut b, 40, 0); // both FATs mirrored
    put16(&mut b, 42, 0); // version 0.0
    put32(&mut b, 44, u64::from(ROOT_CLUSTER));
    put16(&mut b, 48, FSINFO);
    put16(&mut b, 50, BACKUP);
    b[64] = 0x80; // drive number
    b[66] = 0x29; // the next three fields are present
    put32(&mut b, 67, u64::from(v.serial));
    b[71..82].copy_from_slice(label);
    b[82..90].copy_from_slice(b"FAT32   ");
    // Not bootable: the code at 0x5A only halts.
    b[90..94].copy_from_slice(&[0xFA, 0xF4, 0xEB, 0xFD]);
    b[510] = 0x55;
    b[511] = 0xAA;
    b
}

fn fsinfo_sector(l: &Layout) -> Vec<u8> {
    let mut b = vec![0u8; l.sector as usize];
    put32(&mut b, 0, 0x4161_5252);
    put32(&mut b, 484, 0x6141_7272);
    // Every cluster but the root directory's is free; the next free one
    // is the one after it.
    put32(&mut b, 488, l.clusters - 1);
    put32(&mut b, 492, u64::from(ROOT_CLUSTER) + 1);
    put32(&mut b, 508, 0xAA55_0000);
    b
}

/// Sector 2 (and its backup 8): Windows' format ends it with the boot
/// signature too.
fn third_sector(l: &Layout) -> Vec<u8> {
    let mut b = vec![0u8; l.sector as usize];
    b[510] = 0x55;
    b[511] = 0xAA;
    b
}

/// The writes that make an empty FAT32 volume of `size` bytes, in order:
/// everything is zeroed and filled first, the boot sector last, so an
/// interrupted format never looks like a valid volume. The last 64 KiB
/// of the partition are zeroed too (another file system's backup boot
/// sector there, such as NTFS's, would confuse tools).
pub fn format(size: u64, sector: u64, v: &Volume) -> Result<(Layout, Vec<Write>), String> {
    let l = layout(size, sector)?;
    let label = label_bytes(v.label)?;
    let s = l.sector;
    let at = |sectors: u64| sectors * s;
    let mut w = Vec::new();
    let zero = |offset: u64, len: u64| Write {
        offset,
        data: Data::Zeros(len),
    };
    let bytes = |offset: u64, b: Vec<u8>| Write {
        offset,
        data: Data::Bytes(b),
    };
    // The reserved area (old boot sectors, exFAT's boot region), both
    // FATs and the root directory's cluster: zeros first.
    w.push(zero(0, at(l.data_start()) + l.cluster_size()));
    let tail = (64 * 1024).min(size / s * s);
    let tail_at = (size / s * s) - tail;
    if tail_at > at(l.data_start()) + l.cluster_size() {
        w.push(zero(tail_at, tail));
    }
    // FAT entries 0 and 1 (media byte, clean shutdown, no errors) and 2
    // (the root directory: one cluster, end of chain), in both FATs.
    let mut fat0 = vec![0u8; s as usize];
    put32(&mut fat0, 0, 0x0FFF_FFF8);
    put32(&mut fat0, 4, 0x0FFF_FFFF);
    put32(&mut fat0, 8, 0x0FFF_FFFF);
    for f in 0..FATS {
        w.push(bytes(at(l.reserved + f * l.fat_sectors), fat0.clone()));
    }
    // The label's entry in the root directory (Explorer shows that one).
    if !v.label.is_empty() {
        let (date, time) = dos_stamp(v.made);
        let mut e = vec![0u8; 32];
        e[0..11].copy_from_slice(&label);
        e[11] = 0x08; // volume label
        put16(&mut e, 22, u64::from(time));
        put16(&mut e, 24, u64::from(date));
        let mut sec = vec![0u8; s as usize];
        sec[..32].copy_from_slice(&e);
        w.push(bytes(at(l.data_start()), sec));
    }
    let boot = boot_sector(&l, v, &label);
    let info = fsinfo_sector(&l);
    let third = third_sector(&l);
    w.push(bytes(at(BACKUP), boot.clone()));
    w.push(bytes(at(BACKUP + 1), info.clone()));
    w.push(bytes(at(BACKUP + 2), third.clone()));
    w.push(bytes(at(FSINFO), info));
    w.push(bytes(at(2), third));
    w.push(bytes(0, boot));
    debug_assert!(w.iter().all(|x| x.offset + x.data.len() <= size));
    Ok((l, w))
}

/// The largest FAT32 we make: 2 TiB (with 512-byte sectors, the most
/// FAT32 can count, rounded down to whole MiB).
pub const MAX_SIZE: u64 = MAX_SECTORS * 512 / MIB * MIB;

#[cfg(test)]
#[path = "fat32_tests.rs"]
mod tests;
