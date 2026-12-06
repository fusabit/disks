//! Tauri shell for Fusabit Disks.
//!
//! The UI can only call the commands registered here, and it never builds
//! raw commands (see ARCHITECTURE.md): it sends operations,
//! `core` plans and validates them, and `disk-io` runs the resulting
//! commands. Changes run only from `apply_operations`, which the UI calls
//! after the user pressed Apply and confirmed.

mod menu;

use std::collections::HashMap;
use std::sync::Mutex;

use fusabit_core::commands;
use fusabit_core::ops::{self, Operation, Plan, Policy};
use fusabit_core::Inventory;
use fusabit_disk_io::tool::{self as diskio, ToolError};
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

fn policy() -> Policy {
    Policy::for_this_build()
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
    fusabit_platform::discover().map_err(|e| e.to_string())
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
struct CheckResult {
    ok: bool,
    command: String,
    output: String,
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
        let cmd = commands::verify(d, partition.as_deref());
        let out = diskio::run(&cmd, d, policy()).map_err(|e| e.to_string())?;
        Ok(CheckResult {
            ok: out.success,
            command: cmd.display(),
            output: out.text(),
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
}

/// Run the queue, in order, after the user confirmed. Rescans before each
/// step and re-validates it against the disk as it is then.
#[tauri::command]
async fn apply_operations(
    app: AppHandle,
    ops: Vec<Operation>,
    typed_names: HashMap<String, String>,
) -> Result<ApplyReport, String> {
    blocking(move || apply(&app, &ops, &typed_names)).await
}

fn apply(
    app: &AppHandle,
    ops: &[Operation],
    typed: &HashMap<String, String>,
) -> Result<ApplyReport, String> {
    let policy = policy();
    let inv = discover()?;
    let plan = ops::plan(&inv, ops, policy);
    if let Some(e) = &plan.error {
        return Err(format!("Step {}: {}", e.step + 1, e.message));
    }
    for c in &plan.confirmations {
        if typed.get(&c.disk).map(|t| t.trim()) != Some(c.name.as_str()) {
            return Err(format!(
                "Type the name of {} (\"{}\") to confirm.",
                c.disk, c.name
            ));
        }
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

    let total = ops.len();
    let emit = |step: usize, state: &'static str| {
        let _ = app.emit(
            "apply-progress",
            Progress {
                step,
                total,
                summary: plan.steps[step].summary.clone(),
                state,
            },
        );
    };
    let mut current = inv;
    for (i, op) in ops.iter().enumerate() {
        emit(i, "running");
        if i > 0 {
            current = discover()?;
        }
        let result = (|| -> Result<(), ToolError> {
            let refuse = |m: String| ToolError::Refused(m);
            let check = ops::plan(&current, std::slice::from_ref(op), policy);
            if let Some(e) = check.error {
                return Err(refuse(e.message));
            }
            let d = current
                .disks
                .iter()
                .find(|d| d.id == op.disk())
                .ok_or_else(|| refuse(format!("{} is no longer connected", op.disk())))?;
            let cmds = commands::for_operation(op, d, &ops::current_layout(d)).map_err(refuse)?;
            for cmd in cmds {
                report.commands.push(cmd.display());
                diskio::run(&cmd, d, policy)?;
            }
            Ok(())
        })();
        match result {
            Ok(()) => {
                report.completed += 1;
                emit(i, "done");
            }
            Err(e) => {
                emit(i, "failed");
                report.needs_admin = matches!(e, ToolError::NeedsAdmin { .. });
                report.error = Some(format!("Step {} ({}): {e}", i + 1, plan.steps[i].summary));
                break;
            }
        }
    }
    Ok(report)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AppInfo {
    version: &'static str,
    build: &'static str,
    dry_run: bool,
    development: bool,
}

#[tauri::command]
fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        build: env!("FUSABIT_BUILD"),
        dry_run: dry_run(),
        development: cfg!(debug_assertions),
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
            check_for_errors,
            apply_operations,
            app_info,
            open_link,
            set_menu_state,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Fusabit Disks");
}
