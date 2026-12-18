//! What the first bytes of a partition say about its file system, and how
//! that goes into a scanned [`Partition`]. Pure: the bytes come from
//! `disk-io` (the helper, as administrator) or from the read-only reader
//! service on Windows ([`crate::reader`]).

use crate::probe::{self, PROBE_LEN};
use crate::{partition_display_name, FsKind, Partition};

/// What the first bytes (or, for APFS, the container) of an unmounted
/// partition say.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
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
        p.free_space = Some(p.size.saturating_sub(used.min(p.size)));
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

/// Whether a scanned partition is one only the device can identify (an
/// unmounted partition Windows can't read): asked of the reader service
/// at every scan and of the helper by "Identify partition types". Locked
/// partitions (what Windows needs) are never read.
pub fn needs_reading(p: &Partition) -> bool {
    p.details_need_admin && p.fs != FsKind::Unallocated && p.locked.is_none() && p.offset.is_some()
}

/// How many bytes [`identify`] needs, in whole blocks of `block` bytes.
pub fn head_len(block: u64) -> u64 {
    let b = block.max(1);
    (PROBE_LEN as u64).div_ceil(b) * b
}

#[cfg(test)]
#[path = "identify_tests.rs"]
pub(crate) mod tests;
