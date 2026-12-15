//! Raw device access chokepoint.
//!
//! Every read from or write to a block device must go through this crate.
//! No other crate in the workspace may open `/dev/disk*`, `/dev/rdisk*`,
//! `/dev/sd*`, `\\.\PhysicalDrive*` or similar.
//!
//! Changes are made by running `diskutil` (see [`tool`]), which is also
//! the only way this program starts a tool that changes a disk, and by our
//! own partition-table writer ([`raw`]) for table changes `diskutil` can't
//! make. Discovery uses read-only `diskutil` queries in the `platform`
//! crate and never opens a device; recognising ext and NTFS partitions
//! (reading their first bytes) happens here, in [`probe`].

pub mod journal;
#[cfg(unix)]
pub mod probe;
pub mod raw;
pub mod tool;
#[cfg(windows)]
pub mod win;
#[cfg(windows)]
pub mod winbusy;
#[cfg(windows)]
pub mod winguard;
#[cfg(windows)]
pub mod winletter;
#[cfg(windows)]
pub mod winpolicy;
#[cfg(windows)]
pub mod winprobe;
#[cfg(windows)]
mod winstorage;

use std::fmt;

/// Error returned by a device backend.
#[derive(Debug)]
pub struct DeviceError(pub String);

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DeviceError {}

/// A block device opened through this crate.
///
/// Backends (one per OS, behind `#[cfg(target_os = ...)]`) will implement
/// this trait. Writes will only ever be issued for operations that `core`
/// has planned and validated and that the user has explicitly applied.
pub trait Device {
    /// Device size in bytes.
    fn size(&self) -> Result<u64, DeviceError>;
    /// Logical block size in bytes.
    fn block_size(&self) -> Result<u32, DeviceError>;
    /// Read `buf.len()` bytes starting at byte `offset`.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), DeviceError>;
}
