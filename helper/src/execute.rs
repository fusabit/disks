//! Runs a validated queue, step by step, through `disk-io`.
//!
//! Every step starts from a fresh scan of the disks being changed (the one
//! that verified the step before, or a new one with the resize limits
//! before a resize), the target partition is found again by where it
//! starts (macOS renumbers identifiers when a table changes), protection
//! is assessed again, and the single step is planned again by `core`.
//! After its commands the disk is scanned again and compared with the
//! step's preview. The first failure stops the run.
//!
//! For the whole run, macOS is kept from mounting the partitions of the
//! disks being changed (DiskArbitration declines it; see
//! `fusabit_platform::macos::mount_guard`): after a table write macOS
//! re-reads the table and would otherwise mount a partition between two
//! commands, which then fail with "Resource busy". Only while `diskutil`
//! resizes HFS+ or APFS (done mounted) are mounts let through; so a step's
//! `unmountDisk` is skipped when nothing of the disk is mounted. At the end, partitions that were mounted before the run, and
//! new ones, are mounted again; a partition whose step failed is not.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use fusabit_core::commands::{self, Program, ToolCommand};
use fusabit_core::ops::{self, Operation, Policy, RegionContent};
use fusabit_core::probe;
use fusabit_core::units::format_bytes;
use fusabit_core::verify;
use fusabit_core::{assess, Disk, FsKind, Inventory, Partition};
use fusabit_disk_io::tool::{self as diskio, ToolError};

use crate::moves::{self, MoveRecord};
use crate::protocol::{Event, InUse, StepState};
use crate::Detail;

/// Rescans the disks being changed ([`crate::discover_disks`]).
pub type Scan<'a> = &'a dyn Fn(Detail) -> Result<Inventory, String>;

/// What makes a disk the disk the request was checked against. macOS
/// gives a disk's name (`disk4`) to the next disk connected once it is
/// gone: a disk unplugged and another plugged in between two steps would
/// otherwise get the rest of the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    size: u64,
    block_size: Option<u64>,
    media_name: Option<String>,
    bus: Option<String>,
    is_virtual: bool,
    image_path: Option<String>,
}

impl Identity {
    pub fn of(d: &Disk) -> Identity {
        Identity {
            size: d.size,
            block_size: d.block_size,
            media_name: d.media_name.clone(),
            bus: d.bus.clone(),
            is_virtual: d.is_virtual,
            image_path: d.image_path.clone(),
        }
    }
}

/// The identity of every disk of the run, from the scan it was checked on.
pub type Pins = BTreeMap<String, Identity>;

pub fn pin(inv: &Inventory, disks: &BTreeSet<String>) -> Pins {
    inv.disks
        .iter()
        .filter(|d| disks.contains(&d.id))
        .map(|d| (d.id.clone(), Identity::of(d)))
        .collect()
}

const MIB: u64 = 1024 * 1024;

/// Keeps the system from mounting a disk's partitions while it lives
/// (macOS: a mount-approval callback; Windows: no drive letters, no
/// automount, volumes locked between commands: `disk_io::winguard`).
trait Hold {
    fn allow(&self, allow: bool);
    fn declined(&self) -> Vec<String>;
    /// Lets go of the volumes while a command or a scan runs (Windows).
    fn pause(&self) {}
    /// Takes them again (Windows).
    fn resume(&self) {}
    /// The drive letters and folders each partition had (by start)
    /// before the run (Windows).
    fn saved(&self) -> Vec<(u64, Vec<String>)> {
        Vec::new()
    }
    /// The end of the run: paths back (`Some`) or a new letter (`None`)
    /// per partition start; returns notes for the report (Windows).
    fn restore(&self, _plan: &[(u64, Option<Vec<String>>)]) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(windows)]
impl Hold for fusabit_disk_io::winguard::Guard {
    fn allow(&self, _allow: bool) {}
    fn declined(&self) -> Vec<String> {
        Vec::new()
    }
    fn pause(&self) {
        fusabit_disk_io::winguard::Guard::pause(self)
    }
    fn resume(&self) {
        fusabit_disk_io::winguard::Guard::resume(self)
    }
    fn saved(&self) -> Vec<(u64, Vec<String>)> {
        fusabit_disk_io::winguard::Guard::saved(self)
    }
    fn restore(&self, plan: &[(u64, Option<Vec<String>>)]) -> Vec<String> {
        use fusabit_disk_io::winguard::Restore;
        let plan: Vec<(u64, Restore)> = plan
            .iter()
            .map(|(o, p)| (*o, p.clone().map_or(Restore::NewLetter, Restore::Paths)))
            .collect();
        fusabit_disk_io::winguard::Guard::restore(self, &plan)
    }
}

/// Where the Windows guard keeps what it changed until it is put back.
#[cfg(windows)]
pub fn guard_dir() -> std::path::PathBuf {
    crate::moves::data_dir(true).join("Guard")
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
    #[cfg(windows)]
    {
        fusabit_disk_io::winguard::Guard::new(disk, &guard_dir())
            .map(|g| Box::new(g) as Box<dyn Hold>)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = disk;
        Err("not supported on this system".into())
    }
}

/// The note disk-io adds when a removable volume needed a temporary drive
/// letter during an Apply (`disk_io::winstorage::LETTER_FALLBACK`).
const LETTER_FALLBACK: &str = "FUSABIT-LETTER-FALLBACK";

/// The start of a partition a command names that the step's snapshot
/// `disk` does not list (an earlier command of the step made or moved
/// it): the helper scans again first, so `disk-io` checks the command
/// against the disk as it is then. A bundled tool's range must also be
/// the partition's size: after the step's table `edit` (an ext resize)
/// the snapshot still lists the old one. Returns the start, and the size
/// to wait for.
fn needs_rescan(cmd: &ToolCommand, disk: &Disk) -> Option<(u64, Option<u64>)> {
    let at = commands::windows::named_start(cmd)?;
    let len = match cmd.program {
        Program::Bundled(_) => cmd
            .args
            .iter()
            .find_map(|a| commands::windows::parse_device_arg(a))
            .map(|(_, _, len)| len),
        _ => None,
    };
    let listed = disk
        .partitions
        .iter()
        .any(|p| p.offset == Some(at) && len.map_or(true, |l| p.size == l));
    (!listed).then_some((at, len))
}

