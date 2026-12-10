//! Turn parsed diskutil output into the platform-independent model.
//! Pure functions: no commands are run here.

use std::collections::{HashMap, HashSet};

use fusabit_core::{
    assess, partition_display_name, ApfsContainer, ApfsVolume, Disk, FsKind, Inventory, Location,
    Partition, PartitionScheme, Protection,
};

use super::plist_types::{DiskutilInfo, DiskutilList, ListApfsVolume, ListDisk};

/// diskutil reports "no value" as an empty string; treat it as absent.
fn non_empty(s: &Option<String>) -> Option<String> {
    s.as_ref().filter(|v| !v.trim().is_empty()).cloned()
}

fn scheme_from_content(content: Option<&str>) -> PartitionScheme {
    match content.map(str::trim) {
        Some("GUID_partition_scheme") => PartitionScheme::Gpt,
        Some("FDisk_partition_scheme") => PartitionScheme::Mbr,
        Some("Apple_partition_scheme") => PartitionScheme::ApplePartitionMap,
        None | Some("") => PartitionScheme::None,
        Some(other) => PartitionScheme::Other(other.to_string()),
    }
}

/// Device identifiers for which `diskutil info` should be fetched: every
/// physical whole disk and its partitions. Volumes inside APFS containers
/// are fully described by `diskutil list`.
pub fn ids_needing_info(list: &DiskutilList) -> Vec<String> {
    list.all_disks_and_partitions
        .iter()
        .filter(|d| !d.is_apfs_container())
        .flat_map(|d| {
            std::iter::once(d.device_identifier.clone())
                .chain(d.partitions.iter().map(|p| p.device_identifier.clone()))
        })
        .collect()
}

fn build_container(entry: &ListDisk) -> ApfsContainer {
    // Snapshots mounted on behalf of a volume (e.g. the sealed system
    // snapshot at `/`) also appear as their own entries; fold them into
    // their volume instead of listing them twice.
    let snapshot_ids: HashSet<&str> = entry
        .apfs_volumes
        .iter()
        .flat_map(|v| v.mounted_snapshots.iter())
        .filter_map(|s| s.snapshot_bsd.as_deref())
        .collect();

    let volumes = entry
        .apfs_volumes
        .iter()
        .filter(|v| !snapshot_ids.contains(v.device_identifier.as_str()))
        .map(build_volume)
        .collect();

    ApfsContainer {
        id: entry.device_identifier.clone(),
        size: entry.size,
        physical_stores: entry
            .apfs_physical_stores
            .iter()
            .map(|s| s.device_identifier.clone())
            .collect(),
        volumes,
    }
}

fn build_volume(v: &ListApfsVolume) -> ApfsVolume {
    let mount_point = non_empty(&v.mount_point).or_else(|| {
        v.mounted_snapshots
            .iter()
            .find_map(|s| non_empty(&s.snapshot_mount_point))
    });
    ApfsVolume {
        id: v.device_identifier.clone(),
        name: non_empty(&v.volume_name),
        mount_point,
        capacity_in_use: v.capacity_in_use,
        os_internal: v.os_internal,
    }
}

/// Free space is only meaningful for a mounted file system; diskutil
/// reports 0 for anything else.
fn free_space_of(info: Option<&DiskutilInfo>, mount_point: &Option<String>) -> Option<u64> {
    mount_point.as_ref()?;
    info.and_then(|i| i.free_space).filter(|&f| f > 0)
}

fn filesystem_of(info: Option<&DiskutilInfo>) -> Option<String> {
    info.and_then(|i| {
        non_empty(&i.filesystem_user_visible_name).or_else(|| non_empty(&i.filesystem_name))
    })
}

