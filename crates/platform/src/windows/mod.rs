//! Windows discovery, read-only: the Storage Management classes
//! (`MSFT_Disk`, `MSFT_Partition`, `MSFT_Volume` in
//! `root/Microsoft/Windows/Storage`) and `Win32_PageFileUsage`, asked once
//! through Windows PowerShell (`run.rs`), which needs no administrator
//! rights and opens no device.
//!
//! Parsing and assembly ([`build_inventory`]) and the protection rules
//! ([`protect`]) are plain Rust and compile everywhere, so they are
//! unit-tested on every platform; only running PowerShell is Windows-only.
//!
//! Identifiers are Windows' own, never renumbered: a disk is
//! `PhysicalDriveN` (device `\\.\PhysicalDriveN`, "Disk N" in Disk
//! Management), a partition `HarddiskNPartitionM` (the NT device
//! `\Device\HarddiskN\PartitionM`, "Partition M" in diskpart).

mod assemble;
#[cfg(target_os = "windows")]
pub mod disk_events;
pub mod protect;
#[cfg(target_os = "windows")]
mod run;

pub use assemble::{build_inventory, parse_scan, Scan, WinDisk, WinPartition, WinVolume};
pub use protect::protect;
#[cfg(target_os = "windows")]
pub use run::discover;

/// Errors from Windows discovery.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not read the disk list from Windows: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("could not run Windows PowerShell: {0}")]
    Io(#[from] std::io::Error),
    #[error("Windows PowerShell could not list the disks: {0}")]
    Command(String),
}

#[cfg(test)]
mod tests;
