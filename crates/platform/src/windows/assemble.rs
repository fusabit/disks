//! Builds the platform-independent [`Inventory`] from what Windows reports.

use serde::Deserialize;
use serde_json::Value;

use fusabit_core::{
    partition_display_name, Disk, FsKind, Inventory, Location, Partition, PartitionScheme,
};

use super::{protect::protect, Error};

/// One scan as `run.rs` prints it (JSON, PowerShell's property names).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scan {
    #[serde(default)]
    pub disks: Vec<WinDisk>,
    #[serde(default)]
    pub partitions: Vec<WinPartition>,
    #[serde(default)]
    pub volumes: Vec<WinVolume>,
    /// Page files in use, e.g. `C:\pagefile.sys`.
    #[serde(default)]
    pub page_files: Vec<String>,
    /// Hibernation files found (`C:\hiberfil.sys`).
    #[serde(default)]
    pub hibernation_files: Vec<String>,
    /// `%SystemRoot%`, e.g. `C:\Windows`.
    #[serde(default)]
    pub system_root: Option<String>,
}

/// `MSFT_Disk`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct WinDisk {
    pub number: u32,
    pub friendly_name: Option<String>,
    #[serde(default)]
    pub size: u64,
    pub logical_sector_size: Option<u64>,
    /// 0 unknown (raw), 1 MBR, 2 GPT; PowerShell may also give the name.
    pub partition_style: Option<Value>,
    /// `MSFT_Disk.BusType`: number or name.
    pub bus_type: Option<Value>,
    /// Holds the volume Windows is running from.
    pub is_boot: Option<bool>,
    /// Holds the system partition Windows was started from (EFI).
    pub is_system: Option<bool>,
    pub is_offline: Option<bool>,
    pub is_read_only: Option<bool>,
    /// For a VHD/VHDX: the image file.
    pub location: Option<String>,
}

/// `MSFT_Partition`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct WinPartition {
    pub disk_number: u32,
    pub partition_number: u32,
    #[serde(default)]
    pub offset: u64,
    #[serde(default)]
    pub size: u64,
    pub drive_letter: Option<Value>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub access_paths: Vec<String>,
    pub gpt_type: Option<String>,
    pub mbr_type: Option<u32>,
    pub is_boot: Option<bool>,
    pub is_system: Option<bool>,
}

/// `MSFT_Volume`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct WinVolume {
    pub drive_letter: Option<Value>,
    /// `\\?\Volume{guid}\`: matched against the partition's access paths.
    pub path: Option<String>,
    pub file_system: Option<String>,
    pub file_system_label: Option<String>,
    pub size: Option<u64>,
    pub size_remaining: Option<u64>,
    pub allocation_unit_size: Option<u64>,
}

/// PowerShell 5.1 writes an array of one as the bare value.
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(match Option::<Value>::deserialize(d)? {
        Some(Value::Array(a)) => a
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        Some(Value::String(s)) => vec![s],
        _ => Vec::new(),
    })
}

/// Parses `run.rs`'s output (a byte-order mark is ignored).
pub fn parse_scan(json: &str) -> Result<Scan, Error> {
    let json = json.trim_start_matches('\u{feff}').trim();
    // A list of one may come as a bare object: accept both.
    let mut v: Value = serde_json::from_str(json)?;
    if let Value::Object(map) = &mut v {
        for key in [
            "disks",
            "partitions",
            "volumes",
            "pageFiles",
            "hibernationFiles",
        ] {
            if let Some(x) = map.get_mut(key) {
                match x {
                    Value::Array(_) => {}
                    Value::Null => *x = Value::Array(vec![]),
                    _ => *x = Value::Array(vec![x.take()]),
                }
            }
        }
    }
    Ok(serde_json::from_value(v)?)
}

/// A drive letter as PowerShell writes it: `"D"`, a character code, or
/// nothing (`null`, `"\u0000"`, a space).
pub(crate) fn letter(v: &Option<Value>) -> Option<char> {
    let c = match v.as_ref()? {
        Value::String(s) => s.chars().next()?,
        Value::Number(n) => char::from_u32(u32::try_from(n.as_u64()?).ok()?)?,
        _ => return None,
    };
    c.is_ascii_alphabetic().then(|| c.to_ascii_uppercase())
}

/// A numeric CIM code, also when PowerShell wrote its name.
fn code(v: &Option<Value>, names: &[(&str, u32)]) -> Option<u32> {
    match v.as_ref()? {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => names
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(s))
            .map(|(_, c)| *c),
        _ => None,
    }
}

