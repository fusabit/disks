//! Runs a validated queue, step by step, through `disk-io`.
//!
//! Before every step the disks are scanned again, the target partition is
//! found again by where it starts (macOS renumbers identifiers when a table
//! changes), protection is assessed again, and the single step is planned
//! again by `core`. The first failure stops the run.

use std::collections::BTreeSet;

use fusabit_core::ops::{self, Operation, Policy};
use fusabit_core::{assess, commands, Disk, Inventory};
use fusabit_disk_io::tool::{self as diskio, ToolError};

use crate::protocol::{Event, StepState};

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
    let mut current = first;
    let mut completed = 0;
    let mut error = None;
    let mut needs_admin = false;
    for (i, queued) in ops.iter().enumerate() {
        emit(Event::Step {
            step: i,
            state: StepState::Running,
        });
        let result = (|| -> Result<(), ToolError> {
            let refuse = |m: String| ToolError::Refused(m);
            if i > 0 {
                current = scan().map_err(refuse)?;
            }
            let id = queued.disk();
            if !allowed.contains(id) {
                return Err(refuse(format!(
                    "{id} is not one of the disks in the request"
                )));
            }
            let mut disk = find(&current, id).map_err(refuse)?;
            let mut op = queued.clone();
            op.rebind(&disk).map_err(refuse)?;
            let check = ops::plan(&current, std::slice::from_ref(&op), policy);
            if let Some(e) = check.error {
                return Err(refuse(e.message));
            }
            let cmds =
                commands::for_operation(&op, &disk, &ops::current_layout(&disk)).map_err(refuse)?;
            for mut cmd in cmds {
                if let Some((_, offset)) = cmd.offset_placeholder() {
                    // A partition an earlier command of this step created:
                    // wait for macOS to list it, then use its identifier.
                    let (fresh, new_id) = wait_for_partition(scan, id, offset).map_err(refuse)?;
                    disk = fresh;
                    cmd.resolve_placeholder(offset, &new_id);
                }
                emit(Event::Command {
                    command: cmd.display(),
                });
                match diskio::run(&cmd, &disk, policy) {
                    Ok(_) => {}
                    Err(e) if cmd.optional => {
                        eprintln!("fusabit-helper: optional command failed: {e}");
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                completed += 1;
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
                break;
            }
        }
    }
    emit(Event::Finished {
        completed,
        error,
        needs_admin,
    });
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
    const MIB: u64 = 1024 * 1024;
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
        "macOS did not list the new partition on {disk} (at byte {offset}). Nothing more was changed; rescan to see the disk as it is."
    ))
}
