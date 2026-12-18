//! Keeps the operation queue free of changes that no longer have any
//! effect (like GParted's queue):
//!
//! - a new partition table removes every earlier change to that disk;
//! - deleting a partition removes earlier changes to it;
//! - a second format of a partition replaces the first, and drops
//!   earlier renames of it (the format names it);
//! - a second rename of a partition replaces the first (none at all if it
//!   ends up with the name it has);
//! - successive resizes/moves of a partition become one, from where it is
//!   now to where it ends up (none at all if it ends up where it was),
//!   with exact and with estimated limits alike: where it ends up is where
//!   the longer queue's preview puts it (sizes as planned, e.g. NTFS on
//!   Windows in whole MiB), not the last request's raw numbers. The merged
//!   step goes where the first of them was (else where the last was), and
//!   changes of other partitions between them (one moving into space this
//!   one freed) stay, in order, as long as the result is the same;
//! - a partition created and then deleted before Apply leaves the queue.
//!
//! The rules apply to the whole queue, whatever order the changes were
//! queued in. Every simplification is checked: the shorter queue must plan
//! without error and give exactly the same final layout as the longer one;
//! otherwise the queue is kept as it is. Only a new partition table's
//! erasing is applied when the longer queue no longer plans against the
//! latest scan (what it erases is gone either way). The app keeps the queue before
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
                let mut what = match pv.formats.iter().rev().find(|f| &f.partition == partition) {
                    Some(f) => format!("{partition} as {} {}", f.fs.key(), f.name),
                    None => partition.clone(),
                };
                if let Some(r) = pv.renames.iter().find(|r| &r.partition == partition) {
                    what.push_str(&format!(" named {}", r.name));
                }
                what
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
        | Operation::RenamePartition { partition, .. }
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

/// How a rule shortens the queue.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A new partition table erases everything before it on that disk:
    /// whatever those changes did is gone, so dropping them is right even
    /// when the longer queue no longer plans against the latest scan.
    Erase,
    /// Checked: the shorter queue must give exactly the same result.
    Checked,
}