/// The range of a Windows table `add` where the step's snapshot `disk` still
/// lists a partition (an earlier `delete` of the step removed it, as
/// formatting as HFS+ does): the helper scans again until Windows lists
/// the range free, so `disk-io` checks the `add` against the disk as it
/// is then (free space only).
fn needs_free(cmd: &ToolCommand, disk: &Disk) -> Option<(u64, u64)> {
    let a: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
    let (start, len) = match (cmd.program, &a[..]) {
        // Our own table entry on Windows, GPT or MBR
        // (`commands::windows::add_entry`).
        (Program::PartitionTable, ["add", _, _, start, len, ..])
            if commands::windows::disk_number(&cmd.disk).is_some() =>
        {
            (*start, *len)
        }
        _ => return None,
    };
    let s: u64 = start.parse().ok()?;
    let e = s.checked_add(len.parse().ok()?)?;
    disk.partitions
        .iter()
        .any(|p| p.offset.is_some_and(|o| s < o + p.size && o < e))
        .then_some((s, e))
}

/// The size the verified preview `p` gives the existing partition that
/// starts at `at`: the target of the next step must have it.
fn planned_size(p: Option<&ops::DiskPreview>, at: u64) -> Option<u64> {
    p?.regions
        .iter()
        .find(|r| r.offset == at && matches!(r.content, ops::RegionContent::Existing { .. }))
        .map(|r| r.size)
}

/// What each partition of `disk` gets at the end of a Windows run: the
/// paths it had (its start following the moves), or a new drive letter
/// for one the run created or formatted that had none. The partition of
/// a failed step gets nothing.
fn restore_plan(
    disk: &str,
    saved: &[(u64, Vec<String>)],
    moves: &[(String, u64, u64)],
    fresh: &[(String, u64)],
    failed_at: Option<&(String, u64)>,
) -> Vec<(u64, Option<Vec<String>>)> {
    let mut plan: Vec<(u64, Option<Vec<String>>)> = Vec::new();
    for (start, paths) in saved {
        let mut at = *start;
        for (d, from, to) in moves {
            if d == disk && at == *from {
                at = *to;
            }
        }
        plan.push((at, Some(paths.clone())));
    }
    for (d, o) in fresh {
        if d == disk && !plan.iter().any(|(at, _)| at == o) {
            plan.push((*o, None));
        }
    }
    plan.retain(|(at, _)| !failed_at.is_some_and(|(fd, fo)| fd == disk && fo == at));
    plan
}

/// diskutil commands that mount what they make or need the volume
/// mounted: mounts are let through while they run.
fn is_unmount(cmd: &ToolCommand) -> bool {
    let first = cmd.args.first().map(String::as_str);
    (cmd.program == Program::Diskutil && matches!(first, Some("unmount" | "unmountDisk")))
        || (cmd.program == Program::WinStorage && first == Some("release"))
}

fn lets_mount(cmd: &ToolCommand) -> bool {
    // HFS+ and APFS are resized while mounted; diskutil mounts them
    // itself. `diskutil rename` only works on a mounted volume: a Rename
    // step mounts it (`mount`), renames it and unmounts it again.
    // Everything else (eraseVolume, deleteContainer, repairs) works on
    // the unmounted partition, which stays unmounted.
    let a: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
    cmd.program == Program::Diskutil
        && cmd.writes
        && matches!(
            a[..],
            ["resizeVolume", ..] | ["apfs", "resizeContainer", ..] | ["mount", ..] | ["rename", ..]
        )
}

/// A command after which macOS may list the disk's partitions under
/// other identifiers: any table write, and diskutil's own changes.
fn changes_identifiers(cmd: &ToolCommand) -> bool {
    match cmd.program {
        Program::PartitionTable => true,
        Program::Diskutil => {
            cmd.writes
                && !matches!(
                    cmd.args.first().map(String::as_str),
                    Some("unmount" | "unmountDisk" | "mount" | "mountDisk")
                )
        }
        Program::Bundled(_) => false,
        // Windows renumbers partitions after adding or deleting one; its
        // commands name partitions by where they start, so nothing needs
        // resolving, but the identifiers seen before are stale.
        Program::WinStorage => cmd.writes,
    }
}

