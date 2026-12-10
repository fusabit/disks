//! What an APFS container holds, read from its own blocks: the names of
//! its volumes and the space they use. For Windows, which can't mount
//! APFS and lists only the partition (the helper reads it as
//! administrator). Read-only and pure: the caller hands in a reader of
//! the partition's bytes.
//!
//! Layout (Apple File System Reference): block 0 and the checkpoint
//! descriptor area hold container superblocks (`NXSB`); the latest valid
//! one names the object map, a B-tree of (virtual oid, xid) → physical
//! block; the container's `nx_fs_oid` array names its volumes'
//! superblocks (`APSB`) by virtual oid.

const NXSB: &[u8; 4] = b"NXSB";
const APSB: &[u8; 4] = b"APSB";
const OBJ_TYPE_NX_SUPERBLOCK: u32 = 0x1;
const BTNODE_ROOT: u16 = 0x1;
const BTNODE_LEAF: u16 = 0x2;
const BTNODE_FIXED_KV_SIZE: u16 = 0x4;
/// Size of `btree_info_t` at the end of a root node.
const BTREE_INFO: usize = 40;
const NX_MAX_FILE_SYSTEMS: usize = 100;
/// Guard against loops in a damaged tree.
const MAX_DEPTH: usize = 8;

/// One volume of the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub name: String,
    /// `apfs_role`: 0 for an ordinary volume.
    pub role: u16,
    /// Bytes allocated to it (`apfs_fs_alloc_count` blocks).
    pub used: u64,
}

impl Volume {
    /// One of macOS's own helper volumes (Preboot, Recovery, VM, …), not
    /// the user's data: anything but none, system, user and data.
    pub fn os_internal(&self) -> bool {
        !matches!(self.role, 0 | 0x1 | 0x2 | 0x40)
    }
}

/// The container: its block size and volumes, in the superblock's order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    pub block_size: u64,
    pub block_count: u64,
    pub volumes: Vec<Volume>,
}

impl Container {
    /// The partition's name, as on the Mac: its first volume that is not
    /// one of macOS's own (ordinary volumes before system ones), else the
    /// first volume.
    pub fn name(&self) -> Option<String> {
        let named = |v: &&Volume| !v.name.is_empty();
        self.volumes
            .iter()
            .filter(named)
            .find(|v| v.role == 0)
            .or_else(|| self.volumes.iter().filter(named).find(|v| !v.os_internal()))
            .or_else(|| self.volumes.iter().find(named))
            .map(|v| v.name.clone())
    }

    /// Space in use: what its volumes have allocated.
    pub fn used(&self) -> u64 {
        self.volumes.iter().map(|v| v.used).sum()
    }
}

/// APFS's Fletcher-64 checksum of an object (its first 8 bytes hold it).
pub fn checksum(obj: &[u8]) -> u64 {
    let modulus = 0xFFFF_FFFFu64;
    let (mut a, mut b) = (0u64, 0u64);
    for w in obj[8..].chunks_exact(4) {
        a = (a + u64::from(u32::from_le_bytes([w[0], w[1], w[2], w[3]]))) % modulus;
        b = (b + a) % modulus;
    }
    let c1 = modulus - ((a + b) % modulus);
    let c2 = modulus - ((a + c1) % modulus);
    (c2 << 32) | c1
}

fn valid(obj: &[u8]) -> bool {
    obj.len() >= 64 && u64_at(obj, 0) == checksum(obj)
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2)
        .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap_or_default()))
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap_or_default()))
}

