//! The Windows app.
//!
//! It lists disks and partitions (`fusabit_platform::windows`, one
//! read-only PowerShell query), plans and simplifies the queue with
//! `core` exactly like the Mac app, and applies it through
//! `fusabit-helper.exe`, started elevated through UAC once per Apply
//! (`helper_client_windows.rs`); the helper checks and plans everything
//! again itself. The app never writes to a disk. Check for errors, mount,
//! unmount, eject and resuming or discarding an interrupted move run in
//! the helper too (drive letters, chkdsk and the disk itself need
//! administrator rights on Windows), each through one UAC prompt.
//! No native menu: the UI draws its own menu bar inside the window
//! (`app/src/menubar.ts`).
//!
//! The pure commands (`plan_operations`, `queue_add`, â€¦) and the report
//! types are the same as in `macos.rs`; keep them in step.

use std::collections::HashMap;
use std::sync::Mutex;

use std::sync::atomic::{AtomicBool, Ordering};

use fusabit_core::ops::{self, Operation, Plan, Policy};
use fusabit_core::Inventory;
use fusabit_helper::protocol::{
    Event, PartitionDetails, Request, StepState, Task, PROTOCOL_VERSION,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::helper_client_windows as helper_client;

/// The last scan.
#[derive(Default)]
struct AppState {
    inventory: Mutex<Option<Inventory>>,
}

/// With FUSABIT_DRY_RUN set, Apply prints the exact commands instead of
/// running them.
fn dry_run() -> bool {
    std::env::var_os("FUSABIT_DRY_RUN").is_some()
}

/// FUSABIT_IMAGES_ONLY=1: only disk images (VHD/VHDX) can be changed.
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

/// The disks as the app shows them: Windows' list, what the helper read
/// earlier ("Identify partition types", Check, Apply), then the reader
/// service for every partition still unread (ext, HFS+, APFS, … that
/// Windows can't read): no UAC prompt.
fn discover() -> Result<Inventory, String> {
    discover_on(None)
}

/// [`discover`], asking the reader service only about disk `only` when
/// given (`--scan --disk`: test scripts never read another disk).
fn discover_on(only: Option<&str>) -> Result<Inventory, String> {
    let mut inv = discover_layout()?;
    if let Err(why) = crate::reader_client::enrich(&mut inv, only) {
        note_once(why.note());
    }
    Ok(inv)
}

/// Windows' list and what the helper read earlier, without asking the
/// reader service (the quick first scan, and "Identify partition types").
fn discover_layout() -> Result<Inventory, String> {
    let mut inv = fusabit_platform::windows::discover().map_err(|e| e.to_string())?;
    add_known_details(&mut inv);
    Ok(inv)
}

/// The reader service could not be asked: said once per run of the app
/// (`reader_note`), never again.
static NOTE: Mutex<Option<String>> = Mutex::new(None);
static NOTE_SAID: AtomicBool = AtomicBool::new(false);

fn note_once(note: String) {
    if !NOTE_SAID.load(Ordering::SeqCst) {
        *NOTE.lock().unwrap_or_else(|e| e.into_inner()) = Some(note);
    }
}

/// The quiet note about the reader service, once: `None` afterwards.
#[tauri::command]
fn reader_note() -> Option<String> {
    let note = NOTE.lock().unwrap_or_else(|e| e.into_inner()).take();
    if note.is_some() {
        NOTE_SAID.store(true, Ordering::SeqCst);
    }
    note
}

/// "Identify partition types": the helper (one UAC prompt) reads, without
/// writing anything, which file system every partition Windows can't read
/// holds, on every disk that has one; the app keeps what it read until it
/// is closed (`DETAILS`). Returns how many partitions it read. `only`:
/// that disk alone (`--scan --disk`).
fn identify(only: Option<&str>) -> Result<usize, String> {
    let inv = discover_layout()?;
    let disks: Vec<String> = inv
        .disks
        .iter()
        .filter(|d| only.map_or(true, |id| id == d.id))
        .filter(|d| !d.protection.is_protected)
        .filter(|d| {
            d.partitions
                .iter()
                .any(fusabit_core::identify::needs_reading)
        })
        .map(|d| d.id.clone())
        .collect();
    if disks.is_empty() {
        return Ok(0);
    }
    let request = Request {
        version: PROTOCOL_VERSION,
        task: Task::Identify,
        disks,
        operations: vec![],
        images_only: !policy().allow_physical_writes,
    };
    let events = run_simple(&request, "Cancelled. Nothing was read.")?;
    let mut read = 0;
    for ev in &events {
        remember_details(ev);
        if let Event::Details { partitions, .. } = ev {
            read += partitions.len();
        }
    }
    Ok(read)
}

#[tauri::command]
async fn identify_partitions(state: State<'_, AppState>) -> Result<usize, String> {
    let read = blocking(|| identify(None)).await?;
    if let Ok(inv) = blocking(discover).await {
        *state.inventory.lock().unwrap() = Some(inv);
    }
    Ok(read)
}

/// `fusabit-disks.exe --scan [--identify] [--disk PhysicalDriveN]`: the
/// disk list exactly as the app reads it at start (the reader service
/// included), as JSON on stdout with the note the app would show
/// (`readerNote`); first "Identify partition types" with `--identify`.
/// `--disk`: only that disk's partitions are read (by the service or the
/// helper); the list itself opens no device. Reads only; exit 0, 1 when
/// the scan or the identification failed, 64 for bad arguments.
pub fn scan_cli(args: &[String]) -> i32 {
    let (mut identify_first, mut only) = (false, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--identify" => identify_first = true,
            "--disk" => only = it.next().cloned(),
            _ => {
                eprintln!("usage: fusabit-disks --scan [--identify] [--disk PhysicalDriveN]");
                return 64;
            }
        }
    }
    if identify_first {
        if let Err(e) = identify(only.as_deref()) {
            eprintln!("identify: {e}");
            return 1;
        }
    }
    match discover_on(only.as_deref()) {
        Ok(inv) => {
            let out = serde_json::json!({ "readerNote": reader_note(), "inventory": inv });
            println!("{out}");
            0
        }
        Err(e) => {
            eprintln!("scan: {e}");
            1
        }
    }
}

