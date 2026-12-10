//! Short, neutral names for file systems and partition types.
//!
//! The OS reports raw strings such as `Windows_FAT_32`, `Microsoft Basic
//! Data` or `Apple_APFS`. The main UI never shows those: it shows the label
//! of the [`FsKind`] they map to. The raw string is kept on the partition and
//! shown only as "Partition type (raw)".

use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};

/// File-system family of a partition (or a gap on the disk).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FsKind {
    Apfs,
    HfsPlus,
    Ntfs,
    Exfat,
    Fat32,
    Fat16,
    Fat12,
    Ext2,
    Ext3,
    Ext4,
    Btrfs,
    Xfs,
    LinuxSwap,
    EfiSystem,
    Recovery,
    Unallocated,
    Unknown,
}

impl FsKind {
    /// Every kind, in a stable order (useful for legends and tests).
    pub const ALL: [FsKind; 17] = [
        FsKind::Apfs,
        FsKind::HfsPlus,
        FsKind::Ntfs,
        FsKind::Exfat,
        FsKind::Fat32,
        FsKind::Fat16,
        FsKind::Fat12,
        FsKind::Ext2,
        FsKind::Ext3,
        FsKind::Ext4,
        FsKind::Btrfs,
        FsKind::Xfs,
        FsKind::LinuxSwap,
        FsKind::EfiSystem,
        FsKind::Recovery,
        FsKind::Unallocated,
        FsKind::Unknown,
    ];

    /// The label shown in the UI. No vendor or OS names.
    pub fn label(self) -> &'static str {
        match self {
            FsKind::Apfs => "APFS",
            FsKind::HfsPlus => "HFS+",
            FsKind::Ntfs => "NTFS",
            FsKind::Exfat => "exFAT",
            FsKind::Fat32 => "FAT32",
            FsKind::Fat16 => "FAT16",
            FsKind::Fat12 => "FAT12",
            FsKind::Ext2 => "ext2",
            FsKind::Ext3 => "ext3",
            FsKind::Ext4 => "ext4",
            FsKind::Btrfs => "btrfs",
            FsKind::Xfs => "xfs",
            FsKind::LinuxSwap => "Linux swap",
            FsKind::EfiSystem => "EFI System",
            FsKind::Recovery => "Recovery",
            FsKind::Unallocated => "Unallocated",
            FsKind::Unknown => "Unknown",
        }
    }

    /// Stable machine key, used by the UI for colours.
    pub fn key(self) -> &'static str {
        match self {
            FsKind::Apfs => "apfs",
            FsKind::HfsPlus => "hfsplus",
            FsKind::Ntfs => "ntfs",
            FsKind::Exfat => "exfat",
            FsKind::Fat32 => "fat32",
            FsKind::Fat16 => "fat16",
            FsKind::Fat12 => "fat12",
            FsKind::Ext2 => "ext2",
            FsKind::Ext3 => "ext3",
            FsKind::Ext4 => "ext4",
            FsKind::Btrfs => "btrfs",
            FsKind::Xfs => "xfs",
            FsKind::LinuxSwap => "swap",
            FsKind::EfiSystem => "efi",
            FsKind::Recovery => "recovery",
            FsKind::Unallocated => "free",
            FsKind::Unknown => "unknown",
        }
    }

    /// Whether macOS can mount this file system (NTFS read-only). ext,
    /// btrfs, xfs and swap it can't, nor what it does not recognise.
    pub fn mountable(self) -> bool {
        matches!(
            self,
            FsKind::Apfs
                | FsKind::HfsPlus
                | FsKind::Ntfs
                | FsKind::Exfat
                | FsKind::Fat32
                | FsKind::Fat16
                | FsKind::Fat12
                | FsKind::EfiSystem
                | FsKind::Recovery
        )
    }

    /// The kind with this [`FsKind::key`].
    pub fn from_key(key: &str) -> Option<FsKind> {
        FsKind::ALL.iter().copied().find(|k| k.key() == key)
    }

    /// Decide the kind from the raw partition type and the file-system name
    /// reported by the OS. Either may be missing.
    ///
    /// Partition roles (EFI System, Recovery) win over the file system,
    /// because what the partition is for matters more than how it is
    /// formatted. Then the detected file system wins over the partition
    /// type, because the type is only a hint (an MBR `Windows_NTFS` entry
    /// may hold exFAT, a `Microsoft Basic Data` one may hold anything).
    pub fn classify(type_name: Option<&str>, filesystem: Option<&str>) -> FsKind {
        let ty = normalise(type_name);
        let fs = normalise(filesystem);

        if let Some(kind) = role_from_type(&ty) {
            return kind;
        }
        if let Some(kind) = from_filesystem(&fs) {
            return kind;
        }
        from_type(&ty).unwrap_or(FsKind::Unknown)
    }
}

