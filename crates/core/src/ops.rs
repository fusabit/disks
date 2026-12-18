//! The operation queue: what the user asked for, simulated on a copy of the
//! disk layout so the UI can preview the result, validated step by step,
//! and described in plain language. Nothing here touches a disk.
//!
//! Every change only adds an [`Operation`] to the queue. The queue is
//! executed (by the app, through `disk-io`) only after Apply and an explicit
//! confirmation.

use serde::{Deserialize, Serialize};

use crate::commands::{self, ToolCommand};
use crate::fs_kind::FsKind;
use crate::model::{Disk, Inventory, Partition, PartitionScheme};
use crate::safety::ProtectionReason;
use crate::units::{format_bytes, MIB};

/// Partition table types the user can create.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TableScheme {
    Gpt,
    Mbr,
}

impl TableScheme {
    pub fn label(self) -> &'static str {
        match self {
            TableScheme::Gpt => "GPT",
            TableScheme::Mbr => "MBR",
        }
    }
}

/// File systems a new partition can get (New Partition, Format).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NewFs {
    Apfs,
    Exfat,
    Fat32,
    /// Made by `diskutil eraseVolume "MS-DOS FAT16"`.
    Fat16,
    HfsPlus,
    /// Made with the bundled e2fsprogs (`mke2fs -t ext4|ext3|ext2`).
    Ext4,
    Ext3,
    Ext2,
    /// Made with the bundled ntfs-3g tools (`mkntfs`).
    Ntfs,
}

/// 1 TiB.
const TIB: u64 = 1024 * 1024 * MIB;

/// Most clusters a FAT16 file system can have: with more, every reader
/// (Windows, macOS, `probe::parse_fat`) counts it as FAT32.
pub const FAT16_MAX_CLUSTERS: u64 = 65_524;

/// The largest FAT16 cluster that both Windows and macOS make and read:
/// 32 KiB (Windows uses 64 KiB only from 2 GB on, which macOS's
/// `newfs_msdos` never makes).
pub const FAT16_MAX_CLUSTER: u64 = 32 * 1024;

/// The largest partition that still gets at most [`FAT16_MAX_CLUSTERS`]
/// clusters of `cluster` bytes with `sector`-byte sectors, for the
/// smallest layout any formatter writes: one reserved sector, a root
/// directory of 512 entries (32 bytes each), two FATs just large enough
/// for every cluster (2 bytes per cluster, plus the 2 reserved entries).
/// One sector more and a formatter using `cluster` makes 65,525 clusters
/// (FAT32 to every reader); a formatter with more overhead makes fewer.
/// Windows gave a 2,147,466,752-byte partition 65,535 clusters of 32 KiB.
pub const fn fat16_max_size(sector: u64, cluster: u64) -> u64 {
    let reserved = 1;
    let root = (512u64 * 32).div_ceil(sector);
    let fat = ((FAT16_MAX_CLUSTERS + 2) * 2).div_ceil(sector);
    let per_cluster = cluster / sector;
    // Up to one cluster's worth of sectors (less one) after the last
    // cluster stays unused, so it doesn't add a cluster.
    let sectors = reserved + root + 2 * fat + (FAT16_MAX_CLUSTERS + 1) * per_cluster - 1;
    sectors * sector
}

/// 2147401728 as "2,147,401,728".
fn group_digits(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::new();
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// FAT16's largest partition: 2,147,401,728 bytes (4,194,144 sectors of
/// 512 bytes; 4 KiB sectors give the same).
pub const FAT16_MAX_SIZE: u64 = fat16_max_size(512, FAT16_MAX_CLUSTER);

/// The smallest partition a file system may have, the one rule for New
/// Partition and Format (`NewFs::min_size`) and for Resize/Move (no
/// partition is shrunk below it): a partition the app makes can always be
/// resized later, and shrunk back to the size it was made with. Measured
/// on disk images: what the OS reports as the smallest size of a new,
/// empty file system ([`safe_minimum`] of it) fits, also after growing it.
/// FAT: what libparted needs to keep the FAT type
/// (`probe::fat_smallest`) for the boot sector `diskutil` writes, and
/// FAT32 above 260 MiB, where `diskutil` starts using 4 KiB clusters
/// (smaller ones fatresize can't resize). An existing FAT partition's
/// own boot sector gives its real smallest size (`ResizeLimits::
/// smallest`), never more than this. 0 for file systems we can neither
/// make nor resize.
pub fn smallest_size(kind: FsKind) -> u64 {
    let fat = |k| {
        crate::probe::fat_as_diskutil_makes(k)
            .and_then(|f| crate::probe::fat_smallest(&f))
            .unwrap_or(0)
    };
    match kind {
        FsKind::Apfs | FsKind::HfsPlus | FsKind::Ext4 => 64 * MIB,
        FsKind::Ext3 => 48 * MIB,
        FsKind::Ext2 | FsKind::Ntfs => 40 * MIB,
        FsKind::Exfat => 8 * MIB,
        FsKind::Fat32 => fat(FsKind::Fat32).max(crate::probe::FAT32_SMALL_CLUSTERS_UP_TO + MIB),
        FsKind::Fat16 => fat(FsKind::Fat16),
        _ => 0,
    }
}

impl NewFs {
    /// Every file system we can make, in the order the dialogs offer them.
    pub const ALL: [NewFs; 9] = [
        NewFs::Apfs,
        NewFs::Exfat,
        NewFs::Fat32,
        NewFs::Fat16,
        NewFs::HfsPlus,
        NewFs::Ntfs,
        NewFs::Ext4,
        NewFs::Ext3,
        NewFs::Ext2,
    ];

    /// What Windows can make, in the same order: natively
    /// (`Format-Volume`; FAT32 over 32 GB by `crate::fat32`), HFS+ with the
    /// bundled newfs_hfs and ext2/3/4 with the bundled mke2fs
    /// (`commands::windows`). No APFS.
    pub const WINDOWS: [NewFs; 8] = [
        NewFs::Exfat,
        NewFs::Fat32,
        NewFs::Fat16,
        NewFs::Ntfs,
        NewFs::HfsPlus,
        NewFs::Ext4,
        NewFs::Ext3,
        NewFs::Ext2,
    ];

    /// The file systems the dialogs offer on this platform.
    pub fn available(windows: bool) -> &'static [NewFs] {
        if windows {
            &NewFs::WINDOWS
        } else {
            &NewFs::ALL
        }
    }

    pub fn kind(self) -> FsKind {
        match self {
            NewFs::Apfs => FsKind::Apfs,
            NewFs::Exfat => FsKind::Exfat,
            NewFs::Fat32 => FsKind::Fat32,
            NewFs::Fat16 => FsKind::Fat16,
            NewFs::HfsPlus => FsKind::HfsPlus,
            NewFs::Ext4 => FsKind::Ext4,
            NewFs::Ext3 => FsKind::Ext3,
            NewFs::Ext2 => FsKind::Ext2,
            NewFs::Ntfs => FsKind::Ntfs,
        }
    }

    /// The file system we make for this kind, if we can make it (FAT12 is
    /// named by its rules: those of FAT16).
    pub fn of_kind(kind: FsKind) -> Option<NewFs> {
        Some(match kind {
            FsKind::Apfs => NewFs::Apfs,
            FsKind::Exfat => NewFs::Exfat,
            FsKind::Fat32 => NewFs::Fat32,
            FsKind::Fat16 => NewFs::Fat16,
            FsKind::HfsPlus => NewFs::HfsPlus,
            FsKind::Ext4 => NewFs::Ext4,
            FsKind::Ext3 => NewFs::Ext3,
            FsKind::Ext2 => NewFs::Ext2,
            FsKind::Ntfs => NewFs::Ntfs,
            _ => return None,
        })
    }

    /// True for the file systems our bundled tools make (not diskutil).
    pub fn bundled(self) -> bool {
        matches!(self, NewFs::Ext4 | NewFs::Ext3 | NewFs::Ext2 | NewFs::Ntfs)
    }

    /// Smallest partition we offer for this file system: the shared
    /// [`smallest_size`], which Resize/Move never shrinks below either.
    pub fn min_size(self) -> u64 {
        smallest_size(self.kind())
    }

    /// Largest partition for this file system: FAT16 [`FAT16_MAX_SIZE`]
    /// (65,524 clusters of 32 KiB, exactly), FAT32 2 TiB (its
    /// 32-bit sector count, 512-byte sectors), ext2/ext3 16 TiB (32-bit
    /// block numbers, 4 KiB blocks; ext4 is made with 64-bit ones).
    pub fn max_size(self) -> u64 {
        match self {
            NewFs::Fat16 => FAT16_MAX_SIZE,
            // 2^32 - 1 sectors of 512 bytes, whole MiB (`fat32::MAX_SIZE`).
            NewFs::Fat32 => crate::fat32::MAX_SIZE,
            NewFs::Ext3 | NewFs::Ext2 => 16 * TIB,
            _ => u64::MAX,
        }
    }

    /// Why a partition of `size` bytes can't get this file system, in
    /// plain words with what to choose instead; `None` when it fits.
    pub fn size_problem(self, size: u64) -> Option<String> {
        let label = self.kind().label();
        if size < self.min_size() {
            return Some(format!(
                "{label} needs at least {}, so that it can be resized later; this one would have {}.",
                format_bytes(self.min_size()),
                format_bytes(size)
            ));
        }
        if size > self.max_size() {
            let (why, instead) = match self {
                NewFs::Fat16 => (
                    "more would need over 65,524 clusters of 32 KiB, which makes it FAT32",
                    "FAT32 or exFAT",
                ),
                NewFs::Fat32 => ("its sector count is 32 bits", "exFAT"),
                _ => ("its block numbers are 32 bits", "ext4"),
            };
            // Close to the limit both round to the same text: exact bytes.
            let (max, have) = (format_bytes(self.max_size()), format_bytes(size));
            let (max, have) = if max == have {
                (
                    format!("{} bytes", group_digits(self.max_size())),
                    format!("{} bytes", group_digits(size)),
                )
            } else {
                (max, have)
            };
            return Some(format!(
                "{label} can be at most {max} ({why}); this one would have {have}. Choose {instead} for a partition this large."
            ));
        }
        None
    }

    /// The name `diskutil` gets when the user leaves the name empty: the
    /// macOS default for the file system. ext and NTFS (our own tools)
    /// take no name at all, so their label stays empty.
    pub fn default_name(self) -> &'static str {
        match self {
            NewFs::Fat32 | NewFs::Fat16 => "UNTITLED",
            NewFs::Ext4 | NewFs::Ext3 | NewFs::Ext2 | NewFs::Ntfs => "",
            _ => "Untitled",
        }
    }

    /// Checks a volume name and returns it as it will be written: an empty
    /// name becomes [`NewFs::default_name`], FAT names are stored in upper
    /// case. The rules are what `diskutil` accepts for each file system
    /// (tested on disk images, macOS 26): names it refuses are refused
    /// here, with the reason.
    pub fn normalise_name(self, name: &str) -> Result<String, String> {
        let name = name.trim();
        if name.is_empty() {
            return Ok(self.default_name().to_string());
        }
        if name.starts_with('-') {
            return Err("The name can't start with \"-\".".into());
        }
        if name.chars().any(char::is_control) {
            return Err("The name can't contain control characters.".into());
        }
        if looks_like_device(name) {
            return Err(format!(
                "“{name}” looks like a disk identifier; choose another name."
            ));
        }
        let units = name.encode_utf16().count();
        let first_bad = |bad: &str| name.chars().find(|c| bad.contains(*c));
        let label = self.kind().label();
        match self {
            // Everything but the length is allowed, ":" and "/" included.
            NewFs::Apfs if units > 255 => Err("APFS names can have at most 255 characters.".into()),
            NewFs::HfsPlus => {
                if name.contains(':') || name.contains('/') {
                    Err("HFS+ names can't contain \":\" or \"/\".".into())
                } else if units > 255 {
                    Err("HFS+ names can have at most 255 characters.".into())
                } else {
                    Ok(name.to_string())
                }
            }
            NewFs::Exfat => {
                if first_bad(":/*?\\\"<>|").is_some() {
                    Err("exFAT names can't contain : / * ? \\ \" < > or |.".into())
                } else if units > 11 {
                    Err("exFAT names can have at most 11 characters.".into())
                } else if name.len() > 23 {
                    // diskutil measures the name in UTF-8: 23 bytes.
                    Err("This name is too long for exFAT: letters outside A–Z take 2 to 4 of the 23 bytes it allows, so only about 7 to 11 fit.".into())
                } else {
                    Ok(name.to_string())
                }
            }
            NewFs::Fat32 | NewFs::Fat16 => {
                let upper = name.to_uppercase();
                let ok = |c: char| c.is_ascii_alphanumeric() || " _-!#$%&'()@^`{}~".contains(c);
                if !upper.chars().all(ok) {
                    Err(format!("{label} names can only use the letters A–Z (no accents), digits, spaces and _ - ! # $ % & ' ( ) @ ^ ` {{ }} ~ (no commas or periods)."))
                } else if upper.chars().count() > 11 {
                    Err(format!("{label} names can have at most 11 characters."))
                } else {
                    Ok(upper)
                }
            }
            // ext labels are 16 bytes of UTF-8.
            NewFs::Ext4 | NewFs::Ext3 | NewFs::Ext2 if name.len() > 16 => Err(format!(
                "{label} names can have at most 16 bytes (16 plain letters or digits)."
            )),
            NewFs::Ntfs if units > 32 => Err("NTFS names can have at most 32 characters.".into()),
            NewFs::Ntfs if name.chars().any(|c| "\\*?\"<>|".contains(c)) => {
                Err("NTFS names can't contain \\ * ? \" < > or |.".into())
            }
            _ => Ok(name.to_string()),
        }
    }
}