/// Build a partition, deriving its neutral file-system kind and the name
/// shown first in the UI.
#[allow(clippy::too_many_arguments)]
fn new_partition(
    id: String,
    offset: Option<u64>,
    size: u64,
    type_name: Option<String>,
    filesystem: Option<String>,
    volume_name: Option<String>,
    free_space: Option<u64>,
    mount_point: Option<String>,
    apfs_container: Option<ApfsContainer>,
) -> Partition {
    let fs = FsKind::classify(type_name.as_deref(), filesystem.as_deref());
    let mut p = Partition {
        id,
        offset,
        size,
        type_name,
        filesystem,
        fs,
        display_name: String::new(),
        volume_name,
        mount_point,
        free_space,
        fs_block_size: None,
        apfs_container,
        resize_limits: None,
        details_need_admin: false,
        has_files: None,
        locked: None,
    };
    p.display_name = partition_display_name(&p);
    p
}

/// Combine `diskutil list` with per-device `diskutil info` results.
///
/// Missing `info` entries are tolerated; the affected disk then gets
/// `Location::Unknown`, which makes it protected.
pub fn build_inventory(
    list: &DiskutilList,
    infos: &HashMap<String, DiskutilInfo>,
    image_paths: &HashMap<String, String>,
) -> Inventory {
    let mut containers: HashMap<String, ApfsContainer> = HashMap::new();
    let mut container_order: Vec<String> = Vec::new();
    for entry in list
        .all_disks_and_partitions
        .iter()
        .filter(|d| d.is_apfs_container())
    {
        let c = build_container(entry);
        for store in &c.physical_stores {
            container_order.push(store.clone());
            containers.insert(store.clone(), c.clone());
        }
    }
    let mut attached: HashSet<String> = HashSet::new();

    let mut disks = Vec::new();
    for entry in list
        .all_disks_and_partitions
        .iter()
        .filter(|d| !d.is_apfs_container())
    {
        let info = infos.get(&entry.device_identifier);

        let mut partitions: Vec<Partition> = entry
            .partitions
            .iter()
            .map(|p| {
                let pinfo = infos.get(&p.device_identifier);
                let container = containers.get(&p.device_identifier).cloned();
                if let Some(c) = &container {
                    attached.insert(c.id.clone());
                }
                let filesystem =
                    filesystem_of(pinfo).or_else(|| container.as_ref().map(|_| "APFS".to_string()));
                let mount_point = non_empty(&p.mount_point)
                    .or_else(|| pinfo.and_then(|i| non_empty(&i.mount_point)));
                new_partition(
                    p.device_identifier.clone(),
                    pinfo.and_then(|i| i.partition_offset),
                    p.size,
                    non_empty(&p.content),
                    filesystem,
                    non_empty(&p.volume_name)
                        .or_else(|| pinfo.and_then(|i| non_empty(&i.volume_name))),
                    free_space_of(pinfo, &mount_point),
                    mount_point,
                    container,
                )
            })
            .collect();

        // `diskutil list` leaves the content empty for a GPT without
        // partitions, or even names another scheme for it
        // ("Apple_partition_scheme" for a GPT just written on a disk image,
        // seen after FAT16 was on it); `diskutil info` names the table that
        // is there. With partitions, the list's content is used.
        let list_content = non_empty(&entry.content);
        let info_content = info.and_then(|i| non_empty(&i.content));
        let mut scheme = scheme_from_content(
            if partitions.is_empty() {
                info_content.or(list_content)
            } else {
                list_content.or(info_content)
            }
            .as_deref(),
        );
        // A file system directly on the whole disk (no partition table).
        let whole_disk_volume = non_empty(&entry.volume_name).is_some()
            || non_empty(&entry.mount_point).is_some()
            || filesystem_of(info).is_some();
        if partitions.is_empty() && whole_disk_volume {
            if let PartitionScheme::Other(_) = scheme {
                scheme = PartitionScheme::None;
            }
            let mount_point = non_empty(&entry.mount_point)
                .or_else(|| info.and_then(|i| non_empty(&i.mount_point)));
            partitions.push(new_partition(
                entry.device_identifier.clone(),
                Some(0),
                entry.size,
                non_empty(&entry.content),
                filesystem_of(info),
                non_empty(&entry.volume_name)
                    .or_else(|| info.and_then(|i| non_empty(&i.volume_name))),
                free_space_of(info, &mount_point),
                mount_point,
                containers.get(&entry.device_identifier).cloned(),
            ));
            if let Some(c) = containers.get(&entry.device_identifier) {
                attached.insert(c.id.clone());
            }
        }

        let bus = info.and_then(|i| non_empty(&i.bus_protocol));
        let location = match info.and_then(|i| i.internal) {
            Some(true) => Location::Internal,
            Some(false) => Location::External,
            None => Location::Unknown,
        };
        let is_virtual = info
            .and_then(|i| i.virtual_or_physical.as_deref())
            .is_some_and(|v| v.eq_ignore_ascii_case("virtual"))
            || bus.as_deref() == Some("Disk Image");

        let mut disk = Disk {
            id: entry.device_identifier.clone(),
            device_node: info
                .and_then(|i| non_empty(&i.device_node))
                .unwrap_or_else(|| format!("/dev/{}", entry.device_identifier)),
            size: entry.size,
            media_name: info.and_then(|i| non_empty(&i.media_name)),
            scheme,
            bus,
            location,
            is_virtual,
            image_path: image_paths.get(&entry.device_identifier).cloned(),
            removable: info.and_then(|i| i.removable_media).unwrap_or(false),
            ejectable: info.and_then(|i| i.ejectable).unwrap_or(false),
            block_size: info.and_then(|i| i.device_block_size),
            partitions,
            protection: Protection::default(),
            table_locked: None,
        };
        disk.protection = assess(&disk);
        disks.push(disk);
    }

    let mut seen = HashSet::new();
    let unattached_containers = container_order
        .iter()
        .filter_map(|store| containers.get(store))
        .filter(|c| !attached.contains(&c.id) && seen.insert(c.id.clone()))
        .cloned()
        .collect();

    Inventory {
        disks,
        unattached_containers,
        details_pending: false,
    }
}