const STYLES: &[(&str, u32)] = &[("RAW", 0), ("MBR", 1), ("GPT", 2)];

/// `MSFT_Disk.BusType` values and the names shown for them.
const BUSES: &[(&str, u32)] = &[
    ("Unknown", 0),
    ("SCSI", 1),
    ("ATAPI", 2),
    ("ATA", 3),
    ("1394", 4),
    ("SSA", 5),
    ("Fibre Channel", 6),
    ("USB", 7),
    ("RAID", 8),
    ("iSCSI", 9),
    ("SAS", 10),
    ("SATA", 11),
    ("SD", 12),
    ("MMC", 13),
    ("Virtual", 14),
    ("File Backed Virtual", 15),
    ("Storage Spaces", 16),
    ("NVMe", 17),
    ("SCM", 18),
    ("UFS", 19),
];

pub(crate) const BUS_USB: u32 = 7;
pub(crate) const BUS_SD: u32 = 12;
pub(crate) const BUS_MMC: u32 = 13;
pub(crate) const BUS_1394: u32 = 4;
/// A VHD/VHDX/ISO attached from a file.
pub(crate) const BUS_FILE: u32 = 15;

/// Where a disk with bus `bus` is connected. Only USB, SD/MMC, FireWire and
/// attached image files count as external; everything else (SATA, NVMe,
/// SAS, RAID, Storage Spaces, a Hyper-V virtual disk…) is internal, and a
/// bus Windows does not report is unknown: both are protected.
pub(crate) fn location_of(bus: Option<u32>) -> Location {
    match bus {
        None | Some(0) => Location::Unknown,
        Some(BUS_USB | BUS_SD | BUS_MMC | BUS_1394 | BUS_FILE) => Location::External,
        Some(_) => Location::Internal,
    }
}

const GPT_EFI: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const GPT_MSR: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
pub(crate) const GPT_WINDOWS_RECOVERY: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";
/// MBR type of a Windows recovery partition.
pub(crate) const MBR_WINDOWS_RECOVERY: u32 = 0x27;

/// Raw partition type names, as macOS's diskutil names them where it does
/// (so `FsKind::classify` understands them). Shown only as "Partition
/// type (raw)".
const GPT_TYPES: &[(&str, &str)] = &[
    (GPT_EFI, "EFI System Partition"),
    (GPT_MSR, "Microsoft Reserved"),
    (
        "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7",
        "Microsoft Basic Data",
    ),
    (GPT_WINDOWS_RECOVERY, "Windows Recovery"),
    (
        "5808c8aa-7e8f-42e0-85d2-e1e90434cfb3",
        "Microsoft LDM Metadata",
    ),
    ("af9b60a0-1431-4f62-bc68-3311714a69ad", "Microsoft LDM Data"),
    (
        "e75caf8f-f680-4cee-afa3-b001e56efc2d",
        "Microsoft Storage Spaces",
    ),
    ("0fc63daf-8483-4772-8e79-3d69d8477de4", "Linux Filesystem"),
    ("0657fd6d-a4ab-43c4-84e5-0933c84b4f4f", "Linux Swap"),
    ("e6d6d379-f507-44c2-a23c-238f2a3df928", "Linux LVM"),
    ("7c3457ef-0000-11aa-aa11-00306543ecac", "Apple APFS"),
    ("48465300-0000-11aa-aa11-00306543ecac", "Apple HFS"),
    ("426f6f74-0000-11aa-aa11-00306543ecac", "Apple Boot"),
];

const MBR_TYPES: &[(u32, &str)] = &[
    (0x01, "FAT12"),
    (0x04, "FAT16"),
    (0x05, "Extended"),
    (0x06, "FAT16"),
    (0x07, "NTFS/exFAT"),
    (0x0B, "FAT32"),
    (0x0C, "FAT32"),
    (0x0E, "FAT16"),
    (0x0F, "Extended"),
    (MBR_WINDOWS_RECOVERY, "Windows Recovery"),
    (0x82, "Linux Swap"),
    (0x83, "Linux"),
    (0x8E, "Linux LVM"),
    (0xAF, "Apple HFS"),
    (0xEE, "GPT Protective"),
    (0xEF, "EFI System Partition"),
];

fn guid(s: &str) -> String {
    s.trim_matches(|c| c == '{' || c == '}')
        .to_ascii_lowercase()
}

