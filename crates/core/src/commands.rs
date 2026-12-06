//! The exact `diskutil` commands for each operation. Pure: this only builds
//! argument lists. Running them is `disk-io`'s job, and nothing else may.
//!
//! The command forms were checked on a disk image (see
//! scripts/make-test-disk.sh):
//! - `addPartition` needs an existing partition to follow, works only on
//!   GPT, and does not accept `R` (rest of disk) as a size;
//! - the first partition on an empty table therefore uses `partitionDisk`;
//! - `eraseDisk free … MBR` writes no table macOS recognises, so an empty
//!   MBR is made by partitioning with one placeholder partition and
//!   deleting it;
//! - `eraseVolume free` deletes a partition; an APFS partition is deleted
//!   with `apfs deleteContainer`;
//! - APFS is only allowed on GPT.

use crate::model::Disk;
use crate::ops::{DiskPreview, NewFs, Operation, RegionContent, SimScheme, TableScheme, MIN_FREE};

/// Only `diskutil` for now. External file-system tools come later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Diskutil,
}

impl Program {
    /// Absolute path: never looked up in `PATH`.
    pub fn path(self) -> &'static str {
        match self {
            Program::Diskutil => "/usr/sbin/diskutil",
        }
    }
}

/// A fully specified command line. Arguments are passed as an argument
/// vector (no shell), so names with spaces or quotes are safe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCommand {
    pub program: Program,
    pub args: Vec<String>,
    /// Text fed to the command's standard input (e.g. a "y" confirmation).
    pub stdin: Option<String>,
    /// Whole disk this command acts on, e.g. `disk5`.
    pub disk: String,
    /// False for read-only checks.
    pub writes: bool,
}

/// Placeholder for a partition that an earlier, not yet executed step
/// creates. Only appears in dry-run output; never executed.
pub const PLACEHOLDER_PREFIX: &str = "<";

impl ToolCommand {
    fn new(disk: &str, writes: bool, args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::Diskutil,
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: None,
            disk: disk.to_string(),
            writes,
        }
    }

    /// Shell-style rendering for dry runs and logs, e.g.
    /// `diskutil addPartition disk5s2 ExFAT 'My Data' 500000000B`.
    pub fn display(&self) -> String {
        let mut out = String::from("diskutil");
        for a in &self.args {
            out.push(' ');
            out.push_str(&shell_quote(a));
        }
        if let Some(input) = &self.stdin {
            out = format!(
                "printf {} | {out}",
                shell_quote(&input.replace('\n', "\\n"))
            );
        }
        out
    }

    /// True if an argument still refers to a not-yet-created partition.
    pub fn has_placeholder(&self) -> bool {
        self.args.iter().any(|a| a.starts_with(PLACEHOLDER_PREFIX))
    }
}

fn shell_quote(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./%".contains(c))
        && !s.starts_with(PLACEHOLDER_PREFIX);
    // Placeholders are shown as they are; they are never executed.
    if plain || s.starts_with(PLACEHOLDER_PREFIX) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn personality(fs: NewFs) -> &'static str {
    match fs {
        NewFs::Apfs => "APFS",
        NewFs::Exfat => "ExFAT",
        NewFs::Fat32 => "FAT32",
    }
}

fn scheme_arg(s: SimScheme) -> Option<&'static str> {
    match s {
        SimScheme::Gpt => Some("GPT"),
        SimScheme::Mbr => Some("MBR"),
        _ => None,
    }
}

fn bytes(size: u64) -> String {
    format!("{size}B")
}

/// The APFS container stored on `partition`, if it is one.
fn container_of<'a>(d: &'a Disk, partition: &str) -> Option<&'a str> {
    d.partitions
        .iter()
        .find(|p| p.id == partition)
        .and_then(|p| p.apfs_container.as_ref())
        .map(|c| c.id.as_str())
}