/// Whether anything of `disk` (its partitions, its APFS containers) is
/// mounted right now, from the kernel's mount table.
fn anything_mounted(disk: &Disk) -> bool {
    #[cfg(target_os = "macos")]
    {
        let mut ids = vec![disk.id.clone()];
        ids.extend(
            disk.partitions
                .iter()
                .filter_map(|p| p.apfs_container.as_ref().map(|c| c.id.clone())),
        );
        fusabit_platform::macos::mounts::any_mounted(&ids)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = disk;
        true
    }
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
fn preflight(
    ops: &[Operation],
    inv: &Inventory,
    allowed: &BTreeSet<String>,
    pins: &Pins,
) -> Vec<InUse> {
    let mut out: Vec<InUse> = Vec::new();
    for op in ops {
        let Ok(d) = find(inv, op.disk(), pins) else {
            continue;
        };
        if !allowed.contains(&d.id) {
            continue;
        }
        let cmds = commands::for_operation(op, &d, &ops::current_layout(&d)).unwrap_or_default();
        let unmounts = cmds.iter().any(is_unmount);
        let target = match op {
            Operation::ResizePartition { partition, .. }
            | Operation::DeletePartition { partition, .. }
            | Operation::FormatPartition { partition, .. } => Some(partition.clone()),
            // A mounted volume is renamed as it is (diskutil), unless the
            // rename unmounts it (NTFS).
            Operation::RenamePartition { partition, .. } if unmounts => Some(partition.clone()),
            Operation::Repair { partition, .. } => partition.clone(),
            _ => None,
        };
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
/// `stop()` says the user pressed "Stop after this step": checked before
/// every step after the first, never during one. Moves keep their progress
/// record in `moves_dir`.
#[allow(clippy::too_many_arguments)]
pub fn run(
    ops: &[Operation],
    allowed: &BTreeSet<String>,
    policy: Policy,
    first: Inventory,
    scan: Scan,
    stop: &dyn Fn() -> bool,
    moves_dir: &Path,
    emit: &mut dyn FnMut(Event),
) {
    let run_started = std::time::Instant::now();
    let pins = pin(&first, allowed);
    emit(Event::Started { steps: ops.len() });
    // Mounted before the run (partition starts), and every start.
    let mut was_mounted = mounted_starts(&first, allowed);
    let mut known = all_starts(&first, allowed);
    // Partitions the run created or formatted: mounted at the end, which
    // also makes macOS look at them again (it may have looked before their
    // file system was written, and would keep saying there is none).
    let mut fresh: Vec<(String, u64)> = Vec::new();
    let mut holds: Vec<(String, Box<dyn Hold>)> = Vec::new();
    for disk in allowed {
        match hold(disk) {
            Ok(h) => holds.push((disk.clone(), h)),
            Err(e) => eprintln!("fusabit-helper: can't hold {disk} unmounted: {e}"),
        }
    }
    // Scans open the volumes (Windows reads their file systems): the
    // guard lets go while one runs.
    let raw_scan = scan;
    let guarded = |detail: Detail| {
        for (_, h) in &holds {
            h.pause();
        }
        let r = raw_scan(detail);
        for (_, h) in &holds {
            h.resume();
        }
        r
    };
    let scan: Scan = &guarded;
    // The layout each disk was verified to have after its last step.
    let mut verified: std::collections::HashMap<String, ops::DiskPreview> =
        std::collections::HashMap::new();
    // Partitions moved by earlier steps: (disk, old start, new start).
    let mut moves: Vec<(String, u64, u64)> = Vec::new();
    let mut current = first;
    // The scan that verified the last step: nothing ran since, so the
    // next step starts from it instead of scanning again.
    let mut last: Option<Inventory> = None;
    let mut completed = 0;
    let mut error = None;
    let mut needs_admin = false;
    // The partition (disk, start) of the step that failed.
    let mut failed_at: Option<(String, u64)> = None;
    // Apps using a partition the queue needs: stop before anything runs.
    let t = std::time::Instant::now();
    let busy = preflight(ops, &current, allowed, &pins);
    crate::log::time("check which apps use the partitions", t);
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
        if i > 0 && stop() {
            emit(Event::Stopped { completed });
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
            | Operation::RenamePartition { offset, .. }
            | Operation::Repair { offset, .. } => *offset,
            Operation::NewPartitionTable { .. } => None,
        };
        // What a move of this step records before its copy starts.
        let mut record: Option<MoveRecord> = None;
        // Partition starts this step creates or formats.
        let mut made_now: Vec<u64> = Vec::new();
        let step_started = std::time::Instant::now();
        let result = (|| -> Result<(), Halt> {
            let refuse = |m: String| Halt::Tool(ToolError::Refused(m));
            let id = op.disk().to_string();
            if i > 0 {
                // A resize needs the space in use and the limits, read
                // again now; other steps start from the last step's scan.
                let full = matches!(op, Operation::ResizePartition { .. });
                current = match last.take() {
                    Some(inv) if !full && is_listed(&inv, &id) => inv,
                    _ => {
                        let t = std::time::Instant::now();
                        let inv = scan(if full { Detail::Full } else { Detail::Layout })
                            .map_err(refuse)?;
                        crate::log::time("rescan before the step", t);
                        inv
                    }
                };
                if is_gone_now(&id) || !current.disks.iter().any(|d| d.id == id) && is_gone(&id) {
                    return Err(Halt::Gone(id));
                }
            }
            if !allowed.contains(&id) {
                return Err(refuse(format!(
                    "{id} is not one of the disks in the request"
                )));
            }
            let disk = find(&current, &id, &pins).map_err(refuse)?;
            // The target by its start and the size the last verified
            // layout gives it; else by the old rule (a start within it).
            let size = target_start.and_then(|at| planned_size(verified.get(&id), at));
            if !op.resolve(&disk, size).map_err(refuse)? {
                op.rebind(&disk).map_err(refuse)?;
            }
            let check = ops::plan(&current, std::slice::from_ref(&op), policy);
            if let Some(e) = check.error {
                return Err(refuse(if i > 0 {
                    format!(
                        "{} The disk is not as the preview showed, so this step was not started and nothing more was written.",
                        e.message
                    )
                } else {
                    e.message
                }));
            }
            // What the disk must look like when this step is done.
            let expected = check
                .previews
                .into_iter()
                .find(|p| p.disk == id)
                .ok_or_else(|| refuse(format!("no preview for {id}")))?;
            made_now = made_by(&expected);
            let cmds =
                commands::for_operation(&op, &disk, &ops::current_layout(&disk)).map_err(refuse)?;
            // Partition moved by this step: kept in a record, so the move
            // can be finished if the disk goes away during the copy.
            if let Operation::ResizePartition {
                offset: Some(_),
                partition,
                size,
                new_start: Some(_),
                ..
            } = &op
            {
                if let Some(p) = disk.partitions.iter().find(|p| &p.id == partition) {
                    record = Some(MoveRecord {
                        disk: id.clone(),
                        disk_size: disk.size,
                        scheme: String::new(),
                        media_name: disk.media_name.clone(),
                        image_path: disk.image_path.clone(),
                        name: p.display_name.clone(),
                        fs: p.fs.key().to_string(),
                        from: 0,
                        to: 0,
                        len: 0,
                        size: *size,
                    });
                }
            }
            run_commands(
                i,
                cmds,
                disk.clone(),
                policy,
                scan,
                &holds,
                moves_dir,
                record.as_mut(),
                &pins,
                emit,
            )?;
            let t = std::time::Instant::now();
            let confirmed = confirm(&expected, &disk, scan);
            crate::log::time("verify the step's result", t);
            last = Some(confirmed?);
            verified.insert(id.clone(), expected);
            Ok(())
        })();
        crate::log::time(&format!("step {}", i + 1), step_started);
        match result {
            Ok(()) => {
                completed += 1;
                fresh.extend(made_now.iter().map(|&o| (op.disk().to_string(), o)));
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
            Err(Halt::Unexpected(why)) => {
                emit(Event::Step {
                    step: i,
                    state: StepState::Failed,
                });
                error = Some(format!(
                    "This step did not give the planned result: {why}. It is not counted as done, and the steps after it were not run. Check the disk before you go on."
                ));
                failed_at = target_start.map(|o| (op.disk().to_string(), o));
                break;
            }
            Err(Halt::Tool(e)) => {
                emit(Event::Step {
                    step: i,
                    state: StepState::Failed,
                });
                needs_admin = matches!(e, ToolError::NeedsAdmin { .. });
                error = Some(e.to_string());
                failed_at = target_start.map(|o| (op.disk().to_string(), o));
                break;
            }
            Err(Halt::Gone(disk)) => {
                emit(Event::Step {
                    step: i,
                    state: StepState::Failed,
                });
                let resumable = record
                    .as_ref()
                    .is_some_and(|r| r.len > 0 && moves::interrupted(moves_dir, r));
                error = Some(disconnected_text(&disk, resumable));
                emit(Event::Disconnected {
                    step: i,
                    disk: disk.clone(),
                    resumable,
                });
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
    // Windows: drive letters back, new partitions get one.
    for (disk, h) in &holds {
        let plan = restore_plan(disk, &h.saved(), &moves, &fresh, failed_at.as_ref());
        for message in h.restore(&plan) {
            emit(Event::Note { message });
        }
    }
    drop(holds);
    let scan = raw_scan;
    let t = std::time::Instant::now();
    remount(
        allowed,
        policy,
        scan,
        last.take(),
        &was_mounted,
        &known,
        &fresh,
        failed_at.as_ref(),
        &pins,
        emit,
    );
    crate::log::time("mount again", t);
    let t = std::time::Instant::now();
    send_details(allowed, scan, emit);
    crate::log::time("read the details for the app", t);
    crate::log::time("whole run", run_started);
    emit(Event::Finished {
        completed,
        error,
        needs_admin,
    });
}

/// Why a step stopped.
enum Halt {
    Tool(ToolError),
    /// The commands succeeded, but the disk is not what the step planned.
    Unexpected(String),
    /// The disk disappeared (disconnected) during the step.
    Gone(String),
}

impl From<ToolError> for Halt {
    fn from(e: ToolError) -> Halt {
        Halt::Tool(e)
    }
}

/// The whole disk's device node is gone (it was disconnected). macOS
/// removes it a moment after the device; a failing command waits up to
/// about two seconds for that.
fn is_gone(disk: &str) -> bool {
    for attempt in 0..10 {
        if !node_exists(disk) {
            return true;
        }
        if attempt < 9 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    false
}

/// What the user learns when the disk went away during a step.
pub fn disconnected_text(disk: &str, resumable: bool) -> String {
    let computer = if cfg!(windows) { "computer" } else { "Mac" };
    if resumable {
        format!(
            "{disk} was disconnected during this step, in the middle of moving the partition's data. The progress of the move is saved on this {computer}. Connect the same disk again (directly to the {computer}, not through a hub or dock) and choose Resume interrupted move; until then no other change to that disk is possible. Don't open the partition in the meantime."
        )
    } else {
        format!(
            "{disk} was disconnected during this step. The file system it was changing may be left half changed: connect the disk again and check it for errors before using it."
        )
    }
}

/// Runs one step's commands on `disk`, in order. A command that fails on a
/// disk that disappeared stops with [`Halt::Gone`]. `record`: the step
/// moves a partition; the record is saved before the copy starts and
/// removed once the move is done (and kept when it was interrupted).
#[allow(clippy::too_many_arguments)]
fn run_commands(
    i: usize,
    cmds: Vec<ToolCommand>,
    mut disk: Disk,
    policy: Policy,
    scan: Scan,
    holds: &[(String, Box<dyn Hold>)],
    moves_dir: &Path,
    mut record: Option<&mut MoveRecord>,
    pins: &Pins,
    emit: &mut dyn FnMut(Event),
) -> Result<(), Halt> {
    let id = disk.id.clone();
    let refuse = |m: String| Halt::Tool(ToolError::Refused(m));
    let allow = |yes: bool| {
        for (d, h) in holds {
            if *d == id {
                h.allow(yes);
            }
        }
    };
    let held = holds.iter().any(|(d, _)| *d == id);
    // Placeholders already resolved since the last command that may have
    // changed the identifiers: (start, identifier).
    let mut resolved: Vec<(u64, String)> = Vec::new();
    for mut cmd in cmds {
        if is_gone_now(&id) {
            return Err(Halt::Gone(id));
        }
        while let Some((_, offset)) = cmd.offset_placeholder() {
            if let Some((_, known)) = resolved.iter().find(|(o, _)| *o == offset) {
                // Listed already, and nothing changed the table since.
                cmd.resolve_placeholder(offset, &known.clone());
                continue;
            }
            // A partition an earlier command of this step created
            // or moved: wait for macOS to list it, then use its
            // identifier.
            let waited = std::time::Instant::now();
            let found = wait_for_partition(scan, &id, offset, None, pins);
            crate::log::time("wait for the new partition to be listed", waited);
            let (fresh, new_id) = match found {
                Ok(x) => x,
                Err(_) if is_gone(&id) => return Err(Halt::Gone(id)),
                Err(e) => return Err(refuse(e)),
            };
            disk = fresh;
            cmd.resolve_placeholder(offset, &new_id);
            resolved.push((offset, new_id));
        }
        // A partition an earlier command of this step made or moved
        // (Windows names it by its start): checked on a fresh scan.
        if let Some((at, len)) = needs_rescan(&cmd, &disk) {
            let waited = std::time::Instant::now();
            let found = wait_for_partition(scan, &id, at, len, pins);
            crate::log::time("wait for the partition to be listed", waited);
            disk = match found {
                Ok((fresh, _)) => fresh,
                Err(_) if is_gone(&id) => return Err(Halt::Gone(id)),
                Err(e) => return Err(refuse(e)),
            };
        }
        // Space an earlier command of this step freed (Windows `delete`):
        // checked on a scan that lists it free.
        if let Some(range) = needs_free(&cmd, &disk) {
            let waited = std::time::Instant::now();
            let found = wait_for_free(scan, &id, range, pins);
            crate::log::time("wait for the space to be listed free", waited);
            disk = match found {
                Ok(fresh) => fresh,
                Err(_) if is_gone(&id) => return Err(Halt::Gone(id)),
                Err(e) => return Err(refuse(e)),
            };
        }
        // The disk's partitions are held unmounted for the whole run
        // (the first unmount of the disk did it): another unmount is only
        // run when the kernel's mount table shows something of the disk
        // mounted (APFS volumes, or what a resize mounted).
        if held
            && cmd.program == Program::Diskutil
            && cmd.args.first().map(String::as_str) == Some("unmountDisk")
            && !anything_mounted(&disk)
        {
            crate::log::note(&format!("skipped (nothing mounted): {}", cmd.display()));
            continue;
        }
        // The copy of a move: its record first.
        let copies = cmd.program == Program::PartitionTable
            && matches!(
                cmd.args.first().map(String::as_str),
                Some("move" | "resume")
            );
        if copies {
            if let Some(rec) = record.as_deref_mut() {
                if cmd.args[0] == "move" {
                    let num = |k: usize| cmd.args.get(k).and_then(|a| a.parse::<u64>().ok());
                    rec.scheme = cmd.args[2].clone();
                    rec.from = num(3).unwrap_or(0);
                    rec.to = num(4).unwrap_or(0);
                    rec.len = num(5).unwrap_or(0);
                    moves::save(moves_dir, rec).map_err(|e| {
                        refuse(format!(
                            "Could not keep the move's progress record ({e}); nothing was moved"
                        ))
                    })?;
                }
            }
        }
        emit(Event::Command {
            command: cmd.display(),
        });
        let opens = lets_mount(&cmd);
        if opens {
            allow(true);
        }
        for (d, h) in holds {
            if *d == id {
                h.pause();
            }
        }
        let mut last = 0u64;
        let started = std::time::Instant::now();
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
        crate::log::time(&format!("command: {}", cmd.display()), started);
        crate::log::io_stats(&cmd.display());
        for (d, h) in holds {
            if *d == id {
                h.resume();
            }
        }
        if opens {
            allow(false);
        }
        if changes_identifiers(&cmd) {
            resolved.clear();
        }
        if copies {
            if let Some(rec) = record.as_deref() {
                // Done, or failed before anything was written: no record.
                if out.is_ok() || !moves::interrupted(moves_dir, rec) {
                    moves::remove(moves_dir, rec);
                }
            }
        }
        let failed = match &out {
            Ok(o) => !o.success && !cmd.writes && !cmd.optional,
            Err(_) => !cmd.optional,
        };
        if failed && is_gone(&id) {
            return Err(Halt::Gone(id));
        }
        match out {
            Ok(out) if !out.success && !cmd.writes && !cmd.optional => {
                // A read-only check before (or after) a change
                // found problems: stop here.
                return Err(Halt::Tool(ToolError::Failed {
                    command: cmd.display(),
                    output: out.text(),
                }));
            }
            Ok(out) => {
                // Windows: a removable volume needed a temporary drive
                // letter after all (test-removable.ps1 fails on this).
                for line in out.stderr.lines().filter(|l| l.contains(LETTER_FALLBACK)) {
                    crate::log::note(line);
                    let message = line
                        .split_once(": ")
                        .map_or(line, |(_, rest)| rest)
                        .to_string();
                    emit(Event::Note { message });
                }
                if let Some(change) = cmd.change_with_output(&out.stdout) {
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
                // Windows: the volume could not be locked; Windows does
                // not say which app holds it.
                if cmd.program == Program::WinStorage && matches!(e, ToolError::Busy { .. }) {
                    let at = cmd.args.get(2).and_then(|s| s.parse::<u64>().ok());
                    items.extend(
                        disk.partitions
                            .iter()
                            .filter(|p| at.map_or(p.mount_point.is_some(), |o| p.offset == Some(o)))
                            .map(|p| InUse {
                                partition: p.id.clone(),
                                name: p.display_name.clone(),
                                apps: vec![],
                            }),
                    );
                }
                if items.is_empty() {
                    #[cfg(target_os = "macos")]
                    let dissenter = fusabit_platform::macos::in_use::parse_dissenter(&text);
                    #[cfg(not(target_os = "macos"))]
                    let dissenter: Option<String> = {
                        let _ = &text;
                        None
                    };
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
                    return Err(Halt::Tool(e));
                }
                let message = format!(
                    "{}. This step stopped before writing anything. Quit the app or close those files, then try again.",
                    in_use_text(&items)
                );
                emit(Event::InUse { items });
                return Err(Halt::Tool(ToolError::Refused(message)));
            }
            Err(e) => return Err(Halt::Tool(e)),
        }
    }
    Ok(())
}

/// `id` is in the scan `inv`.
fn is_listed(inv: &Inventory, id: &str) -> bool {
    inv.disks.iter().any(|d| d.id == id)
}

/// The device node is gone right now (no waiting).
fn is_gone_now(disk: &str) -> bool {
    !node_exists(disk)
}

/// The whole disk's device is there (`/dev/diskN`; Windows:
/// `\\.\PhysicalDriveN`, opened with no access rights: nothing is read).
fn node_exists(disk: &str) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        disk.starts_with("PhysicalDrive")
            && std::fs::OpenOptions::new()
                .access_mode(0)
                .share_mode(3)
                .open(format!(r"\\.\{disk}"))
                .is_ok()
    }
    #[cfg(not(windows))]
    {
        Path::new(&format!("/dev/{disk}")).exists()
    }
}

/// Finishes the move `rec` describes on `disk_id` (validated: the disk
/// matches the record and may be changed). One step, reported like an
/// Apply of one operation.
pub fn resume(
    rec: &MoveRecord,
    disk_id: &str,
    policy: Policy,
    first: Inventory,
    scan: Scan,
    moves_dir: &Path,
    emit: &mut dyn FnMut(Event),
) {
    emit(Event::Started { steps: 1 });
    emit(Event::Step {
        step: 0,
        state: StepState::Running,
    });
    let allowed: BTreeSet<String> = [disk_id.to_string()].into();
    let mut holds: Vec<(String, Box<dyn Hold>)> = Vec::new();
    match hold(disk_id) {
        Ok(h) => holds.push((disk_id.to_string(), h)),
        Err(e) => eprintln!("fusabit-helper: can't hold {disk_id} unmounted: {e}"),
    }
    let known = all_starts(&first, &allowed);
    let pins = pin(&first, &allowed);
    let result = (|| -> Result<(), Halt> {
        let disk = find(&first, disk_id, &pins).map_err(|e| Halt::Tool(ToolError::Refused(e)))?;
        let cmds = commands::resume_move(
            &disk,
            &ops::current_layout(&disk),
            rec.from,
            rec.to,
            rec.len,
            rec.size,
            rec.fs_kind(),
        )
        .map_err(|e| Halt::Tool(ToolError::Refused(e)))?;
        let mut copy = rec.clone();
        run_commands(
            0,
            cmds,
            disk,
            policy,
            scan,
            &holds,
            moves_dir,
            Some(&mut copy),
            &pins,
            emit,
        )?;
        confirm_moved(disk_id, rec, scan)
    })();
    let (completed, error) = match result {
        Ok(()) => {
            emit(Event::Step {
                step: 0,
                state: StepState::Done,
            });
            (1, None)
        }
        Err(Halt::Tool(e)) => {
            emit(Event::Step {
                step: 0,
                state: StepState::Failed,
            });
            (0, Some(e.to_string()))
        }
        Err(Halt::Unexpected(why)) => {
            emit(Event::Step {
                step: 0,
                state: StepState::Failed,
            });
            (
                0,
                Some(format!(
                    "The move did not give the planned result: {why}. Check the disk before you go on."
                )),
            )
        }
        Err(Halt::Gone(d)) => {
            emit(Event::Step {
                step: 0,
                state: StepState::Failed,
            });
            let resumable = moves::interrupted(moves_dir, rec);
            emit(Event::Disconnected {
                step: 0,
                disk: d.clone(),
                resumable,
            });
            (0, Some(disconnected_text(&d, resumable)))
        }
    };
    let failed_at = error.as_ref().map(|_| (disk_id.to_string(), rec.from));
    // Windows: drive letters back, at the new start once moved.
    let moves = if error.is_none() {
        vec![(disk_id.to_string(), rec.from, rec.to)]
    } else {
        Vec::new()
    };
    for (disk, h) in &holds {
        let plan = restore_plan(disk, &h.saved(), &moves, &[], failed_at.as_ref());
        for message in h.restore(&plan) {
            emit(Event::Note { message });
        }
    }
    drop(holds);
    remount(
        &allowed,
        policy,
        scan,
        None,
        &[],
        &known,
        &[],
        failed_at.as_ref(),
        &pins,
        emit,
    );
    send_details(&allowed, scan, emit);
    emit(Event::Finished {
        completed,
        error,
        needs_admin: false,
    });
}

/// Mounts again what was mounted before the run, and new partitions, but
/// not the partition of a failed step (its file system may be half
/// changed; it is left for the user to check).
#[allow(clippy::too_many_arguments)]
fn remount(
    allowed: &BTreeSet<String>,
    policy: Policy,
    scan: Scan,
    last: Option<Inventory>,
    was_mounted: &[(String, u64)],
    known: &[(String, u64)],
    fresh: &[(String, u64)],
    failed_at: Option<&(String, u64)>,
    pins: &Pins,
    emit: &mut dyn FnMut(Event),
) {
    // Windows: the guard gave the drive letters back before this.
    if cfg!(windows) {
        return;
    }
    // The scan that verified the last step, when the run ended with it.
    let Some(inv) = last.or_else(|| scan(Detail::Layout).ok()) else {
        return;
    };
    for d in inv.disks.iter().filter(|d| allowed.contains(&d.id)) {
        let Ok(disk) = find(&inv, &d.id, pins) else {
            continue;
        };
        for p in &disk.partitions {
            let Some(o) = p.offset else { continue };
            // macOS can't mount ext2/3/4; asking only takes time.
            if p.mount_point.is_some()
                || matches!(
                    p.fs,
                    FsKind::Apfs | FsKind::Unallocated | FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4
                )
            {
                continue;
            }
            // A partition made in this run counts as new even where one
            // started before (within a MiB): an EFI System partition at
            // 20 KB, deleted, and a new one at 1 MiB.
            let wanted = near(was_mounted, &d.id, o)
                || fresh.iter().any(|(fd, fo)| fd == &d.id && *fo == o)
                || !near(known, &d.id, o);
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
            let t = std::time::Instant::now();
            let mounted = diskio::run(&cmd, &disk, policy);
            crate::log::time(&format!("command: {}", cmd.display()), t);
            if let Err(e) = mounted {
                eprintln!("fusabit-helper: could not mount {} again: {e}", p.id);
            }
        }
    }
}

/// Partition starts the step previewed in `p` creates or formats.
fn made_by(p: &ops::DiskPreview) -> Vec<u64> {
    p.regions
        .iter()
        .filter(|r| match &r.content {
            RegionContent::New { .. } => true,
            RegionContent::Existing { partition } => {
                p.formats.iter().any(|f| &f.partition == partition)
            }
            RegionContent::Free => false,
        })
        .map(|r| r.offset)
        .collect()
}

/// The file system really on partition `p` of `d`, read from its first
/// bytes (read-only, through `disk-io`): `None` when it can't be read.
fn real_fs(d: &Disk, p: &Partition) -> Option<Option<FsKind>> {
    // Windows too: while the guard holds a volume dismounted, Windows
    // lists no file system for it (a resumed move was reported as holding
    // "no NTFS file system" though it did).
    fusabit_disk_io::raw::read_partition_start(d, &p.id)
        .ok()
        .map(|start| probe::detect_fs(&start))
}

/// After a step's commands: the disk must be what the step's preview
/// shows (`verify::verify_step`). macOS may list a changed table a moment
/// late, so a mismatch is looked at again for up to about 10 seconds.
fn confirm(expected: &ops::DiskPreview, before: &Disk, scan: Scan) -> Result<Inventory, Halt> {
    let mut why = String::new();
    for attempt in 0..20 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let inv = match scan(Detail::Layout) {
            Ok(inv) => inv,
            Err(e) => {
                why = e;
                continue;
            }
        };
        let Some(after) = inv.disks.iter().find(|d| d.id == before.id) else {
            if is_gone(&before.id) {
                return Err(Halt::Gone(before.id.clone()));
            }
            why = format!("{} is not listed", before.id);
            continue;
        };
        match verify::verify_step(expected, before, after, &|p| real_fs(after, p)) {
            Ok(()) => return Ok(inv),
            Err(e) => why = e,
        }
    }
    Err(Halt::Unexpected(why))
}

/// After a resumed move: the partition is at its new start with its size
/// and still holds its file system.
fn confirm_moved(disk_id: &str, rec: &MoveRecord, scan: Scan) -> Result<(), Halt> {
    let mut why = String::new();
    for attempt in 0..20 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let Ok(inv) = scan(Detail::Layout) else {
            continue;
        };
        let Some(d) = inv.disks.iter().find(|d| d.id == disk_id) else {
            continue;
        };
        let Some(p) = d.partitions.iter().find(|p| p.offset == Some(rec.to)) else {
            why = format!("there is no partition at {}", format_bytes(rec.to));
            continue;
        };
        if p.size.abs_diff(rec.size) >= MIB {
            why = format!(
                "the partition at {} has {} instead of {}",
                format_bytes(rec.to),
                format_bytes(p.size),
                format_bytes(rec.size)
            );
            continue;
        }
        let want = rec.fs_kind();
        match real_fs(d, p) {
            Some(Some(k)) if k == want => return Ok(()),
            None if p.fs == want => return Ok(()),
            Some(Some(k)) => {
                why = format!(
                    "the partition holds {} instead of {}",
                    k.label(),
                    want.label()
                )
            }
            _ => why = format!("the partition holds no {} file system", want.label()),
        }
    }
    Err(Halt::Unexpected(why))
}

/// What the run leaves on each disk it changed, read here (as root on a
/// physical disk): the app puts it into its own scans, which can't read
/// physical disks, so it never shows "Unknown" for a file system macOS
/// can't name (ext4) or has not looked at again.
fn send_details(allowed: &BTreeSet<String>, scan: Scan, emit: &mut dyn FnMut(Event)) {
    let Ok(inv) = scan(Detail::Full) else { return };
    for d in inv.disks.iter().filter(|d| allowed.contains(&d.id)) {
        let empty_mbr = d.scheme == fusabit_core::PartitionScheme::Mbr && d.partitions.is_empty();
        emit(Event::Details {
            partitions: crate::inspect::details(d),
            disk: Some(d.id.clone()),
            empty_mbr,
        });
    }
}

/// The disk from a scan, with protection assessed again here, and only if
/// it is still the disk the run was checked against (`pins`).
fn find(inv: &Inventory, id: &str, pins: &Pins) -> Result<Disk, String> {
    let mut d = inv
        .disks
        .iter()
        .find(|d| d.id == id)
        .cloned()
        .ok_or_else(|| format!("{id} is no longer connected"))?;
    if pins.get(id).is_some_and(|p| *p != Identity::of(&d)) {
        return Err(format!(
            "{id} is no longer the disk this was checked against (it was disconnected and another disk now has its name). Nothing more was written to it"
        ));
    }
    d.protection = assess(&d);
    if d.protection.is_protected {
        return Err(format!("{id} is a protected disk"));
    }
    Ok(d)
}

/// Rescans until the partition starting at `offset` (within 1 MiB) is
/// listed on `disk`, for up to about 10 seconds.
fn wait_for_partition(
    scan: Scan,
    disk: &str,
    offset: u64,
    len: Option<u64>,
    pins: &Pins,
) -> Result<(Disk, String), String> {
    for attempt in 0..20 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let inv = scan(Detail::Layout)?;
        let Ok(d) = find(&inv, disk, pins) else {
            continue;
        };
        let found = d
            .partitions
            .iter()
            .find(|p| match len {
                // Exactly there, with exactly this size.
                Some(l) => p.offset == Some(offset) && p.size == l,
                None => p.offset.is_some_and(|o| o >= offset && o - offset < MIB),
            })
            .map(|p| p.id.clone());
        if let Some(id) = found {
            return Ok((d, id));
        }
    }
    Err(format!(
        "The system did not list the partition on {disk} at byte {offset}. Rescan to see the disk as it is."
    ))
}

/// Scans `disk` again until no partition overlaps `range` (up to 10 s).
fn wait_for_free(scan: Scan, disk: &str, range: (u64, u64), pins: &Pins) -> Result<Disk, String> {
    let (s, e) = range;
    for attempt in 0..20 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let inv = scan(Detail::Layout)?;
        let Ok(d) = find(&inv, disk, pins) else {
            continue;
        };
        if !d
            .partitions
            .iter()
            .any(|p| p.offset.is_some_and(|o| s < o + p.size && o < e))
        {
            return Ok(d);
        }
    }
    Err(format!(
        "The system still lists a partition on {disk} at byte {s}. Rescan to see the disk as it is."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusabit_core::{Location, PartitionScheme, Protection};

    fn disk(id: &str, media: &str) -> Disk {
        Disk {
            id: id.into(),
            device_node: format!("/dev/{id}"),
            size: 16_000_000_000,
            media_name: Some(media.into()),
            scheme: PartitionScheme::Gpt,
            bus: Some("USB".into()),
            location: Location::External,
            is_virtual: false,
            image_path: None,
            removable: true,
            ejectable: true,
            block_size: Some(512),
            partitions: vec![],
            protection: Protection::default(),
            table_locked: None,
        }
    }

    fn win_cmd(args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::WinStorage,
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: None,
            disk: "PhysicalDrive4".into(),
            writes: args[0] != "scan",
            optional: false,
            ok_exit: &[0],
        }
    }

    fn win_disk(parts: &[(u64, u64)]) -> Disk {
        let mut d = disk("PhysicalDrive4", "Virtual Disk");
        d.device_node = r"\\.\PhysicalDrive4".into();
        d.partitions = parts
            .iter()
            .enumerate()
            .map(|(i, &(o, size))| Partition {
                id: format!("Harddisk4Partition{}", i + 1),
                offset: Some(o),
                size,
                type_name: None,
                filesystem: None,
                fs: FsKind::Ntfs,
                display_name: String::new(),
                volume_name: None,
                mount_point: None,
                free_space: None,
                fs_block_size: None,
                apfs_container: None,
                resize_limits: None,
                details_need_admin: false,
                has_files: None,
                locked: None,
            })
            .collect();
        d
    }

    /// Cause of "not a change this disk allows: windows-storage format …"
    /// right after `add` in the same step (and of a scan at the new start
    /// after a move): such a command is checked on a fresh scan.
    #[test]
    fn a_command_on_a_partition_the_step_just_made_waits_for_a_fresh_scan() {
        let d = win_disk(&[(MIB, 300 * MIB)]);
        let at = 1300 * MIB;
        let fmt = win_cmd(&["format", "4", &at.to_string(), "FAT", "NEW", "6"]);
        assert_eq!(needs_rescan(&fmt, &d), Some((at, None)));
        let scan_new = win_cmd(&["scan", "4", &at.to_string()]);
        assert_eq!(needs_rescan(&scan_new, &d), Some((at, None)));
        // Listed already, or naming no partition: no extra scan.
        let known = win_cmd(&["label", "4", &MIB.to_string(), "X"]);
        assert_eq!(needs_rescan(&known, &d), None);
        assert_eq!(needs_rescan(&win_cmd(&["release", "4", "all"]), &d), None);
    }

    /// An ext grow edits the entry, then runs e2fsck and resize2fs on the
    /// new range: they wait for a scan that lists the new size.
    #[test]
    fn a_bundled_tool_after_a_resize_waits_for_the_new_size() {
        let d = win_disk(&[(MIB, 300 * MIB)]);
        let tool = |len: u64| ToolCommand {
            program: Program::Bundled(commands::FsTool::E2fsck),
            ..win_cmd(&["-f", "-y", &commands::windows::device_arg("4", MIB, len)])
        };
        assert_eq!(needs_rescan(&tool(300 * MIB), &d), None);
        assert_eq!(
            needs_rescan(&tool(500 * MIB), &d),
            Some((MIB, Some(500 * MIB)))
        );
    }

    fn table_cmd(disk: &str, args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::PartitionTable,
            disk: disk.into(),
            ..win_cmd(args)
        }
    }

    /// Format as HFS+ deletes the entry and adds it again in one step:
    /// the `add` (our table writer's, on GPT and MBR) is checked on a scan
    /// that lists the space free.
    #[test]
    fn an_add_where_the_step_just_deleted_waits_for_the_space_to_be_free() {
        let d = win_disk(&[(MIB, 300 * MIB), (400 * MIB, 100 * MIB)]);
        let add = |scheme: &str, start: u64, len: u64| {
            table_cmd(
                "PhysicalDrive4",
                &[
                    "add",
                    "PhysicalDrive4",
                    scheme,
                    &start.to_string(),
                    &len.to_string(),
                    "hfsplus",
                    "x",
                ],
            )
        };
        for scheme in ["GPT", "MBR"] {
            assert_eq!(
                needs_free(&add(scheme, MIB, 300 * MIB), &d),
                Some((MIB, 301 * MIB))
            );
            // Overlapping only the end of a listed partition counts too.
            assert_eq!(
                needs_free(&add(scheme, 450 * MIB, MIB), &d),
                Some((450 * MIB, 451 * MIB))
            );
            // Free space already: no extra scan.
            assert_eq!(needs_free(&add(scheme, 301 * MIB, 99 * MIB), &d), None);
        }
        assert_eq!(
            needs_free(&win_cmd(&["delete", "4", &MIB.to_string()]), &d),
            None
        );
    }

    /// The target of the next step is the partition at its start with the
    /// size the verified layout gives it.
    #[test]
    fn the_verified_layout_gives_the_size_a_target_must_have() {
        let preview = ops::DiskPreview {
            disk: "PhysicalDrive4".into(),
            scheme: ops::SimScheme::Gpt,
            new_table: None,
            regions: vec![
                ops::Region {
                    offset: MIB,
                    size: 500 * MIB,
                    content: ops::RegionContent::Existing {
                        partition: "Harddisk4Partition2".into(),
                    },
                },
                ops::Region {
                    offset: 501 * MIB,
                    size: 100 * MIB,
                    content: ops::RegionContent::Free,
                },
            ],
            deleted: vec![],
            repairs: vec![],
            formats: vec![],
            renames: vec![],
            resized: vec![],
            resize: vec![],
            new_partition_blocked: None,
            offsets_known: true,
        };
        assert_eq!(planned_size(Some(&preview), MIB), Some(500 * MIB));
        assert_eq!(planned_size(Some(&preview), 501 * MIB), None, "free space");
        assert_eq!(planned_size(None, MIB), None, "nothing verified yet");
    }

    /// Windows: letters back where they were (moves followed), a new
    /// letter for partitions the run made, nothing for a failed step's.
    #[test]
    fn drive_letters_are_restored_by_start_after_the_run() {
        let saved = vec![
            (MIB, vec![r"E:\".to_string()]),
            (400 * MIB, vec![r"F:\".into()]),
        ];
        let moves = vec![("PhysicalDrive4".to_string(), MIB, 200 * MIB)];
        let fresh = vec![
            ("PhysicalDrive4".to_string(), 400 * MIB),
            ("PhysicalDrive4".to_string(), 900 * MIB),
            ("PhysicalDrive9".to_string(), 5 * MIB),
        ];
        let plan = restore_plan("PhysicalDrive4", &saved, &moves, &fresh, None);
        assert_eq!(
            plan,
            vec![
                (200 * MIB, Some(vec![r"E:\".to_string()])),
                (400 * MIB, Some(vec![r"F:\".to_string()])),
                (900 * MIB, None),
            ]
        );
        let failed = ("PhysicalDrive4".to_string(), 900 * MIB);
        let plan = restore_plan("PhysicalDrive4", &saved, &moves, &fresh, Some(&failed));
        assert!(!plan.iter().any(|(at, _)| *at == 900 * MIB));
    }

    /// Cause of "can't hold PhysicalDrive4 unmounted: not supported": the
    /// Windows guard exists; it refuses anything but a PhysicalDrive before
    /// changing anything.
    #[cfg(windows)]
    #[test]
    fn windows_holds_only_physical_drives() {
        let err = hold("disk4").err().unwrap();
        assert!(err.contains("not a Windows disk"), "{err}");
    }

    /// A disk unplugged during Apply and another one plugged in gets the
    /// same name; the rest of the queue must not run on it.
    #[test]
    fn a_disk_that_took_the_name_of_the_checked_one_is_refused() {
        let first = Inventory {
            disks: vec![disk("disk4", "SanDisk Ultra")],
            unattached_containers: vec![],
            details_pending: false,
        };
        let pins = pin(&first, &["disk4".to_string()].into());
        find(&first, "disk4", &pins).unwrap();
        let other = Inventory {
            disks: vec![disk("disk4", "Kingston DataTraveler")],
            unattached_containers: vec![],
            details_pending: false,
        };
        assert!(find(&other, "disk4", &pins)
            .unwrap_err()
            .contains("no longer the disk"));
        let mut bigger = disk("disk4", "SanDisk Ultra");
        bigger.size *= 2;
        let bigger = Inventory {
            disks: vec![bigger],
            unattached_containers: vec![],
            details_pending: false,
        };
        assert!(find(&bigger, "disk4", &pins).is_err());
        // A disk not pinned (not part of the run) is not judged here.
        find(&other, "disk4", &Pins::new()).unwrap();
    }
}
