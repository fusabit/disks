//! The helper's own checks of a request, against its own scan of the
//! disks. Nothing the app decided is taken on trust: protection is assessed
//! again from the scan, every device must be one the request names, and
//! the queue is planned again by `core`.

use std::collections::BTreeSet;

use fusabit_core::ops::{self, Operation, Policy};
use fusabit_core::{assess, Inventory, ProtectionReason};

use crate::is_disk_image;
use crate::protocol::{Request, Task, MAX_OPERATIONS, PROTOCOL_VERSION};

/// A whole-disk identifier: `disk` and digits (macOS) or `PhysicalDrive`
/// and digits (Windows), nothing else. Either must still be a disk of the
/// helper's own scan.
fn is_whole_disk_id(s: &str) -> bool {
    s.strip_prefix("disk")
        .or_else(|| s.strip_prefix("PhysicalDrive"))
        .is_some_and(|n| !n.is_empty() && n.len() <= 6 && n.bytes().all(|b| b.is_ascii_digit()))
}

fn reason_text(d: &fusabit_core::Disk, r: &ProtectionReason) -> String {
    match r {
        ProtectionReason::Internal => "it is an internal disk".into(),
        ProtectionReason::LocationUnknown if d.is_windows() => {
            "Windows does not say how it is connected".into()
        }
        ProtectionReason::LocationUnknown => {
            "macOS does not say whether it is internal or external".into()
        }
        ProtectionReason::BootDisk => "it is the boot disk".into(),
        ProtectionReason::SystemVolumeMounted { mount_point } => {
            format!("it holds a mounted system volume ({mount_point})")
        }
    }
}

/// The policy the helper runs with: images only if the request or the
/// helper's own environment says so.
pub fn policy(req: &Request, env_images_only: Option<&str>) -> Policy {
    let env = Policy::from_images_only(env_images_only);
    Policy {
        allow_physical_writes: env.allow_physical_writes && !req.images_only,
    }
}

/// Checks `req` against `inv` (the helper's own scan). On success returns
/// the operations with every target partition pinned to where it starts,
/// ready for [`crate::execute::run`].
pub fn validate(req: &Request, inv: &Inventory, policy: Policy) -> Result<Vec<Operation>, String> {
    if req.version != PROTOCOL_VERSION {
        return Err(format!(
            "The helper speaks protocol version {PROTOCOL_VERSION}, the request is version {}.",
            req.version
        ));
    }
    if req.task != Task::Apply {
        return Err("This request does not apply changes.".into());
    }
    if req.operations.is_empty() {
        return Err("The request has no operations.".into());
    }
    if req.operations.len() > MAX_OPERATIONS {
        return Err(format!(
            "The request has more than {MAX_OPERATIONS} operations."
        ));
    }

    let mut named = BTreeSet::new();
    for id in &req.disks {
        if !is_whole_disk_id(id) {
            return Err(format!("{id:?} is not a whole-disk identifier."));
        }
        if !named.insert(id.as_str()) {
            return Err(format!("{id} is named twice."));
        }
    }
    let used: BTreeSet<&str> = req.operations.iter().map(Operation::disk).collect();
    if let Some(id) = used.difference(&named).next() {
        return Err(format!("{id} is not one of the disks in the request."));
    }
    if let Some(id) = named.difference(&used).next() {
        return Err(format!(
            "{id} is in the request, but no operation changes it."
        ));
    }

    for id in &named {
        let d = inv
            .disks
            .iter()
            .find(|d| d.id == *id)
            .ok_or_else(|| format!("{id} is no longer connected."))?;
        // Assessed again from this scan; the app's verdict is not used.
        let protection = assess(d);
        if let Some(r) = protection.reasons.first() {
            return Err(format!(
                "{id} is protected: {}. Nothing was changed.",
                reason_text(d, r)
            ));
        }
        if !is_disk_image(d) && !policy.allow_physical_writes {
            return Err(format!(
                "{id} is not a disk image, and FUSABIT_IMAGES_ONLY=1 allows only disk images."
            ));
        }
    }

    // Our own scan with protection re-assessed, so `core` and `disk-io`
    // see the helper's verdict too.
    let mut inv = inv.clone();
    for d in &mut inv.disks {
        d.protection = assess(d);
    }
    // Each partition is found by where it starts in this scan: Windows
    // renumbers partitions when a table changes, so an identifier in the
    // request may be stale.
    let mut operations = req.operations.clone();
    for op in &mut operations {
        if let Some(d) = inv.disks.iter().find(|d| d.id == op.disk()) {
            op.resolve(d, None)?;
        }
    }
    let plan = ops::plan(&inv, &operations, policy);
    if let Some(e) = plan.error {
        return Err(format!("Step {}: {}", e.step + 1, e.message));
    }
    if let Some(s) = plan.steps.iter().find(|s| !named.contains(s.disk.as_str())) {
        return Err(format!(
            "A step changes {}, which is not in the request.",
            s.disk
        ));
    }

    let mut pinned = operations;
    for op in &mut pinned {
        if let Some(d) = inv.disks.iter().find(|d| d.id == op.disk()) {
            op.pin_offset(d);
        }
    }
    Ok(pinned)
}

