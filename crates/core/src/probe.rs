//! Recognising ext2/3/4 and NTFS from their on-disk structures, and
//! reading what the bundled tools report about them. Pure: `disk-io`
//! reads the bytes and runs the read-only tools, and passes them here.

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

/// Resize limits from a minimum size; the maximum is decided by the free
/// space after the partition (see `ops`), so it is just `size` here.
pub fn limits(minimum: u64, size: u64) -> ResizeLimits {
    ResizeLimits {
        min: minimum.min(size),
        max: size,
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