/// The raw partition type string ("Microsoft Basic Data", "MBR 0x07").
fn type_name(p: &WinPartition) -> Option<String> {
    if let Some(g) = p.gpt_type.as_deref().filter(|g| !g.is_empty()) {
        let g = guid(g);
        return Some(
            GPT_TYPES
                .iter()
                .find(|(id, _)| *id == g)
                .map_or_else(|| format!("{{{g}}}"), |(_, name)| (*name).to_string()),
        );
    }
    let t = p.mbr_type?;
    Some(
        MBR_TYPES
            .iter()
            .find(|(id, _)| *id == t)
            .map_or_else(|| format!("MBR 0x{t:02X}"), |(_, name)| (*name).to_string()),
    )
}

pub(crate) fn is_windows_recovery(p: &WinPartition) -> bool {
    p.gpt_type.as_deref().map(guid).as_deref() == Some(GPT_WINDOWS_RECOVERY)
        || p.mbr_type == Some(MBR_WINDOWS_RECOVERY)
}

pub(crate) fn is_reserved(p: &WinPartition) -> bool {
    p.gpt_type.as_deref().map(guid).as_deref() == Some(GPT_MSR)
}

/// The file-system name Windows gives, in the words `FsKind::classify`
/// knows. Windows says only "FAT" for FAT12 and FAT16: below 16 MiB it is
/// taken as FAT12 (what Windows itself makes there), else FAT16.
fn filesystem(v: &WinVolume, size: u64) -> Option<String> {
    let fs = v.file_system.as_deref()?.trim();
    match fs.to_ascii_uppercase().as_str() {
        "" | "RAW" | "UNKNOWN" => None,
        "FAT" if size < 16 << 20 => Some("FAT12".into()),
        "FAT" => Some("FAT16".into()),
        _ => Some(fs.to_string()),
    }
}

/// The volume on partition `p`: the one whose `\\?\Volume{…}\` path is
/// among its access paths.
pub(crate) fn volume_of<'a>(scan: &'a Scan, p: &WinPartition) -> Option<&'a WinVolume> {
    scan.volumes.iter().find(|v| {
        v.path
            .as_deref()
            .is_some_and(|path| p.access_paths.iter().any(|a| a.eq_ignore_ascii_case(path)))
    })
}

/// Where a partition is mounted: its drive letter (`D:\`), else the first
/// folder it is mounted in.
fn mount_point(p: &WinPartition, v: Option<&WinVolume>) -> Option<String> {
    if let Some(l) = letter(&p.drive_letter).or_else(|| v.and_then(|v| letter(&v.drive_letter))) {
        return Some(format!("{l}:\\"));
    }
    p.access_paths
        .iter()
        .find(|a| !a.starts_with("\\\\?\\") && !a.is_empty())
        .cloned()
}

fn partition(scan: &Scan, p: &WinPartition) -> Partition {
    let vol = volume_of(scan, p);
    let type_name = type_name(p);
    let filesystem = vol.and_then(|v| filesystem(v, p.size));
    let fs = FsKind::classify(type_name.as_deref(), filesystem.as_deref());
    let mount_point = mount_point(p, vol);
    let volume_name = vol
        .and_then(|v| v.file_system_label.as_deref())
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    let mut part = Partition {
        id: format!("Harddisk{}Partition{}", p.disk_number, p.partition_number),
        offset: Some(p.offset),
        size: p.size,
        type_name,
        filesystem,
        fs,
        display_name: String::new(),
        volume_name,
        free_space: mount_point
            .as_ref()
            .and_then(|_| vol.and_then(|v| v.size_remaining)),
        fs_block_size: mount_point
            .as_ref()
            .and_then(|_| vol.and_then(|v| v.allocation_unit_size))
            .filter(|&b| b > 0),
        mount_point,
        apfs_container: None,
        // NTFS: estimated from the space in use Windows reports (no
        // administrator rights needed); `Resize-Partition` refuses at
        // Apply what Windows can't do, and the step is verified.
        resize_limits: (fs == FsKind::Ntfs)
            .then(|| vol.and_then(|v| Some(v.size?.saturating_sub(v.size_remaining?))))
            .flatten()
            .map(|used| fusabit_core::ResizeLimits {
                estimated: true,
                ..fusabit_core::probe::limits(used, p.size)
            }),
        // Windows mounts no volume on it: what it holds can only be read
        // from the device, which needs administrator rights.
        details_need_admin: vol.is_none()
            && !matches!(fs, FsKind::EfiSystem | FsKind::Recovery)
            && !is_reserved(p),
        has_files: None,
        locked: None,
    };
    // FAT16/FAT32: estimated like on the Mac from the space in use and the
    // cluster size Windows reports (fatresize keeps or halves clusters);
    // the helper reads the real limits from the boot sector and the FAT
    // (`disk_io::winprobe`) and refuses at Apply what they don't allow.
    if matches!(fs, FsKind::Fat16 | FsKind::Fat32) {
        let seen = Partition {
            free_space: part
                .free_space
                .or_else(|| vol.and_then(|v| v.size_remaining)),
            fs_block_size: part
                .fs_block_size
                .or_else(|| vol.and_then(|v| v.allocation_unit_size).filter(|&b| b > 0)),
            ..part.clone()
        };
        part.resize_limits = fusabit_core::probe::estimated_limits(&seen);
    }
    part.display_name = partition_display_name(&part);
    part
}

