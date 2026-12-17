//! Recognising ext2/3/4, NTFS and FAT from their on-disk structures, and
//! reading what the bundled tools report about them. Pure: `disk-io`
//! reads the bytes and runs the read-only tools, and passes them here.

use crate::units::MIB;
use crate::{FsKind, ResizeLimits};

/// Bytes `disk-io` reads from the start of a partition: enough for the
/// NTFS boot sector (offset 0) and the ext superblock (offset 1024).
pub const PROBE_LEN: usize = 4096;

/// What an ext superblock says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtInfo {
    pub kind: FsKind,
    pub label: Option<String>,
    pub block_size: u64,
    pub blocks: u64,
    pub free_blocks: u64,
}

impl ExtInfo {
    pub fn size(&self) -> u64 {
        self.blocks * self.block_size
    }
    pub fn free(&self) -> u64 {
        self.free_blocks.min(self.blocks) * self.block_size
    }
}

fn u16_at(b: &[u8], at: usize) -> u64 {
    u16::from_le_bytes([b[at], b[at + 1]]) as u64
}
fn u32_at(b: &[u8], at: usize) -> u64 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as u64
}

const EXT_MAGIC: u64 = 0xEF53;
const COMPAT_HAS_JOURNAL: u64 = 0x4;
const INCOMPAT_EXTENTS: u64 = 0x40;
const INCOMPAT_64BIT: u64 = 0x80;
const INCOMPAT_FLEX_BG: u64 = 0x200;
const RO_COMPAT_HUGE_FILE: u64 = 0x8;
const RO_COMPAT_GDT_CSUM: u64 = 0x10;
const RO_COMPAT_DIR_NLINK: u64 = 0x20;
const RO_COMPAT_EXTRA_ISIZE: u64 = 0x40;
const RO_COMPAT_METADATA_CSUM: u64 = 0x400;

/// Reads an ext2/3/4 superblock from the first [`PROBE_LEN`] bytes of a
/// partition (the superblock starts at byte 1024).
pub fn parse_ext(start: &[u8]) -> Option<ExtInfo> {
    let sb = start.get(1024..2048)?;
    if u16_at(sb, 0x38) != EXT_MAGIC {
        return None;
    }
    let log = u32_at(sb, 0x18);
    if log > 6 {
        return None; // block sizes above 64 KiB don't exist
    }
    let block_size = 1024u64 << log;
    let (compat, incompat, ro) = (u32_at(sb, 0x5C), u32_at(sb, 0x60), u32_at(sb, 0x64));
    let wide = incompat & INCOMPAT_64BIT != 0;
    let hi = |at: usize| if wide { u32_at(sb, at) << 32 } else { 0 };
    let blocks = u32_at(sb, 0x04) | hi(0x150);
    let free_blocks = u32_at(sb, 0x0C) | hi(0x158);
    if blocks == 0 {
        return None;
    }
    let ext4_incompat = INCOMPAT_EXTENTS | INCOMPAT_64BIT | INCOMPAT_FLEX_BG;
    let ext4_ro = RO_COMPAT_HUGE_FILE
        | RO_COMPAT_GDT_CSUM
        | RO_COMPAT_DIR_NLINK
        | RO_COMPAT_EXTRA_ISIZE
        | RO_COMPAT_METADATA_CSUM;
    let kind = if incompat & ext4_incompat != 0 || ro & ext4_ro != 0 {
        FsKind::Ext4
    } else if compat & COMPAT_HAS_JOURNAL != 0 {
        FsKind::Ext3
    } else {
        FsKind::Ext2
    };
    let raw = &sb[0x78..0x88];
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let label = String::from_utf8_lossy(&raw[..end]).trim().to_string();
    Some(ExtInfo {
        kind,
        label: (!label.is_empty()).then_some(label),
        block_size,
        blocks,
        free_blocks,
    })
}

/// True if the partition starts with an NTFS boot sector.
pub fn is_ntfs(start: &[u8]) -> bool {
    start.len() >= 512 && &start[3..11] == b"NTFS    " && start[510] == 0x55 && start[511] == 0xAA
}

/// The file system that really is at the start of a partition (its first
/// [`PROBE_LEN`] bytes), by its own signature, whatever macOS reports or
/// the partition type says. `None`: nothing we recognise (e.g. zeros).
/// Apply uses it to check every step's result.
pub fn detect_fs(start: &[u8]) -> Option<FsKind> {
    if let Some(ext) = parse_ext(start) {
        return Some(ext.kind);
    }
    if is_ntfs(start) {
        return Some(FsKind::Ntfs);
    }
    let boot = start.get(..512)?;
    let signed = boot[510] == 0x55 && boot[511] == 0xAA;
    if signed && &boot[3..11] == b"EXFAT   " {
        return Some(FsKind::Exfat);
    }
    // APFS container superblock (block 0), HFS+/HFSX volume header (1024).
    if start.get(32..36) == Some(b"NXSB") {
        return Some(FsKind::Apfs);
    }
    if matches!(start.get(1024..1026), Some(b"H+" | b"HX")) {
        return Some(FsKind::HfsPlus);
    }
    parse_fat(start).map(|f| f.kind)
}

