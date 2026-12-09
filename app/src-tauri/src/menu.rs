//! The menu bar. Item clicks are forwarded to the UI as "menu" events; the
//! UI enables and disables the Disk and Partition items to match the
//! selection (see `set_menu_state`).

use std::collections::HashMap;

use std::sync::Mutex;

use tauri::menu::{Menu, MenuItem, MenuItemBuilder, PredefinedMenuItem, Submenu, SubmenuBuilder};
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
    ("partition.resize", "Resize/Move…", None),
    ("partition.check", "Check Partition for Errors", None),
    // "Mount" or "Unmount", whichever applies to the selection.
    ("partition.mount", "Mount", None),
];

/// Kept so items can be enabled and disabled later.
pub struct MenuItems(pub HashMap<String, MenuItem<Wry>>);

/// The Partition menu, in order (`None`: a separator). Items the selected
/// partition's file system doesn't support are left out (`set_visible`).
const PARTITION_ITEMS: [Option<&str>; 8] = [
    Some("partition.new"),
    Some("partition.delete"),
    Some("partition.format"),
    Some("partition.rename"),
    Some("partition.resize"),
    None,
    Some("partition.mount"),
    Some("partition.check"),
];

/// The Partition submenu and the items it shows now.
pub struct PartitionMenu {
    menu: Submenu<Wry>,
    separator: PredefinedMenuItem<Wry>,
    shown: Mutex<Vec<&'static str>>,
}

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
    let separator = PredefinedMenuItem::separator(app)?;
    let mut b = SubmenuBuilder::new(app, "Partition");
    for entry in PARTITION_ITEMS {
        b = match entry {
            Some(id) => b.item(&get(id)),
            None => b.item(&separator),
        };
    }
    let partition = b.build()?;
    let window = SubmenuBuilder::new(app, "Window")
        .item(&PredefinedMenuItem::minimize(app, None)?)
        .item(&PredefinedMenuItem::maximize(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::close_window(app, None)?)
        .build()?;

    app.manage(PartitionMenu {
        menu: partition.clone(),
        separator,
        shown: Mutex::new(PARTITION_ITEMS.iter().flatten().copied().collect()),
    });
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

/// Shows only the Partition items marked visible (missing ones stay
/// shown): an operation the selected partition's file system doesn't
/// support is not in the menu at all. The submenu is rebuilt only when the
/// set changes.
pub fn set_visible(app: &AppHandle, visible: &HashMap<String, bool>) {
    let (Some(pm), Some(items)) = (app.try_state::<PartitionMenu>(), app.try_state::<MenuItems>())
    else {
        return;
    };
    let want: Vec<&'static str> = PARTITION_ITEMS
        .iter()
        .flatten()
        .copied()
        .filter(|id| visible.get(*id).copied().unwrap_or(true))
        .collect();
    let mut shown = pm.shown.lock().unwrap();
    if *shown == want {
        return;
    }
    while let Ok(Some(_)) = pm.menu.remove_at(0) {}
    // A separator only between two groups that both show something.
    let mut pending_separator = false;
    let mut any = false;
    for entry in PARTITION_ITEMS {
        match entry {
            None => pending_separator = any,
            Some(id) if want.contains(&id) => {
                if pending_separator {
                    let _ = pm.menu.append(&pm.separator);
                    pending_separator = false;
                }
                if let Some(i) = items.0.get(id) {
                    let _ = pm.menu.append(i);
                    any = true;
                }
            }
            Some(_) => {}
        }
    }
    *shown = want;
}
