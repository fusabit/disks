//! What Windows needs, locked per partition.
//!
//! Locked (`Partition::locked`; nothing may delete, format, rename,
//! repair, resize or move them, or overlap them):
//! - the partition Windows runs from (`IsBoot`, `%SystemRoot%`'s drive);
//! - on the disk that holds it: its EFI System partition, Microsoft
//!   Reserved partition and Windows recovery partitions;
//! - the system partition Windows was started from (`IsSystem`), wherever
//!   it is;
//! - any volume holding a page file, swap file or hibernation file.
//!
//! A disk with a locked partition gets `Disk::table_locked`: its
//! partition table is never replaced. Every other partition, on that disk
//! too, and every other disk, internal or external, can be changed. Only a
//! disk whose bus Windows doesn't report stays locked as a whole
//! (`core::assess`, LocationUnknown), and so does a disk Windows calls the
//! boot disk when the partition Windows runs from can't be found on it.
//!
//! The helper scans for itself and gets the same locks from this function,
//! then `core` refuses the operations (`ops::plan`) and every command
//! (`commands::locked_conflict` in `disk-io`).

use fusabit_core::{assess, Disk, FsKind, Protection, ProtectionReason};

use super::assemble::{is_reserved, is_windows_recovery, letter, Scan, WinDisk, WinPartition};

fn drive_of(path: &str) -> Option<char> {
    let mut c = path.chars();
    let l = c.next()?;
    (l.is_ascii_alphabetic() && c.next() == Some(':')).then(|| l.to_ascii_uppercase())
}

pub const RUNS_FROM_IT: &str = "Windows runs from it";
pub const NEEDED_TO_START: &str = "Windows needs it to start";
pub const SYSTEM_PARTITION: &str = "Windows starts from it";
pub const PAGE_FILE: &str = "it holds the Windows page file";
pub const HIBERNATION: &str = "it holds the Windows hibernation file";
pub const TABLE: &str = "Windows runs from this disk or needs a partition on it";

/// Sets `disk.protection`, every partition's `locked` and
/// `disk.table_locked`. `parts` are `disk.partitions`' sources, in the
/// same order.
pub fn protect(disk: &mut Disk, win: &WinDisk, parts: &[&WinPartition], scan: &Scan) {
    let windows_drive = scan.system_root.as_deref().and_then(drive_of);
    let drives =
        |list: &[String]| -> Vec<char> { list.iter().filter_map(|p| drive_of(p)).collect() };
    let page_files = drives(&scan.page_files);
    let hibernation = drives(&scan.hibernation_files);

    let runs_windows = |p: &WinPartition| {
        let l = letter(&p.drive_letter);
        p.is_boot == Some(true) || (l.is_some() && l == windows_drive)
    };
    let windows_here = parts.iter().any(|p| runs_windows(p));

    for (part, p) in disk.partitions.iter_mut().zip(parts) {
        let l = letter(&p.drive_letter);
        let why = if runs_windows(p) {
            Some(RUNS_FROM_IT)
        } else if p.is_system == Some(true) {
            Some(SYSTEM_PARTITION)
        } else if windows_here
            && (part.fs == FsKind::EfiSystem || is_reserved(p) || is_windows_recovery(p))
        {
            Some(NEEDED_TO_START)
        } else if l.is_some_and(|l| page_files.contains(&l)) {
            Some(PAGE_FILE)
        } else if l.is_some_and(|l| hibernation.contains(&l)) {
            Some(HIBERNATION)
        } else {
            None
        };
        part.locked = why.map(str::to_string);
    }

    let mut reasons = assess(disk).reasons;
    if win.is_boot == Some(true) && !windows_here && !reasons.contains(&ProtectionReason::BootDisk)
    {
        // Windows says it runs from this disk, but which partition is not
        // known: lock all of it.
        reasons.insert(0, ProtectionReason::BootDisk);
    }
    disk.protection = Protection {
        is_protected: !reasons.is_empty(),
        reasons,
    };
    disk.table_locked = disk
        .partitions
        .iter()
        .any(|p| p.locked.is_some())
        .then(|| TABLE.to_string());
}