/// Lower case, with `_` and `-` turned into spaces and runs of spaces
/// collapsed, so `Windows_FAT_32` and `windows fat 32` compare equal.
fn normalise(s: Option<&str>) -> String {
    s.unwrap_or("")
        .to_ascii_lowercase()
        .replace(['_', '-', '(', ')'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

const EFI_GUID: &str = "c12a7328 f81f 11d2 ba4b 00a0c93ec93b";

fn role_from_type(ty: &str) -> Option<FsKind> {
    if ty == "efi" || ty == "efi system partition" || ty == EFI_GUID {
        return Some(FsKind::EfiSystem);
    }
    if ty == "apple boot" || ty.contains("recovery") {
        return Some(FsKind::Recovery);
    }
    None
}

fn from_filesystem(fs: &str) -> Option<FsKind> {
    if fs.is_empty() {
        return None;
    }
    let has = |w: &str| fs.split(' ').any(|t| t == w);
    let kind = if fs.contains("apfs") {
        FsKind::Apfs
    } else if fs.contains("exfat") {
        FsKind::Exfat
    } else if fs.contains("fat32") || has("fat 32") {
        FsKind::Fat32
    } else if fs.contains("fat16") {
        FsKind::Fat16
    } else if fs.contains("fat12") {
        FsKind::Fat12
    } else if fs.contains("mac os extended") || has("hfs") || has("hfs+") || has("hfsx") {
        FsKind::HfsPlus
    } else if fs.contains("ntfs") {
        FsKind::Ntfs
    } else if has("ext4") {
        FsKind::Ext4
    } else if has("ext3") {
        FsKind::Ext3
    } else if has("ext2") {
        FsKind::Ext2
    } else if has("btrfs") {
        FsKind::Btrfs
    } else if has("xfs") {
        FsKind::Xfs
    } else if fs.contains("swap") {
        FsKind::LinuxSwap
    } else {
        return None;
    };
    Some(kind)
}

fn from_type(ty: &str) -> Option<FsKind> {
    let kind = if ty.starts_with("apple apfs") {
        FsKind::Apfs
    } else if ty == "apple hfs" || ty == "apple hfsx" {
        FsKind::HfsPlus
    } else if ty == "windows ntfs" {
        FsKind::Ntfs
    } else if ty.contains("fat 32") || ty.contains("fat32") {
        FsKind::Fat32
    } else if ty.contains("fat 16") || ty.contains("fat16") {
        FsKind::Fat16
    } else if ty.contains("fat 12") || ty.contains("fat12") {
        FsKind::Fat12
    } else if ty.contains("swap") {
        FsKind::LinuxSwap
    } else {
        return None;
    };
    Some(kind)
}

/// Serialised as `{ "key": "fat32", "label": "FAT32", "mountable": true }`
/// so the UI gets the label (and what macOS can mount) from here and never
/// builds its own.
impl Serialize for FsKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("FsKind", 3)?;
        s.serialize_field("key", self.key())?;
        s.serialize_field("label", self.label())?;
        s.serialize_field("mountable", &self.mountable())?;
        s.end()
    }
}

/// Shown for a partition without a name, whatever its file system.
pub const NO_NAME: &str = "No name";

/// The name shown first for a partition: its own name
/// ([`crate::Partition::label`]: the volume label, or an APFS container's
/// volume name), or "No name" for every file system.
pub fn partition_display_name(p: &crate::Partition) -> String {
    p.label()
        .map_or_else(|| NO_NAME.to_string(), str::to_string)
}

#[cfg(test)]
mod tests {
    use super::FsKind::*;
    use super::*;

    fn c(ty: Option<&str>, fs: Option<&str>) -> FsKind {
        FsKind::classify(ty, fs)
    }

    #[test]
    fn raw_partition_types_map_to_neutral_kinds() {
        assert_eq!(c(Some("Windows_FAT_32"), None), Fat32);
        assert_eq!(c(Some("DOS_FAT_32"), None), Fat32);
        assert_eq!(c(Some("Windows_FAT_16"), None), Fat16);
        assert_eq!(c(Some("DOS_FAT_16"), None), Fat16);
        assert_eq!(c(Some("DOS_FAT_12"), None), Fat12);
        assert_eq!(c(Some("Windows_NTFS"), None), Ntfs);
        assert_eq!(c(Some("Apple_APFS"), None), Apfs);
        assert_eq!(c(Some("Apple_APFS_ISC"), None), Apfs);
        assert_eq!(c(Some("Apple_HFS"), None), HfsPlus);
        assert_eq!(c(Some("Apple_HFSX"), None), HfsPlus);
        assert_eq!(c(Some("Linux Swap"), None), LinuxSwap);
    }

    #[test]
    fn roles_win_over_file_system() {
        assert_eq!(c(Some("EFI"), Some("MS-DOS (FAT32)")), EfiSystem);
        assert_eq!(
            c(Some("C12A7328-F81F-11D2-BA4B-00A0C93EC93B"), None),
            EfiSystem
        );
        assert_eq!(c(Some("Apple_APFS_Recovery"), Some("APFS")), Recovery);
        assert_eq!(c(Some("Apple_Boot"), None), Recovery);
        assert_eq!(c(Some("Windows Recovery"), Some("NTFS")), Recovery);
    }

    #[test]
    fn detected_file_system_wins_over_type_hint() {
        // MBR type 0x07 is used for both NTFS and exFAT.
        assert_eq!(c(Some("Windows_NTFS"), Some("ExFAT")), Exfat);
        assert_eq!(c(Some("Microsoft Basic Data"), Some("ExFAT")), Exfat);
        assert_eq!(
            c(Some("Microsoft Basic Data"), Some("MS-DOS (FAT32)")),
            Fat32
        );
        assert_eq!(c(Some("Microsoft Basic Data"), Some("MS-DOS FAT16")), Fat16);
        assert_eq!(
            c(Some("Apple_HFS"), Some("Mac OS Extended (Journaled)")),
            HfsPlus
        );
        assert_eq!(c(Some("Linux Filesystem"), Some("ext4")), Ext4);
        assert_eq!(c(Some("Linux Filesystem"), Some("ext3")), Ext3);
        assert_eq!(c(Some("Linux Filesystem"), Some("ext2")), Ext2);
        assert_eq!(c(Some("Linux Filesystem"), Some("btrfs")), Btrfs);
        assert_eq!(c(Some("Linux Filesystem"), Some("xfs")), Xfs);
        assert_eq!(c(None, Some("APFS")), Apfs);
        assert_eq!(c(None, Some("NTFS")), Ntfs);
    }

    #[test]
    fn unreadable_or_missing_is_unknown() {
        // macOS cannot read Linux file systems, so the type alone does not
        // say which one it is.
        assert_eq!(c(Some("Linux Filesystem"), None), Unknown);
        assert_eq!(c(Some("Microsoft Basic Data"), None), Unknown);
        assert_eq!(c(None, None), Unknown);
        assert_eq!(c(Some("something odd"), Some("weirdfs")), Unknown);
    }

    #[test]
    fn labels_have_no_vendor_or_os_names() {
        for kind in FsKind::ALL {
            let label = kind.label().to_ascii_lowercase();
            for banned in ["windows", "microsoft", "apple", "mac", "dos"] {
                assert!(!label.contains(banned), "{label} contains {banned}");
            }
        }
    }

    #[test]
    fn keys_are_unique() {
        let keys: std::collections::HashSet<_> = FsKind::ALL.iter().map(|k| k.key()).collect();
        assert_eq!(keys.len(), FsKind::ALL.len());
        for kind in FsKind::ALL {
            assert_eq!(FsKind::from_key(kind.key()), Some(kind));
        }
        assert_eq!(FsKind::from_key("nope"), None);
    }

    #[test]
    fn serialises_key_and_label() {
        let json = serde_json::to_string(&Fat32).unwrap();
        assert_eq!(json, r#"{"key":"fat32","label":"FAT32","mountable":true}"#);
        assert!(!Ext4.mountable() && !Unknown.mountable() && !LinuxSwap.mountable());
        assert!(Exfat.mountable() && Ntfs.mountable() && Fat16.mountable());
    }

    #[test]
    fn display_names() {
        use crate::{ApfsContainer, ApfsVolume, Partition};
        let part = |fs, name: Option<&str>| Partition {
            id: "disk9s1".into(),
            offset: None,
            size: 1,
            type_name: None,
            filesystem: None,
            fs,
            display_name: String::new(),
            volume_name: name.map(Into::into),
            mount_point: None,
            free_space: None,
            fs_block_size: None,
            apfs_container: None,
            resize_limits: None,
            details_need_admin: false,
            has_files: None,
            locked: None,
        };
        assert_eq!(
            partition_display_name(&part(Exfat, Some("BACKUP"))),
            "BACKUP"
        );
        // Every file system without a name: "No name", never "NTFS partition".
        for kind in [Exfat, Ntfs, Ext4, Fat32, Unknown, EfiSystem, HfsPlus] {
            assert_eq!(partition_display_name(&part(kind, None)), NO_NAME);
            assert_eq!(partition_display_name(&part(kind, Some("  "))), NO_NAME);
        }
        assert_eq!(
            partition_display_name(&part(Fat32, Some("NO NAME"))),
            NO_NAME
        );
        assert_eq!(
            partition_display_name(&part(Ntfs, Some("NO NAME"))),
            "NO NAME"
        );
        // APFS: the first volume that is not macOS's own.
        let vol = |id: &str, name: &str, internal| ApfsVolume {
            id: id.into(),
            name: Some(name.into()),
            mount_point: None,
            capacity_in_use: None,
            os_internal: internal,
        };
        let mut apfs = part(Apfs, None);
        apfs.apfs_container = Some(ApfsContainer {
            id: "disk10".into(),
            size: 1,
            physical_stores: vec!["disk9s1".into()],
            volumes: vec![
                vol("disk10s2", "Preboot", true),
                vol("disk10s1", "Photos", false),
            ],
        });
        assert_eq!(partition_display_name(&apfs), "Photos");
        assert_eq!(apfs.renamable_volume().unwrap().id, "disk10s1");
        apfs.apfs_container.as_mut().unwrap().volumes.clear();
        assert_eq!(partition_display_name(&apfs), NO_NAME);
    }
}
