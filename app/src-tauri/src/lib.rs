//! Tauri shell for Fusabit Disks.
//!
//! The UI can only call the commands registered here, and it never builds
//! raw commands (see ARCHITECTURE.md): it sends operations,
//! `core` plans and validates them, and `disk-io` runs the resulting
//! commands. Changes run only from `apply_operations`, which the UI calls
//! after the user pressed Apply and confirmed, and only in the separate
//! `fusabit-helper` program (see `helper_client.rs`); the app itself never
//! writes to a disk.

#[cfg(target_os = "macos")]
mod authorize;
mod helper_client;
mod menu;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use fusabit_core::check;
use fusabit_core::ops::{self, Operation, Plan, Policy};
use fusabit_core::Inventory;
use fusabit_disk_io::tool as diskio;
use fusabit_helper::protocol::{
    Event, PartitionDetails, Request, StepState, Task, PROTOCOL_VERSION,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

/// The last full scan, used to plan the queue the UI shows.
#[derive(Default)]
struct AppState {
    inventory: Mutex<Option<Inventory>>,
}

static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// With FUSABIT_TIMING set, prints how long after launch something happened.
fn timing(what: &str) {
    if std::env::var_os("FUSABIT_TIMING").is_some() {
        let since = STARTED.get_or_init(std::time::Instant::now).elapsed();
        eprintln!("fusabit: {what} at {since:?} after launch");
    }
}

/// With FUSABIT_DRY_RUN set, Apply prints the exact commands instead of
/// running them.
fn dry_run() -> bool {
    std::env::var_os("FUSABIT_DRY_RUN").is_some()
}

/// FUSABIT_IMAGES_ONLY=1: hidden safety mode for automated testing; only
/// disk images can be changed. No badge or other sign in the UI.
fn policy() -> Policy {
    Policy::from_images_only(std::env::var("FUSABIT_IMAGES_ONLY").ok().as_deref())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("background task failed: {e}"))?
}

#[cfg(target_os = "macos")]
fn discover() -> Result<Inventory, String> {
    let mut inv = fusabit_platform::discover().map_err(|e| e.to_string())?;
    // ext and NTFS: names, space in use and resize limits (read-only).
    fusabit_disk_io::probe::enrich(&mut inv);
    add_known_details(&mut inv);
    Ok(inv)
}

#[cfg(not(target_os = "macos"))]
fn discover() -> Result<Inventory, String> {
    Err("Disk listing is only implemented for macOS so far.".into())
}