/// Every way one rule could shorten `ops`, wherever its operations are.
fn candidates(
    inv: &Inventory,
    ops: &[Operation],
    current: &Plan,
    policy: Policy,
) -> Vec<(Kind, String, Vec<Operation>)> {
    let mut out = Vec::new();
    let without = |drop: &[usize]| -> Vec<Operation> {
        ops.iter()
            .enumerate()
            .filter(|(i, _)| !drop.contains(i))
            .map(|(_, o)| o.clone())
            .collect()
    };
    for (j, op) in ops.iter().enumerate() {
        let disk = op.disk();
        let earlier = |f: &dyn Fn(&Operation) -> bool| -> Vec<usize> {
            ops[..j]
                .iter()
                .enumerate()
                .filter(|(_, o)| o.disk() == disk && f(o))
                .map(|(i, _)| i)
                .collect()
        };
        let (kind, drop) = match op {
            // Everything earlier on that disk.
            Operation::NewPartitionTable { .. } => (Kind::Erase, earlier(&|_| true)),
            // Earlier changes to the same partition.
            Operation::DeletePartition { partition, .. } => (
                Kind::Checked,
                earlier(&|o| target(o) == Some(partition.as_str())),
            ),
            // An earlier format or rename of the same partition.
            Operation::FormatPartition { partition, .. } => (
                Kind::Checked,
                earlier(&|o| {
                    matches!(
                        o,
                        Operation::FormatPartition { .. } | Operation::RenamePartition { .. }
                    ) && target(o) == Some(partition.as_str())
                }),
            ),
            // An earlier rename of the same partition.
            Operation::RenamePartition { partition, .. } => {
                let renames = earlier(&|o| {
                    matches!(o, Operation::RenamePartition { .. })
                        && target(o) == Some(partition.as_str())
                });
                if !renames.is_empty() {
                    // Back to the name it has: none of them.
                    let mut all = renames.clone();
                    all.push(j);
                    out.push((Kind::Checked, disk.to_string(), without(&all)));
                }
                (Kind::Checked, renames)
            }
            _ => continue,
        };
        if !drop.is_empty() {
            out.push((kind, disk.to_string(), without(&drop)));
        }
    }
    // Successive resizes/moves of one partition: one step from where it
    // is before the first of them to where the queue's preview has it
    // after the last, at the first one's place (the other changes between
    // them then see its final place), else at the last one's. Every run of
    // its steps is tried, the longest first, so changes of other
    // partitions between them (one moving into space this one freed)
    // never stop the rest from merging. Each candidate is checked by
    // `simplify`: it must plan and give exactly the same result.
    let mut chains: Vec<(String, String)> = Vec::new();
    for op in ops {
        if let Operation::ResizePartition {
            disk, partition, ..
        } = op
        {
            let key = (disk.clone(), partition.clone());
            if !chains.contains(&key) {
                chains.push(key);
            }
        }
    }
    for (disk, partition) in chains {
        let same: Vec<usize> = ops
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                matches!(o, Operation::ResizePartition { .. })
                    && o.disk() == disk
                    && target(o) == Some(partition.as_str())
            })
            .map(|(i, _)| i)
            .collect();
        if same.len() < 2 {
            continue;
        }
        // Where the partition is after the first `n` operations.
        let place_at = |n: usize| -> Option<(u64, u64)> {
            let p = if n == ops.len() {
                current.clone()
            } else {
                plan(inv, &ops[..n], policy)
            };
            if p.error.is_some() {
                return None;
            }
            p.previews
                .iter()
                .find(|pv| pv.disk == disk)?
                .regions
                .iter()
                .find(|r| {
                    matches!(&r.content, RegionContent::Existing { partition: q } if *q == partition)
                })
                .map(|r| (r.offset, r.size))
        };
        // Before each of its steps and after each: planned once.
        let before: Vec<Option<(u64, u64)>> = same.iter().map(|&i| place_at(i)).collect();
        let after: Vec<Option<(u64, u64)>> = same.iter().map(|&i| place_at(i + 1)).collect();
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for a in 0..same.len() {
            for b in a + 1..same.len() {
                runs.push((a, b));
            }
        }
        runs.sort_by_key(|&(a, b)| (std::cmp::Reverse(b - a), a));
        for (a, b) in runs {
            let (first, last) = (same[a], same[b]);
            let (Some(before), Some(after)) = (before[a], after[b]) else {
                continue;
            };
            let offset = match &ops[first] {
                Operation::ResizePartition { offset, .. } => *offset,
                _ => None,
            };
            let merged = (after != before).then(|| Operation::ResizePartition {
                disk: disk.clone(),
                partition: partition.clone(),
                offset,
                size: after.1,
                new_start: (after.0 != before.0).then_some(after.0),
            });
            let run = &same[a..=b];
            for at in [first, last] {
                let mut next = Vec::new();
                for (i, o) in ops.iter().enumerate() {
                    if i == at {
                        next.extend(merged.clone());
                    } else if !run.contains(&i) {
                        next.push(o.clone());
                    }
                }
                out.push((Kind::Checked, disk.clone(), next));
            }
        }
    }
    out
}

/// The queue with every change that no longer has any effect left out,
/// whatever order they were queued in: each rule is applied only when the
/// shorter queue plans and gives exactly the same result.
pub fn simplify(inv: &Inventory, ops: &[Operation], policy: Policy) -> Vec<Operation> {
    let mut ops = ops.to_vec();
    // Each accepted rule removes at least one operation, so this ends.
    'again: loop {
        let current = plan(inv, &ops, policy);
        for (kind, disk, next) in candidates(inv, &ops, &current, policy) {
            let after_plan = plan(inv, &next, policy);
            let Some(after) = outcome(&after_plan, &disk, None) else {
                continue;
            };
            let same = match outcome(&current, &disk, None) {
                Some(before) => before == after,
                // The longer queue no longer plans (e.g. against a newer
                // scan): only a new table's erasing is certain.
                None => kind == Kind::Erase,
            };
            if same && next.len() < ops.len() {
                ops = next;
                continue 'again;
            }
        }
        return ops;
    }
}

/// Add `op` to `queue` (already checked by the caller with `plan`) and drop
/// what it makes pointless, wherever it is in the queue.
pub fn add(inv: &Inventory, queue: &[Operation], op: Operation, policy: Policy) -> Simplified {
    let mut full = queue.to_vec();
    full.push(op);
    let ops = simplify(inv, &full, policy);
    // Earlier changes only: the new one is not counted (a resize back to
    // where the partition was removes the earlier one and itself).
    let removed = (full.len() - ops.len()).min(queue.len());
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
