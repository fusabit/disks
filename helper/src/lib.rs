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

// The same helper on macOS and Windows (started through UAC there). Only
// the file checks differ (`files.rs`: modes and owners; `files_windows.rs`:
// the folder's ACL and owner, no reparse points), and mounting and
// ejecting (`release.rs`) is macOS only so far.
/// "0.1.0 (build 2ae6822abcde)": the helper's version and the commit it
/// was built from (`build.rs`), printed and logged at the start of every
/// run.
pub const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (build ",
    env!("FUSABIT_BUILD"),
    ")"
);

pub mod execute;
#[cfg(unix)]
pub mod files;
#[cfg(windows)]
#[path = "files_windows.rs"]
pub mod files;
pub mod inspect;
pub mod log;
pub mod moves;
pub mod protocol;
pub mod release;
pub mod validate;

use fusabit_core::Inventory;

/// Scans the disks (read-only), with ext/NTFS details from `disk-io`.
#[cfg(target_os = "macos")]
pub fn discover() -> Result<Inventory, String> {
    let started = std::time::Instant::now();
    let mut inv = fusabit_platform::discover().map_err(|e| e.to_string())?;
    fusabit_disk_io::probe::enrich(&mut inv);
    log::time("scan of every disk", started);
    Ok(inv)
}

/// How much a rescan during Apply reads ([`discover_disks`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// The layout and what each partition holds: enough to find
    /// partitions and to verify a step against its preview.
    Layout,
    /// Also the space in use and the resize limits (bundled tools and
    /// macOS asked): before a step that resizes or moves.
    Full,
}

/// Scans only `disks` (and lists the rest without details, as
/// protected): the helper's rescans during Apply.
#[cfg(target_os = "macos")]
pub fn discover_disks(disks: &[String], detail: Detail) -> Result<Inventory, String> {
    let started = std::time::Instant::now();
    let mut inv = fusabit_platform::discover_disks(disks, detail == Detail::Full)
        .map_err(|e| e.to_string())?;
    match detail {
        Detail::Full => fusabit_disk_io::probe::enrich(&mut inv),
        Detail::Layout => fusabit_disk_io::probe::enrich_layout(&mut inv),
    }
    log::time(
        &format!("scan of {} ({detail:?})", disks.join(", ")),
        started,
    );
    Ok(inv)
}

/// Windows: one scan of every disk (Windows' Storage Management, which
/// also sets the locks on what Windows needs: never taken from the
/// request).
#[cfg(windows)]
pub fn discover() -> Result<Inventory, String> {
    let started = std::time::Instant::now();
    let mut inv = fusabit_platform::windows::discover().map_err(|e| e.to_string())?;
    fusabit_disk_io::winprobe::enrich_windows(&mut inv);
    log::time("scan of every disk", started);
    Ok(inv)
}

/// Windows: the same scan. `Layout` reads the partitions Windows does not
/// mount only on the disks being changed (a step's verification must see
/// an ext label `tune2fs` just wrote); `Full` reads them on every disk.
#[cfg(windows)]
pub fn discover_disks(disks: &[String], detail: Detail) -> Result<Inventory, String> {
    let started = std::time::Instant::now();
    let mut inv = fusabit_platform::windows::discover().map_err(|e| e.to_string())?;
    if detail == Detail::Full {
        fusabit_disk_io::winprobe::enrich_windows(&mut inv);
        // Before a resize: FAT's real limits.
        fusabit_disk_io::winprobe::enrich_fat(&mut inv, disks);
    } else {
        fusabit_disk_io::winprobe::enrich_windows_disks(&mut inv, disks);
    }
    log::time(
        &format!("scan of {} ({detail:?})", disks.join(", ")),
        started,
    );
    Ok(inv)
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn discover_disks(_disks: &[String], _detail: Detail) -> Result<Inventory, String> {
    Err("Disk listing is not implemented on this system.".into())
}

#[cfg(not(any(target_os = "macos", windows)))]
pub fn discover() -> Result<Inventory, String> {
    Err("Disk listing is not implemented on this system.".into())
}

/// A disk image attached with `hdiutil` (the same rule as `disk-io`).
pub fn is_disk_image(d: &fusabit_core::Disk) -> bool {
    d.is_virtual && d.bus.as_deref() == Some("Disk Image")
}
