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
use windows_sys::Win32::Storage::FileSystem::{IOCTL_VOLUME_IS_OFFLINE, IOCTL_VOLUME_ONLINE};
use windows_sys::Win32::System::Ioctl::{
    DISK_GEOMETRY_EX, DRIVE_LAYOUT_INFORMATION_EX, FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME,
    IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, IOCTL_DISK_UPDATE_PROPERTIES,
    PARTITION_INFORMATION_EX, VOLUME_DISK_EXTENTS,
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
/// ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND: no such device.
const FILE_NOT_FOUND: i32 = 2;
const PATH_NOT_FOUND: i32 = 3;
/// ERROR_INVALID_FUNCTION: the device is not a volume.
const INVALID_FUNCTION: i32 = 1;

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
/// handles close), after which Windows may mount them again. `notes`
/// says which, and how they were found (for a failure's report).
pub struct Held {
    #[allow(dead_code)]
    handles: Vec<OwnedHandle>,
    pub notes: Vec<String>,
}

impl Held {
    fn new(handles: Vec<OwnedHandle>) -> Held {
        Held {
            handles,
            notes: Vec::new(),
        }
    }

    /// Adds the volumes `other` holds.
    pub fn extend(&mut self, other: Held) {
        self.handles.extend(other.handles);
        self.notes.extend(other.notes);
    }
}

/// The number Windows gives the partition starting at `start` among
/// `(PartitionNumber, StartingOffset)` of a drive layout (0: an unused
/// MBR slot).
pub(crate) fn partition_number_in(layout: &[(u32, u64)], start: u64) -> Option<u32> {
    layout
        .iter()
        .find(|&&(m, s)| m != 0 && s == start)
        .map(|&(m, _)| m)
}

/// `(PartitionNumber, StartingOffset)` of every entry of disk `n`'s
/// layout as Windows holds it now (`IOCTL_DISK_GET_DRIVE_LAYOUT_EX`,
/// read access only: nothing is written).
fn drive_layout(n: u32) -> std::io::Result<Vec<(u32, u64)>> {
    let h = open_volume(&format!(r"\\.\PhysicalDrive{n}"), GENERIC_READ)?;
    Ok(layout_entries(h.as_raw_handle() as HANDLE)?
        .into_iter()
        .map(|(m, s, _)| (m, s))
        .collect())
}

/// `(PartitionNumber, StartingOffset, PartitionLength)` of every entry of
/// the layout of the disk open as `h` (`IOCTL_DISK_GET_DRIVE_LAYOUT_EX`,
/// which needs read access only; nothing is written).
pub(crate) fn layout_entries(h: HANDLE) -> std::io::Result<Vec<(u32, u64, u64)>> {
    // Room for 256 entries (GPT has 128, MBR with logical ones fewer).
    let room =
        size_of::<DRIVE_LAYOUT_INFORMATION_EX>() + 256 * size_of::<PARTITION_INFORMATION_EX>();
    let mut buf = vec![0u64; room.div_ceil(8)];
    ioctl(
        h,
        IOCTL_DISK_GET_DRIVE_LAYOUT_EX,
        buf.as_mut_ptr() as *mut c_void,
        (buf.len() * 8) as u32,
    )?;
    // SAFETY: the buffer holds a DRIVE_LAYOUT_INFORMATION_EX with
    // `PartitionCount` entries (at most the room given, checked below).
    let l = unsafe { &*(buf.as_ptr() as *const DRIVE_LAYOUT_INFORMATION_EX) };
    let count = (l.PartitionCount as usize).min(256);
    // SAFETY: as above; the array continues past its declared 1.
    let entries = unsafe { std::slice::from_raw_parts(l.PartitionEntry.as_ptr(), count) };
    Ok(entries
        .iter()
        .map(|e| {
            (
                e.PartitionNumber,
                e.StartingOffset as u64,
                e.PartitionLength as u64,
            )
        })
        .collect())
}

/// Locks and dismounts the volume on the partition of disk `n` that
/// starts at `start`, opened through the partition's own device name
/// (`\\?\GLOBALROOT\Device\HarddiskN\PartitionM`, M from Windows' layout
/// of the disk). This reaches the volume also when the mount manager no
/// longer lists it, or lists it without extents: after one of our table
/// writes, with automount off, Windows makes it offline (writes to its
/// sectors through the disk: "not ready", os error 21), or keeps the old
/// file system's volume after a type change (writes: "access denied").
/// An offline volume is brought online first, so it can be locked and
/// dismounted. `Ok(None)`: no partition starts there, or it has no volume.
fn lock_partition_volume(n: u32, start: u64) -> Result<Option<Held>, LockError> {
    let layout = drive_layout(n)
        .map_err(|e| LockError::Other(format!("could not read the layout of disk {n}: {e}")))?;
    let Some(m) = partition_number_in(&layout, start) else {
        return Ok(None);
    };
    let path = format!(r"\\?\GLOBALROOT\Device\Harddisk{n}\Partition{m}");
    let h = match open_volume(&path, GENERIC_READ | GENERIC_WRITE) {
        Ok(h) => h,
        Err(e) if matches!(e.raw_os_error(), Some(FILE_NOT_FOUND | PATH_NOT_FOUND)) => {
            return Ok(None)
        }
        Err(e) => return Err(LockError::Other(format!("could not open {path}: {e}"))),
    };
    let raw = h.as_raw_handle() as HANDLE;
    // A volume spread over several disks is never ours to lock.
    let mut ext = vec![0u64; (size_of::<VOLUME_DISK_EXTENTS>() * 16).div_ceil(8)];
    if ioctl(
        raw,
        IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
        ext.as_mut_ptr() as *mut c_void,
        (ext.len() * 8) as u32,
    )
    .is_ok()
    {
        // SAFETY: a VOLUME_DISK_EXTENTS with at most 16 entries.
        let v = unsafe { &*(ext.as_ptr() as *const VOLUME_DISK_EXTENTS) };
        let k = (v.NumberOfDiskExtents as usize).min(16);
        // SAFETY: as above.
        let ex = unsafe { std::slice::from_raw_parts(v.Extents.as_ptr(), k) };
        if ex.iter().any(|e| e.DiskNumber != n) {
            return Err(LockError::Other(format!(
                "{path} also uses another disk; it can't be changed here"
            )));
        }
    }
    // IOCTL_VOLUME_IS_OFFLINE succeeds only for an offline volume.
    let offline = ioctl(raw, IOCTL_VOLUME_IS_OFFLINE, std::ptr::null_mut(), 0).is_ok();
    if offline {
        ioctl(raw, IOCTL_VOLUME_ONLINE, std::ptr::null_mut(), 0).map_err(|e| {
            LockError::Other(format!("could not bring the volume {path} online: {e}"))
        })?;
    }
    if let Err(e) = ioctl(raw, FSCTL_LOCK_VOLUME, std::ptr::null_mut(), 0) {
        return match e.raw_os_error() {
            // Not a volume (a partition Windows made none for): nothing
            // claims its sectors.
            Some(INVALID_FUNCTION) => Ok(None),
            Some(ACCESS_DENIED | SHARING_VIOLATION | LOCK_VIOLATION) => Err(LockError::InUse(path)),
            _ => Err(LockError::Other(format!("could not lock {path}: {e}"))),
        };
    }
    ioctl(raw, FSCTL_DISMOUNT_VOLUME, std::ptr::null_mut(), 0)
        .map_err(|e| LockError::Other(format!("could not dismount {path}: {e}")))?;
    let mut held = Held::new(vec![h]);
    held.notes.push(format!(
        "locked and dismounted {path}{}",
        if offline {
            " (it was offline: brought online first)"
        } else {
            ""
        }
    ));
    Ok(Some(held))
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
    // One partition: its volume through the partition's own device, which
    // finds it whatever the mount manager lists. Only if Windows' layout
    // can't be read or shows none there, by the mount manager's list.
    let mut notes = Vec::new();
    if let Some(s) = start {
        match lock_partition_volume(n, s) {
            Ok(Some(held)) => return Ok(held),
            // No volume found that way: the list below, as before.
            Ok(None) => {}
            Err(LockError::Other(why)) if why.starts_with("could not read the layout") => {
                notes.push(why)
            }
            Err(e) => return Err(e),
        }
    }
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
        notes.push(format!("locked and dismounted {path}"));
        held.push(h);
    }
    Ok(Held {
        handles: held,
        notes,
    })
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
    (Held::new(held), skipped)
}

