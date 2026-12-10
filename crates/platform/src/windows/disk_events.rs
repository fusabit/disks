//! Tells the app when Windows's disks change: a disk plugged in or
//! removed, a partition (volume) added or removed, a volume mounted or
//! dismounted, a drive letter or mount folder added, removed or changed.
//! Read-only: it opens no disk or volume.
//!
//! Two sources, both only listening:
//! - Plug and Play notifications (`CM_Register_Notification`) for disk and
//!   volume device interfaces: arrival and removal, on a system thread;
//! - every second, the list of volumes and their drive letters and mount
//!   folders from the mount manager (`FindFirstVolumeW`,
//!   `GetVolumePathNamesForVolumeNameW`, what `mountvol` shows); a change
//!   in it is a change. Cheap: no volume is opened, no disk spun up.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Register_Notification, CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER,
    CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CR_SUCCESS, HCMNOTIFICATION,
};
use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumePathNamesForVolumeNameW,
};

/// `GUID_DEVINTERFACE_DISK` and `GUID_DEVINTERFACE_VOLUME` (ntddstor.h).
const DISK: GUID = GUID::from_u128(0x53f56307_b6bf_11d0_94f2_00a0c91efb8b);
const VOLUME: GUID = GUID::from_u128(0x53f5630d_b6bf_11d0_94f2_00a0c91efb8b);

struct Watcher {
    ready: AtomicBool,
    on_change: Box<dyn Fn() + Send + Sync>,
}

impl Watcher {
    fn fire(&self) {
        if self.ready.load(Ordering::SeqCst) {
            (self.on_change)();
        }
    }
}

unsafe extern "system" fn pnp_event(
    _notify: HCMNOTIFICATION,
    context: *const c_void,
    _action: CM_NOTIFY_ACTION,
    _data: *const CM_NOTIFY_EVENT_DATA,
    _size: u32,
) -> u32 {
    // SAFETY: `context` is the leaked `Watcher`, alive for the process.
    unsafe { &*(context as *const Watcher) }.fire();
    0
}

/// Every volume (`\\?\Volume{…}\`) with its drive letters and mount
/// folders, sorted: what changes when something is plugged, unplugged,
/// mounted, dismounted or given another letter.
pub fn volume_paths() -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let mut name = [0u16; 64];
    // SAFETY: buffers are ours and their lengths are passed.
    unsafe {
        let find = FindFirstVolumeW(name.as_mut_ptr(), name.len() as u32);
        if find == INVALID_HANDLE_VALUE {
            return out;
        }
        loop {
            let mut paths = vec![0u16; 512];
            let mut needed = 0u32;
            let mut ok = GetVolumePathNamesForVolumeNameW(
                name.as_ptr(),
                paths.as_mut_ptr(),
                paths.len() as u32,
                &mut needed,
            ) != 0;
            if !ok && needed as usize > paths.len() {
                paths = vec![0u16; needed as usize];
                ok = GetVolumePathNamesForVolumeNameW(
                    name.as_ptr(),
                    paths.as_mut_ptr(),
                    paths.len() as u32,
                    &mut needed,
                ) != 0;
            }
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let volume = String::from_utf16_lossy(&name[..end]);
            let list = if ok { split_multi(&paths) } else { Vec::new() };
            out.push((volume, list));
            if FindNextVolumeW(find, name.as_mut_ptr(), name.len() as u32) == 0 {
                break;
            }
        }
        FindVolumeClose(find);
    }
    out.sort();
    out
}

/// A REG_MULTI_SZ-style list: strings ended by NUL, the list by another.
fn split_multi(buf: &[u16]) -> Vec<String> {
    buf.split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// Calls `on_change` after every disk or volume change, for the rest of
/// the process (on a system thread or the watcher's own). Callers
/// debounce: one plug-in gives several events.
pub fn watch(on_change: impl Fn() + Send + Sync + 'static) -> Result<(), String> {
    let watcher: &'static Watcher = Box::leak(Box::new(Watcher {
        ready: AtomicBool::new(false),
        on_change: Box::new(on_change),
    }));
    for class in [DISK, VOLUME] {
        let mut filter = CM_NOTIFY_FILTER {
            cbSize: size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            ..Default::default()
        };
        filter.u.DeviceInterface.ClassGuid = class;
        let mut handle: HCMNOTIFICATION = std::ptr::null_mut();
        // SAFETY: the filter is fully initialised, the context lives for
        // the process; the registration is never removed.
        let r = unsafe {
            CM_Register_Notification(
                &filter,
                watcher as *const Watcher as *const c_void,
                Some(pnp_event),
                &mut handle,
            )
        };
        if r != CR_SUCCESS {
            return Err(format!("CM_Register_Notification failed ({r})"));
        }
    }
    std::thread::Builder::new()
        .name("volume-paths".into())
        .spawn(move || {
            let mut last = volume_paths();
            watcher.ready.store(true, Ordering::SeqCst);
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let now = volume_paths();
                if now != last {
                    last = now;
                    watcher.fire();
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_strings_are_split() {
        let w = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        let mut buf = w(r"C:\");
        buf.push(0);
        buf.extend(w(r"D:\Mounted\"));
        buf.extend([0, 0, 0]);
        assert_eq!(split_multi(&buf), [r"C:\", r"D:\Mounted\"]);
        assert!(split_multi(&[0, 0]).is_empty());
    }

    #[test]
    fn volumes_are_listed_without_opening_any() {
        // Mount manager only; every volume Windows has.
        let v = volume_paths();
        assert!(!v.is_empty());
        assert!(v.iter().all(|(name, _)| name.starts_with(r"\\?\Volume{")));
    }
}
