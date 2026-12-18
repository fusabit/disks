//! Fusabit Disks core: the disk model and safety rules.
//!
//! This crate is pure logic. It never calls the operating system, so all of
//! it can be unit-tested anywhere. `core` decides, `disk-io` executes.

pub mod alloc;
pub mod apfs;
pub mod check;
pub mod commands;
pub mod estimate;
pub mod fat32;
pub mod fs_kind;
pub mod identify;
pub mod model;
pub mod ops;
pub mod probe;
pub mod queue;
pub mod reader;
pub mod safety;
pub mod supported;
pub mod table;
pub mod units;
pub mod verify;

pub use fs_kind::{partition_display_name, FsKind, NO_NAME};
pub use model::*;
pub use safety::{assess, Protection, ProtectionReason};