/// Opens the whole disk read-only (administrator rights needed), for the
/// partition-table structure check. Nothing is written.
pub fn open_disk_read(disk: &Disk) -> std::io::Result<File> {
    let n = disk_number(disk).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a Windows disk", disk.id),
        )
    })?;
    OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(format!(r"\\.\PhysicalDrive{n}"))
}

/// Whether disk `n` holds removable media (a USB stick, an SD card), as
/// its own device descriptor says (`STORAGE_DEVICE_DESCRIPTOR.
/// RemovableMedia`). Windows treats those differently from fixed disks:
/// no mount folders, no volume snapshots (so no online scan). Asked with
/// no access rights: nothing is read from the disk.
pub fn removable_media(n: u32) -> std::io::Result<bool> {
    /// CTL_CODE(IOCTL_STORAGE_BASE 0x2D, 0x500, METHOD_BUFFERED, FILE_ANY_ACCESS).
    const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
    let h = open_volume(&format!(r"\\.\PhysicalDrive{n}"), 0)?;
    // STORAGE_PROPERTY_QUERY: StorageDeviceProperty (0), PropertyStandardQuery (0).
    let query = [0u8; 12];
    let mut out = [0u8; 512];
    let got = ioctl_in(
        &h,
        IOCTL_STORAGE_QUERY_PROPERTY,
        &query,
        out.as_mut_ptr() as *mut c_void,
        out.len() as u32,
    )?;
    removable_from_descriptor(&out[..got as usize])
}

