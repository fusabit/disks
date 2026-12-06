//! The operation queue: what the user asked for, simulated on a copy of the
//! disk layout so the UI can preview the result, validated step by step,
//! and described in plain language. Nothing here touches a disk.
//!
//! Every change only adds an [`Operation`] to the queue. The queue is
//! executed (by the app, through `disk-io`) only after Apply and an explicit
//! confirmation.

use serde::{Deserialize, Serialize};

use crate::commands::{self, ToolCommand};
use crate::fs_kind::FsKind;
use crate::model::{Disk, Inventory, Partition, PartitionScheme};
use crate::safety::ProtectionReason;
use crate::units::{format_bytes, MIB};

/// Partition table types the user can create.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TableScheme {
    Gpt,
    Mbr,
}

impl TableScheme {
    pub fn label(self) -> &'static str {
        match self {
            TableScheme::Gpt => "GPT",
            TableScheme::Mbr => "MBR",
        }
    }
}

/// File systems a new partition can get (for now).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NewFs {
    Apfs,
    Exfat,
    Fat32,
}

impl NewFs {
    pub fn kind(self) -> FsKind {
        match self {
            NewFs::Apfs => FsKind::Apfs,
            NewFs::Exfat => FsKind::Exfat,
            NewFs::Fat32 => FsKind::Fat32,
        }
    }

    /// Smallest partition we offer for this file system.
    pub fn min_size(self) -> u64 {
        match self {
            NewFs::Apfs => 64 * MIB,
            NewFs::Exfat => 8 * MIB,
            NewFs::Fat32 => 40 * MIB,
        }
    }

    /// Largest partition for this file system (FAT32 is limited to 2 TiB
    /// with 512-byte sectors).
    pub fn max_size(self) -> u64 {
        match self {
            NewFs::Fat32 => 2 * 1024 * 1024 * MIB,
            _ => u64::MAX,
        }
    }

    /// Checks a volume name and returns it as it will be written
    /// (FAT32 names are stored in upper case).
    pub fn normalise_name(self, name: &str) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Enter a name.".into());
        }
        if name.starts_with('-') {
            return Err("The name can't start with \"-\".".into());
        }
        if name.chars().any(|c| c.is_control() || c == ':' || c == '/') {
            return Err("The name can't contain \":\", \"/\" or control characters.".into());
        }
        match self {
            NewFs::Fat32 => {
                let upper = name.to_uppercase();
                if upper.chars().count() > 11 {
                    return Err("FAT32 names can have at most 11 characters.".into());
                }
                let ok = |c: char| c.is_ascii_alphanumeric() || " _-!#$%&'()@^`{}~".contains(c);
                if !upper.chars().all(ok) {
                    return Err("FAT32 names can only use A–Z, 0–9, spaces and _ - ! # $ % & ' ( ) @ ^ ` { } ~.".into());
                }
                Ok(upper)
            }
            NewFs::Exfat if name.chars().count() > 15 => {
                Err("exFAT names can have at most 15 characters.".into())
            }
            NewFs::Apfs if name.len() > 255 => Err("The name is too long.".into()),
            _ => Ok(name.to_string()),
        }
    }
}

/// One queued change. Serialised for the UI as `{ "kind": "...", ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Operation {
    /// Replace the partition table of a whole disk. Erases every partition.
    NewPartitionTable {
        disk: String,
        scheme: TableScheme,
    },
    /// New partition at the start of the free region containing `offset`.
    CreatePartition {
        disk: String,
        offset: u64,
        size: u64,
        fs: NewFs,
        name: String,
    },
    DeletePartition {
        disk: String,
        partition: String,
    },
    /// Repair a partition's file system, or the disk's partition map when
    /// `partition` is `None`. Offered after a check found errors.
    Repair {
        disk: String,
        partition: Option<String>,
    },
}

impl Operation {
    pub fn disk(&self) -> &str {
        match self {
            Operation::NewPartitionTable { disk, .. }
            | Operation::CreatePartition { disk, .. }
            | Operation::DeletePartition { disk, .. }
            | Operation::Repair { disk, .. } => disk,
        }
    }
}

