//! The Windows app, first step: read-only.
//!
//! It lists disks and partitions (`fusabit_platform::windows`, one
//! read-only PowerShell query) and changes nothing: the helper and
//! `disk-io` are not even linked into it. Every command that would change
//! or read a device answers that it is not available on Windows yet, and
//! the UI (told by `app_info`'s `readOnly`) offers no change at all.
//! No native menu: the UI draws its own menu bar inside the window
//! (`app/src/menubar.ts`).

use std::collections::HashMap;
use std::sync::Mutex;

use fusabit_core::Inventory;
use serde::Serialize;
use tauri::State;

/// The last scan.
#[derive(Default)]
struct AppState {
    inventory: Mutex<Option<Inventory>>,
}

/// What every command that would change something answers.
const READ_ONLY: &str =
    "Fusabit Disks for Windows only lists disks so far: changes are not available yet.";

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

/// No interrupted moves: nothing is ever moved on Windows yet.
#[tauri::command]
fn interrupted_moves() -> Vec<()> {
    Vec::new()
}

/// Every command of the macOS app that changes, checks or plans something:
/// refused here, with a clear message (the UI offers none of them).
macro_rules! refused {
    ($($name:ident),* $(,)?) => {$(
        #[tauri::command]
        fn $name() -> Result<(), String> {
            Err(READ_ONLY.into())
        }
    )*};
}

refused!(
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
);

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
        dry_run: false,
        platform: std::env::consts::OS,
        read_only: true,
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

/// Nothing to check yet: no helper or tools are bundled on Windows.
pub fn self_check() -> i32 {
    println!("Fusabit Disks for Windows: read-only, no helper or tools bundled yet");
    0
}

pub fn run() {
    tauri::Builder::default()
        .manage(AppState::default())
        .setup(|app| {
            // Disks plugged in or removed, partitions added or removed,
            // volumes mounted or dismounted, drive letters changed: the UI
            // scans again (debounced there, as on the Mac).
            use tauri::Emitter;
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
