//! "Check for errors": reading what `diskutil verifyDisk` / `verifyVolume`
//! report, and a structure check of the partition table for disks where
//! `verifyDisk` can't run (MBR disks: diskutil only verifies GPT).
//!
//! Pure: the app runs the read-only commands through `disk-io` and passes
//! the output here. "macOS can't check this" is never shown as a failure.

use serde::{Deserialize, Serialize};

use crate::{Disk, FsKind};

/// The outcome of checking one thing (the partition table, a partition).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckStatus {
    Ok,
    /// Real problems: shown in red, a repair can be queued.
    Problems,
    /// macOS can't check it; shown in a neutral colour, never as a failure.
    NotChecked,
}

/// One line of the combined result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckItem {
    /// "Partition table" or the partition's display name.
    pub name: String,
    /// The partition identifier, or `None` for the partition table.
    pub partition: Option<String>,
    pub status: CheckStatus,
    /// One short sentence for the user.
    pub message: String,
    /// The command that ran, if any, and its full output.
    pub command: Option<String>,
    pub output: String,
}

pub const NOT_CHECKED_FS: &str = "Not checked: macOS can't verify this file system";
pub const NO_PROBLEMS: &str = "No problems found.";

/// diskutil error codes meaning "this check is not available here", not
/// "this disk is damaged". -69773 and -69771 come from `verifyDisk` on
/// disks it does not support (MBR, too small); -69846 is "Unrecognized
/// file system" from `verifyVolume`.
const UNSUPPORTED_CODES: [&str; 3] = ["(-69773)", "(-69771)", "(-69846)"];
const UNSUPPORTED_TEXT: [&str; 5] = [
    "unable to verify this whole disk",
    "unrecognized file system",
    "does not support",
    "is not supported",
    "not supported for this",
];

fn says_unsupported(output: &str) -> bool {
    let lower = output.to_lowercase();
    UNSUPPORTED_CODES.iter().any(|c| output.contains(c))
        || UNSUPPORTED_TEXT.iter().any(|t| lower.contains(t))
}

/// Reads the result of `diskutil verifyDisk`.
pub fn disk_status(success: bool, output: &str) -> CheckStatus {
    if success {
        CheckStatus::Ok
    } else if says_unsupported(output) || says_no_permission(output) || says_busy(output) {
        CheckStatus::NotChecked
    } else {
        CheckStatus::Problems
    }
}

/// The check could not open the device: no administrator rights (macOS
/// lets only root read physical disks). Never a sign of damage, even when
/// the tool goes on to say so (`ntfsfix` then reports "Volume is corrupt").
pub fn says_no_permission(output: &str) -> bool {
    let lower = output.to_lowercase();
    [
        "permission denied",
        "operation not permitted",
        "must be root",
    ]
    .iter()
    .any(|t| lower.contains(t))
}

/// The check could not open the device because it was in use ("Resource
/// busy"). Never a sign of damage either.
pub fn says_busy(output: &str) -> bool {
    let lower = output.to_lowercase();
    lower.contains("resource busy") || lower.contains("device busy")
}

pub const NOT_CHECKED_BUSY: &str =
    "Not checked: the partition was in use (Resource busy). This is not a sign of damage; try again.";

pub const NOT_CHECKED_PERMISSION: &str =
    "Not checked: administrator rights are needed to read this disk.";

/// Reads the result of `diskutil verifyVolume`.
pub fn volume_status(success: bool, output: &str) -> CheckStatus {
    disk_status(success, output)
}

/// False for file systems neither macOS nor our bundled tools can check
/// (ext2/3/4 use `e2fsck`, NTFS `ntfsfix`; see `commands::verify`).
pub fn can_verify(fs: FsKind) -> bool {
    !matches!(
        fs,
        FsKind::Btrfs | FsKind::Xfs | FsKind::LinuxSwap | FsKind::Unallocated | FsKind::Unknown
    )
}