/// How many bytes of its partition the file system at its start says it
/// covers, read from its first [`PROBE_LEN`] bytes: ext (blocks), NTFS
/// (sectors plus the backup boot sector after them), exFAT
/// (VolumeLength), HFS+ (total blocks) and FAT (total sectors). The table
/// writer refuses to make a partition smaller than this: a file system is
/// always shrunk before its table entry. `None`: none of these.
pub fn fs_size(start: &[u8]) -> Option<(FsKind, u64)> {
    if let Some(ext) = parse_ext(start) {
        return Some((ext.kind, ext.size()));
    }
    let boot = start.get(..512)?;
    if is_ntfs(start) {
        let sector = u16_at(boot, 0x0B);
        let sectors = u64::from_le_bytes(boot[0x28..0x30].try_into().ok()?);
        return Some((FsKind::Ntfs, sectors.checked_add(1)?.checked_mul(sector)?));
    }
    if boot[510] == 0x55 && boot[511] == 0xAA && &boot[3..11] == b"EXFAT   " {
        let length = u64::from_le_bytes(boot[0x48..0x50].try_into().ok()?);
        let shift = u32::from(boot[0x6C]);
        if !(9..=12).contains(&shift) {
            return None;
        }
        return Some((FsKind::Exfat, length.checked_mul(1 << shift)?));
    }
    if matches!(start.get(1024..1026), Some(b"H+" | b"HX")) {
        let h = start.get(1024..1024 + 0x30)?;
        let be = |at: usize| u32::from_be_bytes(h[at..at + 4].try_into().unwrap()) as u64;
        return Some((FsKind::HfsPlus, be(0x28) * be(0x2C)));
    }
    parse_fat(start).map(|f| (f.kind, f.size))
}

/// The minimum size from `resize2fs -P` ("Estimated minimum size of the
/// filesystem: N", in file-system blocks), in bytes.
pub fn resize2fs_minimum(output: &str, block_size: u64) -> Option<u64> {
    output
        .lines()
        .find_map(|l| l.split_once("Estimated minimum size of the filesystem:"))
        .and_then(|(_, n)| n.trim().parse::<u64>().ok())
        .map(|blocks| blocks * block_size)
}

/// What `ntfsresize -i` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NtfsInfo {
    /// "Current volume size: N bytes".
    pub size: Option<u64>,
    /// "You might resize at N bytes": the smallest size.
    pub minimum: u64,
}

pub fn parse_ntfsresize_info(output: &str) -> Option<NtfsInfo> {
    let number_after = |key: &str| {
        output.lines().find_map(|l| {
            let rest = l.split_once(key)?.1.trim_start();
            rest.split_whitespace().next()?.parse::<u64>().ok()
        })
    };
    Some(NtfsInfo {
        size: number_after("Current volume size:"),
        minimum: number_after("You might resize at")?,
    })
}

/// What a FAT boot sector (BPB) says. Not exFAT (its BPB is zero).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FatInfo {
    /// FAT12, FAT16 or FAT32, by the number of clusters (as Microsoft
    /// defines it), not by any label.
    pub kind: FsKind,
    /// Bytes per cluster.
    pub cluster_size: u64,
    /// Size of the file system in bytes.
    pub size: u64,
    /// Bytes per sector.
    pub sector_size: u64,
    /// Sectors before the first FAT.
    pub reserved_sectors: u64,
    /// Number of FATs (2 as a rule).
    pub fats: u64,
    /// Entries of the FAT12/16 root directory (0 on FAT32).
    pub root_entries: u64,
}

