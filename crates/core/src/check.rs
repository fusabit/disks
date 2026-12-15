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

// ------------------------------------------------------------- Windows

/// Windows: a file system nothing on Windows can check.
pub const NOT_CHECKED_FS_WINDOWS: &str = "Not checked: Windows can't verify this file system";

/// Windows: what `Repair-Volume -Scan` (NTFS) and `chkdsk` (FAT, exFAT)
/// check; the bundled `fsck_hfs` checks HFS+ and `e2fsck` ext2/3/4.
pub fn can_verify_on_windows(fs: FsKind) -> bool {
    matches!(
        fs,
        FsKind::Ntfs
            | FsKind::Exfat
            | FsKind::Fat32
            | FsKind::Fat16
            | FsKind::Fat12
            | FsKind::HfsPlus
            | FsKind::Ext2
            | FsKind::Ext3
            | FsKind::Ext4
    )
}

/// Reads `e2fsck -f -n` (exit 0: clean; 4: errors left uncorrected, which
/// is how a read-only check reports problems; 8 and up: it could not
/// check).
pub fn e2fsck_status(code: Option<i32>) -> CheckStatus {
    match code {
        Some(0) => CheckStatus::Ok,
        Some(c) if c & 4 != 0 && c < 8 => CheckStatus::Problems,
        _ => CheckStatus::NotChecked,
    }
}

/// The one-sentence message for `e2fsck -f -n`.
pub fn e2fsck_message(status: CheckStatus, output: &str) -> String {
    match status {
        CheckStatus::Ok => NO_PROBLEMS.into(),
        CheckStatus::Problems => {
            "Problems found: the ext file system needs a repair. Queue a repair to fix it.".into()
        }
        CheckStatus::NotChecked => {
            let last = output
                .lines()
                .map(str::trim)
                .rfind(|l| !l.is_empty() && !l.starts_with("e2fsck "));
            match last {
                Some(l) => format!("Not checked: {l}"),
                None => "Not checked: there is no ext file system on this partition.".into(),
            }
        }
    }
}

/// Reads `fsck_hfs -n` (exit 0: clean; 8 with "corrupt": problems).
pub fn fsck_hfs_status(code: Option<i32>, output: &str) -> CheckStatus {
    match code {
        Some(0) => CheckStatus::Ok,
        _ if output.contains("found corrupt") || output.contains("needs to be repaired") => {
            CheckStatus::Problems
        }
        _ => CheckStatus::NotChecked,
    }
}

/// The one-sentence message for `fsck_hfs -n`. Its banner ("** <device>
/// (NO WRITE)", "Executing fsck_hfs (version …)") is never the reason:
/// with nothing after it, fsck_hfs found no HFS+ volume at all.
pub fn fsck_hfs_message(status: CheckStatus, output: &str) -> String {
    match status {
        CheckStatus::Ok => NO_PROBLEMS.into(),
        CheckStatus::Problems => {
            "Problems found: the HFS+ volume needs a repair. Queue a repair to fix it.".into()
        }
        CheckStatus::NotChecked => {
            let last = output.lines().map(str::trim).rfind(|l| {
                !l.is_empty() && !l.starts_with("** ") && !l.starts_with("Executing fsck_hfs")
            });
            match last {
                Some(l) => format!("Not checked: {l}"),
                None => "Not checked: there is no HFS+ volume on this partition.".into(),
            }
        }
    }
}

/// The result words of `disk-io`'s Windows `scan`: `Repair-Volume`'s
/// own (`NoErrorsFound`, `ScanNeeded`, `SpotFixNeeded`,
/// `FullRepairNeeded`), or for chkdsk `ErrorsFound`.
const SCAN_PROBLEMS: [&str; 4] = [
    "ScanNeeded",
    "SpotFixNeeded",
    "FullRepairNeeded",
    "ErrorsFound",
];