/// Whether the device node `from` ("/dev/disk4s1", or a snapshot of it,
/// "/dev/disk4s1s1") is the device `id` ("disk4s1").
fn mounted_from(from: &str, id: &str) -> bool {
    let Some(rest) = from.strip_prefix("/dev/").and_then(|d| d.strip_prefix(id)) else {
        return false;
    };
    rest.is_empty()
        || rest
            .strip_prefix('s')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Takes the mount state of every partition and APFS volume from the
/// kernel's mount table: `(device node, mount point, free bytes)`.
/// `diskutil` does not always report it (an exFAT volume it had not
/// probed again), and the kernel's table is right for every file system.
/// A mount point the table does not have is gone; free space is filled in
/// where it was unknown. Pure; the caller reads the table.
pub fn apply_mount_table(inv: &mut Inventory, table: &[(String, String, u64, u64)]) {
    let find = |id: &str| table.iter().find(|(from, ..)| mounted_from(from, id));
    for d in &mut inv.disks {
        for p in &mut d.partitions {
            match &mut p.apfs_container {
                Some(c) => {
                    for v in &mut c.volumes {
                        v.mount_point = find(&v.id).map(|(_, on, ..)| on.clone());
                    }
                }
                None => match find(&p.id) {
                    Some((_, on, free, block)) => {
                        p.mount_point = Some(on.clone());
                        p.free_space = p.free_space.or(Some((*free).min(p.size)));
                        p.fs_block_size = (*block > 0).then_some(*block);
                    }
                    None => {
                        p.mount_point = None;
                        p.fs_block_size = None;
                    }
                },
            }
        }
    }
    for c in &mut inv.unattached_containers {
        for v in &mut c.volumes {
            v.mount_point = find(&v.id).map(|(_, on, ..)| on.clone());
        }
    }
}
