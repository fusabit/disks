//! The menu bar. Item clicks are forwarded to the UI as "menu" events; the
//! UI enables and disables the Disk and Partition items to match the
//! selection (see `set_menu_state`).

use std::collections::HashMap;

use tauri::menu::{Menu, MenuItem, MenuItemBuilder, PredefinedMenuItem, SubmenuBuilder};
use tauri::{AppHandle, Manager, Runtime, Wry};

pub const ABOUT: &str = "about";

/// Items whose enabled state follows the selection.
pub const ACTION_ITEMS: [(&str, &str, Option<&str>); 11] = [
    ("undo", "Undo", Some("CmdOrCtrl+Z")),
    ("disk.new-table", "New Partition Table…", None),
    ("disk.check", "Check Disk for Errors", None),
    ("refresh", "Refresh", Some("CmdOrCtrl+R")),
    ("partition.new", "New Partition…", Some("CmdOrCtrl+N")),
    ("partition.delete", "Delete Partition", None),
    ("partition.format", "Format…", None),
    ("partition.rename", "Rename…", None),
    ("partition.resize", "Resize…", None),
    ("partition.check", "Check Partition for Errors", None),
    // "Mount" or "Unmount", whichever applies to the selection.
    ("partition.mount", "Mount", None),
];

/// Kept so items can be enabled and disabled later.
pub struct MenuItems(pub HashMap<String, MenuItem<Wry>>);

fn item<R: Runtime>(
    app: &AppHandle<R>,
    id: &str,
    label: &str,
    accel: Option<&str>,
) -> tauri::Result<MenuItem<R>> {
    let mut b = MenuItemBuilder::with_id(id, label).enabled(id == "refresh");
    if let Some(a) = accel {
        b = b.accelerator(a);
    }
    b.build(app)
}

pub fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let mut items = HashMap::new();
    for (id, label, accel) in ACTION_ITEMS {
        items.insert(id.to_string(), item(app, id, label, accel)?);
    }
    let get = |id: &str| items[id].clone();

    let app_menu = SubmenuBuilder::new(app, "Fusabit Disks")
        .item(&MenuItemBuilder::with_id(ABOUT, "About Fusabit Disks").build(app)?)
        .separator()
        .item(&PredefinedMenuItem::services(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::hide(app, None)?)
        .item(&PredefinedMenuItem::hide_others(app, None)?)
        .item(&PredefinedMenuItem::show_all(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::quit(app, None)?)
        .build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .item(&get("undo"))
        .separator()
        .item(&PredefinedMenuItem::cut(app, None)?)
        .item(&PredefinedMenuItem::copy(app, None)?)
        .item(&PredefinedMenuItem::paste(app, None)?)
        .item(&PredefinedMenuItem::select_all(app, None)?)
        .build()?;
    let disk = SubmenuBuilder::new(app, "Disk")
        .item(&get("disk.new-table"))
        .item(&get("disk.check"))
        .separator()
        .item(&get("refresh"))
        .build()?;
    let partition = SubmenuBuilder::new(app, "Partition")
        .item(&get("partition.new"))
        .item(&get("partition.delete"))
        .item(&get("partition.format"))
        .item(&get("partition.rename"))
        .item(&get("partition.resize"))
        .separator()
        .item(&get("partition.mount"))
        .item(&get("partition.check"))
        .build()?;
    let window = SubmenuBuilder::new(app, "Window")
        .item(&PredefinedMenuItem::minimize(app, None)?)
        .item(&PredefinedMenuItem::maximize(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::close_window(app, None)?)
        .build()?;

    app.manage(MenuItems(items));
    Menu::with_items(app, &[&app_menu, &edit, &disk, &partition, &window])
}

pub fn set_enabled(app: &AppHandle, enabled: &HashMap<String, bool>) {
    if let Some(items) = app.try_state::<MenuItems>() {
        for (id, on) in enabled {
            if let Some(i) = items.0.get(id) {
                let _ = i.set_enabled(*on);
            }
        }
    }
}

/// Item texts that follow the selection ("Mount" / "Unmount").
pub fn set_labels(app: &AppHandle, labels: &HashMap<String, String>) {
    if let Some(items) = app.try_state::<MenuItems>() {
        for (id, text) in labels {
            if let Some(i) = items.0.get(id) {
                let _ = i.set_text(text);
            }
        }
    }
}