/// Whether physical disks may be changed. The shipped app allows it; debug
/// builds do not (in development only disk images
/// are ever written).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub allow_physical_writes: bool,
}

impl Policy {
    /// Release builds allow physical disks; debug builds only disk images.
    pub fn for_this_build() -> Policy {
        Policy {
            allow_physical_writes: !cfg!(debug_assertions),
        }
    }
}

/// What a stretch of the simulated disk holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RegionContent {
    /// A partition that exists on the disk now.
    Existing {
        partition: String,
    },
    /// A partition the queue will create (step index, 0-based).
    New {
        step: usize,
        fs: FsKind,
        name: String,
    },
    Free,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub offset: u64,
    pub size: u64,
    pub content: RegionContent,
}

/// The partition table as simulated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SimScheme {
    Gpt,
    Mbr,
    /// No partition table (blank disk, or a file system on the whole disk).
    None,
    /// A table we can't change (e.g. Apple Partition Map).
    Unsupported,
}

impl From<TableScheme> for SimScheme {
    fn from(s: TableScheme) -> Self {
        match s {
            TableScheme::Gpt => SimScheme::Gpt,
            TableScheme::Mbr => SimScheme::Mbr,
        }
    }
}

/// A disk as it will look after the queued steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskPreview {
    pub disk: String,
    pub scheme: SimScheme,
    /// Set when a queued step replaces the partition table.
    pub new_table: Option<TableScheme>,
    pub regions: Vec<Region>,
    /// Existing partitions that the queue removes (deleted, or erased by a
    /// new table).
    pub deleted: Vec<String>,
    /// Queued repairs: partition ids, or the disk id for the whole disk.
    pub repairs: Vec<String>,
    /// False if the OS did not report partition positions; then the layout
    /// is approximate and new partitions can't be placed.
    pub offsets_known: bool,
}

/// One validated step, ready to show in the queue and confirmation dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub disk: String,
    /// Plain language, e.g. "disk4: delete partition TEST FAT32 (300 MB)".
    pub summary: String,
    /// The exact commands that will run (dry run). Later steps may refer to
    /// partitions an earlier step creates, shown as `<…>`.
    pub commands: Vec<String>,
}

/// A step that can't be queued, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanError {
    pub step: usize,
    pub message: String,
}

/// A physical disk the user must name to confirm Apply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TypedConfirmation {
    pub disk: String,
    pub name: String,
}

/// The whole queue, simulated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// Valid steps (all of them when `error` is `None`).
    pub steps: Vec<Step>,
    /// Every disk as it will look after the valid steps (unchanged disks
    /// as they are now).
    pub previews: Vec<DiskPreview>,
    pub error: Option<PlanError>,
    pub confirmations: Vec<TypedConfirmation>,
}

/// Gaps smaller than this are alignment, not usable free space.
pub const MIN_FREE: u64 = MIB;
/// How far execution may find a free region from where the plan expected
/// it (earlier steps are aligned by the OS, so sizes shift slightly).
const TOLERANCE: u64 = 16 * MIB;

fn block(d: &Disk) -> u64 {
    d.block_size.filter(|&b| b >= 512).unwrap_or(512)
}

fn usable_range(d: &Disk, scheme: SimScheme) -> (u64, u64) {
    let b = block(d);
    match scheme {
        // Primary header + 128 entries in front, backup copy at the end.
        SimScheme::Gpt => (34 * b, d.size.saturating_sub(33 * b)),
        SimScheme::Mbr => (b, d.size),
        SimScheme::None | SimScheme::Unsupported => (0, d.size),
    }
}

fn scheme_of(d: &Disk) -> SimScheme {
    match d.scheme {
        PartitionScheme::Gpt => SimScheme::Gpt,
        PartitionScheme::Mbr => SimScheme::Mbr,
        PartitionScheme::None => SimScheme::None,
        PartitionScheme::ApplePartitionMap | PartitionScheme::Other(_) => SimScheme::Unsupported,
    }
}

