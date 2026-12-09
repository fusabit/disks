//! Recognises ext2/3/4 and NTFS partitions that macOS can't name, by
//! reading their first bytes, and asks the bundled tools (read-only) for
//! the label, the space in use and how far they can shrink. FAT16/FAT32
//! partitions are read too: their boot sector tells the FAT type and
//! cluster size, which decide how far fatresize can resize them.
//!
//! Only partitions of unprotected disks are probed; nothing is written.
//! Partitions that can't be read (a physical disk without administrator
//! rights) keep what macOS reported and are marked
//! `details_need_admin`: core then estimates their limits from what macOS
//! reports (`probe::estimated_limits`), and at Apply the helper runs this
//! same probe as root. A mounted NTFS volume needs no reading: macOS
//! reports its free space.

use fusabit_core::commands;
use fusabit_core::ops::Policy;
use fusabit_core::probe::{self, parse_ext};
use fusabit_core::table;
use fusabit_core::{partition_display_name, Disk, FsKind, Inventory, Partition, PartitionScheme};

use crate::raw::{read_first_block, read_partition_start};
use crate::tool;

fn worth_probing(p: &Partition) -> bool {
    p.apfs_container.is_none()
        && !matches!(p.fs, FsKind::EfiSystem | FsKind::Recovery | FsKind::Apfs)
        && (p.filesystem.is_none()
            || matches!(
                p.fs,
                FsKind::Ntfs
                    | FsKind::Ext2
                    | FsKind::Ext3
                    | FsKind::Ext4
                    | FsKind::Fat12
                    | FsKind::Fat16
                    | FsKind::Fat32
            ))
}

/// Runs a read-only bundled tool query and returns its output.
fn query(cmd: Option<commands::ToolCommand>, disk: &Disk) -> Option<String> {
    let cmd = cmd?;
    debug_assert!(!cmd.writes);
    let out = tool::run(&cmd, disk, Policy::from_images_only(Some("1"))).ok()?;
    out.success.then(|| out.text())
}

pub fn enrich(inv: &mut Inventory) {
    enrich_with(inv, true);
}

/// Only what the partitions hold (ext/NTFS/FAT from their first bytes,
/// the ext label) and empty MBRs: no bundled tool is run and nothing is
/// read for used space or files. For the helper's rescans between and
/// after steps, which only compare the layout with the preview; a step
/// that needs the limits (a resize) scans with [`enrich`].
pub fn enrich_layout(inv: &mut Inventory) {
    enrich_with(inv, false);
}