/// "disk4", "disk4s2": a name like this would be taken for a device by
/// the commands' checks.
fn looks_like_device(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("disk") else {
        return false;
    };
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let mut parts = rest.split('s');
    parts.next().is_some_and(digits) && parts.all(digits)
}

/// Characters a rename refuses on every file system: they cause problems
/// on macOS (":" "/"), Windows (\ : * ? " < > |) or Linux ("/").
pub const RENAME_FORBIDDEN: &str = "\\/:*?\"<>|";

/// Checks a new name for an existing partition with file system `fs` and
/// returns it as it will be written (FAT in upper case). Each file
/// system's own rules ([`NewFs::normalise_name`]) plus
/// [`RENAME_FORBIDDEN`] and control characters; commas are allowed where
/// the file system allows them (not on FAT). An empty name removes the
/// name where the file system can have none (ext, NTFS); `diskutil`
/// always needs one.
pub fn rename_check(fs: FsKind, name: &str) -> Result<String, String> {
    let Some(new) = NewFs::of_kind(if fs == FsKind::Fat12 {
        FsKind::Fat16
    } else {
        fs
    }) else {
        return Err(match fs {
            FsKind::Unknown | FsKind::Unallocated => {
                "Partitions with an unknown file system can't be renamed.".to_string()
            }
            _ => format!("{} partitions can't be renamed.", fs.label()),
        });
    };
    let trimmed = name.trim();
    if trimmed.chars().any(char::is_control) {
        return Err("The name can't contain control characters.".into());
    }
    if let Some(c) = trimmed.chars().find(|c| RENAME_FORBIDDEN.contains(*c)) {
        return Err(format!(
            "The name can't contain “{c}”: \\ / : * ? \" < > and | cause problems on macOS, Windows or Linux."
        ));
    }
    if trimmed.is_empty() {
        return if new.bundled() {
            Ok(String::new())
        } else {
            Err(format!("{} partitions need a name.", fs.label()))
        };
    }
    new.normalise_name(trimmed)
}

/// Added to a step that rests on estimated limits (`ResizeInfo::estimated`).
pub const ESTIMATED_NOTE: &str =
    "; its exact limits are read when you press Apply, and the step is refused before anything is written if they don't allow it";

/// [`rename_check`] for a partition on a physical disk whose file system
/// only root can read and macOS can't name (`details_need_admin`, most
/// likely ext2/3/4 or NTFS): the name must suit both, so ext's shorter
/// limit and NTFS's forbidden characters both apply. The helper checks it
/// again at Apply against the real file system, before writing.
pub fn rename_check_unread(name: &str) -> Result<String, String> {
    rename_check(FsKind::Ntfs, name)?;
    rename_check(FsKind::Ext4, name)
}

/// One queued change. Serialised for the UI as `{ "kind": "...", ... }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Operation {
    /// Replace the partition table of a whole disk. Erases every partition.
    NewPartitionTable { disk: String, scheme: TableScheme },
    /// New partition at the start of the free region containing `offset`,
    /// or at `start` (a whole MiB inside that region) when set.
    CreatePartition {
        disk: String,
        offset: u64,
        size: u64,
        fs: NewFs,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<u64>,
    },
    /// `offset` (where the partition starts) is how Apply finds the
    /// partition again: macOS renumbers identifiers when the table changes.
    /// Optional for callers; Apply fills it in from its first scan.
    DeletePartition {
        disk: String,
        partition: String,
        #[serde(default)]
        offset: Option<u64>,
    },
    /// Repair a partition's file system, or the disk's partition map when
    /// `partition` is `None`. Offered after a check found errors.
    Repair {
        disk: String,
        partition: Option<String>,
        #[serde(default)]
        offset: Option<u64>,
    },
    /// Erase a partition with a new file system and name.
    FormatPartition {
        disk: String,
        partition: String,
        #[serde(default)]
        offset: Option<u64>,
        fs: NewFs,
        name: String,
    },
    /// Give a partition (its file system) a new name; nothing else
    /// changes. An APFS partition: its first volume that is not macOS's
    /// own ([`crate::Partition::renamable_volume`]).
    RenamePartition {
        disk: String,
        partition: String,
        #[serde(default)]
        offset: Option<u64>,
        name: String,
    },
    /// Grow or shrink a partition, and move it when `new_start` is set
    /// (Move/Resize, like GParted): its data is copied block by block to
    /// the new start, into free space before or after it.
    ResizePartition {
        disk: String,
        partition: String,
        #[serde(default)]
        offset: Option<u64>,
        size: u64,
        /// The new start in bytes; `None` keeps the start.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_start: Option<u64>,
    },
}