/// Reads the FAT boot sector at the start of a partition.
pub fn parse_fat(start: &[u8]) -> Option<FatInfo> {
    let b = start.get(..512)?;
    if b[510] != 0x55 || b[511] != 0xAA || !matches!(b[0], 0xEB | 0xE9) {
        return None;
    }
    let sector = u16_at(b, 11);
    let per_cluster = b[13] as u64;
    let reserved = u16_at(b, 14);
    let fats = b[16] as u64;
    let root_entries = u16_at(b, 17);
    let total = match u16_at(b, 19) {
        0 => u32_at(b, 32),
        n => n,
    };
    let fat_size = match u16_at(b, 22) {
        0 => u32_at(b, 36),
        n => n,
    };
    if !matches!(sector, 512 | 1024 | 2048 | 4096)
        || !per_cluster.is_power_of_two()
        || per_cluster > 128
        || reserved == 0
        || fats == 0
        || fat_size == 0
        || total == 0
    {
        return None;
    }
    let root_sectors = (root_entries * 32).div_ceil(sector);
    let data = total.checked_sub(reserved + fats * fat_size + root_sectors)?;
    let clusters = data / per_cluster;
    if clusters == 0 {
        return None;
    }
    let kind = fat_kind_of_clusters(clusters);
    Some(FatInfo {
        kind,
        cluster_size: sector * per_cluster,
        size: total * sector,
        sector_size: sector,
        reserved_sectors: reserved,
        fats,
        root_entries,
    })
}

/// "Min size: N" from `fatresize -i`: the bytes the file system's data
/// needs (it may count on a FAT16/FAT32 conversion we never make, so it
/// is only the space in use; [`fat_limits`] adds the type's own bounds).
pub fn parse_fatresize_minimum(output: &str) -> Option<u64> {
    output
        .lines()
        .find_map(|l| l.strip_prefix("Min size:"))
        .and_then(|n| n.trim().parse().ok())
}

/// Smallest cluster size libparted resizes with: FAT16 1 KiB, FAT32 4 KiB.
fn fat_min_cluster_size(kind: FsKind) -> Option<u64> {
    match kind {
        FsKind::Fat16 => Some(1024),
        FsKind::Fat32 => Some(4096),
        _ => None,
    }
}

/// The fewest clusters libparted accepts after a resize without changing
/// the FAT type: FAT16 32,760 (half its most), FAT32 65,520.
fn fat_min_clusters(kind: FsKind) -> Option<u64> {
    match kind {
        FsKind::Fat16 => Some(0xfff0 / 2),
        FsKind::Fat32 => Some(0xfff0),
        _ => None,
    }
}

/// Whether fatresize can change this FAT's size: FAT16 or FAT32 with
/// clusters of at least libparted's smallest (it keeps or halves them,
/// never enlarges them).
pub fn fat_resizable(info: &FatInfo) -> bool {
    fat_min_cluster_size(info.kind).is_some_and(|c| info.cluster_size >= c)
}

/// The smallest size this FAT16/FAT32 file system can be resized to
/// without changing its type, computed from its own boot sector as
/// libparted does (`fat_calc_resize_sizes`): its reserved sectors (at
/// least libparted's: FAT32 32, FAT16 1), the FAT16 root directory, the
/// FATs for the fewest clusters it accepts, and those clusters at the
/// smallest size libparted halves this file system's clusters down to;
/// plus one of its own clusters for libparted's alignment, rounded up to a
/// whole MiB. `None` for other file systems.
pub fn fat_smallest(info: &FatInfo) -> Option<u64> {
    let clusters = fat_min_clusters(info.kind)?;
    let floor = fat_min_cluster_size(info.kind)?;
    // Halved down to libparted's smallest (a power of two of the sector).
    let mut cluster = info.cluster_size.max(floor);
    while cluster / 2 >= floor {
        cluster /= 2;
    }
    let sector = info.sector_size.max(512);
    let reserved = info
        .reserved_sectors
        .max(if info.kind == FsKind::Fat32 { 32 } else { 1 });
    let entry = if info.kind == FsKind::Fat32 { 4 } else { 2 };
    let fat_sectors = ((clusters + 2) * entry).div_ceil(sector);
    let root_sectors = (info.root_entries * 32).div_ceil(sector);
    let sectors = reserved + info.fats.max(1) * fat_sectors + root_sectors;
    let bytes = sectors * sector + clusters * cluster + info.cluster_size.max(cluster);
    Some(bytes.div_ceil(MIB) * MIB)
}

/// The FAT type a cluster count makes (as Microsoft defines it, and every
/// reader counts): FAT16 up to `ops::FAT16_MAX_CLUSTERS`.
pub fn fat_kind_of_clusters(clusters: u64) -> FsKind {
    match clusters {
        0..=4084 => FsKind::Fat12,
        4085..=crate::ops::FAT16_MAX_CLUSTERS => FsKind::Fat16,
        _ => FsKind::Fat32,
    }
}