/// Partitions and free space of a disk as it is now, in disk order.
pub fn current_layout(d: &Disk) -> DiskPreview {
    let scheme = scheme_of(d);
    let (start, end) = usable_range(d, scheme);
    let offsets_known = d.partitions.iter().all(|p| p.offset.is_some());

    let mut parts: Vec<&Partition> = d.partitions.iter().collect();
    if offsets_known {
        parts.sort_by_key(|p| p.offset);
    }

    let mut regions = Vec::new();
    let mut cursor = start;
    for p in parts {
        let offset = if offsets_known {
            p.offset.unwrap_or(cursor)
        } else {
            cursor
        };
        if offset > cursor && offset - cursor >= MIN_FREE {
            regions.push(Region {
                offset: cursor,
                size: offset - cursor,
                content: RegionContent::Free,
            });
        }
        regions.push(Region {
            offset,
            size: p.size,
            content: RegionContent::Existing {
                partition: p.id.clone(),
            },
        });
        cursor = cursor.max(offset.saturating_add(p.size));
    }
    if end > cursor && end - cursor >= MIN_FREE {
        regions.push(Region {
            offset: cursor,
            size: end - cursor,
            content: RegionContent::Free,
        });
    }

    DiskPreview {
        disk: d.id.clone(),
        scheme,
        new_table: None,
        regions,
        deleted: Vec::new(),
        repairs: Vec::new(),
        offsets_known,
    }
}

impl DiskPreview {
    fn partition_count(&self) -> usize {
        self.regions
            .iter()
            .filter(|r| !matches!(r.content, RegionContent::Free))
            .count()
    }

    /// Index of the free region at `offset`, allowing for small shifts.
    fn free_region_at(&self, offset: u64) -> Option<usize> {
        let free = |r: &Region| matches!(r.content, RegionContent::Free);
        self.regions
            .iter()
            .position(|r| free(r) && offset >= r.offset && offset < r.offset + r.size)
            .or_else(|| {
                self.regions
                    .iter()
                    .position(|r| free(r) && r.offset > offset && r.offset - offset <= TOLERANCE)
            })
    }

    fn existing(&self, id: &str) -> Option<usize> {
        self.regions.iter().position(
            |r| matches!(&r.content, RegionContent::Existing { partition } if partition == id),
        )
    }

    /// Merge neighbouring free regions and drop slivers.
    fn tidy(&mut self) {
        let mut out: Vec<Region> = Vec::with_capacity(self.regions.len());
        for r in self.regions.drain(..) {
            match (out.last_mut(), &r.content) {
                (Some(prev), RegionContent::Free)
                    if matches!(prev.content, RegionContent::Free) =>
                {
                    prev.size = r.offset + r.size - prev.offset;
                }
                _ => out.push(r),
            }
        }
        out.retain(|r| !matches!(r.content, RegionContent::Free) || r.size >= MIN_FREE);
        self.regions = out;
    }
}

/// The largest size a new partition may have in a free region: whole MiB,
/// one MiB short of the end so the OS's own alignment always fits.
pub fn max_new_partition_size(free_region_size: u64) -> u64 {
    (free_region_size.saturating_sub(MIB) / MIB) * MIB
}

fn protection_text(reasons: &[ProtectionReason]) -> String {
    let why = match reasons.first() {
        Some(ProtectionReason::BootDisk) => "your Mac is running from it",
        Some(ProtectionReason::Internal) => "it is an internal disk",
        Some(ProtectionReason::LocationUnknown) => {
            "macOS did not say whether it is internal or external"
        }
        Some(ProtectionReason::SystemVolumeMounted { .. }) => {
            "a macOS system volume is mounted from it"
        }
        None => "it is protected",
    };
    format!("This disk is locked: {why}.")
}

