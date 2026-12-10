//! Protected disks on Windows.
//!
//! A disk is refused for every change when it is internal (or Windows does
//! not say where it is connected, `core::assess`), and also when it holds
//! anything Windows needs:
//! - the volume Windows is running from (`IsBoot`, `%SystemRoot%`'s drive)
//!   → [`ProtectionReason::BootDisk`];
//! - any other mounted volume with a Windows installation on it;
//! - the system partition Windows was started from (`IsSystem`: EFI, or
//!   the active MBR partition);
//! - a Windows recovery partition;
//! - a page file.
//!
//! The last four are given as `SystemVolumeMounted`, whose `mountPoint`
//! says what it is ("C:\ (page file)"); the UI words them for Windows.
//! `core::assess` alone does not know these facts: whatever re-checks
//! protection on Windows (the helper, before every step) must use this
//! function.

use fusabit_core::{assess, Disk, Protection, ProtectionReason};

use super::assemble::{is_windows_recovery, letter, Scan, WinDisk, WinPartition};

fn drive_of(path: &str) -> Option<char> {
    let mut c = path.chars();
    let l = c.next()?;
    (l.is_ascii_alphabetic() && c.next() == Some(':')).then(|| l.to_ascii_uppercase())
}

pub fn protection(disk: &Disk, win: &WinDisk, parts: &[&WinPartition], scan: &Scan) -> Protection {
    let mut reasons = assess(disk).reasons;
    let mut system = |what: String| {
        let r = ProtectionReason::SystemVolumeMounted { mount_point: what };
        if !reasons.contains(&r) {
            reasons.push(r);
        }
    };

    let windows_drive = scan.system_root.as_deref().and_then(drive_of);
    let page_files: Vec<char> = scan.page_files.iter().filter_map(|p| drive_of(p)).collect();
    let installs: Vec<char> = scan
        .windows_installs
        .iter()
        .filter_map(|p| drive_of(p))
        .collect();

    let mut boot = win.is_boot == Some(true);
    for p in parts {
        let l = letter(&p.drive_letter);
        if p.is_boot == Some(true) || (l.is_some() && l == windows_drive) {
            boot = true;
        } else if let Some(l) = l.filter(|l| installs.contains(l)) {
            system(format!("{l}:\\ (a Windows installation)"));
        }
        if p.is_system == Some(true) {
            system("System partition Windows starts from".into());
        }
        if is_windows_recovery(p) {
            system("Windows recovery partition".into());
        }
        if let Some(l) = l.filter(|l| page_files.contains(l)) {
            system(format!("{l}:\\ (page file)"));
        }
    }
    if win.is_system == Some(true) {
        system("System partition Windows starts from".into());
    }
    drop(system);
    if boot && !reasons.contains(&ProtectionReason::BootDisk) {
        reasons.insert(0, ProtectionReason::BootDisk);
    }
    Protection {
        is_protected: !reasons.is_empty(),
        reasons,
    }
}
