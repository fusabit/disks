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
//! - APFS is only allowed on GPT;
//! - `addPartition` can't add to a non-empty MBR disk, nor fill free space
//!   before the first partition. There we add the table entry ourselves
//!   (`crate::table`, written by `disk-io` while the disk is unmounted),
//!   then format the new partition with `eraseVolume`;
//! - macOS renumbers partition identifiers after such a change (and after
//!   `eraseVolume`), so later commands refer to the new partition by where
//!   it starts (see [`offset_placeholder`]); Apply resolves it after a
//!   rescan;
//! - an APFS physical store can't be erased with `eraseVolume`; `apfs
//!   deleteContainer <container> <name>` turns it into an HFS+ volume first;
//! - `resizeVolume` resizes HFS+; APFS uses `apfs resizeContainer`; exFAT
//!   and FAT32 can't be resized by diskutil.

use crate::model::Disk;
use crate::ops::{DiskPreview, NewFs, Operation, RegionContent, SimScheme, TableScheme, MIN_FREE};
use crate::table::EntryKind;
use crate::units::MIB;

/// What runs a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Diskutil,
    /// Our own partition-table writer inside `disk-io` (no external
    /// program): `add <disk> <GPT|MBR> <start> <size> <kind> <name>`, with
    /// start and size in bytes. See [`crate::table`].
    PartitionTable,
}

impl Program {
    /// Absolute path: never looked up in `PATH`. `None` for in-process
    /// programs.
    pub fn path(self) -> Option<&'static str> {
        match self {
            Program::Diskutil => Some("/usr/sbin/diskutil"),
            Program::PartitionTable => None,
        }
    }

    /// Name shown in dry runs and logs.
    pub fn name(self) -> &'static str {
        match self {
            Program::Diskutil => "diskutil",
            Program::PartitionTable => "fusabit-write-table",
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
    /// A failure is reported but does not stop the queue (e.g. mounting
    /// the volumes again afterwards).
    pub optional: bool,
}

/// Placeholder for a partition that an earlier, not yet executed step
/// creates. Only appears in dry-run output; never executed.
pub const PLACEHOLDER_PREFIX: &str = "<";

const OFFSET_PLACEHOLDER: &str = "<partition at byte ";

/// Stands for "the partition that starts at `offset`", resolved at Apply
/// time after a rescan (identifiers change when the table changes).
pub fn offset_placeholder(offset: u64) -> String {
    format!("{OFFSET_PLACEHOLDER}{offset}>")
}

impl ToolCommand {
    fn new(disk: &str, writes: bool, args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::Diskutil,
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: None,
            disk: disk.to_string(),
            writes,
            optional: false,
        }
    }

    fn table(disk: &str, args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::PartitionTable,
            ..ToolCommand::new(disk, true, args)
        }
    }

    fn optional(mut self) -> ToolCommand {
        self.optional = true;
        self
    }

    /// The offset of an "at byte" placeholder in the arguments, if any:
    /// `(argument index, offset)`.
    pub fn offset_placeholder(&self) -> Option<(usize, u64)> {
        self.args.iter().enumerate().find_map(|(i, a)| {
            a.strip_prefix(OFFSET_PLACEHOLDER)?
                .strip_suffix('>')?
                .parse()
                .ok()
                .map(|o| (i, o))
        })
    }

    /// Shell-style rendering for dry runs and logs, e.g.
    /// `diskutil addPartition disk5s2 ExFAT 'My Data' 500000000B`.
    pub fn display(&self) -> String {
        let mut out = String::from(self.program.name());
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
        NewFs::HfsPlus => "JHFS+",
    }
}

fn entry_kind(fs: NewFs) -> EntryKind {
    match fs {
        NewFs::Apfs => EntryKind::Apfs,
        NewFs::Exfat => EntryKind::BasicData,
        NewFs::Fat32 => EntryKind::Fat32,
        NewFs::HfsPlus => EntryKind::HfsPlus,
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
                Some(RegionContent::Existing { partition }) if before.scheme == SimScheme::Gpt => {
                    partition.clone()
                }
                Some(RegionContent::New { step, .. }) if before.scheme == SimScheme::Gpt => {
                    format!(
                        "{PLACEHOLDER_PREFIX}partition created by step {}>",
                        step + 1
                    )
                }
                // MBR with partitions, or space before the first partition:
                // write the table entry ourselves, then format it.
                _ => {
                    let block = d.block_size.filter(|&b| b >= 512).unwrap_or(512);
                    let start = region.offset.div_ceil(MIB) * MIB;
                    let end = (start + *size).min(region.offset + region.size);
                    let len = end.saturating_sub(start) / block * block;
                    if len == 0 {
                        return Err("no room for the partition after alignment".into());
                    }
                    let (start_arg, len_arg) = (start.to_string(), len.to_string());
                    let target = offset_placeholder(start);
                    return Ok(vec![
                        ToolCommand::new(id, true, &["unmountDisk", id]),
                        ToolCommand::table(
                            id,
                            &[
                                "add",
                                id,
                                scheme,
                                &start_arg,
                                &len_arg,
                                entry_kind(*fs).arg(),
                                &name,
                            ],
                        ),
                        ToolCommand::new(
                            id,
                            true,
                            &["eraseVolume", personality(*fs), &name, &target],
                        ),
                        ToolCommand::new(id, true, &["mountDisk", id]).optional(),
                    ]);
                }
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

        Operation::FormatPartition {
            partition,
            fs,
            name,
            ..
        } => {
            let name = fs.normalise_name(name)?;
            match container_of(d, partition) {
                // An APFS physical store: deleting the container leaves an
                // HFS+ volume with the new name, which is then erased as
                // the chosen file system (it keeps its identifier).
                Some(container) => {
                    let mut cmds = vec![ToolCommand::new(
                        id,
                        true,
                        &["apfs", "deleteContainer", container, &name],
                    )];
                    if *fs != NewFs::HfsPlus {
                        cmds.push(ToolCommand::new(
                            id,
                            true,
                            &["eraseVolume", personality(*fs), &name, partition],
                        ));
                    }
                    Ok(cmds)
                }
                None => Ok(vec![ToolCommand::new(
                    id,
                    true,
                    &["eraseVolume", personality(*fs), &name, partition],
                )]),
            }
        }

        Operation::ResizePartition {
            partition, size, ..
        } => Ok(vec![match container_of(d, partition) {
            Some(_) => ToolCommand::new(
                id,
                true,
                &["apfs", "resizeContainer", partition, &bytes(*size)],
            ),
            None => ToolCommand::new(id, true, &["resizeVolume", partition, &bytes(*size)]),
        }]),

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