#[cfg(target_os = "macos")]
fn discover_quick() -> Result<Inventory, String> {
    fusabit_platform::discover_quick().map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
fn discover_quick() -> Result<Inventory, String> {
    discover()
}

/// Fast first look (layout only, every disk locked). Read-only.
#[tauri::command]
async fn list_disks_quick() -> Result<Inventory, String> {
    blocking(discover_quick).await
}

/// Full scan. Read-only.
#[tauri::command]
async fn list_disks(state: State<'_, AppState>) -> Result<Inventory, String> {
    timing("list_disks called");
    let inv = blocking(discover).await?;
    *state.inventory.lock().unwrap() = Some(inv.clone());
    timing("list_disks done");
    Ok(inv)
}

/// Simulate and validate a queue against the last scan. Pure; changes
/// nothing.
#[tauri::command]
fn plan_operations(state: State<'_, AppState>, ops: Vec<Operation>) -> Result<Plan, String> {
    let guard = state.inventory.lock().unwrap();
    let inv = guard
        .as_ref()
        .ok_or("The disks have not been scanned yet.")?;
    Ok(ops::plan(inv, &ops, policy()))
}

/// Add `op` to the queue and drop earlier changes it makes pointless
/// (`core::queue::add`). Pure; changes nothing on any disk.
#[tauri::command]
fn queue_add(
    state: State<'_, AppState>,
    ops: Vec<Operation>,
    op: Operation,
) -> Result<fusabit_core::queue::Simplified, String> {
    let guard = state.inventory.lock().unwrap();
    let inv = guard
        .as_ref()
        .ok_or("The disks have not been scanned yet.")?;
    Ok(fusabit_core::queue::add(inv, &ops, op, policy()))
}

/// Remove a queued new partition (step `step`): deleting it before Apply.
/// Pure.
#[tauri::command]
fn queue_remove_created(
    state: State<'_, AppState>,
    ops: Vec<Operation>,
    step: usize,
) -> Result<fusabit_core::queue::Simplified, String> {
    let guard = state.inventory.lock().unwrap();
    let inv = guard
        .as_ref()
        .ok_or("The disks have not been scanned yet.")?;
    fusabit_core::queue::remove_created(inv, &ops, step, policy())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NameCheck {
    /// Why diskutil (or the bundled tool) would refuse the name.
    error: Option<String>,
    /// The name as it will be written: the default for an empty name, FAT32
    /// in upper case. Empty when the file system gets no label.
    effective: String,
}

/// Checks a volume name for a file system with core's rules. Pure.
#[tauri::command]
fn check_name(fs: ops::NewFs, name: String) -> NameCheck {
    match fs.normalise_name(&name) {
        Ok(effective) => NameCheck {
            error: None,
            effective,
        },
        Err(e) => NameCheck {
            error: Some(e),
            effective: String::new(),
        },
    }
}

/// Checks a new name for an existing partition whose file system has the
/// key `fs` (`FsKind::key`) with core's rename rules. Pure.
#[tauri::command]
fn check_rename(fs: String, name: String) -> NameCheck {
    let kind = fusabit_core::FsKind::from_key(&fs).unwrap_or(fusabit_core::FsKind::Unknown);
    match ops::rename_check(kind, &name) {
        Ok(effective) => NameCheck {
            error: None,
            effective,
        },
        Err(e) => NameCheck {
            error: Some(e),
            effective: String::new(),
        },
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FsLimits {
    fs: ops::NewFs,
    min: u64,
    /// `None`: no limit of its own.
    max: Option<u64>,
}

/// Every file system New Partition and Format offer, in order, with the
/// partition sizes it takes (core's limits). Pure.
#[tauri::command]
fn new_fs_limits() -> Vec<FsLimits> {
    ops::NewFs::ALL
        .iter()
        .map(|&fs| FsLimits {
            fs,
            min: fs.min_size(),
            max: (fs.max_size() != u64::MAX).then_some(fs.max_size()),
        })
        .collect()
}

/// Where a new partition can go in the free region at `offset` with
/// `size` bytes (core's `new_placement`): New Partition's bar and fields
/// use only this. Pure.
#[tauri::command]
fn new_placement(offset: u64, size: u64) -> Option<ops::NewPlacement> {
    ops::new_placement(offset, size)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckResult {
    /// One line per thing checked: the partition table, then each
    /// partition when the disk could not be verified as a whole.
    items: Vec<check::CheckItem>,
    /// Whether a repair of the whole disk's partition map can be queued
    /// (only where `diskutil verifyDisk` itself ran and found problems).
    disk_repairable: bool,
}

/// How the helper is started for `d`: as the user for disk images and
/// protected disks (read-only checks of those run as before, with what
/// macOS lets the user read), as root through the authorization prompt for
/// other physical disks, which only root can read.
fn read_launch(d: &fusabit_core::Disk) -> helper_client::Launch {
    if fusabit_helper::is_disk_image(d) || fusabit_core::assess(d).is_protected {
        helper_client::Launch::Direct
    } else {
        helper_client::Launch::Authorized
    }
}

/// Runs a read-only task in the helper and returns its events (after the
/// helper said it finished without an error).
/// "Stop after this step" (Apply) and Stop (Check for errors), pressed in
/// the UI while the helper runs.
static STOP_APPLY: AtomicBool = AtomicBool::new(false);
static STOP_CHECK: AtomicBool = AtomicBool::new(false);

/// A check the user stopped.
const STOPPED_CHECK: &str = "Stopped. The check only reads the disk; nothing was changed.";

fn run_read_task(d: &fusabit_core::Disk, task: Task, prompt: &str) -> Result<Vec<Event>, String> {
    let request = Request {
        version: PROTOCOL_VERSION,
        task,
        disks: vec![d.id.clone()],
        operations: vec![],
        images_only: !policy().allow_physical_writes,
    };
    let mut events = Vec::new();
    let stop = matches!(request.task, Task::Check { .. }).then(|| {
        STOP_CHECK.store(false, Ordering::SeqCst);
        &STOP_CHECK
    });
    let outcome = helper_client::run(&request, read_launch(d), prompt, stop, &mut |ev| {
        events.push(ev.clone())
    });
    match outcome {
        helper_client::Outcome::Finished { error: None, .. } => Ok(events),
        helper_client::Outcome::Finished { error: Some(e), .. } => Err(e),
        helper_client::Outcome::Cancelled => Err(CANCELLED.into()),
        helper_client::Outcome::Stopped => Err(STOPPED_CHECK.into()),
        helper_client::Outcome::Refused(m) | helper_client::Outcome::Failed(m) => Err(m),
    }
}

/// The administrator prompt was cancelled for a read-only task.
const CANCELLED: &str = "Cancelled. Nothing was read.";

fn find_disk(inv: &Inventory, disk: &str) -> Result<fusabit_core::Disk, String> {
    inv.disks
        .iter()
        .find(|d| d.id == disk)
        .cloned()
        .ok_or_else(|| format!("{disk} is no longer connected."))
}

/// Check a disk or partition for errors. Read-only, so it runs at once,
/// in the helper: on a physical disk with administrator rights (asked for
/// like for Apply), since macOS lets only root read it.
#[tauri::command]
async fn check_for_errors(disk: String, partition: Option<String>) -> Result<CheckResult, String> {
    blocking(move || {
        let d = find_disk(&discover()?, &disk)?;
        let prompt = format!("Fusabit Disks wants to check {disk} for errors (read-only).");
        let events = run_read_task(&d, Task::Check { partition }, &prompt)?;
        events
            .into_iter()
            .find_map(|ev| match ev {
                Event::Checked {
                    items,
                    disk_repairable,
                } => Some(CheckResult {
                    items,
                    disk_repairable,
                }),
                _ => None,
            })
            .ok_or_else(|| "The helper did not report the check.".into())
    })
    .await
}

/// Partition details the helper read as root, per disk, put into every
/// later scan while the partitions are unchanged (`inspect::apply_details`).
static DETAILS: Mutex<Option<HashMap<String, Vec<PartitionDetails>>>> = Mutex::new(None);

/// Disks (id, size) the helper last found with an MBR without partitions:
/// macOS lists them with no partition table, and only root can read
/// sector 0 of a physical disk.
static EMPTY_MBR: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

/// Keeps what an Apply's helper read about `disk` (`Event::Details`).
fn remember_details(disk: &str, partitions: Vec<PartitionDetails>, empty_mbr: bool) {
    DETAILS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(disk.to_string(), partitions);
    let mut empty = EMPTY_MBR.lock().unwrap_or_else(|e| e.into_inner());
    empty.retain(|(d, _)| d != disk);
    if empty_mbr {
        if let Ok(inv) = fusabit_platform::discover_quick() {
            if let Some(d) = inv.disks.iter().find(|d| d.id == disk) {
                empty.push((disk.to_string(), d.size));
            }
        }
    }
}

fn add_known_details(inv: &mut Inventory) {
    {
        let empty = EMPTY_MBR.lock().unwrap_or_else(|e| e.into_inner());
        for d in &mut inv.disks {
            if d.scheme == fusabit_core::PartitionScheme::None
                && d.partitions.is_empty()
                && empty
                    .iter()
                    .any(|(id, size)| *id == d.id && *size == d.size)
            {
                d.scheme = fusabit_core::PartitionScheme::Mbr;
            }
        }
    }
    let known = DETAILS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(known) = known.as_ref() else { return };
    for d in &mut inv.disks {
        if let Some(details) = known.get(&d.id) {
            fusabit_helper::inspect::apply_details(d, details);
        }
    }
}

/// Reads the partition details of a physical disk that only root can read
/// (file system, space in use, resize limits), through the helper with
/// administrator rights, and returns the scan with them. Read-only.
#[tauri::command]
async fn inspect_disk(state: State<'_, AppState>, disk: String) -> Result<Inventory, String> {
    let inv = blocking(move || {
        let d = find_disk(&discover()?, &disk)?;
        let prompt = format!(
            "Fusabit Disks wants to read how much of each partition on {disk} is in use (read-only)."
        );
        let events = run_read_task(&d, Task::Inspect, &prompt)?;
        let details = events
            .into_iter()
            .find_map(|ev| match ev {
                Event::Details { partitions, .. } => Some(partitions),
                _ => None,
            })
            .ok_or("The helper did not report the details.")?;
        DETAILS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(disk, details);
        discover()
    })
    .await?;
    *state.inventory.lock().unwrap() = Some(inv.clone());
    Ok(inv)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    step: usize,
    total: usize,
    summary: String,
    /// "running", "done" or "failed"
    state: &'static str,
    /// Bytes copied and verified so far while a partition is moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
}

/// One change the helper made, with the step it belongs to.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Change {
    step: usize,
    summary: String,
    change: String,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct ApplyReport {
    dry_run: bool,
    /// Steps that finished.
    completed: usize,
    /// Commands run (or, in a dry run, that would run), in order.
    commands: Vec<String>,
    /// Set when a step failed; later steps did not run.
    error: Option<String>,
    needs_admin: bool,
    /// The administrator prompt was cancelled; nothing ran.
    cancelled: bool,
    /// Every change made, in order: also those of a step that failed
    /// later. Empty means nothing on the disk was changed.
    changes: Vec<Change>,
    /// Things to know after the run (e.g. a partition left unmounted).
    notes: Vec<String>,
    /// Partitions apps are using: the run stopped before writing (the
    /// app offers Try again).
    in_use: Vec<fusabit_helper::protocol::InUse>,
    /// "Stop after this step": the run stopped after `completed` steps;
    /// the rest did not run and stays in the queue.
    stopped: bool,
    /// The disk disappeared during a step.
    disconnected: Option<Disconnected>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Disconnected {
    step: usize,
    disk: String,
    /// The step was a move whose progress is recorded: it can be resumed.
    resumable: bool,
}

/// "Stop after this step" while Apply runs.
#[tauri::command]
fn stop_after_step() {
    STOP_APPLY.store(true, Ordering::SeqCst);
}

/// Stop a running check for errors (read-only: at once).
#[tauri::command]
fn stop_check() {
    STOP_CHECK.store(true, Ordering::SeqCst);
}

/// Run the queue, in order, after the user confirmed. Rescans before each
/// step and re-validates it against the disk as it is then.
#[tauri::command]
async fn apply_operations(app: AppHandle, ops: Vec<Operation>) -> Result<ApplyReport, String> {
    blocking(move || apply(&app, &ops)).await
}

fn apply(app: &AppHandle, ops: &[Operation]) -> Result<ApplyReport, String> {
    let policy = policy();
    let inv = discover()?;
    let plan = ops::plan(&inv, ops, policy);
    if let Some(e) = &plan.error {
        return Err(format!("Step {}: {}", e.step + 1, e.message));
    }

    let mut report = ApplyReport {
        dry_run: dry_run(),
        ..Default::default()
    };
    if report.dry_run {
        for (i, s) in plan.steps.iter().enumerate() {
            println!("# step {}: {}", i + 1, s.summary);
            for c in &s.commands {
                println!("{c}");
                report.commands.push(c.clone());
            }
        }
        return Ok(report);
    }

    // The helper does the work and checks everything again itself. It
    // needs administrator rights only for disks that are not disk images.
    let mut disks: Vec<String> = Vec::new();
    for op in ops {
        if !disks.iter().any(|d| d == op.disk()) {
            disks.push(op.disk().to_string());
        }
    }
    let physical: Vec<&str> = disks
        .iter()
        .filter(|id| {
            !inv.disks
                .iter()
                .any(|d| d.id == **id && fusabit_helper::is_disk_image(d))
        })
        .map(String::as_str)
        .collect();
    let launch = if physical.is_empty() {
        helper_client::Launch::Direct
    } else {
        helper_client::Launch::Authorized
    };
    let prompt = format!(
        "Fusabit Disks wants to apply the changes you confirmed to {}.",
        physical.join(", ")
    );
    let request = Request {
        version: PROTOCOL_VERSION,
        task: Task::Apply,
        disks,
        operations: ops.to_vec(),
        images_only: !policy.allow_physical_writes,
    };

    let summaries: Vec<String> = plan.steps.iter().map(|s| s.summary.clone()).collect();
    STOP_APPLY.store(false, Ordering::SeqCst);
    run_change(app, &request, launch, &prompt, &summaries, report)
}

/// Runs a change request (Apply, Resume interrupted move) through the
/// helper and collects what it reports; progress goes to the UI as
/// `apply-progress` events.
fn run_change(
    app: &AppHandle,
    request: &Request,
    launch: helper_client::Launch,
    prompt: &str,
    summaries: &[String],
    mut report: ApplyReport,
) -> Result<ApplyReport, String> {
    let total = summaries.len();
    let summary_of = |step: usize| summaries.get(step).cloned().unwrap_or_default();
    let mut on_event = |ev: &Event| match ev {
        Event::Step { step, state } => {
            let _ = app.emit(
                "apply-progress",
                Progress {
                    step: *step,
                    total,
                    summary: summary_of(*step),
                    state: match state {
                        StepState::Running => "running",
                        StepState::Done => "done",
                        StepState::Failed => "failed",
                    },
                    done: None,
                    bytes: None,
                },
            );
        }
        Event::Progress {
            step,
            done,
            total: bytes,
        } => {
            let _ = app.emit(
                "apply-progress",
                Progress {
                    step: *step,
                    total,
                    summary: summary_of(*step),
                    state: "running",
                    done: Some(*done),
                    bytes: Some(*bytes),
                },
            );
        }
        Event::Command { command } => report.commands.push(command.clone()),
        Event::Changed { step, change } => report.changes.push(Change {
            step: *step,
            summary: summary_of(*step),
            change: change.clone(),
        }),
        Event::Note { message } => report.notes.push(message.clone()),
        Event::InUse { items } => report.in_use.extend(items.iter().cloned()),
        Event::Stopped { .. } => report.stopped = true,
        Event::Details {
            partitions,
            disk: Some(disk),
            empty_mbr,
        } => remember_details(disk, partitions.clone(), *empty_mbr),
        Event::Disconnected {
            step,
            disk,
            resumable,
        } => {
            report.disconnected = Some(Disconnected {
                step: *step,
                disk: disk.clone(),
                resumable: *resumable,
            })
        }
        _ => {}
    };
    let outcome = helper_client::run(request, launch, prompt, Some(&STOP_APPLY), &mut on_event);
    match outcome {
        helper_client::Outcome::Finished {
            completed,
            error,
            needs_admin,
        } => {
            report.completed = completed;
            report.needs_admin = needs_admin;
            report.error = error.map(|e| {
                let summary = summaries.get(completed).map_or("", |s| s.as_str());
                format!("Step {} ({summary}): {e}", completed + 1)
            });
            Ok(report)
        }
        helper_client::Outcome::Cancelled => {
            report.cancelled = true;
            Ok(report)
        }
        helper_client::Outcome::Stopped => Ok(report),
        helper_client::Outcome::Refused(m) if report.changes.is_empty() => Err(m),
        helper_client::Outcome::Failed(m) if report.changes.is_empty() => Err(m),
        // The helper changed something and then ended without a normal
        // report: show the error together with what was changed.
        helper_client::Outcome::Refused(m) | helper_client::Outcome::Failed(m) => {
            report.error = Some(m);
            Ok(report)
        }
    }
}

/// A move a disconnection interrupted, on a disk that is connected now.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PendingMove {
    /// The disk's identifier now.
    disk: String,
    /// The partition's name.
    name: String,
    /// File-system label ("FAT32").
    fs: String,
    from: u64,
    to: u64,
    len: u64,
    size: u64,
}

/// Records of interrupted moves: the helper's as root (physical disks)
/// and as the user (disk images).
fn move_records() -> Vec<fusabit_helper::moves::MoveRecord> {
    let home = std::env::var("HOME").ok();
    let mut all = fusabit_helper::moves::load_all(&fusabit_helper::moves::dir(true, None));
    all.extend(fusabit_helper::moves::load_all(
        &fusabit_helper::moves::dir(false, home.as_deref()),
    ));
    all
}

/// Interrupted moves on the disks connected now (from the last scan).
#[tauri::command]
fn interrupted_moves(state: State<'_, AppState>) -> Vec<PendingMove> {
    let Some(inv) = state.inventory.lock().unwrap().clone() else {
        return Vec::new();
    };
    let records = move_records();
    inv.disks
        .iter()
        .filter_map(|d| {
            let r = fusabit_helper::moves::pending_for(&records, d)?;
            Some(PendingMove {
                disk: d.id.clone(),
                name: r.name.clone(),
                fs: r.fs_kind().label().to_string(),
                from: r.from,
                to: r.to,
                len: r.len,
                size: r.size,
            })
        })
        .collect()
}

/// How the helper is started to change `disk`: as the user for a disk
/// image, as root otherwise.
fn change_launch(d: &fusabit_core::Disk) -> helper_client::Launch {
    if fusabit_helper::is_disk_image(d) {
        helper_client::Launch::Direct
    } else {
        helper_client::Launch::Authorized
    }
}

/// Finishes the interrupted move on `disk` (the user confirmed).
#[tauri::command]
async fn resume_move(app: AppHandle, disk: String) -> Result<ApplyReport, String> {
    blocking(move || {
        let d = find_disk(&discover()?, &disk)?;
        let name = move_records()
            .into_iter()
            .find(|r| r.matches(&d))
            .map(|r| r.name)
            .ok_or_else(|| format!("{disk} has no interrupted move."))?;
        let request = Request {
            version: PROTOCOL_VERSION,
            task: Task::ResumeMove,
            disks: vec![disk.clone()],
            operations: vec![],
            images_only: !policy().allow_physical_writes,
        };
        let prompt = format!("Fusabit Disks wants to finish moving {name} on {disk}.");
        STOP_APPLY.store(false, Ordering::SeqCst);
        run_change(
            &app,
            &request,
            change_launch(&d),
            &prompt,
            &[format!("{disk}: finish moving {name}")],
            ApplyReport::default(),
        )
    })
    .await
}

/// Forgets the interrupted move on `disk` (the user confirmed the
/// warning): its record is deleted; the move can't be finished any more.
#[tauri::command]
async fn discard_move(disk: String) -> Result<(), String> {
    blocking(move || {
        let d = find_disk(&discover()?, &disk)?;
        let request = Request {
            version: PROTOCOL_VERSION,
            task: Task::DiscardMove,
            disks: vec![disk.clone()],
            operations: vec![],
            images_only: !policy().allow_physical_writes,
        };
        let prompt =
            format!("Fusabit Disks wants to delete the record of the interrupted move on {disk}.");
        match helper_client::run(&request, change_launch(&d), &prompt, None, &mut |_| {}) {
            helper_client::Outcome::Finished { error: None, .. } => Ok(()),
            helper_client::Outcome::Finished { error: Some(e), .. } => Err(e),
            helper_client::Outcome::Cancelled => {
                Err("Cancelled. The interrupted move was kept.".into())
            }
            helper_client::Outcome::Stopped => Ok(()),
            helper_client::Outcome::Refused(m) | helper_client::Outcome::Failed(m) => Err(m),
        }
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: &'static str,
    build: &'static str,
    dry_run: bool,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        build: env!("FUSABIT_BUILD"),
        dry_run: dry_run(),
    }
}

/// Open one of the project's fixed links in the default browser.
#[tauri::command]
fn open_link(which: String) -> Result<(), String> {
    let url = match which.as_str() {
        "website" => "https://fusabit.com",
        "repository" => "https://github.com/fusabit/disks",
        _ => return Err("unknown link".into()),
    };
    std::process::Command::new("/usr/bin/open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// What Mount or Unmount did.
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct MountResult {
    /// Unmount was refused because apps have files open there (never
    /// forced); empty when it worked.
    in_use: Vec<fusabit_helper::protocol::InUse>,
}

/// Mounts or unmounts a partition now, outside the queue (no data
/// changes), through `disk-io` (which refuses protected disks and, with
/// `FUSABIT_IMAGES_ONLY=1`, anything but disk images). An APFS partition
/// is its container's volumes. Unmount is never forced: when apps keep it
/// busy, it says which.
#[tauri::command]
async fn set_mounted(
    state: State<'_, AppState>,
    disk: String,
    partition: String,
    mount: bool,
) -> Result<MountResult, String> {
    let result =
        blocking(move || -> Result<MountResult, String> {
            let inv = discover()?;
            let mut d = find_disk(&inv, &disk)?;
            d.protection = fusabit_core::assess(&d);
            if d.protection.is_protected {
                return Err(format!(
                    "{disk} is locked; its partitions are not mounted or unmounted here."
                ));
            }
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == partition)
                .cloned()
                .ok_or_else(|| format!("{partition} is no longer there. Refresh and try again."))?;
            let cmd = fusabit_core::commands::mount_toggle(&d, &partition, mount)?;
            match diskio::run(&cmd, &d, policy()) {
                Ok(_) => Ok(MountResult::default()),
                Err(e) if !mount => {
                    let text = e.to_string();
                    let points: Vec<String> =
                        p.mount_point
                            .iter()
                            .cloned()
                            .chain(p.apfs_container.iter().flat_map(|c| {
                                c.volumes.iter().filter_map(|v| v.mount_point.clone())
                            }))
                            .collect();
                    #[cfg(target_os = "macos")]
                    let mut apps: Vec<String> = points
                        .iter()
                        .flat_map(|m| fusabit_platform::macos::in_use::apps_using(m))
                        .collect();
                    #[cfg(not(target_os = "macos"))]
                    let mut apps: Vec<String> = Vec::new();
                    #[cfg(target_os = "macos")]
                    if apps.is_empty() {
                        apps.extend(fusabit_platform::macos::in_use::parse_dissenter(&text));
                    }
                    apps.sort();
                    apps.dedup();
                    if apps.is_empty() {
                        let _ = points;
                        return Err(text);
                    }
                    Ok(MountResult {
                        in_use: vec![fusabit_helper::protocol::InUse {
                            partition: p.id.clone(),
                            name: p.display_name.clone(),
                            apps,
                        }],
                    })
                }
                Err(e) => Err(e.to_string()),
            }
        })
        .await;
    // The disks changed (mount points): keep the scan the queue is planned
    // against current.
    if let Ok(inv) = blocking(discover).await {
        *state.inventory.lock().unwrap() = Some(inv);
    }
    result
}

/// Menu item states, sent by the UI whenever the selection or queue changes.
#[tauri::command]
fn set_menu_state(
    app: AppHandle,
    enabled: HashMap<String, bool>,
    labels: Option<HashMap<String, String>>,
    visible: Option<HashMap<String, bool>>,
) {
    menu::set_enabled(&app, &enabled);
    menu::set_labels(&app, &labels.unwrap_or_default());
    menu::set_visible(&app, &visible.unwrap_or_default());
}

fn open_about(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("about") {
        let _ = w.set_focus();
        return;
    }
    let _ = WebviewWindowBuilder::new(app, "about", WebviewUrl::App("about.html".into()))
        .title("About Fusabit Disks")
        .inner_size(340.0, 400.0)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .center()
        .build();
}

/// Prints where this app finds its helper and its file-system tools, and
/// returns 0 when every one is inside the app bundle that holds this
/// executable (`Contents/`), never somewhere else (not the repository, not
/// `PATH`). Touches no disk.
pub fn self_check() -> i32 {
    let contents = std::env::current_exe()
        .ok()
        .and_then(|e| e.canonicalize().ok())
        .and_then(|e| e.parent().and_then(|m| m.parent()).map(|c| c.to_path_buf()));
    let inside = |p: &std::path::Path| {
        contents
            .as_ref()
            .is_some_and(|c| p.canonicalize().is_ok_and(|p| p.starts_with(c)))
    };
    let mut ok = contents.as_ref().is_some_and(|c| c.ends_with("Contents"));
    println!(
        "app: {}",
        contents
            .as_ref()
            .map_or("?".into(), |c| c.display().to_string())
    );
    let mut report = |what: &str, found: Result<std::path::PathBuf, String>| match found {
        Ok(p) if inside(&p) => println!("ok      {what}: {}", p.display()),
        Ok(p) => {
            ok = false;
            println!("OUTSIDE {what}: {}", p.display());
        }
        Err(e) => {
            ok = false;
            println!("MISSING {what}: {e}");
        }
    };
    report("fusabit-helper", helper_client::helper_path());
    for tool in fusabit_core::commands::FsTool::ALL {
        report(
            tool.file_name(),
            diskio::bundled_tool_path(tool).map_err(|e| e.to_string()),
        );
    }
    i32::from(!ok)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    timing("process start");
    tauri::Builder::default()
        .manage(AppState::default())
        .setup(|app| {
            app.set_menu(menu::build(app.handle())?)?;
            // Disks plugged in or removed, volumes mounted, unmounted or
            // ejected (also from Finder): the UI scans again.
            #[cfg(target_os = "macos")]
            {
                let handle = app.handle().clone();
                let _ = fusabit_platform::macos::disk_events::watch(move || {
                    let _ = handle.emit("disks-changed", ());
                });
            }
            timing("setup");
            Ok(())
        })
        .on_menu_event(|app, event| {
            let id = event.id().as_ref();
            if id == menu::ABOUT {
                open_about(app);
            } else if let Some(main) = app.get_webview_window("main") {
                // Everything else is an action on the UI's selection.
                let _ = main.emit("menu", id.to_string());
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_disks_quick,
            list_disks,
            plan_operations,
            queue_add,
            queue_remove_created,
            check_name,
            check_rename,
            new_fs_limits,
            new_placement,
            check_for_errors,
            inspect_disk,
            apply_operations,
            stop_after_step,
            stop_check,
            interrupted_moves,
            resume_move,
            discard_move,
            app_info,
            open_link,
            set_menu_state,
            set_mounted,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Fusabit Disks");
}
