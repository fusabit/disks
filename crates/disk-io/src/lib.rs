//! Raw device access chokepoint.
//!
//! Every read from or write to a block device must go through this crate.
//! No other crate in the workspace may open `/dev/disk*`, `/dev/rdisk*`,
//! `/dev/sd*`, `\\.\PhysicalDrive*` or similar.
//!
//! At this stage (MVP step 1: read-only listing) nothing needs raw access,
//! so this crate only defines the interface. There are deliberately no
//! backends yet: discovery uses `diskutil` in the `platform` crate, which
//! never opens a device itself.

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
