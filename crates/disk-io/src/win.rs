//! The Windows device layer: what `raw` needs from Windows, and the
//! volume locks that every write to a disk's sectors goes through.
//!
//! - The disk is opened as `\\.\PhysicalDriveN` (the scan's
//!   `device_node`, checked again here), read and write, shared, and
//!   checked against the scan's size and block size before anything is
//!   written (`IOCTL_DISK_GET_DRIVE_GEOMETRY_EX`).
//! - Windows refuses writes to the sectors of a mounted volume. Before a
//!   partition's data is touched, its volume is locked (`FSCTL_LOCK_VOLUME`,
//!   which fails while any app has a file open on it: never forced) and
//!   dismounted (`FSCTL_DISMOUNT_VOLUME`). The lock lasts as long as the
//!   returned [`Held`] lives: a move keeps it for the whole copy.
//! - After a table write, `IOCTL_DISK_UPDATE_PROPERTIES` makes Windows
//!   read the table again.
//!
//! Volumes are found through the mount manager (`FindFirstVolumeW`) and
//! matched by their extents (`IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`, asked
//! with no access rights): only volumes on this disk are ever opened for
//! locking.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::Ioctl::{
    DISK_GEOMETRY_EX, FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_UPDATE_PROPERTIES, VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

use fusabit_core::Disk;

/// CTL_CODE(IOCTL_VOLUME_BASE, 0, METHOD_BUFFERED, FILE_ANY_ACCESS).
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;
pub(crate) const GENERIC_READ: u32 = 0x8000_0000;
pub(crate) const GENERIC_WRITE: u32 = 0x4000_0000;
/// ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
const ACCESS_DENIED: i32 = 5;
const SHARING_VIOLATION: i32 = 32;
const LOCK_VIOLATION: i32 = 33;

/// Positioned reads and writes, as `std::os::unix::fs::FileExt` has them.
pub trait FileExt {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> std::io::Result<()>;
    fn write_all_at(&self, buf: &[u8], offset: u64) -> std::io::Result<()>;
}

impl FileExt for File {
    fn read_exact_at(&self, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
        use std::os::windows::fs::FileExt as _;
        while !buf.is_empty() {
            match self.seek_read(buf, offset)? {
                0 => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "read past the end of the device",
                    ))
                }
                n => {
                    buf = &mut buf[n..];
                    offset += n as u64;
                }
            }
        }
        Ok(())
    }

    fn write_all_at(&self, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
        use std::os::windows::fs::FileExt as _;
        while !buf.is_empty() {
            match self.seek_write(buf, offset)? {
                0 => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "the device took nothing",
                    ))
                }
                n => {
                    buf = &buf[n..];
                    offset += n as u64;
                }
            }
        }
        Ok(())
    }
}

/// The disk number in `\\.\PhysicalDriveN`, or `None` if `disk` is not a
/// Windows disk as the scan names them.
pub fn disk_number(disk: &Disk) -> Option<u32> {
    let n: u32 = disk
        .device_node
        .strip_prefix(r"\\.\PhysicalDrive")?
        .parse()
        .ok()?;
    (disk.id == format!("PhysicalDrive{n}")).then_some(n)
}

/// Opens the whole disk for reading and writing (administrator rights
/// needed), shared, with writes going straight to the device.
pub fn open_disk(disk: &Disk) -> std::io::Result<File> {
    let n = disk_number(disk).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a Windows disk", disk.id),
        )
    })?;
    const FILE_FLAG_WRITE_THROUGH: u32 = 0x8000_0000;
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_WRITE_THROUGH)
        .open(format!(r"\\.\PhysicalDrive{n}"))
}

