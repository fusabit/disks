//! Protected-disk rules.
//!
//! A disk is protected — refused for any change — when it is internal, when
//! it is the boot disk, when it holds a mounted macOS system volume, or when
//! we cannot tell where it is connected. There is no override yet; when one
//! is added it must be explicit and documented.

use serde::Serialize;

use crate::model::{Disk, Location};

/// Why a disk is protected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum ProtectionReason {
    /// The OS marks the disk as internal.
    Internal,
    /// The OS did not report whether the disk is internal or external.
    LocationUnknown,
    /// A volume on this disk is mounted at `/`.
    BootDisk,
    /// A macOS system volume (`/System/Volumes/...`) is mounted from it.
    SystemVolumeMounted {
        #[serde(rename = "mountPoint")]
        mount_point: String,
    },
}

/// Result of assessing a disk. Empty `reasons` means changes are allowed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Protection {
    pub is_protected: bool,
    pub reasons: Vec<ProtectionReason>,
}

impl Protection {
    fn from_reasons(reasons: Vec<ProtectionReason>) -> Self {
        Protection {
            is_protected: !reasons.is_empty(),
            reasons,
        }
    }
}

fn is_system_mount(mount_point: &str) -> bool {
    mount_point == "/System/Volumes" || mount_point.starts_with("/System/Volumes/")
}