fn partition_name(d: &Disk, id: &str) -> String {
    d.partitions
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.display_name.clone())
        .unwrap_or_else(|| id.to_string())
}

fn partition_size(d: &Disk, id: &str) -> u64 {
    d.partitions
        .iter()
        .find(|p| p.id == id)
        .map_or(0, |p| p.size)
}

/// Checks that apply to every operation on `d`.
fn check_disk(d: &Disk, inv: &Inventory, policy: Policy) -> Result<(), String> {
    if inv.details_pending {
        return Err("Disk details are still loading. Try again in a moment.".into());
    }
    if d.protection.is_protected {
        return Err(protection_text(&d.protection.reasons));
    }
    if !d.is_virtual && !policy.allow_physical_writes {
        return Err(
            "This is a development build: it only changes disk images, never physical disks."
                .into(),
        );
    }
    Ok(())
}

/// Apply one operation to the simulated disk. Returns the plain-language
/// summary on success.
fn simulate(
    op: &Operation,
    step: usize,
    d: &Disk,
    sim: &mut DiskPreview,
) -> Result<String, String> {
    match op {
        Operation::NewPartitionTable { scheme, .. } => {
            let erased: Vec<String> = sim
                .regions
                .iter()
                .filter_map(|r| match &r.content {
                    RegionContent::Existing { partition } => Some(partition.clone()),
                    _ => None,
                })
                .collect();
            let count = sim.partition_count();
            sim.deleted.extend(erased);
            sim.scheme = (*scheme).into();
            sim.new_table = Some(*scheme);
            sim.repairs.clear();
            let (start, end) = usable_range(d, sim.scheme);
            sim.regions = vec![Region {
                offset: start,
                size: end - start,
                content: RegionContent::Free,
            }];
            sim.offsets_known = true;
            Ok(format!(
                "{}: new {} partition table, erasing {}",
                d.id,
                scheme.label(),
                match count {
                    0 => "nothing (the disk has no partitions)".to_string(),
                    1 => "its only partition".to_string(),
                    n => format!("all {n} partitions"),
                }
            ))
        }

        Operation::CreatePartition {
            offset,
            size,
            fs,
            name,
            ..
        } => {
            match sim.scheme {
                SimScheme::Gpt | SimScheme::Mbr => {}
                SimScheme::None => {
                    return Err("This disk has no partition table. Create one first.".into())
                }
                SimScheme::Unsupported => {
                    return Err("This partition table type can't be changed. Create a new GPT or MBR table first.".into())
                }
            }
            if !sim.offsets_known {
                return Err(
                    "macOS did not report where the partitions are. Rescan and try again.".into(),
                );
            }
            let name = fs.normalise_name(name)?;
            if *fs == NewFs::Apfs && sim.scheme != SimScheme::Gpt {
                return Err("APFS needs a GPT partition table.".into());
            }
            let idx = sim
                .free_region_at(*offset)
                .ok_or("There is no free space at that position.")?;
            let empty = sim.partition_count() == 0;
            match sim.scheme {
                SimScheme::Mbr if !empty => return Err(
                    "On MBR disks a partition can only be added while the disk is empty (for now)."
                        .into(),
                ),
                SimScheme::Gpt if !empty && idx == 0 => {
                    return Err("Free space before the first partition can't be used yet.".into())
                }
                _ => {}
            }
            let region = sim.regions[idx].clone();
            let max = max_new_partition_size(region.size).min(fs.max_size());
            if *size < fs.min_size() {
                return Err(format!(
                    "{} partitions must be at least {}.",
                    fs.kind().label(),
                    format_bytes(fs.min_size())
                ));
            }
            if *size > max {
                if region.size < fs.min_size() + MIB {
                    return Err("This free space is too small.".into());
                }
                return Err(format!("At most {} fits here.", format_bytes(max)));
            }
            let new = Region {
                offset: region.offset,
                size: *size,
                content: RegionContent::New {
                    step,
                    fs: fs.kind(),
                    name: name.clone(),
                },
            };
            let rest = Region {
                offset: region.offset + size,
                size: region.size - size,
                content: RegionContent::Free,
            };
            sim.regions.splice(idx..=idx, [new, rest]);
            sim.tidy();
            Ok(format!(
                "{}: create {} partition {}, {}",
                d.id,
                fs.kind().label(),
                name,
                format_bytes(*size)
            ))
        }

        Operation::DeletePartition { partition, .. } => {
            if !matches!(sim.scheme, SimScheme::Gpt | SimScheme::Mbr) {
                return Err("Only partitions in a GPT or MBR table can be deleted.".into());
            }
            let idx = sim.existing(partition).ok_or_else(|| {
                if sim.deleted.contains(partition) {
                    "This partition is already being removed.".to_string()
                } else {
                    format!("{partition} is not on this disk.")
                }
            })?;
            sim.regions[idx].content = RegionContent::Free;
            sim.deleted.push(partition.clone());
            sim.repairs.retain(|r| r != partition);
            sim.tidy();
            Ok(format!(
                "{}: delete partition {} ({})",
                d.id,
                partition_name(d, partition),
                format_bytes(partition_size(d, partition))
            ))
        }

        Operation::Repair { partition, .. } => match partition {
            Some(p) => {
                sim.existing(p)
                    .ok_or("This partition is removed by an earlier change.")?;
                sim.repairs.push(p.clone());
                Ok(format!(
                    "{}: repair partition {}",
                    d.id,
                    partition_name(d, p)
                ))
            }
            None => {
                if sim.new_table.is_some() {
                    return Err("The partition table is already being replaced.".into());
                }
                sim.repairs.push(d.id.clone());
                Ok(format!("{}: repair the partition map", d.id))
            }
        },
    }
}