impl Operation {
    pub fn disk(&self) -> &str {
        match self {
            Operation::NewPartitionTable { disk, .. }
            | Operation::CreatePartition { disk, .. }
            | Operation::DeletePartition { disk, .. }
            | Operation::Repair { disk, .. }
            | Operation::FormatPartition { disk, .. }
            | Operation::RenamePartition { disk, .. }
            | Operation::ResizePartition { disk, .. } => disk,
        }
    }

    /// The existing partition this operation acts on, with its start.
    fn target_mut(&mut self) -> Option<(&mut String, &mut Option<u64>)> {
        match self {
            Operation::DeletePartition {
                partition, offset, ..
            }
            | Operation::FormatPartition {
                partition, offset, ..
            }
            | Operation::RenamePartition {
                partition, offset, ..
            }
            | Operation::ResizePartition {
                partition, offset, ..
            } => Some((partition, offset)),
            Operation::Repair {
                partition: Some(partition),
                offset,
                ..
            } => Some((partition, offset)),
            _ => None,
        }
    }

    /// Records where the target partition starts, if not known yet.
    /// Called on every queued operation when Apply begins.
    pub fn pin_offset(&mut self, d: &Disk) {
        if let Some((id, offset)) = self.target_mut() {
            if offset.is_none() {
                *offset = d
                    .partitions
                    .iter()
                    .find(|p| p.id == *id)
                    .and_then(|p| p.offset);
            }
        }
    }

    /// Finds the target partition again by exactly where it starts and,
    /// when known, its size (within 1 MiB): Windows renumbers partitions
    /// when a table changes, so the identifier in a queue may name another
    /// partition, or none, by the time it runs. `Ok(true)`: the target is
    /// the one partition starting there; `Ok(false)`: none starts exactly
    /// there (the caller may fall back to [`Operation::rebind`]); `Err`:
    /// one starts there with another size, so it is not the planned one.
    pub fn resolve(&mut self, d: &Disk, size: Option<u64>) -> Result<bool, String> {
        let Some((id, offset)) = self.target_mut() else {
            return Ok(true);
        };
        let Some(at) = *offset else {
            return Ok(true);
        };
        let here: Vec<&Partition> = d
            .partitions
            .iter()
            .filter(|p| p.offset == Some(at))
            .collect();
        let [p] = here[..] else {
            return Ok(false);
        };
        if let Some(want) = size {
            if p.size.abs_diff(want) >= MIB {
                return Err(format!(
                    "The partition at {} from the start of the disk has {} now, not {} as planned.",
                    format_bytes(at),
                    format_bytes(p.size),
                    format_bytes(want)
                ));
            }
        }
        *id = p.id.clone();
        Ok(true)
    }

    /// Before each step at Apply time: finds the target partition again by
    /// where it starts, since macOS renumbers identifiers when a table
    /// changes (and reformatting may move the start to the next MiB).
    pub fn rebind(&mut self, d: &Disk) -> Result<(), String> {
        let Some((id, offset)) = self.target_mut() else {
            return Ok(());
        };
        let Some(at) = *offset else {
            return Ok(());
        };
        let found = d
            .partitions
            .iter()
            .find(|p| p.offset.is_some_and(|o| at >= o && at < o + p.size))
            .or_else(|| {
                d.partitions
                    .iter()
                    .filter(|p| p.offset.is_some_and(|o| o >= at && o - at <= TOLERANCE))
                    .min_by_key(|p| p.offset)
            })
            .ok_or_else(|| format!("The partition that was at {id} can't be found any more."))?;
        *id = found.id.clone();
        *offset = found.offset;
        Ok(())
    }
}

/// Whether physical disks may be changed. Normally they may (after the
/// queue, confirmation and Apply). The hidden images-only mode for
/// automated testing (`FUSABIT_IMAGES_ONLY=1`)
/// allows only disk images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub allow_physical_writes: bool,
}

impl Policy {
    /// The policy for the value of `FUSABIT_IMAGES_ONLY`: exactly "1"
    /// limits writes to disk images.
    pub fn from_images_only(value: Option<&str>) -> Policy {
        Policy {
            allow_physical_writes: value != Some("1"),
        }
    }
}

/// What a stretch of the simulated disk holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum RegionContent {
    /// A partition that exists on the disk now.
    Existing {
        partition: String,
    },
    /// A partition the queue will create (step index, 0-based).
    New {
        step: usize,
        fs: FsKind,
        name: String,
    },
    Free,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub offset: u64,
    pub size: u64,
    pub content: RegionContent,
}

/// The partition table as simulated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SimScheme {
    Gpt,
    Mbr,
    /// No partition table (blank disk, or a file system on the whole disk).
    None,
    /// A table we can't change (e.g. Apple Partition Map).
    Unsupported,
}

impl From<TableScheme> for SimScheme {
    fn from(s: TableScheme) -> Self {
        match s {
            TableScheme::Gpt => SimScheme::Gpt,
            TableScheme::Mbr => SimScheme::Mbr,
        }
    }
}

/// A disk as it will look after the queued steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskPreview {
    pub disk: String,
    pub scheme: SimScheme,
    /// Set when a queued step replaces the partition table.
    pub new_table: Option<TableScheme>,
    pub regions: Vec<Region>,
    /// Existing partitions that the queue removes (deleted, or erased by a
    /// new table).
    pub deleted: Vec<String>,
    /// Queued repairs: partition ids, or the disk id for the whole disk.
    pub repairs: Vec<String>,
    /// Existing partitions the queue reformats.
    pub formats: Vec<FormatPreview>,
    /// Existing partitions the queue renames, with their new names.
    pub renames: Vec<RenamePreview>,
    /// Existing partitions the queue resizes.
    pub resized: Vec<String>,
    /// How far each existing partition can be resized after the queue, or
    /// why it can't.
    pub resize: Vec<ResizeInfo>,
    /// Why no partition can be added to this disk, e.g. a full MBR.
    pub new_partition_blocked: Option<String>,
    /// False if the OS did not report partition positions; then the layout
    /// is approximate and new partitions can't be placed.
    pub offsets_known: bool,
}

/// A queued format: the partition keeps its place and size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormatPreview {
    pub partition: String,
    pub fs: FsKind,
    pub name: String,
}

/// A queued rename: only the name changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenamePreview {
    pub partition: String,
    pub name: String,
}

/// Resize range of a partition, in bytes. `reason` is set (and `min` =
/// `max` = `current`) when it can't be resized.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResizeInfo {
    pub partition: String,
    pub current: u64,
    pub min: u64,
    pub max: u64,
    pub reason: Option<String>,
    /// Where the partition starts now, and the earliest start and latest
    /// end it may get (free space before and after it). `min_start` =
    /// `start` when it can't be moved (`move_reason` says why).
    pub start: u64,
    pub min_start: u64,
    pub max_end: u64,
    /// The range of the start edge with the end kept (dragging the left
    /// edge in the map or in the Move/Resize dialog): earlier grows the
    /// partition into free space before it, later shrinks it from the left
    /// and leaves free space at its start. Both whole MiB (or the current
    /// start). Both = `start` when the start can't change that way.
    /// From [`start_edge_range`]: the map and the dialog use only these,
    /// so neither allows what the plan refuses.
    pub edge_min_start: u64,
    pub edge_max_start: u64,
    pub move_reason: Option<String>,
    /// Why its size can't change, only where it is (exFAT, FAT with
    /// clusters too small for the resizer); the Move dialog shows it and
    /// the size item is "Move…".
    pub size_reason: Option<String>,
    /// The file system's smallest size (`smallest_size`; FAT its own):
    /// the dialog says "FAT32: at least 270 MB".
    pub floor: u64,
    /// The limits are estimated from what macOS reports without
    /// administrator rights (a physical disk, `probe::estimated_limits`):
    /// the helper reads the real ones at Apply and refuses the step,
    /// before writing anything, if they don't allow it.
    pub estimated: bool,
    /// Why its size item can do nothing now (the real cause: "This FAT32
    /// partition uses 512-byte clusters, so it can only be moved, not
    /// resized. There is no free space next to it to move it into."), or
    /// `None` when something is possible. The app shows the item disabled
    /// with this, and no handles.
    pub unavailable: Option<String>,
    /// What its file system supports (`supported::supported`), and the
    /// size item to offer, if any (`supported::size_action`). The menus,
    /// the map's handles and the details panel follow these.
    pub supports: crate::supported::Supported,
    pub size_action: Option<crate::supported::SizeAction>,
    /// Its menu item and dialog title ("Resize/Move…", "Resize Partition";
    /// `SizeAction::label`, `title`), so the app never names it itself.
    pub size_label: Option<&'static str>,
    pub size_title: Option<&'static str>,
}

/// One validated step, ready to show in the queue and confirmation dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub disk: String,
    /// Plain language, e.g. "disk4: delete partition TEST FAT32 (300 MB)".
    pub summary: String,
    /// The exact commands that will run (dry run). Later steps may refer to
    /// partitions an earlier step creates, shown as `<…>`.
    pub commands: Vec<String>,
    /// How long it is likely to take.
    pub estimate: crate::estimate::Estimate,
}

/// A step that can't be queued, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanError {
    pub step: usize,
    pub message: String,
}

