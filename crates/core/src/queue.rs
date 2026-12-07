//! Keeps the operation queue free of changes that no longer have any
//! effect (like GParted's queue):
//!
//! - a new partition table removes every earlier change to that disk;
//! - deleting a partition removes earlier changes to it;
//! - a second format of a partition replaces the first;
//! - successive resizes/moves of a partition become one, from where it is
//!   now to where it ends up (none at all if it ends up where it was);
//! - a partition created and then deleted before Apply leaves the queue.
//!
//! Every simplification is checked: the shorter queue must plan without
//! error and give exactly the same final layout as the longer one;
//! otherwise the queue is kept as it is. The app keeps the queue before
//! each change, so Undo brings removed changes back.

use serde::Serialize;

use crate::model::Inventory;
use crate::ops::{plan, Operation, Plan, Policy, RegionContent};

/// The queue after a change, and how many earlier changes it dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Simplified {
    pub ops: Vec<Operation>,
    /// Earlier queued changes removed (the new one is not counted).
    pub removed: usize,
    /// What to tell the user, e.g. "2 earlier changes removed because they
    /// no longer have any effect."
    pub note: Option<String>,
}

/// What a disk will hold after a queue: every partition (existing ones by
/// identifier, with the file system a format gives them; new ones by file
/// system and name) with its place and size, and the table type. Free
/// space follows from it.
#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    scheme: String,
    parts: Vec<(u64, u64, String)>,
    repairs: Vec<String>,
}

fn outcome(p: &Plan, disk: &str, skip_step: Option<usize>) -> Option<Outcome> {
    if p.error.is_some() {
        return None;
    }
    let pv = p.previews.iter().find(|x| x.disk == disk)?;
    let mut parts = Vec::new();
    for r in &pv.regions {
        let what = match &r.content {
            RegionContent::Free => continue,
            RegionContent::New { step, .. } if Some(*step) == skip_step => continue,
            RegionContent::New { fs, name, .. } => format!("new {} {name}", fs.key()),
            RegionContent::Existing { partition } => {
                match pv.formats.iter().rev().find(|f| &f.partition == partition) {
                    Some(f) => format!("{partition} as {} {}", f.fs.key(), f.name),
                    None => partition.clone(),
                }
            }
        };
        parts.push((r.offset, r.size, what));
    }
    let kept: Vec<&str> = parts
        .iter()
        .map(|p| p.2.split(' ').next().unwrap_or(""))
        .collect();
    let mut repairs: Vec<String> = pv
        .repairs
        .iter()
        .filter(|r| *r == disk || kept.contains(&r.as_str()))
        .cloned()
        .collect();
    repairs.sort();
    repairs.dedup();
    Some(Outcome {
        scheme: format!("{:?}{:?}", pv.scheme, pv.new_table),
        parts,
        repairs,
    })
}

fn target(op: &Operation) -> Option<&str> {
    match op {
        Operation::DeletePartition { partition, .. }
        | Operation::FormatPartition { partition, .. }
        | Operation::ResizePartition { partition, .. } => Some(partition),
        Operation::Repair {
            partition: Some(p), ..
        } => Some(p),
        _ => None,
    }
}

fn note(removed: usize) -> Option<String> {
    match removed {
        0 => None,
        1 => Some("1 earlier change removed because it no longer has any effect. Undo brings it back.".into()),
        n => Some(format!(
            "{n} earlier changes removed because they no longer have any effect. Undo brings them back."
        )),
    }
}

/// Add `op` to `queue` (already checked by the caller with `plan`) and drop
/// what it makes pointless.
pub fn add(inv: &Inventory, queue: &[Operation], op: Operation, policy: Policy) -> Simplified {
    let disk = op.disk().to_string();
    let mut full = queue.to_vec();
    full.push(op.clone());
    let unchanged = Simplified {
        ops: full.clone(),
        removed: 0,
        note: None,
    };
    let same_disk = |o: &Operation| o.disk() == disk;
    let (kept, add): (Vec<Operation>, Option<Operation>) = match &op {
        Operation::NewPartitionTable { .. } => (
            queue.iter().filter(|o| !same_disk(o)).cloned().collect(),
            Some(op.clone()),
        ),
        Operation::DeletePartition { partition, .. } => (
            queue
                .iter()
                .filter(|o| !(same_disk(o) && target(o) == Some(partition)))
                .cloned()
                .collect(),
            Some(op.clone()),
        ),
        Operation::FormatPartition { partition, .. } => (
            queue
                .iter()
                .filter(|o| {
                    !(same_disk(o)
                        && matches!(o, Operation::FormatPartition { .. })
                        && target(o) == Some(partition))
                })
                .cloned()
                .collect(),
            Some(op.clone()),
        ),
        Operation::ResizePartition {
            partition,
            offset,
            size,
            new_start,
            ..
        } => {
            let earlier: Vec<&Operation> = queue
                .iter()
                .filter(|o| {
                    same_disk(o)
                        && matches!(o, Operation::ResizePartition { .. })
                        && target(o) == Some(partition)
                })
                .collect();
            if earlier.is_empty() {
                return unchanged;
            }
            // Where it ends up: the last start any of them set.
            let mut start = *new_start;
            for o in earlier.iter().rev() {
                if let Operation::ResizePartition { new_start: s, .. } = o {
                    start = start.or(*s);
                }
            }
            let original = inv
                .disks
                .iter()
                .find(|d| d.id == disk)
                .and_then(|d| d.partitions.iter().find(|p| &p.id == partition));
            let Some(original) = original else {
                return unchanged;
            };
            let start = start.filter(|s| Some(*s) != original.offset);
            let kept = queue
                .iter()
                .filter(|o| !earlier.iter().any(|e| std::ptr::eq(*e, *o)))
                .cloned()
                .collect();
            let merged =
                (start.is_some() || *size != original.size).then(|| Operation::ResizePartition {
                    disk: disk.clone(),
                    partition: partition.clone(),
                    offset: *offset,
                    size: *size,
                    new_start: start,
                });
            (kept, merged)
        }
        Operation::CreatePartition { .. } | Operation::Repair { .. } => return unchanged,
    };
    let removed = queue.len() - kept.len();
    if removed == 0 {
        return unchanged;
    }
    let mut ops = kept;
    ops.extend(add);
    let before = outcome(&plan(inv, &full, policy), &disk, None);
    let after = outcome(&plan(inv, &ops, policy), &disk, None);
    if before.is_none() || before != after {
        return unchanged;
    }
    Simplified {
        ops,
        removed,
        note: note(removed),
    }
}

/// Delete a partition the queue would create (step `step`, a
/// `CreatePartition`): it leaves the queue. Refused when a later change
/// depends on where it is.
pub fn remove_created(
    inv: &Inventory,
    queue: &[Operation],
    step: usize,
    policy: Policy,
) -> Result<Simplified, String> {
    let Some(op @ Operation::CreatePartition { .. }) = queue.get(step) else {
        return Err("That new partition is no longer in the queue.".into());
    };
    let disk = op.disk().to_string();
    let mut ops = queue.to_vec();
    ops.remove(step);
    let before = outcome(&plan(inv, queue, policy), &disk, Some(step));
    let after_plan = plan(inv, &ops, policy);
    let after = outcome(&after_plan, &disk, None);
    if before.is_none() || before != after {
        return Err(
            "This new partition can't be removed on its own: a later change depends on where it is. Undo the later changes first."
                .into(),
        );
    }
    Ok(Simplified {
        ops,
        removed: 1,
        note: Some("The new partition was taken out of the queue. Undo brings it back.".into()),
    })
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
