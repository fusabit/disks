//! macOS discovery via `diskutil list -plist` and `diskutil info -plist`.

mod assemble;
#[cfg(target_os = "macos")]
pub mod disk_events;
pub mod in_use;
#[cfg(target_os = "macos")]
pub mod mount_guard;
#[cfg(target_os = "macos")]
pub mod mounts;
mod plist_types;
#[cfg(target_os = "macos")]
mod run;

pub use assemble::{apply_mount_table, build_inventory, ids_needing_info};
pub use plist_types::{
    parse_hdiutil_info, parse_info, parse_list, parse_resize_limits, DiskutilInfo, DiskutilList,
    HdiutilInfo,
};
#[cfg(target_os = "macos")]
pub use run::{discover, discover_disks, discover_quick, is_valid_device_id};

/// Errors from macOS discovery.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not parse diskutil output: {0}")]
    Parse(#[from] plist::Error),
    #[error("could not run diskutil: {0}")]
    Io(#[from] std::io::Error),
    #[error("{args} failed: {stderr}")]
    Command { args: String, stderr: String },
    #[error("refusing invalid device identifier {0:?}")]
    InvalidDeviceId(String),
}

#[cfg(test)]
mod tests;