/// The whole queue, simulated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// Valid steps (all of them when `error` is `None`).
    pub steps: Vec<Step>,
    /// Every disk as it will look after the valid steps (unchanged disks
    /// as they are now).
    pub previews: Vec<DiskPreview>,
    pub error: Option<PlanError>,
    /// How long the valid steps are likely to take, in seconds and in
    /// words ("about 2 to 9 minutes"), for the Apply dialog.
    pub estimate: crate::estimate::Estimate,
    pub estimate_text: String,
}

/// Gaps smaller than this are alignment, not usable free space.
pub const MIN_FREE: u64 = MIB;
/// How far execution may find a free region from where the plan expected
/// it (earlier steps are aligned by the OS, so sizes shift slightly).
const TOLERANCE: u64 = 16 * MIB;

fn block(d: &Disk) -> u64 {
    d.block_size.filter(|&b| b >= 512).unwrap_or(512)
}

fn usable_range(d: &Disk, scheme: SimScheme) -> (u64, u64) {
    let b = block(d);
    match scheme {
        // Primary header + 128 entries in front, backup copy at the end.
        SimScheme::Gpt => (34 * b, d.size.saturating_sub(33 * b)),
        SimScheme::Mbr => (b, d.size),
        SimScheme::None | SimScheme::Unsupported => (0, d.size),
    }
}

pub(crate) fn scheme_of(d: &Disk) -> SimScheme {
    match d.scheme {
        PartitionScheme::Gpt => SimScheme::Gpt,
        PartitionScheme::Mbr => SimScheme::Mbr,
        PartitionScheme::None => SimScheme::None,
        PartitionScheme::ApplePartitionMap | PartitionScheme::Other(_) => SimScheme::Unsupported,
    }
}

/// Partitions and free space of a disk as it is now, in disk order.
pub fn current_layout(d: &Disk) -> DiskPreview {
    let scheme = scheme_of(d);
    let (start, end) = usable_range(d, scheme);
    let offsets_known = d.partitions.iter().all(|p| p.offset.is_some());

    let mut parts: Vec<&Partition> = d.partitions.iter().collect();
    if offsets_known {
        parts.sort_by_key(|p| p.offset);
    }

    let mut regions = Vec::new();
    let mut cursor = start;
    for p in parts {
        let offset = if offsets_known {
            p.offset.unwrap_or(cursor)
        } else {
            cursor
        };
        if offset > cursor && offset - cursor >= MIN_FREE {
            regions.push(Region {
                offset: cursor,
                size: offset - cursor,
                content: RegionContent::Free,
            });
        }
        regions.push(Region {
            offset,
            size: p.size,
            content: RegionContent::Existing {
                partition: p.id.clone(),
            },
        });
        cursor = cursor.max(offset.saturating_add(p.size));
    }
    if end > cursor && end - cursor >= MIN_FREE {
        regions.push(Region {
            offset: cursor,
            size: end - cursor,
            content: RegionContent::Free,
        });
    }

    DiskPreview {
        disk: d.id.clone(),
        scheme,
        new_table: None,
        regions,
        deleted: Vec::new(),
        repairs: Vec::new(),
        formats: Vec::new(),
        renames: Vec::new(),
        resized: Vec::new(),
        resize: Vec::new(),
        new_partition_blocked: None,
        offsets_known,
    }
}

impl DiskPreview {
    fn partition_count(&self) -> usize {
        self.regions
            .iter()
            .filter(|r| !matches!(r.content, RegionContent::Free))
            .count()
    }

    /// Index of the free region at `offset`, allowing for small shifts.
    fn free_region_at(&self, offset: u64) -> Option<usize> {
        let free = |r: &Region| matches!(r.content, RegionContent::Free);
        self.regions
            .iter()
            .position(|r| free(r) && offset >= r.offset && offset < r.offset + r.size)
            .or_else(|| {
                self.regions
                    .iter()
                    .position(|r| free(r) && r.offset > offset && r.offset - offset <= TOLERANCE)
            })
    }

    fn existing(&self, id: &str) -> Option<usize> {
        self.regions.iter().position(
            |r| matches!(&r.content, RegionContent::Existing { partition } if partition == id),
        )
    }

    /// Merge neighbouring free regions and drop slivers.
    fn tidy(&mut self) {
        let mut out: Vec<Region> = Vec::with_capacity(self.regions.len());
        for r in self.regions.drain(..) {
            match (out.last_mut(), &r.content) {
                (Some(prev), RegionContent::Free)
                    if matches!(prev.content, RegionContent::Free) =>
                {
                    prev.size = r.offset + r.size - prev.offset;
                }
                _ => out.push(r),
            }
        }
        out.retain(|r| !matches!(r.content, RegionContent::Free) || r.size >= MIN_FREE);
        self.regions = out;
    }
}

/// Shown when an MBR disk has no free entry left.
pub const MBR_FULL: &str =
    "MBR disks can hold at most 4 partitions. Delete one first, or use a GPT partition table.";

fn round_up_mib(n: u64) -> u64 {
    n.div_ceil(MIB) * MIB
}

/// The smallest size we allow when shrinking: what the OS says is the
/// minimum (its used space), plus 10% or at least 32 MiB of headroom.
pub fn safe_minimum(os_minimum: u64) -> u64 {
    round_up_mib(os_minimum + (os_minimum / 10).max(32 * MIB))
}

/// Why a partition with this file system can't be resized, if it can't.
/// Windows resizes NTFS (`Resize-Partition`), ext2/3/4 (the bundled
/// resize2fs) and FAT16/FAT32 (the bundled fatresize).
fn resize_unsupported(d: &Disk, fs: FsKind) -> Option<String> {
    if d.is_windows() && fs == FsKind::HfsPlus {
        return Some(crate::commands::windows::HFS_FIXED_SIZE.into());
    }
    if d.is_windows()
        && !matches!(
            fs,
            FsKind::Ntfs
                | FsKind::Exfat
                | FsKind::Ext2
                | FsKind::Ext3
                | FsKind::Ext4
                | FsKind::Fat16
                | FsKind::Fat32
        )
    {
        return Some(format!(
            "{} partitions can't be resized on Windows yet: only NTFS, ext2/3/4, FAT16 and FAT32 can.",
            fs.label()
        ));
    }
    match fs {
        FsKind::Apfs | FsKind::HfsPlus => None,
        // With the bundled resize2fs, ntfsresize and fatresize.
        FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4 | FsKind::Ntfs => None,
        FsKind::Fat16 | FsKind::Fat32 => None,
        FsKind::Exfat => {
            Some("exFAT partitions can't be resized yet: no tool can resize exFAT.".into())
        }
        FsKind::Fat12 => Some("FAT12 partitions can't be resized.".into()),
        FsKind::EfiSystem | FsKind::Recovery => {
            Some(format!("{} partitions can't be resized.", fs.label()))
        }
        FsKind::Unknown | FsKind::Unallocated => {
            Some("Partitions with an unknown file system can't be resized.".into())
        }
        _ => Some(format!("{} partitions can't be resized yet.", fs.label())),
    }
}

/// Why a partition can't be moved (Move/Resize), if it can't. Moving
/// copies its data block by block through `disk-io`; the file system must
/// not store where its partition starts (or we fix the copy: FAT's and
/// NTFS's "hidden sectors").
fn move_unsupported(d: &Disk, sim: &DiskPreview, id: &str, fs: FsKind) -> Option<String> {
    if d.is_windows()
        && !matches!(
            fs,
            FsKind::Ntfs
                | FsKind::Ext2
                | FsKind::Ext3
                | FsKind::Ext4
                | FsKind::Fat16
                | FsKind::Fat32
        )
        && crate::commands::windows::moves_at_its_size(fs).is_none()
    {
        return Some(format!(
            "{} partitions can't be moved on Windows yet: only NTFS, ext2/3/4, FAT16, FAT32, exFAT and HFS+ can.",
            fs.label()
        ));
    }
    match fs {
        FsKind::HfsPlus | FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4 | FsKind::Ntfs => {}
        FsKind::Fat16 | FsKind::Fat32 | FsKind::Exfat => {}
        FsKind::Apfs => return Some(
            "APFS containers can't be moved: macOS keeps them in use. They can still be resized."
                .into(),
        ),
        _ => return Some(format!("{} partitions can't be moved.", fs.label())),
    }
    layout_move_unsupported(d, sim, id)
}

/// Why no partition at this place could be moved, whatever its file system.
fn layout_move_unsupported(d: &Disk, sim: &DiskPreview, id: &str) -> Option<String> {
    if !sim.offsets_known {
        return Some(format!(
            "{} did not report where the partitions start.",
            d.os_name()
        ));
    }
    if sim.scheme == SimScheme::Mbr && commands::partition_number(id).is_some_and(|n| n > 4) {
        return Some("Partitions inside an extended partition can't be moved yet.".into());
    }
    if d.block_size.is_some_and(|b| b > 4096 || MIB % b != 0) {
        return Some("The disk's block size is not supported for moving.".into());
    }
    None
}

/// How far a partition can be resized and moved in the simulated layout.
#[derive(Debug, Clone)]
struct Range {
    start: u64,
    current: u64,
    min: u64,
    /// The largest size at the current start.
    max: u64,
    min_start: u64,
    max_end: u64,
    /// FAT's own largest size, if any.
    fat_max: Option<u64>,
    /// Whether the size can change (exFAT: no).
    fixed: bool,
    /// The file system's smallest size (`smallest_size`, FAT its own).
    floor: u64,
    /// Why its size can't change, when `fixed`.
    size_reason: Option<String>,
    /// From estimated limits (`probe::estimated_limits`).
    estimated: bool,
}

