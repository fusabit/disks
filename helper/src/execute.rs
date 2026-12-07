//! Runs a validated queue, step by step, through `disk-io`.
//!
//! Before every step the disks are scanned again, the target partition is
//! found again by where it starts (macOS renumbers identifiers when a table
//! changes), protection is assessed again, and the single step is planned
//! again by `core`. The first failure stops the run.
//!
//! For the whole run, macOS is kept from mounting the partitions of the
//! disks being changed (DiskArbitration declines it; see
//! `fusabit_platform::macos::mount_guard`): after a table write macOS
//! re-reads the table and would otherwise mount a partition between two
//! commands, which then fail with "Resource busy". Only while `diskutil`
//! itself formats, adds or resizes (it mounts what it made) are mounts let
//! through. At the end, partitions that were mounted before the run, and
//! new ones, are mounted again; a partition whose step failed is not.

use std::collections::BTreeSet;

use fusabit_core::commands::{self, Program, ToolCommand};
use fusabit_core::ops::{self, Operation, Policy};
use fusabit_core::{assess, Disk, FsKind, Inventory};
use fusabit_disk_io::tool::{self as diskio, ToolError};

use crate::protocol::{Event, InUse, StepState};

const MIB: u64 = 1024 * 1024;

/// Keeps macOS from mounting a disk's partitions while it lives.
trait Hold {
    fn allow(&self, allow: bool);
    fn declined(&self) -> Vec<String>;
}

#[cfg(target_os = "macos")]
impl Hold for fusabit_platform::macos::mount_guard::MountGuard {
    fn allow(&self, allow: bool) {
        fusabit_platform::macos::mount_guard::MountGuard::allow(self, allow)
    }
    fn declined(&self) -> Vec<String> {
        fusabit_platform::macos::mount_guard::MountGuard::declined(self)
    }
}

fn hold(disk: &str) -> Result<Box<dyn Hold>, String> {
    #[cfg(target_os = "macos")]
    {
        fusabit_platform::macos::mount_guard::MountGuard::new(disk)
            .map(|g| Box::new(g) as Box<dyn Hold>)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = disk;
        Err("not supported on this system".into())
    }
}

/// diskutil commands that mount what they make or need the volume
/// mounted: mounts are let through while they run.
fn is_unmount(cmd: &ToolCommand) -> bool {
    cmd.program == Program::Diskutil
        && matches!(
            cmd.args.first().map(String::as_str),
            Some("unmount" | "unmountDisk")
        )
}

fn lets_mount(cmd: &ToolCommand) -> bool {
    cmd.program == Program::Diskutil
        && cmd.writes
        && !matches!(
            cmd.args.first().map(String::as_str),
            Some("unmount" | "unmountDisk" | "mount" | "mountDisk")
        )
}

/// Apps with files open on the volume mounted at `mount_point`.
fn apps_using(mount_point: &str) -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        fusabit_platform::macos::in_use::apps_using(mount_point)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = mount_point;
        Vec::new()
    }
}

/// The partitions of `d` named in `ids` that are mounted and in use.
fn in_use_of(d: &Disk, ids: &[String]) -> Vec<InUse> {
    d.partitions
        .iter()
        .filter(|p| ids.contains(&p.id) && p.fs != FsKind::Apfs)
        .filter_map(|p| {
            let apps = apps_using(p.mount_point.as_deref()?);
            (!apps.is_empty()).then(|| InUse {
                partition: p.id.clone(),
                name: p.display_name.clone(),
                apps,
            })
        })
        .collect()
}

/// Before anything runs: the mounted partitions the queue needs unmounted
/// (all of a disk's when a step unmounts the whole disk, else the step's
/// own partition) that apps have files open on. Read-only; nothing is
/// unmounted, never forced.
fn preflight(ops: &[Operation], inv: &Inventory, allowed: &BTreeSet<String>) -> Vec<InUse> {
    let mut out: Vec<InUse> = Vec::new();
    for op in ops {
        let Ok(d) = find(inv, op.disk()) else {
            continue;
        };
        if !allowed.contains(&d.id) {
            continue;
        }
        let target = match op {
            Operation::ResizePartition { partition, .. }
            | Operation::DeletePartition { partition, .. }
            | Operation::FormatPartition { partition, .. } => Some(partition.clone()),
            Operation::Repair { partition, .. } => partition.clone(),
            _ => None,
        };
        let cmds = commands::for_operation(op, &d, &ops::current_layout(&d)).unwrap_or_default();
        let whole = cmds.iter().any(|c| {
            c.program == Program::Diskutil
                && matches!(
                    c.args.first().map(String::as_str),
                    Some("unmountDisk" | "eraseDisk" | "partitionDisk")
                )
        });
        let ids: Vec<String> = if whole {
            d.partitions.iter().map(|p| p.id.clone()).collect()
        } else {
            target.into_iter().collect()
        };
        for item in in_use_of(&d, &ids) {
            if !out.iter().any(|i| i.partition == item.partition) {
                out.push(item);
            }
        }
    }
    out
}

