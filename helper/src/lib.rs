//! Fusabit Disks helper: the only program that applies queued changes.
//!
//! The app never writes to a disk itself. On Apply it hands the helper a
//! [`protocol::Request`] (JSON: the queued `Operation`s and the disks they
//! touch, never commands or shell strings) and reads [`protocol::Event`]s
//! back. The helper trusts nothing in the request: it scans the disks
//! itself, re-checks every safety rule ([`validate`]), plans the queue with
//! `core`, and runs each step through the `disk-io` chokepoint
//! ([`execute`]), which checks every command once more.
//!
//! How the helper is started is the app's business (`helper_client.rs` in
//! the app): as the user for disk images, with administrator rights through
//! the macOS authorization prompt for physical disks, and later as a signed
//! SMAppService daemon. The request, the checks and the events stay the same.

pub mod execute;
pub mod files;
pub mod inspect;
pub mod log;
pub mod moves;
pub mod protocol;
pub mod validate;

use fusabit_core::Inventory;

/// Scans the disks (read-only), with ext/NTFS details from `disk-io`.
#[cfg(target_os = "macos")]
pub fn discover() -> Result<Inventory, String> {
    let mut inv = fusabit_platform::discover().map_err(|e| e.to_string())?;
    fusabit_disk_io::probe::enrich(&mut inv);
    Ok(inv)
}

#[cfg(not(target_os = "macos"))]
pub fn discover() -> Result<Inventory, String> {
    Err("Disk listing is only implemented for macOS so far.".into())
}

/// A disk image attached with `hdiutil` (the same rule as `disk-io`).
pub fn is_disk_image(d: &fusabit_core::Disk) -> bool {
    d.is_virtual && d.bus.as_deref() == Some("Disk Image")
}