/// Why a partition that can only move keeps its size.
fn size_fixed_reason(windows: bool, fs: FsKind, cluster: Option<u64>) -> String {
    if let Some(why) = windows
        .then(|| crate::commands::windows::moves_at_its_size(fs))
        .flatten()
    {
        return why.into();
    }
    match fs {
        FsKind::Fat16 | FsKind::Fat32 if cluster.is_some() => format!(
            "This {} partition uses {} clusters, so it can only be moved, not resized (resizing needs clusters of at least {}).",
            fs.label(),
            cluster_words(cluster.unwrap_or(0)),
            if fs == FsKind::Fat32 { "4 KiB" } else { "1 KiB" },
        ),
        FsKind::Exfat => crate::commands::windows::EXFAT_FIXED_SIZE.into(),
        FsKind::HfsPlus => crate::commands::windows::HFS_FIXED_SIZE.into(),
        FsKind::Fat16 | FsKind::Fat32 => format!(
            "This {fs} partition can be moved but not resized: its clusters are smaller than the resizer supports ({}). It was made by another tool or an older version.",
            if fs == FsKind::Fat32 { "FAT32 needs at least 4 KiB" } else { "FAT16 needs at least 1 KiB" },
            fs = fs.label()
        ),
        _ => format!("{} partitions can be moved but not resized.", fs.label()),
    }
}

/// "512-byte", "2 KiB".
fn cluster_words(n: u64) -> String {
    if n >= 1024 && n % 1024 == 0 {
        format!("{} KiB", n / 1024)
    } else {
        format!("{n}-byte")
    }
}

/// The start edge's range with the end kept: from the free space before
/// the partition (but no larger than the file system's own maximum) to
/// the smallest size (its start a whole MiB). The one rule for both the
/// map's left handle and the Move/Resize dialog's; `simulate` accepts
/// exactly these starts.
fn start_edge_range(r: &Range, move_reason: Option<&str>) -> (u64, u64) {
    if move_reason.is_some() || r.fixed {
        return (r.start, r.start);
    }
    let end = r.start + r.current;
    let lo = match r.fat_max {
        Some(f) => r.min_start.max(round_up_mib(end.saturating_sub(f))),
        None => r.min_start,
    }
    .min(r.start);
    let hi = (end.saturating_sub(r.min) / MIB * MIB).max(r.start);
    (lo, hi)
}

/// The resize range, with the move range (and why it can't move).
fn move_range(d: &Disk, sim: &DiskPreview, id: &str) -> Result<(Range, Option<String>), String> {
    let p = d
        .partitions
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| format!("{id} is not on this disk."))?;
    if let Some(why) = &p.locked {
        return Err(locked_text(why));
    }
    let idx = sim
        .existing(id)
        .ok_or("This partition is removed by an earlier change.")?;
    if !matches!(sim.scheme, SimScheme::Gpt | SimScheme::Mbr) {
        return Err("Only partitions in a GPT or MBR table can be resized.".into());
    }
    if sim.formats.iter().any(|f| f.partition == id) {
        return Err(
            "This partition is queued for formatting. Apply that first, then resize it.".into(),
        );
    }
    // Only root can read it (a physical disk): estimated from what macOS
    // reports; the helper checks the real limits at Apply.
    let unread = p.details_need_admin && p.resize_limits.is_none();
    let known = if unread {
        crate::probe::estimated_limits(p)
    } else {
        p.resize_limits
    };
    // exFAT can't be resized, but it can be moved at the same size; so
    // can FAT with clusters fatresize can't handle.
    // HFS+ on Windows moves only too (no tool there resizes it).
    let fixed = p.fs == FsKind::Exfat
        || (d.is_windows() && crate::commands::windows::moves_at_its_size(p.fs).is_some())
        || known.is_some_and(|l| l.move_only);
    let unread_unknown = unread && p.fs == FsKind::Unknown;
    if let Some(reason) = resize_unsupported(d, p.fs).filter(|_| !fixed && !unread_unknown) {
        return Err(reason);
    }
    if p.fs == FsKind::Apfs {
        match &p.apfs_container {
            None => return Err("This partition can't be resized.".into()),
            Some(c) if c.physical_stores.len() > 1 => {
                return Err(
                    "APFS containers spread over several partitions can't be resized here.".into(),
                )
            }
            _ => {}
        }
    }
    let current = sim.regions[idx].size;
    let estimated = known.is_some_and(|l| l.estimated);
    let limits = if fixed {
        Some(crate::ResizeLimits {
            min: current,
            max: current,
            ..Default::default()
        })
    } else {
        known
    };
    let size_reason =
        fixed.then(|| size_fixed_reason(d.is_windows(), p.fs, known.and_then(|l| l.cluster_size)));
    let limits = limits.ok_or(match p.fs {
        FsKind::Apfs | FsKind::HfsPlus if !d.is_windows() => {
            "macOS did not report how far this partition can be resized. Rescan and try again."
        }
        FsKind::Ntfs => "The space in use on this NTFS partition could not be read. Check it for errors, then rescan.",
        FsKind::Fat16 | FsKind::Fat32 => "This FAT partition can't be resized: it could not be read, or its clusters are smaller than the resizer supports (FAT32 needs at least 4 KiB, FAT16 1 KiB). Check it for errors, then rescan.",
        _ => "The space in use on this partition could not be read, so it can't be resized safely. Rescan and try again.",
    })?;
    // Never below the file system's smallest size (FAT: its own, from its
    // boot sector, which keeps its type); a partition already smaller
    // (made by another tool) can still grow and move, not shrink.
    let floor = limits.smallest.unwrap_or_else(|| smallest_size(p.fs));
    let min = if fixed {
        current
    } else {
        safe_minimum(limits.min).max(floor).min(current)
    };
    let following = match sim.regions.get(idx + 1) {
        Some(r) if matches!(r.content, RegionContent::Free) => r.size,
        _ => 0,
    };
    let start = sim.regions[idx].offset;
    // Up to the next partition or the last usable sector, exactly.
    let max_end = start + current + following;
    let mut max = if fixed { current } else { max_end - start };
    if d.is_windows() && p.fs == FsKind::Ntfs && !fixed {
        // Windows resizes NTFS to whole MiB only (`commands::windows::ntfs_size`).
        max = (max / MIB * MIB).max(current);
    }
    let mut fat_max = None;
    if commands::is_resizable_fat(p.fs) {
        max = max.min(limits.max.max(current));
        fat_max = Some(limits.max.max(current));
    }
    let move_reason = if unread_unknown {
        layout_move_unsupported(d, sim, id)
    } else {
        move_unsupported(d, sim, id, p.fs)
    };
    let min_start = match idx.checked_sub(1).map(|i| &sim.regions[i]) {
        Some(r) if move_reason.is_none() && matches!(r.content, RegionContent::Free) => {
            round_up_mib(r.offset).min(start)
        }
        _ => start,
    };
    let max_end = if move_reason.is_none() {
        max_end
    } else {
        start + max
    };
    Ok((
        Range {
            start,
            current,
            min,
            max,
            min_start,
            max_end,
            fat_max,
            fixed,
            floor,
            size_reason,
            estimated,
        },
        move_reason,
    ))
}

fn resize_info(d: &Disk, sim: &DiskPreview, id: &str) -> ResizeInfo {
    let mut info = resize_range_info(d, sim, id);
    if let Some(p) = d.partitions.iter().find(|p| p.id == id) {
        info.supports = if d.is_windows() {
            crate::supported::supported_on_windows(p.fs)
        } else {
            crate::supported::supported(p.fs, p.details_need_admin)
        };
        info.size_action = crate::supported::size_action(info.supports, &info);
        info.size_label = info.size_action.map(|a| a.label());
        info.size_title = info.size_action.map(|a| a.title());
    }
    info
}

fn resize_range_info(d: &Disk, sim: &DiskPreview, id: &str) -> ResizeInfo {
    let fs = d
        .partitions
        .iter()
        .find(|p| p.id == id)
        .map_or(FsKind::Unknown, |p| p.fs);
    match move_range(d, sim, id) {
        Ok((r, move_reason)) => {
            let (edge_min_start, edge_max_start) = start_edge_range(&r, move_reason.as_deref());
            let unavailable = nothing_possible(
                fs,
                &r,
                move_reason.as_deref(),
                edge_min_start,
                edge_max_start,
            );
            ResizeInfo {
                partition: id.into(),
                current: r.current,
                min: r.min,
                max: r.max,
                reason: None,
                start: r.start,
                min_start: r.min_start,
                max_end: r.max_end,
                edge_min_start,
                edge_max_start,
                move_reason,
                size_reason: r.size_reason,
                floor: r.floor,
                estimated: r.estimated,
                unavailable,
                supports: Default::default(),
                size_action: None,
                size_label: None,
                size_title: None,
            }
        }
        Err(reason) => {
            let (start, current) = sim
                .existing(id)
                .map_or((0, 0), |i| (sim.regions[i].offset, sim.regions[i].size));
            ResizeInfo {
                partition: id.into(),
                current,
                min: current,
                max: current,
                start,
                min_start: start,
                max_end: start + current,
                edge_min_start: start,
                edge_max_start: start,
                move_reason: Some(reason.clone()),
                size_reason: None,
                floor: 0,
                estimated: false,
                unavailable: Some(reason.clone()),
                reason: Some(reason),
                supports: Default::default(),
                size_action: None,
                size_label: None,
                size_title: None,
            }
        }
    }
}

