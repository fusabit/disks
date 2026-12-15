//! Platform-independent description of disks, partitions and volumes.
//!
//! Platform crates build these values from OS tools; the UI only displays
//! them. All sizes are in bytes.

use serde::{Deserialize, Serialize};

use crate::fs_kind::FsKind;
use crate::safety::Protection;

/// Everything discovered in one scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    /// Physical (or disk-image) whole disks, in the order the OS reports them.
    pub disks: Vec<Disk>,
    /// APFS containers whose physical store was not found on any listed disk.
    /// Kept so that nothing the OS reports is silently hidden.
    pub unattached_containers: Vec<ApfsContainer>,
    /// True for a quick first scan that has the layout but not yet the
    /// per-device details. Every disk is then protected (location unknown)
    /// until the full scan arrives.
    pub details_pending: bool,
}

/// Where a disk is connected, as reported by the OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Location {
    Internal,
    External,
    /// The OS did not say. Treated as protected (fail safe).
    Unknown,
}

/// Partition table type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind", content = "raw")]
pub enum PartitionScheme {
    Gpt,
    Mbr,
    ApplePartitionMap,
    /// No partition table: a file system spans the whole disk, or the disk
    /// is blank.
    None,
    /// Something we do not recognise; the raw OS string is kept.
    Other(String),
}

/// A whole disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Disk {
    /// OS identifier, e.g. `disk4`.
    pub id: String,
    /// Device path, e.g. `/dev/disk4`.
    pub device_node: String,
    pub size: u64,
    /// Model name reported by the device, if any.
    pub media_name: Option<String>,
    pub scheme: PartitionScheme,
    /// Bus, e.g. `USB`, `Apple Fabric`, `Disk Image`.
    pub bus: Option<String>,
    pub location: Location,
    /// True for disk images and other virtual devices.
    pub is_virtual: bool,
    /// For an attached disk image: the image file it comes from.
    pub image_path: Option<String>,
    pub removable: bool,
    pub ejectable: bool,
    pub block_size: Option<u64>,
    /// Partitions in table order. When `scheme` is `None` and the disk holds
    /// a file system, this contains one entry describing the whole disk.
    pub partitions: Vec<Partition>,
    /// Whether this disk must be refused for changes, and why.
    pub protection: Protection,
    /// Why its partition table must never be replaced (and the partition
    /// map not repaired), when the disk itself is not protected but holds
    /// locked partitions (Windows: the disk Windows runs from). Always
    /// `None` on macOS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_locked: Option<String>,
}

/// One entry of a partition table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Partition {
    /// OS identifier, e.g. `disk4s2`.
    pub id: String,
    /// Byte offset from the start of the disk, when the OS reports it.
    pub offset: Option<u64>,
    pub size: u64,
    /// Partition type as reported by the OS, e.g. `EFI`, `Apple_APFS`,
    /// `Microsoft Basic Data`, `Linux Filesystem`.
    pub type_name: Option<String>,
    /// File system name as reported by the OS, e.g. `ExFAT`, `MS-DOS (FAT32)`.
    pub filesystem: Option<String>,
    /// Neutral file-system family, from [`FsKind::classify`]. The UI shows
    /// its label instead of the raw strings above.
    pub fs: FsKind,
    /// Name shown first in the UI: the partition's own name
    /// ([`Partition::label`]), or "No name" for every file system. See
    /// [`crate::partition_display_name`].
    pub display_name: String,
    pub volume_name: Option<String>,
    pub mount_point: Option<String>,
    /// Free bytes in the file system, when it is mounted and the OS reports
    /// it. `None` means unknown, not "full".
    pub free_space: Option<u64>,
    /// The mounted file system's allocation block size (`statfs`
    /// `f_bsize`; for FAT its cluster size), read without administrator
    /// rights. `None` when it is not mounted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_block_size: Option<u64>,
    /// Set when this partition is the physical store of an APFS container.
    pub apfs_container: Option<ApfsContainer>,
    /// Resize limits reported by the OS, for file systems it can resize.
    pub resize_limits: Option<ResizeLimits>,
    /// The partition could not be read without administrator rights (a
    /// physical disk), so its file system, space in use and resize limits
    /// are not known exactly. The app never asks for them: it estimates
    /// them from what macOS reports (`probe::estimated_limits`), and the
    /// helper reads the real ones, as root, when Apply runs.
    pub details_need_admin: bool,
    /// Whether the file system holds files or folders of its own
    /// (`alloc::has_files`; what macOS or Windows add by themselves does
    /// not count). `None`: unknown. Only a partition known to have none is
    /// offered "Recreate empty".
    pub has_files: Option<bool>,
    /// Why this partition must never be changed, when it must not (Windows:
    /// the partition Windows runs from and those it needs to start, see
    /// `platform::windows::protection`). Nothing may delete, format,
    /// rename, repair, resize or move it, and nothing may overlap it.
    /// Always `None` on macOS, where whole disks are protected instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<String>,
}

