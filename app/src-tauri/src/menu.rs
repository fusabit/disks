//! The menu bar. Item clicks are forwarded to the UI as "menu" events; the
//! UI enables and disables the Disk and Partition items to match the
//! selection (see `set_menu_state`).

use std::collections::HashMap;

use std::sync::Mutex;

use tauri::menu::{Menu, MenuItem, MenuItemBuilder, PredefinedMenuItem, Submenu, SubmenuBuilder};
use tauri::{AppHandle, Manager, Runtime, Wry};

pub const ABOUT: &str = "about";

/// Items whose enabled state follows the selection.
pub const ACTION_ITEMS: [(&str, &str, Option<&str>); 12] = [
    ("undo", "Undo", Some("CmdOrCtrl+Z")),
    ("disk.new-table", "New Partition Table…", None),
    ("disk.check", "Check Disk for Errors", None),
    ("disk.eject", "Eject", Some("CmdOrCtrl+E")),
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

/// The Disk menu, in order (`None`: a separator). Eject is left out for
/// the internal disk.
const DISK_ITEMS: [Option<&str>; 6] = [
    Some("disk.new-table"),
    Some("disk.check"),
    None,
    Some("disk.eject"),
    None,
    Some("refresh"),
];

/// A submenu whose items can be left out, and the items it shows now.
struct ShownMenu {
    menu: Submenu<Wry>,
    layout: &'static [Option<&'static str>],
    separators: Vec<PredefinedMenuItem<Wry>>,
    shown: Mutex<Vec<&'static str>>,
}

/// The Disk and Partition submenus.
pub struct ShownMenus(Vec<ShownMenu>);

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
    let shown_menu =
        |title: &str, layout: &'static [Option<&'static str>]| -> tauri::Result<ShownMenu> {
            let mut separators = Vec::new();
            let mut b = SubmenuBuilder::new(app, title);
            for entry in layout {
                b = match entry {
                    Some(id) => b.item(&get(id)),
                    None => {
                        let s = PredefinedMenuItem::separator(app)?;
                        let b = b.item(&s);
                        separators.push(s);
                        b
                    }
                };
            }
            Ok(ShownMenu {
                menu: b.build()?,
                layout,
                separators,
                shown: Mutex::new(layout.iter().flatten().copied().collect()),
            })
        };
    let disk_menu = shown_menu("Disk", &DISK_ITEMS)?;
    let partition_menu = shown_menu("Partition", &PARTITION_ITEMS)?;
    let disk = disk_menu.menu.clone();
    let partition = partition_menu.menu.clone();
    let window = SubmenuBuilder::new(app, "Window")
        .item(&PredefinedMenuItem::minimize(app, None)?)
        .item(&PredefinedMenuItem::maximize(app, None)?)
        .separator()
        .item(&PredefinedMenuItem::close_window(app, None)?)
        .build()?;

    app.manage(ShownMenus(vec![disk_menu, partition_menu]));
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

/// Shows only the Disk and Partition items marked visible (missing ones
/// stay shown): an operation the selected partition's file system doesn't
/// support is not in the menu at all, nor Eject for the internal disk. A
/// submenu is rebuilt only when its set changes.
pub fn set_visible(app: &AppHandle, visible: &HashMap<String, bool>) {
    let (Some(menus), Some(items)) = (app.try_state::<ShownMenus>(), app.try_state::<MenuItems>())
    else {
        return;
    };
    for m in &menus.0 {
        let want: Vec<&'static str> = m
            .layout
            .iter()
            .flatten()
            .copied()
            .filter(|id| visible.get(*id).copied().unwrap_or(true))
            .collect();
        let mut shown = m.shown.lock().unwrap();
        if *shown == want {
            continue;
        }
        while let Ok(Some(_)) = m.menu.remove_at(0) {}
        // A separator only between two groups that both show something.
        let mut pending_separator = None;
        let mut any = false;
        let mut sep = 0;
        for entry in m.layout {
            match entry {
                None => {
                    if any {
                        pending_separator = m.separators.get(sep);
                    }
                    sep += 1;
                }
                Some(id) if want.contains(id) => {
                    if let Some(s) = pending_separator.take() {
                        let _ = m.menu.append(s);
                    }
                    if let Some(i) = items.0.get(*id) {
                        let _ = m.menu.append(i);
                        any = true;
                    }
                }
                Some(_) => {}
            }
        }
        *shown = want;
    }
}