/// `RemovableMedia` from a `STORAGE_DEVICE_DESCRIPTOR` (Version, Size,
/// DeviceType, DeviceTypeModifier, then RemovableMedia at byte 10).
pub(crate) fn removable_from_descriptor(d: &[u8]) -> std::io::Result<bool> {
    d.get(10).map(|&b| b != 0).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the disk's device descriptor is too short",
        )
    })
}

/// The volume (`\\?\Volume{…}`, no trailing `\`) of the partition that
/// starts at `start` on disk `n`, if Windows has one for it.
pub fn volume_at(n: u32, start: u64) -> Option<String> {
    volumes()
        .into_iter()
        .find(|(_, ex)| matches!(ex[..], [(d, s, _)] if d == n && s == start))
        .map(|(path, _)| path)
}

/// Ejects disk `n` like "Safely remove hardware": Plug and Play is asked
/// to eject its device (`CM_Request_Device_EjectW`), or the device it is
/// part of (a USB enclosure) when the disk itself can't be. Windows asks
/// every driver and app first and refuses (a "veto") while something uses
/// it: never forced.
pub fn eject_device(n: u32) -> Result<(), String> {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_Get_Parent, CM_Request_Device_EjectW, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
        CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
    };
    use windows_sys::Win32::System::Ioctl::{
        GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER,
    };
    /// FILE_DEVICE_DISK.
    const DEVICE_DISK: u32 = 7;
    // SAFETY: a class GUID we own; no enumerator, no window.
    let set = unsafe {
        SetupDiGetClassDevsW(
            &GUID_DEVINTERFACE_DISK,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        )
    };
    if set == -1 {
        return Err(format!(
            "could not list the disks: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut devinst = None;
    for i in 0.. {
        let mut iface = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: our set and structure, its size set.
        if unsafe {
            SetupDiEnumDeviceInterfaces(
                set,
                std::ptr::null(),
                &GUID_DEVINTERFACE_DISK,
                i,
                &mut iface,
            )
        } == 0
        {
            break;
        }
        let mut need = 0u32;
        // SAFETY: asks only for the size needed.
        unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                set,
                &iface,
                std::ptr::null_mut(),
                0,
                &mut need,
                std::ptr::null_mut(),
            )
        };
        if (need as usize) < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() {
            continue;
        }
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
        // SAFETY: the buffer is at least the structure's size and 8-aligned.
        unsafe { (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 };
        let mut info = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: the buffer has `need` bytes, as asked.
        if unsafe {
            SetupDiGetDeviceInterfaceDetailW(
                set,
                &iface,
                detail,
                need,
                std::ptr::null_mut(),
                &mut info,
            )
        } == 0
        {
            continue;
        }
        // The NUL-terminated path after cbSize.
        // SAFETY: inside the buffer; the string ends within `need` bytes.
        let path_ptr = unsafe { std::ptr::addr_of!((*detail).DevicePath) } as *const u16;
        let max = (need as usize - 4) / 2;
        // SAFETY: as above.
        let wide_path = unsafe { std::slice::from_raw_parts(path_ptr, max) };
        let end = wide_path.iter().position(|&c| c == 0).unwrap_or(max);
        let path = String::from_utf16_lossy(&wide_path[..end]);
        // No access rights: nothing is read; the number is a query.
        let Ok(h) = open_volume(&path, 0) else {
            continue;
        };
        let mut num = STORAGE_DEVICE_NUMBER {
            DeviceType: 0,
            DeviceNumber: 0,
            PartitionNumber: 0,
        };
        let got = ioctl(
            h.as_raw_handle() as HANDLE,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            &mut num as *mut _ as *mut c_void,
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
        );
        if got.is_ok() && num.DeviceType == DEVICE_DISK && num.DeviceNumber == n {
            devinst = Some(info.DevInst);
            break;
        }
    }
    // SAFETY: the set from SetupDiGetClassDevsW.
    unsafe { SetupDiDestroyDeviceInfoList(set) };
    let devinst = devinst.ok_or_else(|| format!("disk {n} is not connected"))?;
    let try_eject = |inst: u32| -> Result<(), String> {
        let mut veto = 0i32;
        let mut name = [0u16; 260];
        // SAFETY: our buffers with their lengths.
        let r = unsafe {
            CM_Request_Device_EjectW(inst, &mut veto, name.as_mut_ptr(), name.len() as u32, 0)
        };
        if r == CR_SUCCESS && veto == 0 {
            return Ok(());
        }
        let end = name.iter().position(|&c| c == 0).unwrap_or(0);
        let who = String::from_utf16_lossy(&name[..end]);
        Err(if veto != 0 {
            format!(
                "Windows refused to eject it (in use{})",
                if who.is_empty() {
                    String::new()
                } else {
                    format!(": {who}")
                }
            )
        } else {
            format!("Windows could not eject it (error {r})")
        })
    };
    match try_eject(devinst) {
        Ok(()) => Ok(()),
        Err(first) => {
            let mut parent = 0u32;
            // SAFETY: a device instance from the set above.
            if unsafe { CM_Get_Parent(&mut parent, devinst, 0) } == CR_SUCCESS {
                try_eject(parent).map_err(|_| first)
            } else {
                Err(first)
            }
        }
    }
}

#[cfg(test)]
mod lock_tests {
    use super::partition_number_in;

    /// The partition is found by its start; unused MBR slots (number 0)
    /// never match, also at offset 0.
    #[test]
    fn the_partition_is_found_by_where_it_starts() {
        let layout = [
            (0, 0),
            (1, 1 << 20),
            (2, 301 << 20),
            (0, 0),
            (5, 1601 << 20),
        ];
        assert_eq!(partition_number_in(&layout, 301 << 20), Some(2));
        assert_eq!(partition_number_in(&layout, 1601 << 20), Some(5));
        assert_eq!(partition_number_in(&layout, 0), None);
        assert_eq!(partition_number_in(&layout, 302 << 20), None);
    }
}