/// What the OS says about resizing a partition, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResizeLimits {
    /// Smallest size the file system can shrink to (its used space).
    pub min: u64,
    /// Largest size the partition map allows (into following free space).
    pub max: u64,
    /// The file system's own smallest size, read from the partition (FAT:
    /// from its boot sector, `probe::fat_smallest`). `None`: the shared
    /// smallest size of its file system (`ops::smallest_size`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smallest: Option<u64>,
    /// Its size can't change, only where it is (FAT with clusters smaller
    /// than fatresize supports): moved at its size, like exFAT.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub move_only: bool,
    /// FAT's cluster size, when known: the reason a FAT can only move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_size: Option<u64>,
    /// Estimated from what macOS reports without administrator rights
    /// (`probe::estimated_limits`); the helper checks the real limits at
    /// Apply and refuses the step, before writing, if they don't allow it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub estimated: bool,
}

/// An APFS container and the volumes inside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApfsContainer {
    /// Synthesised disk identifier, e.g. `disk3`.
    pub id: String,
    pub size: u64,
    /// Partitions backing this container, e.g. `["disk0s2"]`.
    pub physical_stores: Vec<String>,
    pub volumes: Vec<ApfsVolume>,
}

/// A volume inside an APFS container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApfsVolume {
    pub id: String,
    pub name: Option<String>,
    /// Where the volume (or its mounted snapshot) is mounted.
    pub mount_point: Option<String>,
    pub capacity_in_use: Option<u64>,
    /// macOS-internal helper volume (Preboot, Recovery, ...).
    pub os_internal: bool,
}

impl Partition {
    /// The partition's own name, whatever its file system: its volume
    /// label, or for an APFS container the name of its first volume that
    /// is not one of macOS's own (Preboot, Recovery, VM…), the one
    /// Rename changes. `None` when it has none ("NO NAME" is how FAT
    /// says it has none).
    pub fn label(&self) -> Option<&str> {
        let own = match &self.apfs_container {
            Some(_) => self.renamable_volume().and_then(|v| v.name.as_deref()),
            None => self.volume_name.as_deref(),
        };
        own.map(str::trim)
            .filter(|n| !n.is_empty())
            .filter(|n| !(*n == "NO NAME" && crate::commands::is_fat(self.fs)))
    }

    /// For an APFS container: the volume whose name is the partition's
    /// (its first volume that is not one of macOS's own).
    pub fn renamable_volume(&self) -> Option<&ApfsVolume> {
        let c = self.apfs_container.as_ref()?;
        c.volumes
            .iter()
            .find(|v| !v.os_internal)
            .or_else(|| c.volumes.first())
    }

    /// Bytes in use, when the free space is known. Never underflows.
    pub fn used_space(&self) -> Option<u64> {
        self.free_space.map(|free| self.size.saturating_sub(free))
    }
}

impl ApfsContainer {
    /// Bytes used by all volumes together. Volumes share the container's
    /// space, so this is what is actually taken from it.
    pub fn used_space(&self) -> u64 {
        self.volumes.iter().filter_map(|v| v.capacity_in_use).sum()
    }
}

impl Disk {
    /// A disk Windows reports (`\\.\PhysicalDriveN`). Windows protects
    /// partitions, not whole internal disks (`safety::assess`).
    pub fn is_windows(&self) -> bool {
        self.device_node.starts_with(r"\\.\")
    }

    /// The operating system that reported this disk, for messages: never
    /// "macOS" in what Windows users read.
    pub fn os_name(&self) -> &'static str {
        if self.is_windows() {
            "Windows"
        } else {
            "macOS"
        }
    }

