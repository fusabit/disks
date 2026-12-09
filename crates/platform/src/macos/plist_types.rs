//! Serde mirrors of the parts of diskutil's plist output we use.
//! Unknown keys are ignored, missing ones default, so new macOS versions
//! adding or dropping keys do not break parsing.

use serde::Deserialize;

use super::Error;

/// `diskutil list -plist`
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DiskutilList {
    #[serde(rename = "AllDisksAndPartitions", default)]
    pub all_disks_and_partitions: Vec<ListDisk>,
    #[serde(rename = "WholeDisks", default)]
    pub whole_disks: Vec<String>,
}

/// One whole disk (physical or synthesised APFS container) in the list.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListDisk {
    #[serde(rename = "DeviceIdentifier")]
    pub device_identifier: String,
    #[serde(rename = "Content", default)]
    pub content: Option<String>,
    #[serde(rename = "Size", default)]
    pub size: u64,
    #[serde(rename = "VolumeName", default)]
    pub volume_name: Option<String>,
    #[serde(rename = "MountPoint", default)]
    pub mount_point: Option<String>,
    #[serde(rename = "Partitions", default)]
    pub partitions: Vec<ListPartition>,
    #[serde(rename = "APFSPhysicalStores", default)]
    pub apfs_physical_stores: Vec<StoreRef>,
    #[serde(rename = "APFSVolumes", default)]
    pub apfs_volumes: Vec<ListApfsVolume>,
}

impl ListDisk {
    pub fn is_apfs_container(&self) -> bool {
        !self.apfs_physical_stores.is_empty()
            || self.content.as_deref() == Some("Apple_APFS_Container")
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListPartition {
    #[serde(rename = "DeviceIdentifier")]
    pub device_identifier: String,
    #[serde(rename = "Content", default)]
    pub content: Option<String>,
    #[serde(rename = "Size", default)]
    pub size: u64,
    #[serde(rename = "VolumeName", default)]
    pub volume_name: Option<String>,
    #[serde(rename = "MountPoint", default)]
    pub mount_point: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct StoreRef {
    #[serde(rename = "DeviceIdentifier")]
    pub device_identifier: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListApfsVolume {
    #[serde(rename = "DeviceIdentifier")]
    pub device_identifier: String,
    #[serde(rename = "VolumeName", default)]
    pub volume_name: Option<String>,
    #[serde(rename = "MountPoint", default)]
    pub mount_point: Option<String>,
    #[serde(rename = "CapacityInUse", default)]
    pub capacity_in_use: Option<u64>,
    #[serde(rename = "OSInternal", default)]
    pub os_internal: bool,
    #[serde(rename = "MountedSnapshots", default)]
    pub mounted_snapshots: Vec<MountedSnapshot>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MountedSnapshot {
    #[serde(rename = "SnapshotBSD", default)]
    pub snapshot_bsd: Option<String>,
    #[serde(rename = "SnapshotMountPoint", default)]
    pub snapshot_mount_point: Option<String>,
}

/// `diskutil info -plist <id>`
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DiskutilInfo {
    #[serde(rename = "DeviceIdentifier")]
    pub device_identifier: String,
    #[serde(rename = "DeviceNode", default)]
    pub device_node: Option<String>,
    #[serde(rename = "Size", default)]
    pub size: Option<u64>,
    #[serde(rename = "Content", default)]
    pub content: Option<String>,
    #[serde(rename = "Internal", default)]
    pub internal: Option<bool>,
    #[serde(rename = "BusProtocol", default)]
    pub bus_protocol: Option<String>,
    #[serde(rename = "MediaName", default)]
    pub media_name: Option<String>,
    #[serde(rename = "VirtualOrPhysical", default)]
    pub virtual_or_physical: Option<String>,
    #[serde(rename = "RemovableMedia", default)]
    pub removable_media: Option<bool>,
    #[serde(rename = "Ejectable", default)]
    pub ejectable: Option<bool>,
    #[serde(rename = "DeviceBlockSize", default)]
    pub device_block_size: Option<u64>,
    #[serde(rename = "FilesystemName", default)]
    pub filesystem_name: Option<String>,
    #[serde(rename = "FilesystemUserVisibleName", default)]
    pub filesystem_user_visible_name: Option<String>,
    #[serde(rename = "VolumeName", default)]
    pub volume_name: Option<String>,
    #[serde(rename = "MountPoint", default)]
    pub mount_point: Option<String>,
    #[serde(rename = "PartitionMapPartitionOffset", default)]
    pub partition_offset: Option<u64>,
    #[serde(rename = "FreeSpace", default)]
    pub free_space: Option<u64>,
    #[serde(rename = "WholeDisk", default)]
    pub whole_disk: Option<bool>,
}

/// `hdiutil info -plist`: attached disk images.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HdiutilInfo {
    #[serde(default)]
    pub images: Vec<HdiutilImage>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HdiutilImage {
    #[serde(rename = "image-path", default)]
    pub image_path: Option<String>,
    #[serde(rename = "system-entities", default)]
    pub system_entities: Vec<HdiutilEntity>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HdiutilEntity {
    #[serde(rename = "dev-entry", default)]
    pub dev_entry: Option<String>,
}

impl HdiutilInfo {
    /// Whole-disk identifier (e.g. `disk5`) → image file path.
    pub fn image_paths(&self) -> std::collections::HashMap<String, String> {
        let mut out = std::collections::HashMap::new();
        for image in &self.images {
            let Some(path) = image.image_path.as_ref().filter(|p| !p.is_empty()) else {
                continue;
            };
            for e in &image.system_entities {
                let Some(id) = e.dev_entry.as_deref().and_then(|d| d.strip_prefix("/dev/")) else {
                    continue;
                };
                // Whole disks only: `disk5`, not `disk5s1`.
                if id
                    .strip_prefix("disk")
                    .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
                {
                    out.insert(id.to_string(), path.clone());
                }
            }
        }
        out
    }
}

pub fn parse_hdiutil_info(bytes: &[u8]) -> Result<HdiutilInfo, Error> {
    Ok(plist::from_bytes(bytes)?)
}

pub fn parse_list(bytes: &[u8]) -> Result<DiskutilList, Error> {
    Ok(plist::from_bytes(bytes)?)
}

pub fn parse_info(bytes: &[u8]) -> Result<DiskutilInfo, Error> {
    Ok(plist::from_bytes(bytes)?)
}

/// `diskutil resizeVolume <id> limits -plist` and
/// `diskutil apfs resizeContainer <id> limits -plist`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResizeLimitsPlist {
    #[serde(rename = "MinimumSizeNoGuard")]
    pub minimum: u64,
    #[serde(rename = "MaximumSize")]
    pub maximum: u64,
}

pub fn parse_resize_limits(bytes: &[u8]) -> Result<fusabit_core::ResizeLimits, Error> {
    let p: ResizeLimitsPlist = plist::from_bytes(bytes)?;
    Ok(fusabit_core::ResizeLimits {
        min: p.minimum,
        max: p.maximum,
        ..Default::default()
    })
}