/// Why neither edge can change and the partition can't move: the real
/// cause, never "no room" when there is free space next to it.
fn nothing_possible(
    fs: FsKind,
    r: &Range,
    move_reason: Option<&str>,
    edge_min_start: u64,
    edge_max_start: u64,
) -> Option<String> {
    let end = r.start + r.current;
    let room = r.min_start < r.start || r.max_end > end;
    let can_move = move_reason.is_none() && room;
    if r.min < r.max || edge_min_start < edge_max_start || can_move {
        return None;
    }
    let no_room = "There is no free space next to it.";
    if let Some(size) = &r.size_reason {
        return Some(match move_reason {
            Some(m) if room => format!("{size} {m}"),
            _ => format!("{size} There is no free space next to it to move it into."),
        });
    }
    let shrink = if r.current <= r.floor {
        format!(
            "{} partitions can't be smaller than {}, and this one is {}.",
            fs.label(),
            format_bytes(r.floor),
            format_bytes(r.current)
        )
    } else {
        format!(
            "It can't be smaller: the space in use plus a safety margin is {}.",
            format_bytes(r.min.max(r.current))
        )
    };
    let grow = match r.fat_max {
        Some(f) if r.current >= f && r.max_end > end => format!(
            "It can't grow either: {} can't address more than {} with its clusters.",
            fs.label(),
            format_bytes(f)
        ),
        _ if room => match move_reason {
            Some(m) => format!("The free space is before it, and {}", lower_first(m)),
            None => no_room.into(),
        },
        _ => no_room.into(),
    };
    Some(format!("{shrink} {grow}"))
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or_else(String::new, |f| f.to_lowercase().chain(c).collect())
}

/// The largest size a new partition may have in a free region: whole MiB,
/// one MiB short of the end so the OS's own alignment always fits.
/// Where a new partition of `size` bytes in the free `region` really goes:
/// its start rounded up to a whole MiB, its length cut to whole blocks and
/// to the region. The preview and the commands (`commands::for_operation`)
/// both use this, so the map shows exactly what Apply makes.
pub fn created_extent(
    region: &Region,
    start: Option<u64>,
    size: u64,
    block: u64,
) -> Option<(u64, u64)> {
    let first = round_up_mib(region.offset);
    let start = start.map_or(first, |s| round_up_mib(s).max(first));
    let end = start.checked_add(size)?.min(region.offset + region.size);
    let len = end.saturating_sub(start) / block * block;
    (len > 0).then_some((start, len))
}

/// Where a new partition can go in a free region: New Partition's bar,
/// fields and drag (like the Move/Resize dialog's), and the check of a
/// queued `CreatePartition`, use only this. Any whole-MiB start from
/// `min_start` on is accepted, with a size up to `max_end - start`, so
/// the partition can sit at the start, the end or anywhere between.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewPlacement {
    /// The first whole MiB of the free region.
    pub min_start: u64,
    /// Where a new partition may end at the latest: the end of the free
    /// region, exactly (where the next partition starts, or the last
    /// usable sector), so a partition can fill the space completely.
    pub max_end: u64,
}

impl NewPlacement {
    /// The largest size at `start` (0 where nothing fits or the start is
    /// not a whole MiB inside the range).
    pub fn max_size_at(&self, start: u64) -> u64 {
        if start % MIB != 0 || start < self.min_start {
            return 0;
        }
        self.max_end.saturating_sub(start)
    }

    /// The start that puts a partition of `size` as far right as it goes
    /// (a whole MiB), or `None` if it doesn't fit at all.
    pub fn last_start(&self, size: u64) -> Option<u64> {
        let s = self.max_end.checked_sub(size)? / MIB * MIB;
        (s >= self.min_start).then_some(s)
    }
}

/// [`NewPlacement`] for the free region at `offset` with `size` bytes, or
/// `None` when not even one MiB fits.
pub fn new_placement(offset: u64, size: u64) -> Option<NewPlacement> {
    let min_start = round_up_mib(offset);
    let max_end = offset + size;
    (max_end >= min_start + MIB).then_some(NewPlacement { min_start, max_end })
}

/// The largest new partition in the free region at `offset` with `size`
/// bytes: from its first whole MiB to its very end.
pub fn max_new_partition_size(offset: u64, size: u64) -> u64 {
    new_placement(offset, size).map_or(0, |p| p.max_size_at(p.min_start))
}

fn protection_text(reasons: &[ProtectionReason], windows: bool) -> String {
    let why = match reasons.first() {
        Some(ProtectionReason::BootDisk) if windows => "Windows is running from it",
        Some(ProtectionReason::BootDisk) => "your Mac is running from it",
        Some(ProtectionReason::Internal) => "it is an internal disk",
        Some(ProtectionReason::LocationUnknown) if windows => {
            "Windows did not say how it is connected"
        }
        Some(ProtectionReason::LocationUnknown) => {
            "macOS did not say whether it is internal or external"
        }
        Some(ProtectionReason::SystemVolumeMounted { .. }) if windows => {
            "a Windows system volume is mounted from it"
        }
        Some(ProtectionReason::SystemVolumeMounted { .. }) => {
            "a macOS system volume is mounted from it"
        }
        None => "it is protected",
    };
    format!("This disk is locked: {why}.")
}

/// A volume name for a summary: quoted, or "no name" for an empty label.
fn shown_name(name: &str) -> String {
    if name.is_empty() {
        "no name".into()
    } else {
        format!("named “{name}”")
    }
}

fn partition_name(d: &Disk, id: &str) -> String {
    d.partitions
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.display_name.clone())
        .unwrap_or_else(|| id.to_string())
}

fn partition_size(d: &Disk, id: &str) -> u64 {
    d.partitions
        .iter()
        .find(|p| p.id == id)
        .map_or(0, |p| p.size)
}

/// Checks that apply to every operation on `d`.
fn check_disk(d: &Disk, inv: &Inventory, policy: Policy) -> Result<(), String> {
    if inv.details_pending {
        return Err("Disk details are still loading. Try again in a moment.".into());
    }
    if d.protection.is_protected {
        return Err(protection_text(&d.protection.reasons, d.is_windows()));
    }
    if !d.is_virtual && !policy.allow_physical_writes {
        return Err("Only disk images can be changed while FUSABIT_IMAGES_ONLY=1 is set.".into());
    }
    Ok(())
}

/// Why a locked partition can't be changed, as the UI and the helper say it.
pub fn locked_text(why: &str) -> String {
    format!("This partition is locked: {why}.")
}

/// Locked partitions and tables (`Partition::locked`, `Disk::table_locked`):
/// nothing may replace the table or change a locked partition. Nothing can
/// overlap one either: it stays an existing region of the preview, so new,
/// grown and moved partitions only ever use free space around it.
fn check_locks(op: &Operation, d: &Disk) -> Result<(), String> {
    let table = || {
        d.table_locked.as_deref().map_or(Ok(()), |why| {
            Err(format!(
                "The partition table of this disk can't be replaced or repaired: {why}."
            ))
        })
    };
    let part = |id: &str| {
        d.partitions
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.locked.as_deref())
            .map_or(Ok(()), |why| Err(locked_text(why)))
    };
    match op {
        Operation::NewPartitionTable { .. }
        | Operation::Repair {
            partition: None, ..
        } => table(),
        Operation::CreatePartition { .. } => Ok(()),
        Operation::DeletePartition { partition, .. }
        | Operation::FormatPartition { partition, .. }
        | Operation::RenamePartition { partition, .. }
        | Operation::ResizePartition { partition, .. }
        | Operation::Repair {
            partition: Some(partition),
            ..
        } => part(partition),
    }
}

/// The largest FAT32 file system Windows formats (`Format-Volume`);
/// larger ones are made by our own formatter (`fat32`).
pub const WINDOWS_FAT32_MAX: u64 = 32 * 1024 * MIB;

/// APFS on Windows: shown (name, size, space in use) and deletable only.
pub const APFS_ON_WINDOWS: &str = "APFS partitions can only be deleted on Windows.";