/// Problems in the layout macOS reports: partitions that overlap or reach
/// past the end of the disk.
pub fn layout_problems(d: &Disk) -> Vec<String> {
    let mut out = Vec::new();
    let mut parts: Vec<(u64, u64, &str)> = d
        .partitions
        .iter()
        .filter_map(|p| {
            p.offset
                .map(|o| (o, o.saturating_add(p.size), p.id.as_str()))
        })
        .collect();
    parts.sort();
    for w in parts.windows(2) {
        if w[1].0 < w[0].1 {
            out.push(format!("{} and {} overlap.", w[0].2, w[1].2));
        }
    }
    for (_, end, id) in &parts {
        if *end > d.size {
            out.push(format!("{id} reaches past the end of the disk."));
        }
    }
    out
}

fn u32_at(b: &[u8], at: usize) -> u64 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as u64
}

/// Structure check of an MBR (the disk's first 512 bytes): the boot
/// signature, valid boot flags, every entry inside the disk, no overlaps.
/// `disk_blocks` is the disk size in 512-byte (or native) blocks.
pub fn mbr_problems(sector0: &[u8], disk_blocks: u64) -> Vec<String> {
    if sector0.len() < 512 {
        return vec!["The first sector of the disk could not be read completely.".into()];
    }
    if sector0[510] != 0x55 || sector0[511] != 0xAA {
        return vec!["The partition table has no valid MBR signature.".into()];
    }
    let mut out = Vec::new();
    let mut used: Vec<(u64, u64, usize)> = Vec::new();
    for i in 0..4 {
        let e = &sector0[446 + i * 16..446 + (i + 1) * 16];
        let (flag, ty, start, n) = (e[0], e[4], u32_at(e, 8), u32_at(e, 12));
        if ty == 0 && n == 0 {
            continue;
        }
        let slot = i + 1;
        if flag != 0x00 && flag != 0x80 {
            out.push(format!(
                "Entry {slot} has an invalid boot flag (0x{flag:02X})."
            ));
        }
        if ty == 0 {
            out.push(format!("Entry {slot} has a size but no partition type."));
        }
        if ty == 0xEE {
            // Protective MBR of a GPT disk: covers the whole disk by design.
            continue;
        }
        if start == 0 || n == 0 {
            out.push(format!("Entry {slot} has an invalid start or size."));
            continue;
        }
        if start + n > disk_blocks {
            out.push(format!("Entry {slot} reaches past the end of the disk."));
        }
        for &(s, e, other) in &used {
            if start < e && s < start + n {
                out.push(format!("Entries {other} and {slot} overlap."));
            }
        }
        used.push((start, start + n, slot));
    }
    out
}

/// The partition-table line of the combined result, from the structure
/// checks above.
pub fn table_item(problems: &[String], what_was_checked: &str) -> CheckItem {
    CheckItem {
        name: "Partition table".into(),
        partition: None,
        status: if problems.is_empty() {
            CheckStatus::Ok
        } else {
            CheckStatus::Problems
        },
        message: if problems.is_empty() {
            format!("{NO_PROBLEMS} ({what_was_checked})")
        } else {
            problems.join(" ")
        },
        command: None,
        output: String::new(),
    }
}

/// The one-sentence message for a command result.
pub fn message_for(status: CheckStatus, output: &str) -> String {
    match status {
        CheckStatus::Ok => NO_PROBLEMS.into(),
        CheckStatus::NotChecked if says_busy(output) => NOT_CHECKED_BUSY.into(),
        CheckStatus::NotChecked if says_no_permission(output) => NOT_CHECKED_PERMISSION.into(),
        CheckStatus::NotChecked => NOT_CHECKED_FS.into(),
        CheckStatus::Problems => last_error_line(output)
            .map(|l| format!("Problems found: {l}"))
            .unwrap_or_else(|| "Problems found, or the check could not finish.".into()),
    }
}

fn last_error_line(output: &str) -> Option<String> {
    output
        .lines()
        .map(str::trim)
        .rev()
        .find(|l| {
            let l = l.to_lowercase();
            l.contains("error")
                || l.contains("corrupt")
                || l.contains("invalid")
                || l.contains("needs to be repaired")
        })
        .map(str::to_string)
}

#[cfg(test)]
#[path = "check_tests.rs"]
mod tests;