/// `fusabit-disks.exe --ask-reader <disk number> [start]`: asks the
/// reader service about that disk's partitions and prints its raw
/// answers (`reader_client::ask_cli`). Reads only.
pub fn ask_reader_cli(args: &[String]) -> i32 {
    match fusabit_platform::windows::discover() {
        Ok(inv) => crate::reader_client::ask_cli(&inv, args),
        Err(e) => {
            eprintln!("scan: {e}");
            1
        }
    }
}

/// What the helper read as administrator (APFS and HFS+ names and space
/// in use: only the device tells, and only an administrator can open
/// it), per disk, put into every later scan while the partitions keep
/// their start and size (`inspect::apply_details`), like on the Mac.
static DETAILS: Mutex<Option<HashMap<String, Vec<PartitionDetails>>>> = Mutex::new(None);

fn remember_details(event: &Event) {
    if let Event::Details {
        partitions,
        disk: Some(disk),
        ..
    } = event
    {
        DETAILS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(disk.clone(), partitions.clone());
    }
}

fn add_known_details(inv: &mut Inventory) {
    let known = DETAILS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(known) = known.as_ref() else { return };
    for d in &mut inv.disks {
        if let Some(details) = known.get(&d.id) {
            fusabit_helper::inspect::apply_details(d, details);
        }
    }
}

/// Read-only. One scan gives everything on Windows.
#[tauri::command]
async fn list_disks_quick() -> Result<Inventory, String> {
    blocking(discover_layout).await
}

/// Read-only.
#[tauri::command]
async fn list_disks(state: State<'_, AppState>) -> Result<Inventory, String> {
    let inv = blocking(discover).await?;
    *state.inventory.lock().unwrap() = Some(inv.clone());
    Ok(inv)
}