fn enrich_with(inv: &mut Inventory, full: bool) {
    for d in &mut inv.disks {
        if d.protection.is_protected {
            continue;
        }
        if d.scheme == PartitionScheme::None && d.partitions.is_empty() {
            // macOS lists no scheme for an MBR without partitions (a new,
            // empty MBR table); sector 0 says what it is.
            if read_first_block(d).is_ok_and(|b| table::is_empty_mbr(&b)) {
                d.scheme = PartitionScheme::Mbr;
            }
        }
        for i in 0..d.partitions.len() {
            if !worth_probing(&d.partitions[i]) {
                continue;
            }
            let start = match read_partition_start(d, &d.partitions[i].id) {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    let p = &mut d.partitions[i];
                    match (p.fs, p.free_space) {
                        (FsKind::Ntfs, Some(free)) => {
                            let min = p.size.saturating_sub(free);
                            p.resize_limits = Some(probe::limits(min, p.size));
                        }
                        _ => p.details_need_admin = true,
                    }
                    continue;
                }
                Err(_) => continue,
            };
            if !full {
                let kind = parse_ext(&start)
                    .map(|info| {
                        let p = &mut d.partitions[i];
                        p.volume_name = info.label.clone().or(p.volume_name.take());
                        info.kind
                    })
                    .or_else(|| probe::is_ntfs(&start).then_some(FsKind::Ntfs))
                    .or_else(|| probe::parse_fat(&start).map(|f| f.kind));
                let Some(kind) = kind else { continue };
                if kind == FsKind::Ntfs {
                    // Its name as the volume holds it, for a Rename step's
                    // check and verification: macOS keeps reporting the
                    // name it read before (or none).
                    let id = d.partitions[i].id.clone();
                    if let Some(out) = query(Some(commands::ntfs_label(d, &id)), d) {
                        d.partitions[i].volume_name = probe::parse_ntfs_label(&out);
                    }
                }
                let p = &mut d.partitions[i];
                p.fs = kind;
                p.display_name = partition_display_name(p);
                continue;
            }
            if let Some(info) = parse_ext(&start) {
                d.partitions[i].fs = info.kind;
                let id = d.partitions[i].id.clone();
                let min = query(commands::fs_limits(d, &id), d)
                    .and_then(|o| probe::resize2fs_minimum(&o, info.block_size));
                let p = &mut d.partitions[i];
                p.volume_name = info.label.clone().or(p.volume_name.take());
                p.free_space = p.free_space.or(Some(info.free()));
                p.resize_limits = min.map(|m| probe::limits(m, p.size));
            } else if probe::is_ntfs(&start) {
                d.partitions[i].fs = FsKind::Ntfs;
                let id = d.partitions[i].id.clone();
                // The name the volume holds (None: it could not be read).
                let label = query(Some(commands::ntfs_label(d, &id)), d)
                    .map(|o| probe::parse_ntfs_label(&o));
                let size = d.partitions[i].size;
                let minimum = match d.partitions[i].free_space {
                    // Mounted by macOS (read-only): it reports the free
                    // space, and keeps the block device busy.
                    Some(free) => Some(size.saturating_sub(free)),
                    None => query(commands::fs_limits(d, &id), d)
                        .and_then(|o| probe::parse_ntfsresize_info(&o))
                        .map(|info| info.minimum),
                };
                let p = &mut d.partitions[i];
                // What the volume holds wins: macOS keeps reporting the
                // name it read before a rename.
                if let Some(label) = label {
                    p.volume_name = label;
                }
                if let Some(min) = minimum {
                    p.free_space = p.free_space.or(Some(size.saturating_sub(min)));
                    p.resize_limits = Some(probe::limits(min, size));
                }
            } else if let Some(fat) = probe::parse_fat(&start) {
                d.partitions[i].fs = fat.kind;
                let id = d.partitions[i].id.clone();
                let size = d.partitions[i].size;
                let used = match d.partitions[i].free_space {
                    // Mounted: macOS reports the free space.
                    Some(free) => Some(size.saturating_sub(free)),
                    // fatresize is only asked about a FAT it can resize.
                    None if probe::fat_resizable(&fat) => query(commands::fs_limits(d, &id), d)
                        .and_then(|o| probe::parse_fatresize_minimum(&o)),
                    None => None,
                };
                let p = &mut d.partitions[i];
                if let Some(used) = used {
                    p.free_space = p.free_space.or(Some(size.saturating_sub(used)));
                }
                // Clusters too small for fatresize: it can still move.
                if used.is_some() || !probe::fat_resizable(&fat) {
                    p.resize_limits = probe::fat_limits(&fat, used.unwrap_or(size));
                }
            } else {
                continue;
            }
            let p = &mut d.partitions[i];
            p.display_name = partition_display_name(p);
        }
        if !full {
            continue;
        }
        for i in 0..d.partitions.len() {
            let files = files_of(d, &d.partitions[i]);
            d.partitions[i].has_files = files;
        }
    }
}

/// Whether a partition holds files ([`fusabit_core::Partition::has_files`]):
/// a mounted one by listing it, others by reading the file system's own
/// directories (read-only).
fn files_of(d: &Disk, p: &Partition) -> Option<bool> {
    let readable = matches!(
        p.fs,
        FsKind::Ext2
            | FsKind::Ext3
            | FsKind::Ext4
            | FsKind::Ntfs
            | FsKind::Fat12
            | FsKind::Fat16
            | FsKind::Fat32
            | FsKind::Exfat
            | FsKind::HfsPlus
    );
    if !readable || p.apfs_container.is_some() {
        return None;
    }
    match &p.mount_point {
        Some(mp) => mounted_has_files(std::path::Path::new(mp)),
        None => crate::raw::has_files(d, &p.id, p.size),
    }
}

fn mounted_has_files(root: &std::path::Path) -> Option<bool> {
    use fusabit_core::alloc::{dir_has_files, Entry};
    let mut paths = vec![root.to_path_buf()];
    let list = |at: usize, paths: &mut Vec<std::path::PathBuf>| -> Result<Vec<Entry>, String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(&paths[at]).map_err(|e| e.to_string())? {
            let e = e.map_err(|e| e.to_string())?;
            let dir = e.file_type().map_err(|e| e.to_string())?.is_dir();
            paths.push(e.path());
            out.push(Entry {
                name: e.file_name().to_string_lossy().into_owned(),
                dir,
                location: (paths.len() - 1) as u64,
                len: 0,
            });
        }
        Ok(out)
    };
    let top = list(0, &mut paths).ok()?;
    let mut inner = |e: &Entry| list(e.location as usize, &mut paths);
    dir_has_files(top, false, 0, &mut inner).ok()
}