    /// All mount points on this disk, including volumes inside APFS
    /// containers stored on its partitions.
    pub fn mount_points(&self) -> impl Iterator<Item = &str> {
        self.partitions.iter().flat_map(|p| {
            p.mount_point.as_deref().into_iter().chain(
                p.apfs_container
                    .iter()
                    .flat_map(|c| c.volumes.iter())
                    .filter_map(|v| v.mount_point.as_deref()),
            )
        })
    }

    /// Bytes not covered by any listed partition (unallocated space, GPT
    /// headers, alignment gaps). Approximate: partition offsets are not
    /// known at this stage.
    pub fn unpartitioned_bytes(&self) -> u64 {
        let used: u64 = self.partitions.iter().map(|p| p.size).sum();
        self.size.saturating_sub(used)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(id: &str, size: u64, mount: Option<&str>) -> Partition {
        Partition {
            id: id.into(),
            offset: None,
            size,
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

    fn disk(partitions: Vec<Partition>) -> Disk {
        Disk {
            id: "disk9".into(),
            device_node: "/dev/disk9".into(),
            size: 1000,
            media_name: None,
            scheme: PartitionScheme::Gpt,
            bus: None,
            location: Location::External,
            is_virtual: false,
            image_path: None,
            removable: false,
            ejectable: true,
            block_size: Some(512),
            partitions,
            protection: Protection::default(),
            table_locked: None,
        }
    }

    #[test]
    fn mount_points_include_apfs_volumes() {
        let mut p2 = part("disk9s2", 600, None);
        p2.apfs_container = Some(ApfsContainer {
            id: "disk10".into(),
            size: 600,
            physical_stores: vec!["disk9s2".into()],
            volumes: vec![
                ApfsVolume {
                    id: "disk10s1".into(),
                    name: Some("Data".into()),
                    mount_point: Some("/Volumes/Data".into()),
                    capacity_in_use: Some(10),
                    os_internal: false,
                },
                ApfsVolume {
                    id: "disk10s2".into(),
                    name: Some("Unmounted".into()),
                    mount_point: None,
                    capacity_in_use: None,
                    os_internal: false,
                },
            ],
        });
        let d = disk(vec![part("disk9s1", 200, Some("/Volumes/EFI")), p2]);
        let mounts: Vec<_> = d.mount_points().collect();
        assert_eq!(mounts, vec!["/Volumes/EFI", "/Volumes/Data"]);
    }

    #[test]
    fn unpartitioned_bytes_never_underflows() {
        let d = disk(vec![part("disk9s1", 700, None), part("disk9s2", 200, None)]);
        assert_eq!(d.unpartitioned_bytes(), 100);
        let over = disk(vec![part("disk9s1", 5000, None)]);
        assert_eq!(over.unpartitioned_bytes(), 0);
    }

    #[test]
    fn used_space_needs_known_free_space() {
        let mut p = part("disk9s1", 1000, Some("/Volumes/X"));
        assert_eq!(p.used_space(), None);
        p.free_space = Some(250);
        assert_eq!(p.used_space(), Some(750));
        p.free_space = Some(5000); // bogus OS value: clamp, don't underflow
        assert_eq!(p.used_space(), Some(0));
    }

    #[test]
    fn container_used_space_sums_volumes() {
        let c = ApfsContainer {
            id: "disk10".into(),
            size: 1000,
            physical_stores: vec!["disk9s2".into()],
            volumes: vec![
                ApfsVolume {
                    id: "disk10s1".into(),
                    name: None,
                    mount_point: None,
                    capacity_in_use: Some(300),
                    os_internal: false,
                },
                ApfsVolume {
                    id: "disk10s2".into(),
                    name: None,
                    mount_point: None,
                    capacity_in_use: None,
                    os_internal: true,
                },
                ApfsVolume {
                    id: "disk10s3".into(),
                    name: None,
                    mount_point: None,
                    capacity_in_use: Some(20),
                    os_internal: true,
                },
            ],
        };
        assert_eq!(c.used_space(), 320);
    }

    #[test]
    fn serializes_to_camel_case_json() {
        let d = disk(vec![]);
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["deviceNode"], "/dev/disk9");
        assert_eq!(json["location"], "external");
        assert_eq!(json["scheme"]["kind"], "gpt");
        assert_eq!(json["protection"]["isProtected"], false);
    }
}