fn disk(scan: &Scan, d: &WinDisk) -> Disk {
    let bus = code(&d.bus_type, BUSES);
    let location = location_of(bus);
    let is_image = bus == Some(BUS_FILE);
    let scheme = match code(&d.partition_style, STYLES) {
        Some(1) => PartitionScheme::Mbr,
        Some(2) => PartitionScheme::Gpt,
        Some(0) | None => PartitionScheme::None,
        Some(n) => PartitionScheme::Other(format!("partition style {n}")),
    };
    let mut parts: Vec<&WinPartition> = scan
        .partitions
        .iter()
        .filter(|p| p.disk_number == d.number)
        .collect();
    parts.sort_by_key(|p| (p.offset, p.partition_number));
    let mut disk = Disk {
        id: format!("PhysicalDrive{}", d.number),
        device_node: format!("\\\\.\\PhysicalDrive{}", d.number),
        size: d.size,
        media_name: d
            .friendly_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string),
        scheme,
        bus: bus.map(|b| {
            if is_image {
                // The name macOS gives, which every check of "is a disk
                // image" uses.
                "Disk Image".to_string()
            } else {
                BUSES
                    .iter()
                    .find(|(_, c)| *c == b)
                    .map_or("Unknown", |(n, _)| n)
                    .to_string()
            }
        }),
        location,
        is_virtual: matches!(bus, Some(14 | BUS_FILE)),
        image_path: d
            .location
            .as_deref()
            .filter(|_| is_image)
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string),
        removable: matches!(bus, Some(BUS_USB | BUS_SD | BUS_MMC)),
        ejectable: matches!(bus, Some(BUS_USB | BUS_SD | BUS_MMC | BUS_1394 | BUS_FILE)),
        block_size: d.logical_sector_size.filter(|&s| s > 0),
        partitions: parts.iter().map(|p| partition(scan, p)).collect(),
        protection: Default::default(),
        table_locked: None,
    };
    protect(&mut disk, d, &parts, scan);
    disk
}

/// The inventory: disks in Windows' order (by number), partitions by start.
pub fn build_inventory(scan: &Scan) -> Inventory {
    let mut disks: Vec<&WinDisk> = scan.disks.iter().collect();
    disks.sort_by_key(|d| d.number);
    Inventory {
        disks: disks.into_iter().map(|d| disk(scan, d)).collect(),
        unattached_containers: Vec::new(),
        details_pending: false,
    }
}

#[cfg(test)]
mod type_name_tests {
    use super::*;
    use fusabit_core::verify::type_fits;

    /// Every type name we give an Apple partition fits its file system in
    /// core's verification (Apply checks a new HFS+ partition with it).
    #[test]
    fn apple_type_names_fit_their_file_systems() {
        let name = |g: &str| GPT_TYPES.iter().find(|(id, _)| *id == g).unwrap().1;
        assert!(type_fits(
            FsKind::HfsPlus,
            Some(name("48465300-0000-11aa-aa11-00306543ecac"))
        ));
        assert!(type_fits(
            FsKind::Apfs,
            Some(name("7c3457ef-0000-11aa-aa11-00306543ecac"))
        ));
        let mbr = MBR_TYPES.iter().find(|(t, _)| *t == 0xAF).unwrap().1;
        assert!(type_fits(FsKind::HfsPlus, Some(mbr)));
        for (_, n) in GPT_TYPES.iter().filter(|(_, n)| n.contains("Basic Data")) {
            assert!(type_fits(FsKind::Ntfs, Some(n)) && type_fits(FsKind::Exfat, Some(n)));
        }
    }
}
