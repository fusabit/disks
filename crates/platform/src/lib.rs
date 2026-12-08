//! Disk discovery for Fusabit Disks.
//!
//! macOS uses `diskutil` (read-only subcommands only). Parsing is plain
//! Rust and compiles on every platform so it can be tested anywhere; only
//! actually running `diskutil` is macOS-specific.

pub mod macos;

#[cfg(target_os = "macos")]
pub use macos::{discover, discover_disks, discover_quick};
