//! Tauri shell for Fusabit Disks.
//!
//! The UI can only call the commands registered here. At this stage there is
//! exactly one, and it is read-only: it lists disks. The UI never builds
//! raw commands (see ARCHITECTURE.md).

use fusabit_core::Inventory;

/// List disks and partitions. Read-only.
#[tauri::command]
async fn list_disks() -> Result<Inventory, String> {
    tauri::async_runtime::spawn_blocking(discover)
        .await
        .map_err(|e| format!("disk scan task failed: {e}"))?
}

#[cfg(target_os = "macos")]
fn discover() -> Result<Inventory, String> {
    fusabit_platform::discover().map_err(|e| e.to_string())
}

#[cfg(not(target_os = "macos"))]
fn discover() -> Result<Inventory, String> {
    Err("Disk listing is only implemented for macOS so far.".into())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![list_disks])
        .run(tauri::generate_context!())
        .expect("error while running Fusabit Disks");
}
