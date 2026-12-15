//! Disk discovery for Fusabit Disks.
//!
//! macOS uses `diskutil` (read-only subcommands only), Windows the Storage
//! Management classes through PowerShell (read-only). Parsing is plain
//! Rust and compiles on every platform so it can be tested anywhere; only
//! actually running `diskutil` or PowerShell is platform-specific.

pub mod files;
pub mod macos;
pub mod windows;

#[cfg(target_os = "macos")]
pub use macos::{discover, discover_disks, discover_quick};

/// On Windows one scan gives everything; the quick first look is the same.
#[cfg(target_os = "windows")]
pub use windows::{discover, discover as discover_quick};