/// The boot sector `diskutil eraseVolume` writes for a new FAT16 or FAT32
/// partition (tested on disk images: FAT32 32 reserved sectors, FAT16 one
/// and 512 root entries, two FATs, 512-byte sectors; clusters of at least
/// 4 KiB above 260 MiB for FAT32, 2 KiB from 16 MiB for FAT16).
pub fn fat_as_diskutil_makes(kind: FsKind) -> Option<FatInfo> {
    let (cluster_size, reserved_sectors, root_entries) = match kind {
        FsKind::Fat32 => (4096, 32, 0),
        FsKind::Fat16 => (2048, 1, 512),
        _ => return None,
    };
    Some(FatInfo {
        kind,
        cluster_size,
        size: 0,
        sector_size: 512,
        reserved_sectors,
        fats: 2,
        root_entries,
    })
}

/// FAT32 partitions `diskutil` makes with 512-byte clusters up to this
/// size (Microsoft's table: 4 KiB clusters above 260 MiB, tested on disk
/// images); fatresize can't resize those.
pub const FAT32_SMALL_CLUSTERS_UP_TO: u64 = 260 * MIB;

/// Resize limits of a FAT file system for fatresize, which keeps its type
/// and keeps or halves its cluster size, never enlarges it: `min` is the
/// space in use (`ops` adds headroom), `smallest` its own smallest size
/// ([`fat_smallest`]); `max` is the most clusters its type allows (FAT16
/// 65,520, FAT32 0x0FFFFFF0) of its current size, and at most 2 TiB for
/// FAT32 (our limit for creating it too). With clusters smaller than
/// libparted's minimum its size can't change, but it can still move:
/// `move_only`. `None` for FAT12.
pub fn fat_limits(info: &FatInfo, used: u64) -> Option<ResizeLimits> {
    fat_min_cluster_size(info.kind)?;
    if !fat_resizable(info) {
        return Some(ResizeLimits {
            min: info.size,
            max: info.size,
            smallest: None,
            move_only: true,
            cluster_size: Some(info.cluster_size),
            estimated: false,
        });
    }
    let max = match info.kind {
        FsKind::Fat16 => 0xfff0 * info.cluster_size,
        _ => (0x0fff_fff0 * info.cluster_size).min(2 * 1024 * 1024 * MIB),
    };
    Some(ResizeLimits {
        min: used.min(info.size),
        max: max.max(info.size),
        smallest: fat_smallest(info),
        move_only: false,
        cluster_size: Some(info.cluster_size),
        estimated: false,
    })
}

/// The smallest size of a partition on a physical disk whose file system
/// only root can read and macOS can't name (most likely ext2/3/4): the
/// smallest of the file systems it could be.
pub const UNREAD_SMALLEST: u64 = 40 * MIB;

/// Resize limits of a partition only root can read (a physical disk,
/// `Partition::details_need_admin`), estimated from what macOS reports
/// without administrator rights: the space in use and allocation block
/// size of a mounted volume (`statfs`), else nothing but its size. Marked
/// `estimated`: the helper reads the real limits at Apply and refuses a
/// step they don't allow, before writing anything.
///
/// FAT: a mounted volume's block size is its cluster size, so whether it
/// can only move is known; unmounted, clusters fatresize can resize are
/// assumed (the helper finds out at Apply). ext, NTFS and an unknown file system: at least
/// the space in use (0 when unknown) and their smallest size. `None` for
/// file systems whose limits macOS reports itself (APFS, HFS+) or that
/// can't be resized.
pub fn estimated_limits(p: &crate::Partition) -> Option<ResizeLimits> {
    let used = p.free_space.map_or(0, |f| p.size.saturating_sub(f));
    let mut limits = match p.fs {
        FsKind::Fat16 | FsKind::Fat32 => {
            let mut info = fat_as_diskutil_makes(p.fs)?;
            info.size = p.size;
            let known = p.fs_block_size.filter(|b| *b >= 512);
            info.cluster_size = known.unwrap_or(info.cluster_size);
            let mut l = fat_limits(&info, used)?;
            if known.is_none() {
                l.cluster_size = None;
            }
            l
        }
        FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4 | FsKind::Ntfs => limits(used, p.size),
        FsKind::Unknown => ResizeLimits {
            smallest: Some(UNREAD_SMALLEST),
            ..limits(used, p.size)
        },
        _ => return None,
    };
    limits.estimated = true;
    Some(limits)
}

/// Resize limits from a minimum size; the maximum is decided by the free
/// space after the partition (see `ops`), so it is just `size` here.
pub fn limits(minimum: u64, size: u64) -> ResizeLimits {
    ResizeLimits {
        min: minimum.min(size),
        max: size,
        ..Default::default()
    }
}

/// The label `ntfslabel <device>` prints (its only output line).
pub fn parse_ntfs_label(output: &str) -> Option<String> {
    let l = output.lines().next()?.trim();
    (!l.is_empty()).then(|| l.to_string())
}

#[cfg(test)]
#[path = "probe_tests.rs"]
mod tests;