/// The volume is in use or locked by someone else (not damage).
fn says_in_use_windows(output: &str) -> bool {
    let lower = output.to_lowercase();
    lower.contains("in use by another process")
        || lower.contains("being used by another process")
        || lower.contains("is in use")
}

/// Reads the result of a Windows `scan` (read-only).
pub fn scan_status(success: bool, output: &str) -> CheckStatus {
    let words: Vec<&str> = output.split_whitespace().collect();
    if success && words.contains(&"NoErrorsFound") {
        CheckStatus::Ok
    } else if SCAN_PROBLEMS.iter().any(|p| words.contains(p)) {
        CheckStatus::Problems
    } else {
        CheckStatus::NotChecked
    }
}

/// The one-sentence message for a Windows `scan`.
pub fn scan_message(status: CheckStatus, output: &str) -> String {
    match status {
        CheckStatus::Ok => NO_PROBLEMS.into(),
        CheckStatus::Problems => {
            let fix = if output.contains("FullRepairNeeded") {
                "it needs a full repair"
            } else if output.contains("SpotFixNeeded") {
                "it needs a quick repair"
            } else {
                "it needs a repair"
            };
            format!("Problems found: Windows says {fix}. Queue a repair to fix it.")
        }
        CheckStatus::NotChecked if says_in_use_windows(output) => {
            "Not checked: the partition was in use. This is not a sign of damage; try again.".into()
        }
        CheckStatus::NotChecked if output.to_lowercase().contains("access is denied") => {
            NOT_CHECKED_PERMISSION.into()
        }
        CheckStatus::NotChecked => {
            let last = output
                .lines()
                .map(str::trim)
                .rfind(|l| !l.is_empty())
                .unwrap_or("the check could not run");
            format!("Not checked: {last}")
        }
    }
}

fn first_upper(s: &str) -> String {
    let mut c = s.chars();
    let mut out: String = c
        .next()
        .map(|f| f.to_uppercase().collect())
        .unwrap_or_default();
    out.push_str(c.as_str());
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

/// Structure check of a GPT, read-only, for disks where no OS tool checks
/// the partition map (Windows): both headers (checksums, where they are,
/// where they point: `table::gpt_check_layout`) and both entry arrays'
/// checksums. `read(lba, bytes)` reads whole blocks of the disk.
pub fn gpt_problems(
    read: &mut dyn FnMut(u64, u64) -> Result<Vec<u8>, String>,
    disk_blocks: u64,
    block: u64,
) -> Vec<String> {
    use crate::table::{crc32, gpt_check_layout, gpt_locate};
    let primary = match read(1, block) {
        Ok(b) => b,
        Err(e) => return vec![format!("The GPT header could not be read: {e}.")],
    };
    let loc = match gpt_locate(&primary, block) {
        Ok(l) => l,
        Err(e) => return vec![first_upper(&e)],
    };
    if loc.backup_lba >= disk_blocks {
        return vec!["The backup GPT header is beyond the end of the disk.".into()];
    }
    let backup = match read(loc.backup_lba, block) {
        Ok(b) => b,
        Err(e) => return vec![format!("The backup GPT header could not be read: {e}.")],
    };
    let mut out = Vec::new();
    if let Err(e) = gpt_check_layout(&primary, &backup, disk_blocks, block) {
        out.push(first_upper(&e));
        return out;
    }
    let array_len = u32_at(&primary, 80) * u32_at(&primary, 84);
    for (header, which) in [(&primary, "primary"), (&backup, "backup")] {
        let lba = u64_at(header, 72);
        match read(lba, loc.entries_len) {
            Ok(e) if e.len() as u64 >= array_len => {
                if crc32(&e[..array_len as usize]) as u64 != u32_at(header, 88) {
                    out.push(format!("The {which} GPT entry array's checksum is wrong."));
                }
            }
            Ok(_) | Err(_) => out.push(format!("The {which} GPT entry array could not be read.")),
        }
    }
    out
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
