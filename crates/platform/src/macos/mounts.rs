//! What is mounted right now, from the kernel's mount table (`getfsstat`,
//! read-only, no process started). Every scan takes the mount state from
//! here (`assemble::apply_mount_table`): `diskutil` does not always report
//! it (seen with exFAT), and it is the same for every file system. The helper asks before each
//! `diskutil unmountDisk`: when nothing of the disk is mounted, the
//! unmount is skipped (its partitions are held unmounted by the
//! [`super::mount_guard::MountGuard`] meanwhile).

use std::ffi::{c_char, c_int, CStr};

/// `struct statfs` of <sys/mount.h> (64-bit inodes, the only layout on
/// Apple Silicon).
#[repr(C)]
struct StatFs {
    f_bsize: u32,
    f_iosize: i32,
    f_blocks: u64,
    f_bfree: u64,
    f_bavail: u64,
    f_files: u64,
    f_ffree: u64,
    f_fsid: [i32; 2],
    f_owner: u32,
    f_type: u32,
    f_flags: u32,
    f_fssubtype: u32,
    f_fstypename: [c_char; 16],
    f_mntonname: [c_char; 1024],
    f_mntfromname: [c_char; 1024],
    f_flags_ext: u32,
    f_reserved: [u32; 7],
}

const MNT_NOWAIT: c_int = 2;

extern "C" {
    fn getfsstat(buf: *mut StatFs, bufsize: c_int, mode: c_int) -> c_int;
}

fn read_table() -> Option<Vec<StatFs>> {
    // SAFETY: a null buffer only asks for the count.
    let n = unsafe { getfsstat(std::ptr::null_mut(), 0, MNT_NOWAIT) };
    if n < 0 {
        return None;
    }
    // Room for a few more, in case something is mounted meanwhile.
    let cap = n as usize + 8;
    let mut buf: Vec<StatFs> = Vec::with_capacity(cap);
    let bytes = (cap * std::mem::size_of::<StatFs>()) as c_int;
    // SAFETY: the buffer holds `cap` entries of the kernel's layout.
    let got = unsafe { getfsstat(buf.as_mut_ptr(), bytes, MNT_NOWAIT) };
    if got < 0 {
        return None;
    }
    // SAFETY: the kernel filled `got` entries.
    unsafe { buf.set_len(got as usize) };
    Some(buf)
}

/// Device nodes of every mounted file system ("/dev/disk4s1", …), or
/// `None` when the table can't be read.
pub fn mounted_devices() -> Option<Vec<String>> {
    Some(mount_table()?.into_iter().map(|m| m.from).collect())
}

/// One entry of the kernel's mount table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mounted {
    /// "/dev/disk4s1".
    pub from: String,
    /// "/Volumes/BACKUP".
    pub on: String,
    /// Bytes free for the user (`f_bavail` × `f_bsize`).
    pub free: u64,
    /// The file system's allocation block size (`f_bsize`; FAT: its
    /// cluster size).
    pub block_size: u64,
}

/// Every mounted file system, or `None` when the table can't be read.
pub fn mount_table() -> Option<Vec<Mounted>> {
    let entries = read_table()?;
    Some(
        entries
            .iter()
            .map(|s| Mounted {
                // SAFETY: the kernel ends the names with a NUL.
                from: unsafe { CStr::from_ptr(s.f_mntfromname.as_ptr()) }
                    .to_string_lossy()
                    .into_owned(),
                on: unsafe { CStr::from_ptr(s.f_mntonname.as_ptr()) }
                    .to_string_lossy()
                    .into_owned(),
                free: s.f_bavail.saturating_mul(u64::from(s.f_bsize)),
                block_size: u64::from(s.f_bsize),
            })
            .collect(),
    )
}

/// Whether anything on one of `disks` (whole-disk identifiers, e.g. the
/// disk and its APFS containers) is mounted: `/dev/disk4`, `/dev/disk4s2`,
/// but not `/dev/disk40s1`. Unknown (table unreadable) counts as mounted.
pub fn any_mounted(disks: &[String]) -> bool {
    match mounted_devices() {
        Some(devs) => devs.iter().any(|d| on_disks(d, disks)),
        None => true,
    }
}

fn on_disks(dev: &str, disks: &[String]) -> bool {
    let Some(id) = dev.strip_prefix("/dev/") else {
        return false;
    };
    disks.iter().any(|d| {
        id == d
            || id
                .strip_prefix(d.as_str())
                .is_some_and(|rest| rest.starts_with('s'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_layout_matches_the_kernel() {
        assert_eq!(std::mem::size_of::<StatFs>(), 2168);
        // The root file system is always mounted from some /dev/diskN.
        let devs = mounted_devices().unwrap();
        assert!(devs.iter().any(|d| d.starts_with("/dev/disk")), "{devs:?}");
    }

    #[test]
    fn matches_only_the_given_disks() {
        let disks = vec!["disk4".to_string(), "disk5".to_string()];
        assert!(on_disks("/dev/disk4s1", &disks));
        assert!(on_disks("/dev/disk5s1s1", &disks));
        assert!(on_disks("/dev/disk4", &disks));
        assert!(!on_disks("/dev/disk40s1", &disks));
        assert!(!on_disks("/dev/disk3s1", &disks));
        assert!(!on_disks("map auto_home", &disks));
    }
}
