//! The Windows app.
//!
//! It lists disks and partitions (`fusabit_platform::windows`, one
//! read-only PowerShell query), plans and simplifies the queue with
//! `core` exactly like the Mac app, and applies it through
//! `fusabit-helper.exe`, started elevated through UAC once per Apply
//! (`helper_client_windows.rs`); the helper checks and plans everything
//! again itself. The app never writes to a disk. Check for errors, mount,
//! eject and resuming a move are not available on Windows yet.
//! No native menu: the UI draws its own menu bar inside the window
//! (`app/src/menubar.ts`).
//!
//! The pure commands (`plan_operations`, `queue_add`, …) and the report
//! types are the same as in `macos.rs`; keep them in step.

use std::collections::HashMap;
use std::sync::Mutex;

use std::sync::atomic::{AtomicBool, Ordering};

use fusabit_core::ops::{self, Operation, Plan, Policy};
use fusabit_core::Inventory;
use fusabit_helper::protocol::{Event, Request, StepState, Task, PROTOCOL_VERSION};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::helper_client_windows as helper_client;

/// The last scan.
#[derive(Default)]
struct AppState {
    inventory: Mutex<Option<Inventory>>,
}

/// What the commands Windows can't do yet answer (the UI offers none).
const NOT_YET: &str = "Not available in Fusabit Disks for Windows yet.";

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

fn discover() -> Result<Inventory, String> {
    fusabit_platform::windows::discover().map_err(|e| e.to_string())
}

/// Read-only. One scan gives everything on Windows.
#[tauri::command]
async fn list_disks_quick() -> Result<Inventory, String> {
    blocking(discover).await
}

/// Read-only.
#[tauri::command]
async fn list_disks(state: State<'_, AppState>) -> Result<Inventory, String> {
    let inv = blocking(discover).await?;
    *state.inventory.lock().unwrap() = Some(inv.clone());
    Ok(inv)
}

/// Interrupted moves are not offered for resuming on Windows yet (the
/// helper still refuses other changes to a disk with one).
#[tauri::command]
fn interrupted_moves() -> Vec<()> {
    Vec::new()
}

/// What Windows can't do yet: refused with a clear message (the UI offers
/// none of them).
macro_rules! not_yet {
    ($($name:ident),* $(,)?) => {$(
        #[tauri::command]
        fn $name() -> Result<(), String> {
            Err(NOT_YET.into())
        }
    )*};
}

not_yet!(
    check_for_errors,
    resume_move,
    discard_move,
    set_mounted,
    eject_disk
);

/// Nothing to stop: checks don't run on Windows yet.
#[tauri::command]
fn stop_check() {}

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

/// The file systems Windows can make (exFAT, FAT32, FAT16, NTFS), with
/// their sizes; FAT32 up to what Windows formats. Pure.
#[tauri::command]
fn new_fs_limits() -> Vec<FsLimits> {
    ops::NewFs::available(true)
        .iter()
        .map(|&fs| {
            let mut max = fs.max_size();
            if fs == ops::NewFs::Fat32 {
                max = max.min(ops::WINDOWS_FAT32_MAX);
            }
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
    let total = summaries.len();
    let summary_of = |step: usize| summaries.get(step).cloned().unwrap_or_default();
    STOP_APPLY.store(false, Ordering::SeqCst);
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
    match helper_client::run(&request, Some(&STOP_APPLY), &mut on_event) {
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
/// Mac the native menu opens it).
#[tauri::command]
fn open_about(app: tauri::AppHandle) {
    use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
    if let Some(w) = app.get_webview_window("about") {
        let _ = w.set_focus();
        return;
    }
    let _ = WebviewWindowBuilder::new(&app, "about", WebviewUrl::App("about.html".into()))
        .title("About Fusabit Disks")
        .inner_size(340.0, 400.0)
        .resizable(false)
        .minimizable(false)
        .maximizable(false)
        .center()
        .build();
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

/// The installed app finds its helper next to itself (touches no disk).
pub fn self_check() -> i32 {
    match helper_client::helper_path() {
        Ok(p) => {
            println!("helper: {}", p.display());
            0
        }
        Err(e) => {
            eprintln!("self-check failed: {e}");
            1
        }
    }
}

pub fn run() {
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
        .invoke_handler(tauri::generate_handler![
            list_disks_quick,
            list_disks,
            interrupted_moves,
            app_info,
            open_link,
            open_about,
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
        ])
        .run(tauri::generate_context!())
        .expect("error while running Fusabit Disks");
}