/// Simulate, validate and describe the whole queue against `inv`.
///
/// Stops at the first step that can't be done; `Plan::error` says which
/// and why. Use it to validate a new operation before queueing it: plan
/// the queue plus the candidate and check `error`.
pub fn plan(inv: &Inventory, ops: &[Operation], policy: Policy) -> Plan {
    // Every disk starts as it is now, so the UI draws all maps from here.
    let mut previews: Vec<DiskPreview> = inv.disks.iter().map(current_layout).collect();
    let mut steps = Vec::new();
    let mut error = None;

    for (i, op) in ops.iter().enumerate() {
        let fail = |message: String| Some(PlanError { step: i, message });
        let Some(d) = inv.disks.iter().find(|d| d.id == op.disk()) else {
            error = fail(format!("{} is no longer connected.", op.disk()));
            break;
        };
        if let Err(m) = check_disk(d, inv, policy) {
            error = fail(m);
            break;
        }
        let pos = match previews.iter().position(|p| p.disk == d.id) {
            Some(p) => p,
            None => {
                previews.push(current_layout(d));
                previews.len() - 1
            }
        };
        let before = previews[pos].clone();
        let mut sim = before.clone();
        match simulate(op, i, d, &mut sim) {
            Ok(summary) => {
                let commands = commands::for_operation(op, d, &before)
                    .map(|cs| cs.iter().map(ToolCommand::display).collect())
                    .unwrap_or_default();
                previews[pos] = sim;
                steps.push(Step {
                    disk: d.id.clone(),
                    summary,
                    commands,
                });
            }
            Err(m) => {
                error = fail(m);
                break;
            }
        }
    }

    let mut confirmations: Vec<TypedConfirmation> = Vec::new();
    for s in &steps {
        if let Some(d) = inv.disks.iter().find(|d| d.id == s.disk) {
            if !d.is_virtual && !confirmations.iter().any(|c| c.disk == d.id) {
                confirmations.push(TypedConfirmation {
                    disk: d.id.clone(),
                    name: d.media_name.clone().unwrap_or_else(|| d.id.clone()),
                });
            }
        }
    }

    Plan {
        steps,
        previews,
        error,
        confirmations,
    }
}

#[cfg(test)]
#[path = "ops_tests.rs"]
mod tests;
