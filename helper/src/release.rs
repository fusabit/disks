//! Eject a whole disk now, outside the queue (the app's Disk → Eject),
//! and find the apps that keep a volume busy. Not part of Apply: it runs
//! as the user, through `disk-io` (which refuses protected disks and,
//! with `FUSABIT_IMAGES_ONLY=1`, anything but disk images). Never forced.

use fusabit_core::ops::Policy;
use fusabit_core::{Inventory, Partition};

use crate::protocol::InUse;

/// Where a partition is mounted: its own mount point, or its APFS
/// container's volumes'.
pub fn mount_points(p: &Partition) -> Vec<String> {
    p.mount_point
        .iter()
        .cloned()
        .chain(
            p.apfs_container
                .iter()
                .flat_map(|c| c.volumes.iter().filter_map(|v| v.mount_point.clone())),
        )
        .collect()
}

/// The apps keeping these mount points busy (lsof), else the process
/// diskutil names in `text` ("dissented by"); empty when none is known.
pub fn apps_using(points: &[String], text: &str) -> Vec<String> {
    #[cfg(target_os = "macos")]
    let mut apps: Vec<String> = {
        let mut a: Vec<String> = points
            .iter()
            .flat_map(|m| fusabit_platform::macos::in_use::apps_using(m))
            .collect();
        if a.is_empty() {
            a.extend(fusabit_platform::macos::in_use::parse_dissenter(text));
        }
        a
    };
    #[cfg(not(target_os = "macos"))]
    let mut apps: Vec<String> = {
        let _ = (points, text);
        Vec::new()
    };
    apps.sort();
    apps.dedup();
    apps
}

/// Ejects `disk` (`commands::eject_disk`: every volume unmounted, the disk
/// or disk image detached), like Eject in Finder. `Ok(empty)`: ejected.
/// `Ok(in_use)`: apps keep it busy (per partition, or the process diskutil
/// named); nothing was forced. `Err`: refused or failed otherwise.
pub fn eject(inv: &Inventory, disk: &str, policy: Policy) -> Result<Vec<InUse>, String> {
    let mut d = inv
        .disks
        .iter()
        .find(|d| d.id == disk)
        .cloned()
        .ok_or_else(|| format!("{disk} is no longer connected."))?;
    d.protection = fusabit_core::assess(&d);
    if d.protection.is_protected {
        return Err(format!("{disk} is locked, so it is not ejected here."));
    }
    let cmd = fusabit_core::commands::eject_disk(&d)?;
    let Err(e) = fusabit_disk_io::tool::run(&cmd, &d, policy) else {
        return Ok(Vec::new());
    };
    let text = e.to_string();
    let mut in_use: Vec<InUse> = d
        .partitions
        .iter()
        .filter_map(|p| {
            let points = mount_points(p);
            if points.is_empty() {
                return None;
            }
            let apps = apps_using(&points, "");
            (!apps.is_empty()).then(|| InUse {
                partition: p.id.clone(),
                name: p.display_name.clone(),
                apps,
            })
        })
        .collect();
    if in_use.is_empty() {
        let apps = apps_using(&[], &text);
        if apps.is_empty() {
            return Err(text);
        }
        in_use.push(InUse {
            partition: d.id.clone(),
            name: d.media_name.clone().unwrap_or_else(|| d.id.clone()),
            apps,
        });
    }
    Ok(in_use)
}

/// Mounts or unmounts `partition` of `disk` now (`commands::mount_toggle`,
/// through `disk-io`, never forced). `Ok(empty)`: done. `Ok(in_use)`:
/// apps keep it busy (macOS names them). `Err`: refused or failed (on
/// Windows also "in use": Windows can't say which app).
pub fn set_mounted(
    inv: &Inventory,
    disk: &str,
    partition: &str,
    mount: bool,
    policy: Policy,
) -> Result<Vec<InUse>, String> {
    let mut d = inv
        .disks
        .iter()
        .find(|d| d.id == disk)
        .cloned()
        .ok_or_else(|| format!("{disk} is no longer connected."))?;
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
    let cmd = fusabit_core::commands::mount_toggle(&d, partition, mount)?;
    match fusabit_disk_io::tool::run(&cmd, &d, policy) {
        Ok(_) => Ok(Vec::new()),
        Err(e) if !mount => {
            let text = e.to_string();
            let apps = apps_using(&mount_points(&p), &text);
            if apps.is_empty() {
                return Err(text);
            }
            Ok(vec![InUse {
                partition: p.id.clone(),
                name: p.display_name.clone(),
                apps,
            }])
        }
        Err(e) => Err(e.to_string()),
    }
}
