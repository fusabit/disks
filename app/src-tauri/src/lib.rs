//! Tauri shell for Fusabit Disks.
//!
//! The UI can only call the commands registered by the platform's module,
//! and it never builds raw commands (see ARCHITECTURE.md): it sends
//! operations, `core` plans and validates them, and `disk-io` runs the
//! resulting commands in the separate helper.
//!
//! - `macos.rs`: the full app (also built on Linux until Linux has its own).
//! - `windows.rs`: read-only so far: lists disks, changes nothing, and does
//!   not link the helper or `disk-io` at all.

#[cfg(target_os = "macos")]
mod authorize;
#[cfg(not(windows))]
mod helper_client;
#[cfg(not(windows))]
mod macos;
#[cfg(not(windows))]
mod menu;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
pub use macos::{run, self_check};
#[cfg(windows)]
pub use windows::{run, self_check};
