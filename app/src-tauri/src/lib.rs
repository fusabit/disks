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
use std::sync::Mutex;

use fusabit_core::ops::{self, Operation, Plan, Policy};
use fusabit_core::Inventory;
use fusabit_core::{check, commands};
use fusabit_disk_io::tool::{self as diskio, ToolError};
use fusabit_helper::protocol::{Event, Request, StepState, PROTOCOL_VERSION};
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

/// Runs one read-only verify command and reads its result.
fn verify_item(
    d: &fusabit_core::Disk,
    partition: Option<&fusabit_core::Partition>,
) -> check::CheckItem {
    let cmd = commands::verify(d, partition.map(|p| p.id.as_str()));
    let (status, message, output) = match diskio::run(&cmd, d, policy()) {
        Ok(out) => {
            let text = out.text();
            let status = if partition.is_some() {
                check::volume_status(out.success, &text)
            } else {
                check::disk_status(out.success, &text)
            };
            (status, check::message_for(status, &text), text)
        }
        Err(ToolError::NeedsAdmin { output, .. }) => (
            check::CheckStatus::NotChecked,
            "Not checked: macOS needs administrator rights for this check.".into(),
            output,
        ),
        Err(e) => (
            check::CheckStatus::NotChecked,
            format!("Not checked: {e}"),
            String::new(),
        ),
    };
    check::CheckItem {
        name: partition.map_or("Partition table".into(), |p| p.display_name.clone()),
        partition: partition.map(|p| p.id.clone()),
        status,
        message,
        command: Some(cmd.display()),
        output,
    }
}

/// A partition macOS has no checker for (shown neutral, never as a failure).
fn not_checked(p: &fusabit_core::Partition) -> check::CheckItem {
    check::CheckItem {
        name: p.display_name.clone(),
        partition: Some(p.id.clone()),
        status: check::CheckStatus::NotChecked,
        message: check::NOT_CHECKED_FS.into(),
        command: None,
        output: String::new(),
    }
}

/// Where `verifyDisk` can't run (MBR disks): our own structure check of
/// the table, then `verifyVolume` on every partition macOS can verify.
fn check_each_partition(
    d: &fusabit_core::Disk,
    verify_disk: check::CheckItem,
) -> Vec<check::CheckItem> {
    let mut problems = check::layout_problems(d);
    let mut checked = "layout".to_string();
    #[cfg(unix)]
    if d.scheme == fusabit_core::PartitionScheme::Mbr {
        if let Ok(sector0) = fusabit_disk_io::raw::read_first_block(d) {
            let block = d.block_size.filter(|&b| b >= 512).unwrap_or(512);
            problems.extend(check::mbr_problems(&sector0, d.size / block));
            checked = "MBR structure and layout".into();
        }
    }
    let mut table = check::table_item(&problems, &format!("checked by Fusabit Disks: {checked}"));
    table.command = verify_disk.command;
    table.output = verify_disk.output;
    let mut items = vec![table];
    for p in &d.partitions {
        if check::can_verify(p.fs) {
            items.push(verify_item(d, Some(p)));
        } else {
            items.push(not_checked(p));
        }
    }
    items
}

/// Check a disk or partition for errors. Read-only, so it runs at once.
#[tauri::command]
async fn check_for_errors(disk: String, partition: Option<String>) -> Result<CheckResult, String> {
    blocking(move || {
        let inv = discover()?;
        let d = inv
            .disks
            .iter()
            .find(|d| d.id == disk)
            .ok_or_else(|| format!("{disk} is no longer connected."))?;
        if let Some(id) = partition {
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == id)
                .ok_or_else(|| format!("{id} is no longer there. Refresh and try again."))?;
            let item = if check::can_verify(p.fs) {
                verify_item(d, Some(p))
            } else {
                not_checked(p)
            };
            return Ok(CheckResult {
                items: vec![item],
                disk_repairable: false,
            });
        }
        let whole = verify_item(d, None);
        if whole.status == check::CheckStatus::NotChecked {
            return Ok(CheckResult {
                items: check_each_partition(d, whole),
                disk_repairable: false,
            });
        }
        let disk_repairable = whole.status == check::CheckStatus::Problems;
        Ok(CheckResult {
            items: vec![whole],
            disk_repairable,
        })
    })
    .await
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    step: usize,
    total: usize,
    summary: String,
    /// "running", "done" or "failed"
    state: &'static str,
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
        disks,
        operations: ops.to_vec(),
        images_only: !policy.allow_physical_writes,
    };

    let total = plan.steps.len();
    let mut on_event = |ev: &Event| match ev {
        Event::Step { step, state } => {
            let _ = app.emit(
                "apply-progress",
                Progress {
                    step: *step,
                    total,
                    summary: plan
                        .steps
                        .get(*step)
                        .map_or(String::new(), |s| s.summary.clone()),
                    state: match state {
                        StepState::Running => "running",
                        StepState::Done => "done",
                        StepState::Failed => "failed",
                    },
                },
            );
        }
        Event::Command { command } => report.commands.push(command.clone()),
        _ => {}
    };
    let outcome = helper_client::run(&request, launch, &prompt, &mut on_event);
    match outcome {
        helper_client::Outcome::Finished {
            completed,
            error,
            needs_admin,
        } => {
            report.completed = completed;
            report.needs_admin = needs_admin;
            report.error = error.map(|e| {
                let summary = plan.steps.get(completed).map_or("", |s| s.summary.as_str());
                format!("Step {} ({summary}): {e}", completed + 1)
            });
            Ok(report)
        }
        helper_client::Outcome::Cancelled => {
            report.cancelled = true;
            Ok(report)
        }
        helper_client::Outcome::Refused(m) => Err(m),
        helper_client::Outcome::Failed(m) => Err(m),
    }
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

/// Menu item states, sent by the UI whenever the selection or queue changes.
#[tauri::command]
fn set_menu_state(app: AppHandle, enabled: HashMap<String, bool>) {
    menu::set_enabled(&app, &enabled);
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
            check_name,
            check_for_errors,
            apply_operations,
            app_info,
            open_link,
            set_menu_state,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Fusabit Disks");
}
