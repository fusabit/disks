//! Windows: partition details only the device holds (read-only).

use fusabit_core::{partition_display_name, Disk, FsKind, Inventory};

/// Windows: what only the device can tell about partitions Windows does
/// not mount (it needs administrator rights, so only the helper gets it;
/// without them nothing changes). APFS: the container's name and space in
/// use (`fusabit_core::apfs`); HFS+: its space in use from the volume
/// header. Read-only, whole blocks of the disk, inside the partition.
pub fn enrich_windows(inv: &mut Inventory) {
    for d in &mut inv.disks {
        let block = crate::raw::block(d);
        for i in 0..d.partitions.len() {
            let p = &d.partitions[i];
            let (Some(start), true) = (
                p.offset,
                p.details_need_admin && matches!(p.fs, FsKind::Apfs | FsKind::HfsPlus),
            ) else {
                continue;
            };
            let (size, fs) = (p.size, p.fs);
            let disk: &Disk = d;
            let mut read = |off: u64, len: u64| -> Option<Vec<u8>> {
                let end = off.checked_add(len)?;
                if end > size || off % block != 0 || len % block != 0 {
                    return None;
                }
                crate::raw::read_blocks(disk, (start + off) / block, len).ok()
            };
            let (name, used) = if fs == FsKind::Apfs {
                let Some(c) = fusabit_core::apfs::read(&mut read) else {
                    continue;
                };
                (c.name(), c.used())
            } else {
                let Some(h) = read(0, 4096.max(block)) else {
                    continue;
                };
                if !matches!(h.get(1024..1026), Some(b"H+" | b"HX")) {
                    continue;
                }
                let be =
                    |at: usize| u64::from(u32::from_be_bytes(h[at..at + 4].try_into().unwrap()));
                let (bs, total, free) = (be(1064), be(1068), be(1072));
                (None, total.saturating_sub(free) * bs)
            };
            let p = &mut d.partitions[i];
            if name.is_some() {
                p.volume_name = name;
            }
            p.free_space = Some(p.size.saturating_sub(used));
            p.details_need_admin = false;
            p.display_name = partition_display_name(p);
        }
    }
}