/// "Microsoft Word is using files on UNTITLED; …"
pub fn in_use_text(items: &[InUse]) -> String {
    items
        .iter()
        .map(|i| {
            let who = match i.apps.as_slice() {
                [] => "An app".to_string(),
                [one] => one.clone(),
                many => format!(
                    "{} and {}",
                    many[..many.len() - 1].join(", "),
                    many[many.len() - 1]
                ),
            };
            let verb = if i.apps.len() > 1 { "are" } else { "is" };
            format!("{who} {verb} using files on {}", i.name)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Where a partition starts, before and after the run.
fn mounted_starts(inv: &Inventory, allowed: &BTreeSet<String>) -> Vec<(String, u64)> {
    inv.disks
        .iter()
        .filter(|d| allowed.contains(&d.id))
        .flat_map(|d| {
            d.partitions.iter().filter_map(move |p| {
                (p.mount_point.is_some() && p.fs != FsKind::Apfs)
                    .then_some(())
                    .and(p.offset)
                    .map(|o| (d.id.clone(), o))
            })
        })
        .collect()
}

fn all_starts(inv: &Inventory, allowed: &BTreeSet<String>) -> Vec<(String, u64)> {
    inv.disks
        .iter()
        .filter(|d| allowed.contains(&d.id))
        .flat_map(|d| {
            d.partitions
                .iter()
                .filter_map(move |p| p.offset.map(|o| (d.id.clone(), o)))
        })
        .collect()
}

fn near(list: &[(String, u64)], disk: &str, offset: u64) -> bool {
    list.iter()
        .any(|(d, o)| d == disk && o.abs_diff(offset) < MIB)
}

/// Runs `ops` (from [`crate::validate::validate`]) on the disks `allowed`.
/// `scan` is called before every step after the first; `first` is the scan
/// the request was validated against. Reports through `emit`, ending with
/// [`Event::Finished`].
pub fn run(
    ops: &[Operation],
    allowed: &BTreeSet<String>,
    policy: Policy,
    first: Inventory,
    scan: &dyn Fn() -> Result<Inventory, String>,
    emit: &mut dyn FnMut(Event),
) {
    emit(Event::Started { steps: ops.len() });
    // Mounted before the run (partition starts), and every start.
    let mut was_mounted = mounted_starts(&first, allowed);
    let mut known = all_starts(&first, allowed);
    let mut holds: Vec<(String, Box<dyn Hold>)> = Vec::new();
    for disk in allowed {
        match hold(disk) {
            Ok(h) => holds.push((disk.clone(), h)),
            Err(e) => eprintln!("fusabit-helper: can't hold {disk} unmounted: {e}"),
        }
    }
    let allow = |holds: &[(String, Box<dyn Hold>)], disk: &str, yes: bool| {
        for (d, h) in holds {
            if d == disk {
                h.allow(yes);
            }
        }
    };
    // Partitions moved by earlier steps: (disk, old start, new start).
    let mut moves: Vec<(String, u64, u64)> = Vec::new();
    let mut current = first;
    let mut completed = 0;
    let mut error = None;
    let mut needs_admin = false;
    // The partition (disk, start) of the step that failed.
    let mut failed_at: Option<(String, u64)> = None;
    // Apps using a partition the queue needs: stop before anything runs.
    let busy = preflight(ops, &current, allowed);
    if !busy.is_empty() {
        error = Some(format!(
            "Nothing was changed: {}. Quit the app or close those files, then try again.",
            in_use_text(&busy)
        ));
        emit(Event::InUse { items: busy });
    }
    for (i, queued) in ops.iter().enumerate() {
        if error.is_some() {
            break;
        }
        emit(Event::Step {
            step: i,
            state: StepState::Running,
        });
        let mut op = queued.clone();
        // A partition an earlier step moved is found at its new start.
        if let Operation::ResizePartition {
            disk,
            offset: Some(o),
            ..
        }
        | Operation::DeletePartition {
            disk,
            offset: Some(o),
            ..
        }
        | Operation::FormatPartition {
            disk,
            offset: Some(o),
            ..
        }
        | Operation::Repair {
            disk,
            offset: Some(o),
            ..
        } = &mut op
        {
            for (d, from, to) in &moves {
                if d == disk && *o == *from {
                    *o = *to;
                }
            }
        }
        let target_start = match &op {
            Operation::CreatePartition { offset, .. } => Some(*offset),
            Operation::ResizePartition { offset, .. }
            | Operation::DeletePartition { offset, .. }
            | Operation::FormatPartition { offset, .. }
            | Operation::Repair { offset, .. } => *offset,
            Operation::NewPartitionTable { .. } => None,
        };
        let result = (|| -> Result<(), ToolError> {
            let refuse = |m: String| ToolError::Refused(m);
            if i > 0 {
                current = scan().map_err(refuse)?;
            }
            let id = op.disk().to_string();
            if !allowed.contains(&id) {
                return Err(refuse(format!(
                    "{id} is not one of the disks in the request"
                )));
            }
            let mut disk = find(&current, &id).map_err(refuse)?;
            op.rebind(&disk).map_err(refuse)?;
            let check = ops::plan(&current, std::slice::from_ref(&op), policy);
            if let Some(e) = check.error {
                return Err(refuse(e.message));
            }
            let cmds =
                commands::for_operation(&op, &disk, &ops::current_layout(&disk)).map_err(refuse)?;
            for mut cmd in cmds {
                if let Some((_, offset)) = cmd.offset_placeholder() {
                    // A partition an earlier command of this step created
                    // or moved: wait for macOS to list it, then use its
                    // identifier.
                    let (fresh, new_id) = wait_for_partition(scan, &id, offset).map_err(refuse)?;
                    disk = fresh;
                    cmd.resolve_placeholder(offset, &new_id);
                }
                emit(Event::Command {
                    command: cmd.display(),
                });
                let opens = lets_mount(&cmd);
                if opens {
                    allow(&holds, &id, true);
                }
                let mut last = 0u64;
                let out = diskio::run_with_progress(&cmd, &disk, policy, &mut |done, total| {
                    // About every 1%, and at the end.
                    if done == total || done - last >= total / 100 {
                        last = done;
                        emit(Event::Progress {
                            step: i,
                            done,
                            total,
                        });
                    }
                });
                if opens {
                    allow(&holds, &id, false);
                }
                match out {
                    Ok(out) if !out.success && !cmd.writes && !cmd.optional => {
                        // A read-only check before (or after) a change
                        // found problems: stop here.
                        return Err(ToolError::Failed {
                            command: cmd.display(),
                            output: out.text(),
                        });
                    }
                    Ok(_) => {
                        if let Some(change) = cmd.change() {
                            emit(Event::Changed { step: i, change });
                        }
                    }
                    Err(e) if cmd.optional => {
                        eprintln!("fusabit-helper: optional command failed: {e}");
                    }
                    Err(e) if is_unmount(&cmd) => {
                        // Refused (never forced): say who is using what.
                        let text = e.to_string();
                        let mounted: Vec<String> = disk
                            .partitions
                            .iter()
                            .filter(|p| p.mount_point.is_some())
                            .map(|p| p.id.clone())
                            .collect();
                        let mut items = in_use_of(&disk, &mounted);
                        if items.is_empty() {
                            #[cfg(target_os = "macos")]
                            let dissenter = fusabit_platform::macos::in_use::parse_dissenter(&text);
                            #[cfg(not(target_os = "macos"))]
                            let dissenter: Option<String> = None;
                            if let (Some(app), Some(p)) = (
                                dissenter,
                                disk.partitions.iter().find(|p| p.mount_point.is_some()),
                            ) {
                                items.push(InUse {
                                    partition: p.id.clone(),
                                    name: p.display_name.clone(),
                                    apps: vec![app],
                                });
                            }
                        }
                        if items.is_empty() {
                            return Err(e);
                        }
                        let message = format!(
                            "{}. This step stopped before writing anything. Quit the app or close those files, then try again.",
                            in_use_text(&items)
                        );
                        emit(Event::InUse { items });
                        return Err(ToolError::Refused(message));
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                completed += 1;
                if let Operation::ResizePartition {
                    disk,
                    offset: Some(from),
                    new_start: Some(to),
                    ..
                } = &op
                {
                    if from != to {
                        moves.push((disk.clone(), *from, *to));
                        for (d, o) in was_mounted.iter_mut().chain(known.iter_mut()) {
                            if d == disk && o.abs_diff(*from) < MIB {
                                *o = *to;
                            }
                        }
                    }
                }
                emit(Event::Step {
                    step: i,
                    state: StepState::Done,
                });
            }
            Err(e) => {
                emit(Event::Step {
                    step: i,
                    state: StepState::Failed,
                });
                needs_admin = matches!(e, ToolError::NeedsAdmin { .. });
                error = Some(e.to_string());
                failed_at = target_start.map(|o| (op.disk().to_string(), o));
                break;
            }
        }
    }
    for (disk, h) in &holds {
        let declined = h.declined();
        if !declined.is_empty() {
            eprintln!(
                "fusabit-helper: kept {disk} unmounted; declined mounts of {}",
                declined.join(", ")
            );
        }
    }
    drop(holds);
    remount(
        allowed,
        policy,
        scan,
        &was_mounted,
        &known,
        failed_at.as_ref(),
        emit,
    );
    emit(Event::Finished {
        completed,
        error,
        needs_admin,
    });
}

/// Mounts again what was mounted before the run, and new partitions, but
/// not the partition of a failed step (its file system may be half
/// changed; it is left for the user to check).
fn remount(
    allowed: &BTreeSet<String>,
    policy: Policy,
    scan: &dyn Fn() -> Result<Inventory, String>,
    was_mounted: &[(String, u64)],
    known: &[(String, u64)],
    failed_at: Option<&(String, u64)>,
    emit: &mut dyn FnMut(Event),
) {
    let Ok(inv) = scan() else {
        return;
    };
    for d in inv.disks.iter().filter(|d| allowed.contains(&d.id)) {
        let Ok(disk) = find(&inv, &d.id) else {
            continue;
        };
        for p in &disk.partitions {
            let Some(o) = p.offset else { continue };
            if p.mount_point.is_some() || matches!(p.fs, FsKind::Apfs | FsKind::Unallocated) {
                continue;
            }
            let wanted = near(was_mounted, &d.id, o) || !near(known, &d.id, o);
            if !wanted {
                continue;
            }
            if failed_at.is_some_and(|(fd, fo)| fd == &d.id && fo.abs_diff(o) < MIB) {
                emit(Event::Note {
                    message: format!(
                        "{} was left unmounted because its step failed. Check it for errors before using it.",
                        p.id
                    ),
                });
                continue;
            }
            let cmd = commands::mount_partition(&d.id, &p.id);
            if let Err(e) = diskio::run(&cmd, &disk, policy) {
                eprintln!("fusabit-helper: could not mount {} again: {e}", p.id);
            }
        }
    }
}

/// The disk from a scan, with protection assessed again here.
fn find(inv: &Inventory, id: &str) -> Result<Disk, String> {
    let mut d = inv
        .disks
        .iter()
        .find(|d| d.id == id)
        .cloned()
        .ok_or_else(|| format!("{id} is no longer connected"))?;
    d.protection = assess(&d);
    if d.protection.is_protected {
        return Err(format!("{id} is a protected disk"));
    }
    Ok(d)
}

/// Rescans until the partition starting at `offset` (within 1 MiB) is
/// listed on `disk`, for up to about 10 seconds.
fn wait_for_partition(
    scan: &dyn Fn() -> Result<Inventory, String>,
    disk: &str,
    offset: u64,
) -> Result<(Disk, String), String> {
    for attempt in 0..20 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let inv = scan()?;
        let Ok(d) = find(&inv, disk) else {
            continue;
        };
        let found = d
            .partitions
            .iter()
            .find(|p| p.offset.is_some_and(|o| o >= offset && o - offset < MIB))
            .map(|p| p.id.clone());
        if let Some(id) = found {
            return Ok((d, id));
        }
    }
    Err(format!(
        "macOS did not list the partition on {disk} at byte {offset}. Rescan to see the disk as it is."
    ))
}