/// A move a disconnection interrupted, on a disk that is connected now.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PendingMove {
    disk: String,
    name: String,
    fs: String,
    from: u64,
    to: u64,
    len: u64,
    size: u64,
}

/// The helper's move records (`%ProgramData%\Fusabit Disks\Moves`; it
/// always runs elevated on Windows).
fn move_records() -> Vec<fusabit_helper::moves::MoveRecord> {
    fusabit_helper::moves::load_all(&fusabit_helper::moves::dir(true, None))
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

fn find_disk(inv: &Inventory, disk: &str) -> Result<fusabit_core::Disk, String> {
    inv.disks
        .iter()
        .find(|d| d.id == disk)
        .cloned()
        .ok_or_else(|| format!("{disk} is no longer connected."))
}

fn one_disk_request(disk: &str, task: Task) -> Request {
    Request {
        version: PROTOCOL_VERSION,
        task,
        disks: vec![disk.to_string()],
        operations: vec![],
        images_only: !policy().allow_physical_writes,
    }
}

/// Runs a one-disk task with no report beyond success or an error.
fn run_simple(request: &Request, cancelled: &str) -> Result<Vec<Event>, String> {
    let mut events = Vec::new();
    match helper_client::run(request, None, &mut |ev| events.push(ev.clone())) {
        helper_client::Outcome::Finished { error: None, .. } => Ok(events),
        helper_client::Outcome::Finished { error: Some(e), .. } => Err(e),
        helper_client::Outcome::Cancelled => Err(cancelled.into()),
        helper_client::Outcome::Stopped => Ok(events),
        helper_client::Outcome::Refused(m) | helper_client::Outcome::Failed(m) => Err(m),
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
        let request = one_disk_request(&disk, Task::ResumeMove);
        STOP_APPLY.store(false, Ordering::SeqCst);
        run_change(
            &app,
            &request,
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
        find_disk(&discover()?, &disk)?;
        run_simple(
            &one_disk_request(&disk, Task::DiscardMove),
            "Cancelled. The interrupted move was kept.",
        )
        .map(|_| ())
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckResult {
    items: Vec<fusabit_core::check::CheckItem>,
    disk_repairable: bool,
}

static STOP_CHECK: AtomicBool = AtomicBool::new(false);

/// Check a disk or partition for errors. Read-only, so it runs at once,
/// in the helper, elevated (chkdsk and reading the disk need it).
#[tauri::command]
async fn check_for_errors(disk: String, partition: Option<String>) -> Result<CheckResult, String> {
    blocking(move || {
        find_disk(&discover()?, &disk)?;
        let request = one_disk_request(&disk, Task::Check { partition });
        STOP_CHECK.store(false, Ordering::SeqCst);
        let mut events = Vec::new();
        let outcome = helper_client::run(&request, Some(&STOP_CHECK), &mut |ev| {
            events.push(ev.clone())
        });
        match outcome {
            helper_client::Outcome::Finished { error: None, .. } => {}
            helper_client::Outcome::Finished { error: Some(e), .. } => return Err(e),
            helper_client::Outcome::Cancelled => return Err("Cancelled. Nothing was read.".into()),
            helper_client::Outcome::Stopped => {
                return Err("Stopped. The check only reads the disk; nothing was changed.".into())
            }
            helper_client::Outcome::Refused(m) | helper_client::Outcome::Failed(m) => {
                return Err(m)
            }
        }
        events.iter().for_each(remember_details);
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

/// Stop a running check for errors (read-only: at once).
#[tauri::command]
fn stop_check() {
    STOP_CHECK.store(true, Ordering::SeqCst);
}

/// What Mount, Unmount or Eject did.
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct MountResult {
    in_use: Vec<fusabit_helper::protocol::InUse>,
}

/// Mount, unmount and eject: done or an error. Windows can't say which
/// app keeps a volume busy, so "in use" is the error's own text.
fn mount_result(request: &Request) -> Result<MountResult, String> {
    run_simple(request, "Cancelled. Nothing was changed.").map(|_| MountResult::default())
}

/// Ejects a whole external disk or disk image now, outside the queue
/// (the helper: every volume released, then the disk image detached or
/// the disk ejected like "Safely remove"). Never forced.
#[tauri::command]
async fn eject_disk(state: State<'_, AppState>, disk: String) -> Result<MountResult, String> {
    let result = blocking(move || mount_result(&one_disk_request(&disk, Task::Eject))).await;
    if let Ok(inv) = blocking(discover).await {
        *state.inventory.lock().unwrap() = Some(inv);
    }
    result
}

/// Mounts (a free drive letter) or unmounts (letters and mount folders
/// removed, never forced) a partition now, outside the queue.
#[tauri::command]
async fn set_mounted(
    state: State<'_, AppState>,
    disk: String,
    partition: String,
    mount: bool,
) -> Result<MountResult, String> {
    let result =
        blocking(move || mount_result(&one_disk_request(&disk, Task::Mount { partition, mount })))
            .await;
    if let Ok(inv) = blocking(discover).await {
        *state.inventory.lock().unwrap() = Some(inv);
    }
    result
}

fn last_scan<T>(state: &State<'_, AppState>, f: impl FnOnce(&Inventory) -> T) -> Result<T, String> {
    let guard = state.inventory.lock().unwrap();
    let inv = guard
        .as_ref()
        .ok_or("The disks have not been scanned yet.")?;
    Ok(f(inv))
}

/// Simulate and validate a queue against the last scan. Pure.
#[tauri::command]
fn plan_operations(state: State<'_, AppState>, ops: Vec<Operation>) -> Result<Plan, String> {
    last_scan(&state, |inv| ops::plan(inv, &ops, policy()))
}

/// Add `op` to the queue and drop earlier changes it makes pointless. Pure.
#[tauri::command]
fn queue_add(
    state: State<'_, AppState>,
    ops: Vec<Operation>,
    op: Operation,
) -> Result<fusabit_core::queue::Simplified, String> {
    last_scan(&state, |inv| {
        fusabit_core::queue::add(inv, &ops, op, policy())
    })
}

/// Remove a queued new partition (step `step`). Pure.
#[tauri::command]
fn queue_remove_created(
    state: State<'_, AppState>,
    ops: Vec<Operation>,
    step: usize,
) -> Result<fusabit_core::queue::Simplified, String> {
    last_scan(&state, |inv| {
        fusabit_core::queue::remove_created(inv, &ops, step, policy())
    })?
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NameCheck {
    error: Option<String>,
    effective: String,
}

impl From<Result<String, String>> for NameCheck {
    fn from(r: Result<String, String>) -> NameCheck {
        match r {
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
}

/// Checks a volume name for a file system with core's rules. Pure.
#[tauri::command]
fn check_name(fs: ops::NewFs, name: String) -> NameCheck {
    fs.normalise_name(&name).into()
}

/// Checks a new name for an existing partition with core's rename rules.
/// Pure.
#[tauri::command]
fn check_rename(fs: String, name: String, unread: Option<bool>) -> NameCheck {
    let kind = fusabit_core::FsKind::from_key(&fs).unwrap_or(fusabit_core::FsKind::Unknown);
    if unread == Some(true) && kind == fusabit_core::FsKind::Unknown {
        ops::rename_check_unread(&name).into()
    } else {
        ops::rename_check(kind, &name).into()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FsLimits {
    fs: ops::NewFs,
    min: u64,
    max: Option<u64>,
}

/// The file systems Windows can make (exFAT, FAT32, FAT16, NTFS, HFS+),
/// with their sizes (FAT32 over 32 GB by our own formatter). Pure.
#[tauri::command]
fn new_fs_limits() -> Vec<FsLimits> {
    ops::NewFs::available(true)
        .iter()
        .map(|&fs| {
            let max = fs.max_size();
            FsLimits {
                fs,
                min: fs.min_size(),
                max: (max != u64::MAX).then_some(max),
            }
        })
        .collect()
}

/// Where a new partition can go in a free region (core's range). Pure.
#[tauri::command]
fn new_placement(offset: u64, size: u64) -> Option<ops::NewPlacement> {
    ops::new_placement(offset, size)
}

static STOP_APPLY: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    step: usize,
    total: usize,
    summary: String,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Change {
    step: usize,
    summary: String,
    change: String,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Disconnected {
    step: usize,
    disk: String,
    resumable: bool,
}

/// The same report as on the Mac (`macos.rs`).
#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct ApplyReport {
    dry_run: bool,
    completed: usize,
    commands: Vec<String>,
    error: Option<String>,
    needs_admin: bool,
    cancelled: bool,
    changes: Vec<Change>,
    notes: Vec<String>,
    in_use: Vec<fusabit_helper::protocol::InUse>,
    stopped: bool,
    disconnected: Option<Disconnected>,
}

/// "Stop after this step" while Apply runs.
#[tauri::command]
fn stop_after_step() {
    STOP_APPLY.store(true, Ordering::SeqCst);
}

/// Run the queue after the user confirmed: the helper, elevated through
/// UAC once, checks and plans it again and runs it step by step.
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
    let mut disks: Vec<String> = Vec::new();
    for op in ops {
        if !disks.iter().any(|d| d == op.disk()) {
            disks.push(op.disk().to_string());
        }
    }
    let request = Request {
        version: PROTOCOL_VERSION,
        task: Task::Apply,
        disks,
        operations: ops.to_vec(),
        images_only: !policy.allow_physical_writes,
    };
    let summaries: Vec<String> = plan.steps.iter().map(|s| s.summary.clone()).collect();
    STOP_APPLY.store(false, Ordering::SeqCst);
    run_change(app, &request, &summaries, report)
}

/// Runs a change request (Apply, Resume interrupted move) through the
/// helper and collects what it reports; progress goes to the UI as
/// `apply-progress` events.
fn run_change(
    app: &AppHandle,
    request: &Request,
    summaries: &[String],
    mut report: ApplyReport,
) -> Result<ApplyReport, String> {
    let total = summaries.len();
    let summary_of = |step: usize| summaries.get(step).cloned().unwrap_or_default();
    let progress = |step: usize, state: &'static str, done: Option<u64>, bytes: Option<u64>| {
        let _ = app.emit(
            "apply-progress",
            Progress {
                step,
                total,
                summary: summary_of(step),
                state,
                done,
                bytes,
            },
        );
    };
    let mut on_event = |ev: &Event| match ev {
        Event::Step { step, state } => progress(
            *step,
            match state {
                StepState::Running => "running",
                StepState::Done => "done",
                StepState::Failed => "failed",
            },
            None,
            None,
        ),
        Event::Progress {
            step,
            done,
            total: bytes,
        } => progress(*step, "running", Some(*done), Some(*bytes)),
        Event::Command { command } => report.commands.push(command.clone()),
        Event::Details { .. } => remember_details(ev),
        Event::Changed { step, change } => report.changes.push(Change {
            step: *step,
            summary: summary_of(*step),
            change: change.clone(),
        }),
        Event::Note { message } => report.notes.push(message.clone()),
        Event::InUse { items } => report.in_use.extend(items.iter().cloned()),
        Event::Stopped { .. } => report.stopped = true,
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
    match helper_client::run(request, Some(&STOP_APPLY), &mut on_event) {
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
        helper_client::Outcome::Refused(m) | helper_client::Outcome::Failed(m)
            if report.changes.is_empty() =>
        {
            Err(m)
        }
        helper_client::Outcome::Refused(m) | helper_client::Outcome::Failed(m) => {
            report.error = Some(m);
            Ok(report)
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: &'static str,
    build: &'static str,
    dry_run: bool,
    platform: &'static str,
    read_only: bool,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        build: env!("FUSABIT_BUILD"),
        dry_run: dry_run(),
        platform: std::env::consts::OS,
        read_only: false,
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
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    std::process::Command::new(std::path::Path::new(&root).join("explorer.exe"))
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The About window (the menu bar inside the window asks for it; on the
/// Mac the native menu opens it). `async`: a window made in a synchronous
/// command deadlocks WebView2 on Windows (the window stayed white, could
/// not be closed and outlived the app).
#[tauri::command]
async fn open_about(app: tauri::AppHandle) {
    show_about(&app);
}

/// Opens (or brings forward) the About window. Esc and Ctrl+W close it
/// from a script that runs before the page's own, so they work even if
/// the page fails to load; X and Alt+F4 are the native title bar's.
fn show_about(app: &tauri::AppHandle) {
    use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
    if let Some(w) = app.get_webview_window("about") {
        let _ = w.set_focus();
        return;
    }
    let built = WebviewWindowBuilder::new(app, "about", WebviewUrl::App("about.html".into()))
        .title("About Fusabit Disks")
        .inner_size(340.0, 400.0)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .closable(true)
        .center()
        .initialization_script(ABOUT_CLOSE_KEYS)
        .build();
    if let Err(e) = built {
        eprintln!("fusabit: the About window could not be opened: {e}");
    }
}

/// Esc and Ctrl+W close the About window, without the page's own code.
const ABOUT_CLOSE_KEYS: &str = r#"
document.addEventListener("keydown", function (e) {
  if (e.key === "Escape" || ((e.key === "w" || e.key === "W") && e.ctrlKey)) {
    e.preventDefault();
    var t = window.__TAURI_INTERNALS__;
    if (t) t.invoke("close_about");
  }
}, true);
"#;

/// Closes the About window (its Esc and Ctrl+W).
#[tauri::command]
async fn close_about(app: tauri::AppHandle) {
    use tauri::Manager;
    if let Some(w) = app.get_webview_window("about") {
        let _ = w.destroy();
    }
}

/// The About page has loaded (only `--window-test` waits for it).
#[tauri::command]
fn about_ready() {
    ABOUT_READY.store(true, Ordering::SeqCst);
}

static ABOUT_READY: AtomicBool = AtomicBool::new(false);

/// Whether closing this window quits the app: the main window does, and
/// with it every other window (About) and a running helper is asked to
/// stop after its current step. No window outlives the app.
pub fn closing_quits(label: &str) -> bool {
    label == "main"
}

/// No native menu on Windows: the menu bar inside the window (`menubar.ts`)
/// gets the same state from the UI directly.
#[tauri::command]
fn set_menu_state(
    _enabled: HashMap<String, bool>,
    _labels: Option<HashMap<String, String>>,
    _visible: Option<HashMap<String, bool>>,
) {
}

/// The installed app finds its helper next to itself and the bundled
/// tools in `fs-tools\` there, where the helper looks for them (touches
/// no disk).
pub fn self_check() -> i32 {
    let mut ok = true;
    match helper_client::helper_path() {
        Ok(p) => println!("helper: {}", p.display()),
        Err(e) => {
            eprintln!("self-check failed: {e}");
            ok = false;
        }
    }
    // The reader service's program, which the installer registers.
    let reader = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("fusabit-reader.exe")));
    match reader {
        Some(p) if p.is_file() => println!("reader: {}", p.display()),
        _ => {
            eprintln!("self-check failed: fusabit-reader.exe is missing");
            ok = false;
        }
    }
    let dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("fs-tools")));
    for tool in fusabit_core::commands::FsTool::WINDOWS {
        let path = dir
            .as_ref()
            .map(|d| d.join(format!("{}.exe", tool.file_name())));
        match path {
            Some(p) if p.is_file() => println!("{}: {}", tool.file_name(), p.display()),
            _ => {
                eprintln!("self-check failed: {}.exe is missing", tool.file_name());
                ok = false;
            }
        }
    }
    i32::from(!ok)
}

fn builder() -> tauri::Builder<tauri::Wry> {
    tauri::Builder::default()
        .manage(AppState::default())
        .setup(|app| {
            // Disks plugged in or removed, partitions added or removed,
            // volumes mounted or dismounted, drive letters changed: the UI
            // scans again (debounced there, as on the Mac).
            let handle = app.handle().clone();
            let _ = fusabit_platform::windows::disk_events::watch(move || {
                let _ = handle.emit("disks-changed", ());
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            use tauri::Manager;
            if closing_quits(window.label())
                && matches!(
                    event,
                    tauri::WindowEvent::CloseRequested { .. } | tauri::WindowEvent::Destroyed
                )
            {
                helper_client::stop_running();
                window.app_handle().exit(0);
            }
        })
        .invoke_handler(tauri::generate_handler![
            list_disks_quick,
            list_disks,
            interrupted_moves,
            app_info,
            open_link,
            open_about,
            close_about,
            about_ready,
            set_menu_state,
            plan_operations,
            queue_add,
            queue_remove_created,
            check_name,
            check_rename,
            new_fs_limits,
            new_placement,
            check_for_errors,
            apply_operations,
            stop_after_step,
            stop_check,
            resume_move,
            discard_move,
            set_mounted,
            eject_disk,
            reader_note,
            identify_partitions,
        ])
}

pub fn run() {
    builder()
        .run(tauri::generate_context!())
        .expect("error while running Fusabit Disks");
}

/// `fusabit-disks.exe --window-test`: the app starts as usual, opens the
/// About window, waits for its page, closes it like its X button, opens it
/// again, then closes the main window like its X button. The process must
/// end by itself with exit code 0 (every window closed); a page that never
/// loads, an About window that stays, or a process still running 20 s
/// after the main window closed is a failure (exit 1, the reason on
/// stderr). Touches no disk (scripts/windows/build-windows.ps1).
pub fn window_test() -> i32 {
    use std::time::{Duration, Instant};
    use tauri::Manager;
    fn fail(why: &str) -> ! {
        eprintln!("window-test: FAIL: {why}");
        std::process::exit(1)
    }
    fn main_window(h: &AppHandle) -> tauri::WebviewWindow {
        h.get_webview_window("main")
            .unwrap_or_else(|| fail("no main window"))
    }
    fn wait(what: &str, secs: u64, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(secs);
        while !done() {
            if Instant::now() > end {
                fail(what);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let app = builder()
        .build(tauri::generate_context!())
        .expect("error while building Fusabit Disks");
    let handle = app.handle().clone();
    std::thread::spawn(move || {
        let h = &handle;
        wait("the main window did not open", 30, || {
            h.get_webview_window("main").is_some()
        });
        // The page's scripts need a moment after the window appears.
        std::thread::sleep(Duration::from_secs(3));
        for round in 1..=2 {
            ABOUT_READY.store(false, Ordering::SeqCst);
            // Through the command the menu bar calls, from the main page.
            let _ = main_window(h).eval("window.__TAURI_INTERNALS__.invoke('open_about')");
            wait("the About page did not load", 30, || {
                ABOUT_READY.load(Ordering::SeqCst)
            });
            if round == 1 {
                // Like its X button.
                let w = h
                    .get_webview_window("about")
                    .unwrap_or_else(|| fail("no About window"));
                let _ = w.close();
                wait("the About window did not close", 10, || {
                    h.get_webview_window("about").is_none()
                });
            }
        }
        // The About window stays open; closing the main window must end
        // everything.
        let _ = main_window(h).close();
        std::thread::sleep(Duration::from_secs(20));
        fail("the app was still running 20 s after its main window closed");
    });
    app.run(|_, event| {
        if let tauri::RunEvent::Exit = event {
            eprintln!("window-test: ok");
        }
    });
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_main_window_quits_the_app() {
        assert!(closing_quits("main"));
        assert!(!closing_quits("about"));
    }

    #[test]
    fn about_close_keys_need_no_page_code() {
        // Runs before the page: Esc and Ctrl+W, through the app's own
        // command, never the page's modules.
        assert!(ABOUT_CLOSE_KEYS.contains("Escape"));
        assert!(ABOUT_CLOSE_KEYS.contains("close_about"));
        assert!(!ABOUT_CLOSE_KEYS.contains("import"));
    }
}