/// Decide whether `disk` must be protected. Ignores `disk.protection`.
pub fn assess(disk: &Disk) -> Protection {
    let mut reasons = Vec::new();

    match disk.location {
        // On Windows only partitions are locked (`Partition::locked`,
        // `Disk::table_locked`): internal disks can be changed.
        Location::Internal if disk.is_windows() => {}
        Location::Internal => reasons.push(ProtectionReason::Internal),
        Location::Unknown => reasons.push(ProtectionReason::LocationUnknown),
        Location::External => {}
    }

    let mut boot = false;
    for mount in disk.mount_points() {
        if mount == "/" {
            boot = true;
        } else if is_system_mount(mount) {
            let reason = ProtectionReason::SystemVolumeMounted {
                mount_point: mount.to_string(),
            };
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
    }
    if boot {
        reasons.insert(0, ProtectionReason::BootDisk);
    }

    Protection::from_reasons(reasons)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    fn partition(id: &str, mount: Option<&str>) -> Partition {
        Partition {
            id: id.into(),
            offset: None,
            size: 100,
            type_name: None,
            filesystem: None,
            fs: crate::FsKind::Unknown,
            display_name: String::new(),
            volume_name: None,
            mount_point: mount.map(Into::into),
            free_space: None,
            fs_block_size: None,
            apfs_container: None,
            resize_limits: None,
            details_need_admin: false,
            has_files: None,
            locked: None,
        }
    }

    fn external_disk(partitions: Vec<Partition>) -> Disk {
        Disk {
            id: "disk4".into(),
            device_node: "/dev/disk4".into(),
            size: 1000,
            media_name: Some("USB Stick".into()),
            scheme: PartitionScheme::Gpt,
            bus: Some("USB".into()),
            location: Location::External,
            is_virtual: false,
            image_path: None,
            removable: true,
            ejectable: true,
            block_size: Some(512),
            partitions,
            protection: Protection::default(),
            table_locked: None,
        }
    }

    fn apfs_partition(id: &str, volume_mounts: &[Option<&str>]) -> Partition {
        let mut p = partition(id, None);
        p.apfs_container = Some(ApfsContainer {
            id: "disk5".into(),
            size: 100,
            physical_stores: vec![id.into()],
            volumes: volume_mounts
                .iter()
                .enumerate()
                .map(|(i, m)| ApfsVolume {
                    id: format!("disk5s{}", i + 1),
                    name: None,
                    mount_point: m.map(Into::into),
                    capacity_in_use: None,
                    os_internal: false,
                })
                .collect(),
        });
        p
    }

    #[test]
    fn plain_external_disk_is_not_protected() {
        let d = external_disk(vec![
            partition("disk4s1", None),
            partition("disk4s2", Some("/Volumes/BACKUP")),
        ]);
        let p = assess(&d);
        assert!(!p.is_protected);
        assert!(p.reasons.is_empty());
    }

    #[test]
    fn internal_disk_is_refused() {
        let mut d = external_disk(vec![]);
        d.location = Location::Internal;
        let p = assess(&d);
        assert!(p.is_protected);
        assert_eq!(p.reasons, vec![ProtectionReason::Internal]);
    }

    #[test]
    fn unknown_location_is_refused() {
        let mut d = external_disk(vec![]);
        d.location = Location::Unknown;
        let p = assess(&d);
        assert!(p.is_protected);
        assert_eq!(p.reasons, vec![ProtectionReason::LocationUnknown]);
    }

    #[test]
    fn boot_disk_is_refused_even_when_external() {
        // e.g. macOS booted from an external SSD
        let d = external_disk(vec![
            partition("disk4s1", None),
            apfs_partition("disk4s2", &[Some("/")]),
        ]);
        let p = assess(&d);
        assert!(p.is_protected);
        assert_eq!(p.reasons, vec![ProtectionReason::BootDisk]);
    }

    #[test]
    fn mounted_system_volume_is_refused() {
        let d = external_disk(vec![apfs_partition(
            "disk4s2",
            &[
                Some("/System/Volumes/Data"),
                Some("/System/Volumes/Preboot"),
                None,
            ],
        )]);
        let p = assess(&d);
        assert!(p.is_protected);
        assert_eq!(
            p.reasons,
            vec![
                ProtectionReason::SystemVolumeMounted {
                    mount_point: "/System/Volumes/Data".into()
                },
                ProtectionReason::SystemVolumeMounted {
                    mount_point: "/System/Volumes/Preboot".into()
                },
            ]
        );
    }

    #[test]
    fn lookalike_paths_are_not_system_volumes() {
        let d = external_disk(vec![
            partition("disk4s1", Some("/Volumes/System")),
            partition("disk4s2", Some("/System/VolumesX")),
        ]);
        assert!(!assess(&d).is_protected);
    }

    #[test]
    fn internal_boot_disk_lists_every_reason() {
        let mut d = external_disk(vec![apfs_partition(
            "disk4s2",
            &[Some("/"), Some("/System/Volumes/Data")],
        )]);
        d.location = Location::Internal;
        let p = assess(&d);
        assert_eq!(
            p.reasons,
            vec![
                ProtectionReason::BootDisk,
                ProtectionReason::Internal,
                ProtectionReason::SystemVolumeMounted {
                    mount_point: "/System/Volumes/Data".into()
                },
            ]
        );
    }

    fn disk_image(partitions: Vec<Partition>) -> Disk {
        let mut d = external_disk(partitions);
        d.media_name = Some("Disk Image".into());
        d.bus = Some("Disk Image".into());
        d.is_virtual = true;
        d.removable = false;
        d
    }

    #[test]
    fn external_disk_image_is_not_protected() {
        // What scripts/make-test-disk.sh produces.
        let d = disk_image(vec![
            apfs_partition("disk5s1", &[Some("/Volumes/Test APFS")]),
            partition("disk5s2", Some("/Volumes/Test exFAT")),
        ]);
        assert!(!assess(&d).is_protected);
    }

    #[test]
    fn disk_images_get_no_exemption() {
        // Being virtual never lifts a protection: an image that macOS calls
        // internal, that we cannot place, or that holds the running system
        // is refused like any physical disk.
        let mut d = disk_image(vec![]);
        d.location = Location::Internal;
        assert_eq!(assess(&d).reasons, vec![ProtectionReason::Internal]);

        d.location = Location::Unknown;
        assert_eq!(assess(&d).reasons, vec![ProtectionReason::LocationUnknown]);

        let d = disk_image(vec![apfs_partition(
            "disk5s1",
            &[Some("/"), Some("/System/Volumes/Data")],
        )]);
        let p = assess(&d);
        assert!(p.is_protected);
        assert_eq!(p.reasons[0], ProtectionReason::BootDisk);
    }

    #[test]
    fn physical_internal_disk_stays_locked_whatever_else_is_true() {
        let mut d = external_disk(vec![partition("disk0s2", Some("/Volumes/Spare"))]);
        d.location = Location::Internal;
        d.removable = true;
        d.ejectable = true;
        d.bus = Some("USB".into());
        assert!(assess(&d).is_protected);
    }

    #[test]
    fn windows_locks_partitions_not_internal_disks() {
        // Windows: only what Windows needs is locked, per partition
        // (`Partition::locked`, set by the Windows platform layer).
        let mut d = external_disk(vec![]);
        d.id = "PhysicalDrive1".into();
        d.device_node = r"\\.\PhysicalDrive1".into();
        d.location = Location::Internal;
        assert!(d.is_windows());
        assert!(!assess(&d).is_protected);
        d.location = Location::Unknown;
        assert_eq!(assess(&d).reasons, vec![ProtectionReason::LocationUnknown]);
    }
}