/// What Windows can't do yet, or does differently (`Disk::is_windows`):
/// it makes only exFAT, FAT32, FAT16, NTFS, HFS+ and ext2/3/4, renames
/// no HFS+ and repairs no partition table. Nothing for other disks.
fn check_windows(op: &Operation, d: &Disk) -> Result<(), String> {
    if !d.is_windows() {
        return Ok(());
    }
    let fs = match op {
        Operation::CreatePartition { fs, .. } => Some(*fs),
        Operation::FormatPartition { fs, partition, .. } => {
            if d.partitions
                .iter()
                .any(|p| p.id == *partition && p.fs == FsKind::Apfs)
            {
                return Err(APFS_ON_WINDOWS.into());
            }
            Some(*fs)
        }
        Operation::RenamePartition { partition, .. } => {
            let fs = d
                .partitions
                .iter()
                .find(|p| p.id == *partition)
                .map(|p| p.fs);
            if fs == Some(FsKind::Apfs) {
                return Err(APFS_ON_WINDOWS.into());
            }
            if fs == Some(FsKind::HfsPlus) {
                return Err("HFS+ partitions can't be renamed on Windows yet.".into());
            }
            None
        }
        Operation::Repair {
            partition: None, ..
        } => return Err(crate::commands::windows::REPAIR_TABLE.into()),
        Operation::Repair {
            partition: Some(p), ..
        } => {
            let fs = d.partitions.iter().find(|q| q.id == *p).map(|q| q.fs);
            if !fs.is_some_and(crate::check::can_verify_on_windows) {
                return Err(format!(
                    "{} partitions can't be repaired on Windows.",
                    fs.unwrap_or(FsKind::Unknown).label()
                ));
            }
            return Ok(());
        }
        _ => None,
    };
    if let Some(fs) = fs {
        if !NewFs::WINDOWS.contains(&fs) {
            return Err(format!(
                "{} can't be made on Windows. Choose exFAT, FAT32, FAT16, NTFS, HFS+ or ext2/3/4.",
                fs.kind().label()
            ));
        }
        // Over 32 GB Windows refuses FAT32; our own formatter
        // (`fat32`) makes it then, up to FAT32's own limit (`max_size`).
    }
    Ok(())
}

/// Apply one operation to the simulated disk. Returns the plain-language
/// summary on success.
fn simulate(
    op: &Operation,
    step: usize,
    d: &Disk,
    sim: &mut DiskPreview,
) -> Result<String, String> {
    match op {
        Operation::NewPartitionTable { scheme, .. } => {
            let erased: Vec<String> = sim
                .regions
                .iter()
                .filter_map(|r| match &r.content {
                    RegionContent::Existing { partition } => Some(partition.clone()),
                    _ => None,
                })
                .collect();
            let count = sim.partition_count();
            sim.deleted.extend(erased);
            sim.scheme = (*scheme).into();
            sim.new_table = Some(*scheme);
            sim.repairs.clear();
            let (start, end) = usable_range(d, sim.scheme);
            sim.regions = vec![Region {
                offset: start,
                size: end - start,
                content: RegionContent::Free,
            }];
            sim.offsets_known = true;
            Ok(format!(
                "{}: new {} partition table, erasing {}",
                d.id,
                scheme.label(),
                match count {
                    0 => "nothing (the disk has no partitions)".to_string(),
                    1 => "its only partition".to_string(),
                    n => format!("all {n} partitions"),
                }
            ))
        }

        Operation::CreatePartition {
            offset,
            size,
            fs,
            name,
            start,
            ..
        } => {
            match sim.scheme {
                SimScheme::Gpt | SimScheme::Mbr => {}
                SimScheme::None => {
                    return Err("This disk has no partition table. Create one first.".into())
                }
                SimScheme::Unsupported => {
                    return Err("This partition table type can't be changed. Create a new GPT or MBR table first.".into())
                }
            }
            if !sim.offsets_known {
                return Err(format!(
                    "{} did not report where the partitions are. Rescan and try again.",
                    d.os_name()
                ));
            }
            let name = fs.normalise_name(name)?;
            if *fs == NewFs::Apfs && sim.scheme != SimScheme::Gpt {
                return Err("APFS needs a GPT partition table.".into());
            }
            let idx = sim
                .free_region_at(*offset)
                .ok_or("There is no free space at that position.")?;
            if sim.scheme == SimScheme::Mbr && sim.partition_count() >= 4 {
                return Err(MBR_FULL.into());
            }
            let region = sim.regions[idx].clone();
            let end = region.offset + region.size;
            let placement = new_placement(region.offset, region.size);
            let max = match (*start, placement) {
                (None, _) => max_new_partition_size(region.offset, region.size),
                (Some(s), _) if s % MIB != 0 => {
                    return Err("A new partition must start on a whole MiB.".into())
                }
                (Some(s), _) if s < region.offset || s >= end => {
                    return Err("That start is not in this free space.".into())
                }
                (Some(s), p) => p.map_or(0, |p| p.max_size_at(s)),
            };
            if let Some(problem) = fs.size_problem(*size) {
                return Err(problem);
            }
            if *size > max {
                if max_new_partition_size(region.offset, region.size) < fs.min_size() {
                    return Err(format!(
                        "This free space is too small for {}.",
                        fs.kind().label()
                    ));
                }
                return Err(format!("At most {} fits here.", format_bytes(max)));
            }
            let (start, len) = created_extent(&region, *start, *size, block(d))
                .ok_or("This free space is too small.")?;
            let new = Region {
                offset: start,
                size: len,
                content: RegionContent::New {
                    step,
                    fs: fs.kind(),
                    name: name.clone(),
                },
            };
            let before_gap = Region {
                offset: region.offset,
                size: start - region.offset,
                content: RegionContent::Free,
            };
            let rest = Region {
                offset: start + len,
                size: region.offset + region.size - (start + len),
                content: RegionContent::Free,
            };
            sim.regions.splice(idx..=idx, [before_gap, new, rest]);
            sim.tidy();
            Ok(format!(
                "{}: create {} partition {}, {}",
                d.id,
                fs.kind().label(),
                if name.is_empty() { "(no name)" } else { &name },
                format_bytes(*size)
            ))
        }

        Operation::DeletePartition { partition, .. } => {
            if !matches!(sim.scheme, SimScheme::Gpt | SimScheme::Mbr) {
                return Err("Only partitions in a GPT or MBR table can be deleted.".into());
            }
            let idx = sim.existing(partition).ok_or_else(|| {
                if sim.deleted.contains(partition) {
                    "This partition is already being removed.".to_string()
                } else {
                    format!("{partition} is not on this disk.")
                }
            })?;
            sim.regions[idx].content = RegionContent::Free;
            sim.deleted.push(partition.clone());
            sim.repairs.retain(|r| r != partition);
            sim.formats.retain(|f| f.partition != *partition);
            sim.renames.retain(|r| r.partition != *partition);
            sim.resized.retain(|r| r != partition);
            sim.tidy();
            Ok(format!(
                "{}: delete partition {} ({})",
                d.id,
                partition_name(d, partition),
                format_bytes(partition_size(d, partition))
            ))
        }

        Operation::FormatPartition {
            partition,
            fs,
            name,
            ..
        } => {
            if !matches!(sim.scheme, SimScheme::Gpt | SimScheme::Mbr) {
                return Err("Only partitions in a GPT or MBR table can be formatted.".into());
            }
            let idx = sim.existing(partition).ok_or_else(|| {
                if sim.deleted.contains(partition) {
                    "This partition is removed by an earlier change.".to_string()
                } else {
                    format!("{partition} is not on this disk.")
                }
            })?;
            let p = d.partitions.iter().find(|p| p.id == *partition);
            if let Some(kind @ (FsKind::EfiSystem | FsKind::Recovery)) = p.map(|p| p.fs) {
                return Err(format!(
                    "{} partitions can't be formatted here.",
                    kind.label()
                ));
            }
            let name = fs.normalise_name(name)?;
            if *fs == NewFs::Apfs && sim.scheme != SimScheme::Gpt {
                return Err("APFS needs a GPT partition table.".into());
            }
            let size = sim.regions[idx].size;
            if let Some(problem) = fs.size_problem(size) {
                return Err(problem.replace("would have", "has"));
            }
            sim.formats.retain(|f| f.partition != *partition);
            sim.renames.retain(|r| r.partition != *partition);
            sim.formats.push(FormatPreview {
                partition: partition.clone(),
                fs: fs.kind(),
                name: name.clone(),
            });
            sim.repairs.retain(|r| r != partition);
            Ok(format!(
                "{}: format partition {} as {}, {} (all data on it will be erased)",
                d.id,
                partition_name(d, partition),
                fs.kind().label(),
                shown_name(&name)
            ))
        }

        Operation::ResizePartition {
            partition,
            size,
            new_start,
            ..
        } => {
            let (r, move_reason) = move_range(d, sim, partition)?;
            let Range {
                start,
                current,
                min,
                ..
            } = r;
            let to = new_start.unwrap_or(start);
            let moves = to != start;
            if *size == current && !moves {
                return Err("The partition already has this size and place.".into());
            }
            if moves {
                if let Some(why) = move_reason {
                    return Err(why);
                }
                if to % MIB != 0 {
                    return Err("A moved partition must start on a whole MiB.".into());
                }
                if to < r.min_start {
                    return Err(if r.min_start == start {
                        "There is no free space right before this partition to move into.".into()
                    } else {
                        format!(
                            "It can start at {} at the earliest (the free space before it).",
                            format_bytes(r.min_start)
                        )
                    });
                }
            }
            // The largest size at the new start.
            let max = if moves {
                let room = r.max_end.saturating_sub(to);
                r.fat_max.map_or(room, |f| room.min(f))
            } else {
                r.max
            };
            let scanned = d.partitions.iter().find(|p| p.id == *partition);
            let fs = scanned.map_or(FsKind::Unknown, |p| p.fs);
            // NTFS on Windows: whole MiB only, as the commands will do it;
            // except the size it has on the disk now (dragged back after an
            // earlier queued resize: the queue then merges both into none).
            let size = &if d.is_windows()
                && fs == FsKind::Ntfs
                && scanned.map_or(true, |p| p.size != *size)
            {
                commands::windows::ntfs_size(*size, current)
            } else {
                *size
            };
            if *size == current && !moves {
                return Err("The partition already has this size and place.".into());
            }
            if r.fixed && *size != current {
                return Err(format!(
                    "{} Keep the size at {}.",
                    r.size_reason.as_deref().unwrap_or("Its size can't change."),
                    format_bytes(current)
                ));
            }
            if *size < min {
                if min == current && current <= r.floor {
                    return Err(format!(
                        "{fs} partitions can't be smaller than {}, and this one is {} already: it can grow and move, not shrink.",
                        format_bytes(r.floor),
                        format_bytes(current),
                        fs = fs.label()
                    ));
                }
                if min == r.floor {
                    return Err(if commands::is_resizable_fat(fs) {
                        format!(
                            "The smallest size for this {fs} partition is {}: smaller, it would have too few clusters and have to be converted to another FAT type.",
                            format_bytes(min),
                            fs = fs.label()
                        )
                    } else {
                        format!(
                            "{fs} partitions can't be smaller than {}.",
                            format_bytes(min),
                            fs = fs.label()
                        )
                    });
                }
                return Err(format!(
                    "The smallest safe size is {} (the space in use plus a safety margin).",
                    format_bytes(min)
                ));
            }
            if *size > max {
                if r.fat_max == Some(max) && max > current {
                    return Err(format!(
                        "At most {}: {} with this cluster size can't hold more clusters.",
                        format_bytes(max),
                        fs.label()
                    ));
                }
                if moves {
                    return Err(format!(
                        "At most {} fits at this start (up to the free space after it).",
                        format_bytes(max)
                    ));
                }
                if max == current {
                    return Err(
                        "There is no free space right after this partition to grow into.".into(),
                    );
                }
                return Err(format!("At most {} fits here.", format_bytes(max)));
            }
            let idx = sim.existing(partition).expect("checked by move_range");
            // The span the partition and the free space around it cover.
            let mut lo = start;
            let mut hi = start + current;
            if let Some(next) = sim.regions.get(idx + 1) {
                if matches!(next.content, RegionContent::Free) {
                    hi = next.offset + next.size;
                    sim.regions.remove(idx + 1);
                }
            }
            let mut idx = idx;
            if idx > 0 && matches!(sim.regions[idx - 1].content, RegionContent::Free) {
                lo = sim.regions[idx - 1].offset;
                sim.regions.remove(idx - 1);
                idx -= 1;
            }
            sim.regions[idx].offset = to;
            sim.regions[idx].size = *size;
            if to + size < hi {
                sim.regions.insert(
                    idx + 1,
                    Region {
                        offset: to + size,
                        size: hi - to - size,
                        content: RegionContent::Free,
                    },
                );
            }
            if lo < to {
                sim.regions.insert(
                    idx,
                    Region {
                        offset: lo,
                        size: to - lo,
                        content: RegionContent::Free,
                    },
                );
            }
            sim.tidy();
            if !sim.resized.contains(partition) {
                sim.resized.push(partition.clone());
            }
            let name = partition_name(d, partition);
            let checked = if r.estimated { ESTIMATED_NOTE } else { "" };
            if !moves {
                return Ok(format!(
                    "{}: {} partition {} from {} to {}{checked}",
                    d.id,
                    if *size > current { "grow" } else { "shrink" },
                    name,
                    format_bytes(current),
                    format_bytes(*size)
                ));
            }
            let direction = if to < start { "left" } else { "right" };
            let by = format_bytes(start.abs_diff(to));
            let sized = match (*size).cmp(&current) {
                std::cmp::Ordering::Equal => String::new(),
                std::cmp::Ordering::Greater => {
                    format!(
                        " and grow it from {} to {}",
                        format_bytes(current),
                        format_bytes(*size)
                    )
                }
                std::cmp::Ordering::Less => {
                    format!(
                        " and shrink it from {} to {}",
                        format_bytes(current),
                        format_bytes(*size)
                    )
                }
            };
            Ok(format!(
                "{}: move partition {name} {by} to the {direction}{sized} (its data is copied block by block){checked}",
                d.id
            ))
        }

        Operation::RenamePartition {
            partition, name, ..
        } => {
            let idx = sim.existing(partition).ok_or_else(|| {
                if sim.deleted.contains(partition) {
                    "This partition is removed by an earlier change.".to_string()
                } else {
                    format!("{partition} is not on this disk.")
                }
            })?;
            let _ = idx;
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == *partition)
                .ok_or_else(|| format!("{partition} is not on this disk."))?;
            let format = sim.formats.iter().find(|f| f.partition == *partition);
            let fs = format.map_or(p.fs, |f| f.fs);
            let unread = format.is_none() && p.details_need_admin && fs == FsKind::Unknown;
            if fs == FsKind::Apfs && format.is_none() && p.renamable_volume().is_none() {
                return Err("This APFS container has no volume to rename.".into());
            }
            let new = if unread {
                rename_check_unread(name)?
            } else {
                rename_check(fs, name)?
            };
            let current = sim
                .renames
                .iter()
                .find(|r| r.partition == *partition)
                .map(|r| r.name.clone())
                .or_else(|| format.map(|f| f.name.clone()))
                .unwrap_or_else(|| p.label().unwrap_or("").to_string());
            if new == current {
                return Err(if new.is_empty() {
                    "The partition has no name already.".into()
                } else {
                    format!("The partition is already named “{new}”.")
                });
            }
            sim.renames.retain(|r| r.partition != *partition);
            // Back to the name it has now: nothing left to rename.
            if format.is_some() || new != p.label().unwrap_or("") {
                sim.renames.push(RenamePreview {
                    partition: partition.clone(),
                    name: new.clone(),
                });
            }
            let old = if current.is_empty() {
                format!("{} (no name)", fs.label())
            } else {
                current
            };
            Ok(if new.is_empty() {
                format!("{}: remove the name of partition {old}", d.id)
            } else {
                format!("{}: rename partition {old} to “{new}”", d.id)
            })
        }

        Operation::Repair { partition, .. } => match partition {
            Some(p) => {
                sim.existing(p)
                    .ok_or("This partition is removed by an earlier change.")?;
                sim.repairs.push(p.clone());
                Ok(format!(
                    "{}: repair partition {}",
                    d.id,
                    partition_name(d, p)
                ))
            }
            None => {
                if sim.new_table.is_some() {
                    return Err("The partition table is already being replaced.".into());
                }
                sim.repairs.push(d.id.clone());
                Ok(format!("{}: repair the partition map", d.id))
            }
        },
    }
}