/// An ioctl with an input buffer, on an owned handle.
pub(crate) fn ioctl_in(
    h: &OwnedHandle,
    code: u32,
    input: &[u8],
    out: *mut c_void,
    out_len: u32,
) -> std::io::Result<u32> {
    let mut got = 0u32;
    // SAFETY: `input` is readable for its length, `out` writable for
    // `out_len` bytes (or null with 0); synchronous call.
    let ok = unsafe {
        DeviceIoControl(
            h.as_raw_handle() as HANDLE,
            code,
            if input.is_empty() {
                std::ptr::null()
            } else {
                input.as_ptr() as *const c_void
            },
            input.len() as u32,
            out,
            out_len,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(got)
}

fn ioctl(h: HANDLE, code: u32, out: *mut c_void, out_len: u32) -> std::io::Result<u32> {
    let mut got = 0u32;
    // SAFETY: `out` points to `out_len` writable bytes (or is null with 0);
    // no input buffer; synchronous call.
    let ok = unsafe {
        DeviceIoControl(
            h,
            code,
            std::ptr::null(),
            0,
            out,
            out_len,
            &mut got,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(got)
}

/// The opened disk's block count and block size.
pub fn geometry(f: &File) -> Option<(u64, u32)> {
    let mut g = DISK_GEOMETRY_EX::default();
    ioctl(
        f.as_raw_handle() as HANDLE,
        IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
        &mut g as *mut _ as *mut c_void,
        size_of::<DISK_GEOMETRY_EX>() as u32,
    )
    .ok()?;
    let bs = g.Geometry.BytesPerSector;
    (bs >= 512 && g.DiskSize > 0).then(|| (g.DiskSize as u64 / bs as u64, bs))
}

/// Tells Windows the partition table changed, so it reads it again.
pub fn update_properties(f: &File) -> std::io::Result<()> {
    ioctl(
        f.as_raw_handle() as HANDLE,
        IOCTL_DISK_UPDATE_PROPERTIES,
        std::ptr::null_mut(),
        0,
    )
    .map(|_| ())
}

/// Random bytes from the system's generator.
pub fn random(buf: &mut [u8]) -> std::io::Result<()> {
    // SAFETY: the buffer is ours, its length passed.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(std::io::Error::other(format!(
            "BCryptGenRandom failed ({status:#x})"
        )));
    }
    Ok(())
}

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
}

pub(crate) fn open_volume(path: &str, access: u32) -> std::io::Result<OwnedHandle> {
    let w = wide(path);
    // SAFETY: a valid wide string; a new handle we own on success.
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: just opened, owned by nobody else.
    Ok(unsafe { OwnedHandle::from_raw_handle(h as _) })
}

/// A volume's extents: (disk number, start, length).
pub(crate) type Extents = Vec<(u32, u64, u64)>;

/// Every volume (`\\?\Volume{…}`, no trailing backslash) with its extents.
/// Asked with no access rights.
pub(crate) fn volumes() -> Vec<(String, Extents)> {
    let mut out = Vec::new();
    let mut name = [0u16; 64];
    // SAFETY: our buffer, its length passed.
    let find = unsafe { FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32) };
    if find == INVALID_HANDLE_VALUE {
        return out;
    }
    loop {
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        let path = String::from_utf16_lossy(&name[..end]);
        let path = path.trim_end_matches('\\').to_string();
        if let Ok(h) = open_volume(&path, 0) {
            // Room for 16 extents (a volume on one partition has one).
            let mut buf = vec![0u64; (size_of::<VOLUME_DISK_EXTENTS>() * 16).div_ceil(8)];
            if ioctl(
                h.as_raw_handle() as HANDLE,
                IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
                buf.as_mut_ptr() as *mut c_void,
                (buf.len() * 8) as u32,
            )
            .is_ok()
            {
                // SAFETY: the buffer holds a VOLUME_DISK_EXTENTS with
                // `NumberOfDiskExtents` entries (at most the room given).
                let v = unsafe { &*(buf.as_ptr() as *const VOLUME_DISK_EXTENTS) };
                let n = (v.NumberOfDiskExtents as usize).min(16);
                // SAFETY: as above; the array continues past its declared 1.
                let ex = unsafe { std::slice::from_raw_parts(v.Extents.as_ptr(), n) };
                out.push((
                    path,
                    ex.iter()
                        .map(|e| (e.DiskNumber, e.StartingOffset as u64, e.ExtentLength as u64))
                        .collect(),
                ));
            }
        }
        // SAFETY: as above.
        if unsafe { FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) } == 0 {
            break;
        }
    }
    // SAFETY: the handle from FindFirstVolumeW.
    unsafe { FindVolumeClose(find) };
    out
}

