//! Checking the real result of every step of Apply against its preview.
//!
//! After a step's commands ran, the helper scans the disk again and calls
//! [`verify_step`] with the layout `ops::plan` predicted for that step. A
//! step is only reported done when the disk really is what the preview
//! showed: the table type, every partition's start and size, and for
//! partitions the step created or formatted their file system (read from
//! the partition's own first bytes, [`crate::probe::detect_fs`], not from
//! what macOS last reported) and a partition type that fits it. Pure:
//! the caller reads the disk. A renamed partition must have its new name.

use crate::model::{Disk, Partition};
use crate::ops::{scheme_of, DiskPreview, RegionContent, SimScheme};
use crate::units::{format_bytes, MIB};
use crate::FsKind;

/// What `real_fs` says about a partition: `Some(Some(kind))` read from its
/// first bytes, `Some(None)` read but nothing recognised, `None` could not
/// be read (then what macOS reports is used).
pub type RealFs<'a> = &'a dyn Fn(&Partition) -> Option<Option<FsKind>>;

fn scheme_text(s: SimScheme) -> &'static str {
    match s {
        SimScheme::Gpt => "a GPT partition table",
        SimScheme::Mbr => "an MBR partition table",
        SimScheme::None => "no partition table",
        SimScheme::Unsupported => "a partition table of another type",
    }
}

/// Whether a partition type, as macOS or Windows (our own names in
/// `platform::windows`, "Apple HFS") names it, fits the file system.
/// Unknown types (`None`) are not held against it.
pub fn type_fits(fs: FsKind, type_name: Option<&str>) -> bool {
    let Some(t) = type_name else { return true };
    let t = t.to_ascii_lowercase();
    let any = |names: &[&str]| names.iter().any(|n| t.contains(n));
    match fs {
        FsKind::Apfs => any(&["apple_apfs", "apple apfs", "7c3457ef"]),
        FsKind::HfsPlus => any(&["apple_hfs", "apple hfs", "48465300"]),
        // "NTFS/exFAT", "FAT32", "FAT16": Windows' names of MBR types.
        FsKind::Exfat | FsKind::Ntfs => any(&[
            "microsoft basic data",
            "windows_ntfs",
            "ebd0a0a2",
            "ntfs/exfat",
        ]),
        FsKind::Fat32 | FsKind::Fat16 | FsKind::Fat12 => any(&[
            "microsoft basic data",
            "ebd0a0a2",
            "dos_fat",
            "windows_fat",
            "fat32",
            "fat16",
        ]),
        FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4 => any(&["linux"]),
        _ => true,
    }
}

/// Checks `after` (a fresh scan) against `expected` (the preview of the
/// step, from `ops::plan` on `before`). The error says, in plain words,
/// what differs.
pub fn verify_step(
    expected: &DiskPreview,
    before: &Disk,
    after: &Disk,
    real_fs: RealFs,
) -> Result<(), String> {
    let got = scheme_of(after);
    if got != expected.scheme {
        return Err(format!(
            "{} has {} instead of {}",
            after.id,
            scheme_text(got),
            scheme_text(expected.scheme)
        ));
    }
    let mut unmatched: Vec<&Partition> = after.partitions.iter().collect();
    for r in &expected.regions {
        let what = match &r.content {
            RegionContent::Free => continue,
            RegionContent::New { fs, .. } => Some(*fs),
            RegionContent::Existing { partition } => {
                if let Some(f) = expected.formats.iter().find(|f| &f.partition == partition) {
                    Some(f.fs)
                } else if expected.resized.contains(partition) {
                    // Moved or resized: still the same file system.
                    before
                        .partitions
                        .iter()
                        .find(|p| &p.id == partition)
                        .map(|p| p.fs)
                        .filter(|fs| !matches!(fs, FsKind::Unknown | FsKind::Unallocated))
                } else {
                    None
                }
            }
        };
        let at = format_bytes(r.offset);
        let Some(i) = unmatched.iter().position(|p| p.offset == Some(r.offset)) else {
            return Err(format!(
                "there is no partition at {at} ({} planned there)",
                format_bytes(r.size)
            ));
        };
        let p = unmatched.remove(i);
        if p.size.abs_diff(r.size) >= MIB {
            return Err(format!(
                "the partition at {at} has {} instead of {}",
                format_bytes(p.size),
                format_bytes(r.size)
            ));
        }
        if let RegionContent::Existing { partition } = &r.content {
            if let Some(rn) = expected.renames.iter().find(|x| &x.partition == partition) {
                let got = p.label().unwrap_or("");
                if got != rn.name {
                    let named = |n: &str| {
                        if n.is_empty() {
                            "no name".to_string()
                        } else {
                            format!("the name “{n}”")
                        }
                    };
                    return Err(format!(
                        "the partition at {at} has {} instead of {}",
                        named(got),
                        named(&rn.name)
                    ));
                }
            }
        }
        let Some(want) = what else { continue };
        let found = match real_fs(p) {
            Some(Some(kind)) => kind,
            Some(None) => {
                return Err(format!(
                "the partition at {at} holds no file system that can be recognised ({} planned)",
                want.label()
            ))
            }
            None => p.fs,
        };
        if found != want {
            return Err(format!(
                "the partition at {at} holds {} instead of {}",
                found.label(),
                want.label()
            ));
        }
        if !type_fits(want, p.type_name.as_deref()) {
            return Err(format!(
                "the partition at {at} has the partition type “{}”, which does not fit {}",
                p.type_name.as_deref().unwrap_or(""),
                want.label()
            ));
        }
    }
    if let Some(p) = unmatched.first() {
        let at = p.offset.map_or_else(|| p.id.clone(), format_bytes);
        let was_there = before
            .partitions
            .iter()
            .any(|b| b.offset.is_some() && b.offset == p.offset);
        return Err(if was_there {
            format!("the partition at {at} is still there")
        } else {
            format!(
                "there is a partition at {at} ({}) that was not planned",
                format_bytes(p.size)
            )
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "verify_tests.rs"]
mod tests;