/// Checks a read-only request ([`Task::Inspect`], [`Task::Check`]): one
/// connected disk, no operations, and a partition of that disk if one is
/// named. Run as root (`as_root`), the helper reads only unprotected disks;
/// the app checks protected disks as the user, as macOS allows.
pub fn validate_read<'a>(
    req: &Request,
    inv: &'a Inventory,
    as_root: bool,
) -> Result<&'a fusabit_core::Disk, String> {
    if req.version != PROTOCOL_VERSION {
        return Err(format!(
            "The helper speaks protocol version {PROTOCOL_VERSION}, the request is version {}.",
            req.version
        ));
    }
    if !matches!(req.task, Task::Inspect | Task::Check { .. }) {
        return Err("This request is not read-only.".into());
    }
    if !req.operations.is_empty() {
        return Err("A read-only request has no operations.".into());
    }
    let [id] = req.disks.as_slice() else {
        return Err("A read-only request names exactly one disk.".into());
    };
    if !is_whole_disk_id(id) {
        return Err(format!("{id:?} is not a whole-disk identifier."));
    }
    let d = inv
        .disks
        .iter()
        .find(|d| d.id == *id)
        .ok_or_else(|| format!("{id} is no longer connected."))?;
    let protection = assess(d);
    if let Some(r) = protection.reasons.first() {
        if as_root || req.task == Task::Inspect {
            return Err(format!("{id} is protected: {}.", reason_text(d, r)));
        }
    }
    if let Task::Check { partition: Some(p) } = &req.task {
        if !d.partitions.iter().any(|x| x.id == *p) {
            return Err(format!("{p} is not a partition of {id}."));
        }
    }
    Ok(d)
}

/// Most disks one [`Task::Identify`] reads.
pub const MAX_IDENTIFY_DISKS: usize = 64;

/// Checks a [`Task::Identify`] request: read-only (no operations), one
/// or more distinct whole-disk identifiers, each a connected disk of the
/// helper's own scan that is not protected. Returns those disks.
pub fn validate_identify<'a>(
    req: &Request,
    inv: &'a Inventory,
) -> Result<Vec<&'a fusabit_core::Disk>, String> {
    if req.version != PROTOCOL_VERSION {
        return Err(format!(
            "The helper speaks protocol version {PROTOCOL_VERSION}, the request is version {}.",
            req.version
        ));
    }
    if req.task != Task::Identify {
        return Err("This request is not an identification.".into());
    }
    if !req.operations.is_empty() {
        return Err("A read-only request has no operations.".into());
    }
    if req.disks.is_empty() || req.disks.len() > MAX_IDENTIFY_DISKS {
        return Err(format!(
            "An identification names 1 to {MAX_IDENTIFY_DISKS} disks."
        ));
    }
    let mut seen = BTreeSet::new();
    let mut disks = Vec::new();
    for id in &req.disks {
        if !is_whole_disk_id(id) {
            return Err(format!("{id:?} is not a whole-disk identifier."));
        }
        if !seen.insert(id.as_str()) {
            return Err(format!("{id} is named twice."));
        }
        let d = inv
            .disks
            .iter()
            .find(|d| d.id == *id)
            .ok_or_else(|| format!("{id} is no longer connected."))?;
        if let Some(r) = assess(d).reasons.first() {
            return Err(format!("{id} is protected: {}.", reason_text(d, r)));
        }
        disks.push(d);
    }
    Ok(disks)
}

/// Checks a request that changes one disk without operations
/// ([`Task::ResumeMove`], [`Task::DiscardMove`], [`Task::Mount`],
/// [`Task::Eject`]): one connected disk that is not protected and, with
/// `FUSABIT_IMAGES_ONLY=1`, a disk image. Mount: the partition is on it
/// and not locked; eject: no partition of it is locked.
pub fn validate_one_disk_change<'a>(
    req: &Request,
    inv: &'a Inventory,
    policy: Policy,
) -> Result<&'a fusabit_core::Disk, String> {
    if req.version != PROTOCOL_VERSION {
        return Err(format!(
            "The helper speaks protocol version {PROTOCOL_VERSION}, the request is version {}.",
            req.version
        ));
    }
    if !req.task.changes_one_disk() {
        return Err("This request is not a change of one disk without operations.".into());
    }
    if !req.operations.is_empty() {
        return Err("This request has no operations.".into());
    }
    let [id] = req.disks.as_slice() else {
        return Err("This request names exactly one disk.".into());
    };
    if !is_whole_disk_id(id) {
        return Err(format!("{id:?} is not a whole-disk identifier."));
    }
    let d = inv
        .disks
        .iter()
        .find(|d| d.id == *id)
        .ok_or_else(|| format!("{id} is no longer connected."))?;
    if let Some(r) = assess(d).reasons.first() {
        return Err(format!(
            "{id} is protected: {}. Nothing was changed.",
            reason_text(d, r)
        ));
    }
    if !is_disk_image(d) && !policy.allow_physical_writes {
        return Err(format!(
            "{id} is not a disk image, and FUSABIT_IMAGES_ONLY=1 allows only disk images."
        ));
    }
    match &req.task {
        Task::Mount { partition, .. } => {
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == *partition)
                .ok_or_else(|| format!("{partition} is not on {id}."))?;
            if let Some(why) = &p.locked {
                return Err(format!(
                    "{partition} is locked: {why}. Nothing was changed."
                ));
            }
        }
        Task::Eject => {
            if let Some(p) = d.partitions.iter().find(|p| p.locked.is_some()) {
                return Err(format!(
                    "{id} can't be ejected: {} is locked ({}).",
                    p.id,
                    p.locked.as_deref().unwrap_or("")
                ));
            }
            if let Some(why) = &d.table_locked {
                return Err(format!("{id} can't be ejected: {why}."));
            }
        }
        _ => {}
    }
    Ok(d)
}

#[cfg(test)]
#[path = "validate_tests.rs"]
mod tests;
