//! A rough time estimate for each queued step, shown in the Apply dialog
//! before the user confirms. It is a range: how fast a disk reads and
//! writes is not known before the work starts (a USB stick and a USB SSD
//! report the same bus).
//!
//! Moves dominate: only the blocks the file system uses are copied
//! (`alloc`), each read, written, read back and read again at the end,
//! with two flushes of the progress record per 4 MiB chunk. Space in use
//! comes from the scan (the resize minimum, or size minus free space);
//! when unknown, the whole partition counts.

use serde::Serialize;

use crate::ops::Operation;
use crate::units::MIB;
use crate::{Disk, FsKind, Partition};

/// Seconds, at the fastest and slowest likely speed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Estimate {
    pub min: u64,
    pub max: u64,
}

impl Estimate {
    fn secs(min: f64, max: f64) -> Estimate {
        Estimate {
            min: min.ceil() as u64,
            max: max.ceil().max(min.ceil()) as u64,
        }
    }

    pub fn plus(self, o: Estimate) -> Estimate {
        Estimate {
            min: self.min + o.min,
            max: self.max + o.max,
        }
    }
}

/// Likely sequential speed in bytes per second: (fast, slow).
fn speed(d: &Disk) -> (f64, f64) {
    let mb = 1_000_000.0;
    if d.is_virtual || d.image_path.is_some() || d.bus.as_deref() == Some("Disk Image") {
        return (1500.0 * mb, 300.0 * mb);
    }
    match d.bus.as_deref() {
        Some("USB") => (400.0 * mb, 25.0 * mb),
        Some("Thunderbolt" | "PCI-Express" | "PCI" | "SATA") => (2000.0 * mb, 150.0 * mb),
        _ => (500.0 * mb, 25.0 * mb),
    }
}

/// Bytes the file system uses, as far as the scan knows.
pub fn used_bytes(p: &Partition) -> u64 {
    let used = p
        .resize_limits
        .map(|l| l.min)
        .or(p.free_space.map(|f| p.size.saturating_sub(f)))
        .unwrap_or(p.size);
    used.min(p.size)
}

/// Bytes a move copies: what is used, plus file-system metadata and the
/// rest of the 4 MiB chunks it shares.
fn copied_bytes(p: &Partition, len: u64) -> u64 {
    let used = used_bytes(p);
    (used + used / 5 + 64 * MIB).min(len)
}

/// Time for `passes` sequential passes over `bytes`.
fn io(d: &Disk, bytes: u64, passes: f64) -> (f64, f64) {
    let (fast, slow) = speed(d);
    (bytes as f64 * passes / fast, bytes as f64 * passes / slow)
}

/// A read-only file-system check.
fn check(p: &Partition, d: &Disk) -> (f64, f64) {
    let (a, b) = io(d, used_bytes(p) / 20, 1.0);
    (2.0 + a, 20.0 + b)
}

/// Making a file system of `size` bytes: it writes its metadata, a small
/// share.
fn made(d: &Disk, fs: crate::ops::NewFs, size: u64) -> Estimate {
    let (a, b) = io(d, size / 500, 1.0);
    let extra = if fs.kind() == FsKind::Ntfs { 10.0 } else { 0.0 };
    Estimate::secs(2.0 + a, 15.0 + extra + b)
}

/// How long one queued operation is likely to take on disk `d`.
pub fn step(op: &Operation, d: &Disk) -> Estimate {
    let part = |id: &str| d.partitions.iter().find(|p| p.id == id);
    match op {
        Operation::NewPartitionTable { .. } => Estimate::secs(1.0, 5.0),
        Operation::DeletePartition { .. } => Estimate::secs(1.0, 5.0),
        // A mount, the rename and an unmount at most.
        Operation::RenamePartition { .. } => Estimate::secs(1.0, 10.0),
        Operation::CreatePartition { fs, size, .. } => made(d, *fs, *size),
        Operation::FormatPartition { fs, partition, .. } => {
            made(d, *fs, part(partition).map_or(0, |p| p.size))
        }
        Operation::Repair { partition, .. } => match partition.as_deref().and_then(part) {
            Some(p) => {
                let (a, b) = check(p, d);
                Estimate::secs(2.0 * a, 3.0 * b)
            }
            None => Estimate::secs(2.0, 30.0),
        },
        Operation::ResizePartition {
            partition,
            size,
            new_start,
            ..
        } => {
            let Some(p) = part(partition) else {
                return Estimate::secs(5.0, 60.0);
            };
            let moves = new_start.is_some_and(|s| Some(s) != p.offset);
            let mut t = (2.0, 10.0);
            let mut add = |(a, b): (f64, f64)| {
                t.0 += a;
                t.1 += b;
            };
            if *size != p.size {
                add(check(p, d));
                if *size < p.size {
                    // Shrinking may move data out of the part cut off.
                    add(io(d, used_bytes(p), 1.0));
                } else {
                    add((1.0, 10.0));
                }
            }
            if moves {
                let len = (*size).min(p.size);
                let bytes = copied_bytes(p, len);
                add(check(p, d));
                add(check(p, d));
                // Read, write, read back, verify.
                add(io(d, bytes, 4.0));
                let chunks = bytes.div_ceil(4 * MIB) as f64;
                add((chunks * 0.005, chunks * 0.05));
            }
            Estimate::secs(t.0, t.1)
        }
    }
}

/// Plain words for an estimate, e.g. "about 2 to 9 minutes".
pub fn describe(e: Estimate) -> String {
    fn unit(s: u64) -> (u64, &'static str) {
        if s < 90 {
            (s.max(1), "seconds")
        } else if s < 90 * 60 {
            (s.div_ceil(60), "minutes")
        } else {
            (s.div_ceil(3600), "hours")
        }
    }
    if e.max < 60 {
        return "less than a minute".into();
    }
    let (a, ua) = unit(e.min);
    let (b, ub) = unit(e.max);
    if ua == ub && a == b {
        format!("about {b} {ub}")
    } else if ua == ub {
        format!("about {a} to {b} {ub}")
    } else {
        format!("about {a} {ua} to {b} {ub}")
    }
}

#[cfg(test)]
#[path = "estimate_tests.rs"]
mod tests;