/// Commands for one operation, given the simulated layout just before it
/// (`before`). When `before` comes from a fresh scan (as at Apply time),
/// the result never contains placeholders.
pub fn for_operation(
    op: &Operation,
    d: &Disk,
    before: &DiskPreview,
) -> Result<Vec<ToolCommand>, String> {
    let id = d.id.as_str();
    match op {
        Operation::NewPartitionTable {
            scheme: TableScheme::Gpt,
            ..
        } => Ok(vec![ToolCommand::new(
            id,
            true,
            &["eraseDisk", "free", "none", "GPT", id],
        )]),
        Operation::NewPartitionTable {
            scheme: TableScheme::Mbr,
            ..
        } => {
            // An empty MBR: one placeholder partition, then delete it.
            let first = format!("{id}s1");
            Ok(vec![
                ToolCommand::new(
                    id,
                    true,
                    &["partitionDisk", id, "1", "MBR", "FAT32", "FUSATMP", "R"],
                ),
                ToolCommand::new(id, true, &["eraseVolume", "free", "none", &first]),
            ])
        }

        Operation::CreatePartition {
            offset,
            size,
            fs,
            name,
            ..
        } => {
            let name = fs.normalise_name(name)?;
            let scheme = scheme_arg(before.scheme).ok_or("no partition table")?;
            let idx = before
                .regions
                .iter()
                .position(|r| {
                    matches!(r.content, RegionContent::Free)
                        && *offset >= r.offset.saturating_sub(16 * crate::units::MIB)
                        && *offset < r.offset + r.size
                })
                .ok_or("no free space at that position")?;
            let region = &before.regions[idx];
            let has_partitions = before
                .regions
                .iter()
                .any(|r| !matches!(r.content, RegionContent::Free));

            if !has_partitions {
                // Empty table: (re)write it with the new partition.
                let rest = region.size.saturating_sub(*size);
                let size_arg = bytes(*size);
                let mut args = vec!["partitionDisk", id];
                if rest >= MIN_FREE {
                    args.extend([
                        "2",
                        scheme,
                        personality(*fs),
                        &name,
                        &size_arg,
                        "free",
                        "none",
                        "R",
                    ]);
                } else {
                    args.extend(["1", scheme, personality(*fs), &name, "R"]);
                }
                return Ok(vec![ToolCommand::new(id, true, &args)]);
            }

            let anchor = match idx.checked_sub(1).map(|i| &before.regions[i].content) {
                Some(RegionContent::Existing { partition }) => partition.clone(),
                Some(RegionContent::New { step, .. }) => {
                    format!(
                        "{PLACEHOLDER_PREFIX}partition created by step {}>",
                        step + 1
                    )
                }
                _ => return Err("free space before the first partition can't be used yet".into()),
            };
            Ok(vec![ToolCommand::new(
                id,
                true,
                &[
                    "addPartition",
                    &anchor,
                    personality(*fs),
                    &name,
                    &bytes(*size),
                ],
            )])
        }

        Operation::DeletePartition { partition, .. } => {
            Ok(vec![match container_of(d, partition) {
                Some(container) => {
                    ToolCommand::new(id, true, &["apfs", "deleteContainer", container])
                }
                None => ToolCommand::new(id, true, &["eraseVolume", "free", "none", partition]),
            }])
        }

        Operation::Repair {
            partition: Some(p), ..
        } => {
            let target = container_of(d, p).unwrap_or(p);
            Ok(vec![ToolCommand::new(id, true, &["repairVolume", target])])
        }
        Operation::Repair {
            partition: None, ..
        } => {
            let mut cmd = ToolCommand::new(id, true, &["repairDisk", id]);
            // repairDisk asks "Repairing the partition map might erase …,
            // proceed? (y/N)". The user already confirmed in our dialog.
            cmd.stdin = Some("y\n".into());
            Ok(vec![cmd])
        }
    }
}

/// Read-only check of a partition (its file system) or of the whole disk
/// (its partition map). Runs immediately; never queued.
pub fn verify(d: &Disk, partition: Option<&str>) -> ToolCommand {
    match partition {
        Some(p) => {
            let target = container_of(d, p).unwrap_or(p);
            ToolCommand::new(&d.id, false, &["verifyVolume", target])
        }
        None => ToolCommand::new(&d.id, false, &["verifyDisk", &d.id]),
    }
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;