/// Simulate, validate and describe the whole queue against `inv`.
///
/// Stops at the first step that can't be done; `Plan::error` says which
/// and why. Use it to validate a new operation before queueing it: plan
/// the queue plus the candidate and check `error`.
pub fn plan(inv: &Inventory, ops: &[Operation], policy: Policy) -> Plan {
    // Every disk starts as it is now, so the UI draws all maps from here.
    let mut previews: Vec<DiskPreview> = inv.disks.iter().map(current_layout).collect();
    let mut steps = Vec::new();
    let mut error = None;

    for (i, op) in ops.iter().enumerate() {
        let fail = |message: String| Some(PlanError { step: i, message });
        let Some(d) = inv.disks.iter().find(|d| d.id == op.disk()) else {
            error = fail(format!("{} is no longer connected.", op.disk()));
            break;
        };
        if let Err(m) = check_disk(d, inv, policy)
            .and_then(|()| check_locks(op, d))
            .and_then(|()| check_windows(op, d))
        {
            error = fail(m);
            break;
        }
        let pos = match previews.iter().position(|p| p.disk == d.id) {
            Some(p) => p,
            None => {
                previews.push(current_layout(d));
                previews.len() - 1
            }
        };
        let before = previews[pos].clone();
        let mut sim = before.clone();
        match simulate(op, i, d, &mut sim) {
            Ok(summary) => {
                let commands = commands::for_operation(op, d, &before)
                    .map(|cs| cs.iter().map(ToolCommand::display).collect())
                    .unwrap_or_default();
                previews[pos] = sim;
                steps.push(Step {
                    disk: d.id.clone(),
                    summary,
                    commands,
                    estimate: crate::estimate::step(op, d),
                });
            }
            Err(m) => {
                error = fail(m);
                break;
            }
        }
    }

    for preview in &mut previews {
        if let Some(d) = inv.disks.iter().find(|d| d.id == preview.disk) {
            let ids: Vec<String> = preview
                .regions
                .iter()
                .filter_map(|r| match &r.content {
                    RegionContent::Existing { partition } => Some(partition.clone()),
                    _ => None,
                })
                .collect();
            preview.resize = ids.iter().map(|id| resize_info(d, preview, id)).collect();
            if preview.scheme == SimScheme::Mbr && preview.partition_count() >= 4 {
                preview.new_partition_blocked = Some(MBR_FULL.into());
            }
        }
    }

    let estimate = steps
        .iter()
        .fold(crate::estimate::Estimate::default(), |t, s| {
            t.plus(s.estimate)
        });
    Plan {
        steps,
        previews,
        error,
        estimate,
        estimate_text: crate::estimate::describe(estimate),
    }
}

#[cfg(test)]
#[path = "ops_tests.rs"]
pub(crate) mod tests;