/// Volumes locked and dismounted by us; unlocked when dropped (the
/// handles close), after which Windows may mount them again.
pub struct Held(#[allow(dead_code)] Vec<OwnedHandle>);

impl Held {
    /// Adds the volumes `other` holds.
    pub fn extend(&mut self, other: Held) {
        self.0.extend(other.0);
    }
}

/// Why a volume could not be locked.
#[derive(Debug)]
pub enum LockError {
    /// An app has files open on it (or Windows uses it): never forced.
    InUse(String),
    Other(String),
}

/// Locks and dismounts the volumes on disk `n`: the one whose extent
/// starts at `start`, or all of them (`None`). Nothing found is fine (a
/// partition Windows has no volume for).
pub fn lock_volumes(n: u32, start: Option<u64>) -> Result<Held, LockError> {
    let mut held = Vec::new();
    for (path, extents) in volumes() {
        let ours = extents
            .iter()
            .any(|&(d, s, _)| d == n && start.map_or(true, |want| want == s));
        if !ours {
            continue;
        }
        // A volume spread over several disks is never ours to lock.
        if extents.iter().any(|&(d, _, _)| d != n) {
            return Err(LockError::Other(format!(
                "{path} also uses another disk; it can't be changed here"
            )));
        }
        let h = open_volume(&path, GENERIC_READ | GENERIC_WRITE)
            .map_err(|e| LockError::Other(format!("could not open {path}: {e}")))?;
        let raw = h.as_raw_handle() as HANDLE;
        if let Err(e) = ioctl(raw, FSCTL_LOCK_VOLUME, std::ptr::null_mut(), 0) {
            return Err(match e.raw_os_error() {
                Some(ACCESS_DENIED | SHARING_VIOLATION | LOCK_VIOLATION) => LockError::InUse(path),
                _ => LockError::Other(format!("could not lock {path}: {e}")),
            });
        }
        ioctl(raw, FSCTL_DISMOUNT_VOLUME, std::ptr::null_mut(), 0)
            .map_err(|e| LockError::Other(format!("could not dismount {path}: {e}")))?;
        held.push(h);
    }
    Ok(Held(held))
}

/// Locks and dismounts every volume of disk `n` that can be locked now;
/// returns them held, and the ones left alone with why (an app keeps one
/// open: never forced).
pub fn lock_volumes_best_effort(n: u32, only: Option<&[String]>) -> (Held, Vec<(String, String)>) {
    let mut held = Vec::new();
    let mut skipped = Vec::new();
    for (path, extents) in volumes() {
        if !extents.iter().any(|&(d, _, _)| d == n) || extents.iter().any(|&(d, _, _)| d != n) {
            continue;
        }
        if only.is_some_and(|o| !o.contains(&path)) {
            continue;
        }
        let h = match open_volume(&path, GENERIC_READ | GENERIC_WRITE) {
            Ok(h) => h,
            Err(e) => {
                skipped.push((path, e.to_string()));
                continue;
            }
        };
        let raw = h.as_raw_handle() as HANDLE;
        if let Err(e) = ioctl(raw, FSCTL_LOCK_VOLUME, std::ptr::null_mut(), 0) {
            skipped.push((path, e.to_string()));
            continue;
        }
        let _ = ioctl(raw, FSCTL_DISMOUNT_VOLUME, std::ptr::null_mut(), 0);
        held.push(h);
    }
    (Held(held), skipped)
}