/// Reads the container from `read(offset, length)` (bytes of the
/// partition). `None` when it is not a readable APFS container.
pub fn read(read: &mut dyn FnMut(u64, u64) -> Option<Vec<u8>>) -> Option<Container> {
    let first = read(0, 4096)?;
    if first.get(32..36) != Some(NXSB) {
        return None;
    }
    let bs = u64::from(u32_at(&first, 36));
    if !(4096..=65536).contains(&bs) || !bs.is_power_of_two() {
        return None;
    }
    let mut block = |n: u64| read(n.checked_mul(bs)?, bs);
    let b0 = block(0)?;
    // The latest valid superblock of the checkpoint area, else block 0's.
    let mut best = valid(&b0).then(|| b0.clone());
    let desc_blocks = u32_at(&b0, 104);
    let desc_base = u64_at(&b0, 112);
    // A high bit means the area is a tree (never on a normal container).
    if desc_blocks & 0x8000_0000 == 0 && desc_blocks <= 4096 {
        for i in 0..u64::from(desc_blocks) {
            let Some(b) = block(desc_base + i) else {
                continue;
            };
            let is_sb = b.get(32..36) == Some(NXSB)
                && u32_at(&b, 24) & 0xFFFF == OBJ_TYPE_NX_SUPERBLOCK
                && valid(&b);
            if is_sb
                && !best
                    .as_ref()
                    .is_some_and(|x| u64_at(&b, 16) <= u64_at(x, 16))
            {
                best = Some(b);
            }
        }
    }
    let sb = best?;
    let xid = u64_at(&sb, 16);
    let omap = block(u64_at(&sb, 160))?;
    if !valid(&omap) {
        return None;
    }
    let tree = u64_at(&omap, 48);
    let max = (u32_at(&sb, 180) as usize).min(NX_MAX_FILE_SYSTEMS);
    let mut volumes = Vec::new();
    for i in 0..max {
        let oid = u64_at(&sb, 184 + 8 * i);
        if oid == 0 {
            continue;
        }
        let Some(paddr) = lookup(&mut block, bs as usize, tree, oid, xid) else {
            continue;
        };
        let Some(v) = block(paddr) else { continue };
        if v.get(32..36) != Some(APSB) || !valid(&v) {
            continue;
        }
        let raw = v.get(704..960).unwrap_or_default();
        let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        volumes.push(Volume {
            name: String::from_utf8_lossy(&raw[..end]).into_owned(),
            role: u16_at(&v, 964),
            used: u64_at(&v, 88).saturating_mul(bs),
        });
    }
    Some(Container {
        block_size: bs,
        block_count: u64_at(&sb, 40),
        volumes,
    })
}

/// The physical block of virtual object `oid` as of `xid`, from the
/// object map's B-tree (fixed 16-byte keys `(oid, xid)`; leaf values
/// `(flags, size, paddr)`, index values a child's physical block).
fn lookup(
    block: &mut dyn FnMut(u64) -> Option<Vec<u8>>,
    bs: usize,
    root: u64,
    oid: u64,
    xid: u64,
) -> Option<u64> {
    let mut node_at = root;
    for _ in 0..MAX_DEPTH {
        let node = block(node_at)?;
        if !valid(&node) {
            return None;
        }
        let flags = u16_at(&node, 32);
        if flags & BTNODE_FIXED_KV_SIZE == 0 {
            return None;
        }
        let nkeys = u32_at(&node, 36) as usize;
        let toc_off = usize::from(u16_at(&node, 40));
        let toc_len = usize::from(u16_at(&node, 42));
        let toc = 56 + toc_off;
        let keys = toc + toc_len;
        let vals_end = if flags & BTNODE_ROOT != 0 {
            bs - BTREE_INFO
        } else {
            bs
        };
        let entry = |i: usize| {
            let k = keys + usize::from(u16_at(&node, toc + 4 * i));
            let v = vals_end.checked_sub(usize::from(u16_at(&node, toc + 4 * i + 2)))?;
            Some((u64_at(&node, k), u64_at(&node, k + 8), v))
        };
        let leaf = flags & BTNODE_LEAF != 0;
        let mut found = None;
        for i in 0..nkeys.min(bs / 4) {
            let (k_oid, k_xid, v) = entry(i)?;
            if leaf {
                if k_oid == oid && k_xid <= xid {
                    found = Some(u64_at(&node, v + 8));
                }
            } else if (k_oid, k_xid) <= (oid, xid) {
                found = Some(u64_at(&node, v));
            } else {
                break;
            }
        }
        if leaf {
            return found;
        }
        node_at = found?;
    }
    None
}

#[cfg(test)]
#[path = "apfs_tests.rs"]
mod tests;
