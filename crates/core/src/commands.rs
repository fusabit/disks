//! The exact `diskutil` commands for each operation. Pure: this only builds
//! argument lists. Running them is `disk-io`'s job, and nothing else may.
//!
//! The command forms were checked on a disk image (see
//! scripts/make-test-disk.sh):
//! - `addPartition` needs an existing partition to follow, works only on
//!   GPT, and does not accept `R` (rest of disk) as a size;
//! - `partitionDisk` and `eraseDisk` add an EFI System partition on GPT,
//!   and `addPartition` picks its own start and size: neither is used.
//!   New tables are written empty by our own table writer (`new`, like
//!   GParted), and every new partition is our own table entry, exactly
//!   where the preview puts it, then formatted (`eraseVolume`, or the
//!   bundled `mke2fs`/`mkntfs`);
//! - partitions are deleted by our own table writer (`delete`): `eraseVolume
//!   free` also removes a helper partition after it (Apple_Boot), which
//!   the preview does not show; an APFS container is first turned into an
//!   HFS+ volume with `apfs deleteContainer <container> <name>`;
//! - APFS is only allowed on GPT;
//! - our table entries are written by `disk-io` (`crate::table`) while
//!   the disk is unmounted;
//! - macOS renumbers partition identifiers after such a change (and after
//!   `eraseVolume`), so later commands refer to the new partition by where
//!   it starts (see [`offset_placeholder`]); Apply resolves it after a
//!   rescan;
//! - an APFS physical store can't be erased with `eraseVolume`; `apfs
//!   deleteContainer <container> <name>` turns it into an HFS+ volume first;
//! - `resizeVolume` resizes HFS+; APFS uses `apfs resizeContainer`; exFAT
//!   and FAT can't be resized by diskutil (FAT16/FAT32 use the bundled
//!   `fatresize`, see below; exFAT can't be resized at all).
//!
//! ext4 and NTFS use the tools bundled in the app ([`FsTool`]; built by
//! `scripts/build-fs-tools.sh`), run on the raw partition device
//! (`/dev/rdiskNsM`), with the whole disk unmounted. Their partition
//! entries (type, size) are written by our own table writer, since
//! diskutil does not know these file systems:
//! - create: table `add`, then `mke2fs` / `mkntfs`;
//! - format: table `edit` (type), then `mke2fs` / `mkntfs`;
//! - grow: table `edit` (size), then `e2fsck -f -y` + `resize2fs`, or
//!   `ntfsresize`; shrink: the file system first, then the table entry;
//! - check: `e2fsck -f -n`, `ntfsfix -n` (read-only, on the raw device);
//! - repair: `e2fsck -f -y`, `ntfsfix`.
//!
//! FAT16/FAT32 resize uses the bundled `fatresize` (libparted's FAT
//! resizer, built for macOS with our own device backend). Our build
//! resizes only the file system on the partition device it is given and
//! never touches the partition table (`-n` is refused), so the table entry
//! is ours, like ext4/NTFS: `diskutil verifyVolume` (read-only, fsck_msdos
//! -n) first, then grow: table `edit` (size) + `fatresize -f -s <bytes>`;
//! shrink: `fatresize` first, then the table entry. It never converts
//! between FAT16 and FAT32 (that would need another partition type): the
//! limits in `crate::probe::fat_limits` keep the type.

use crate::model::{Disk, Partition};

pub mod windows;
use crate::ops::{DiskPreview, NewFs, Operation, RegionContent, SimScheme, TableScheme};
use crate::table::EntryKind;

/// File-system tools bundled inside the app (`Contents/Helpers/fs-tools/`),
/// never taken from `PATH`, Homebrew or MacPorts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsTool {
    Mke2fs,
    E2fsck,
    Resize2fs,
    Tune2fs,
    Mkntfs,
    Ntfsresize,
    Ntfsfix,
    Ntfslabel,
    Fatresize,
    /// Windows: HFS+ from Apple's diskdev_cmds (`scripts/windows/
    /// build-fs-tools.ps1`); macOS makes and checks HFS+ itself.
    NewfsHfs,
    FsckHfs,
}

impl FsTool {
    /// The tools bundled with the Windows app (e2fsprogs' e2label is
    /// bundled too, as tune2fs under its own name; we run tune2fs).
    pub const WINDOWS: [FsTool; 7] = [
        FsTool::NewfsHfs,
        FsTool::Fatresize,
        FsTool::FsckHfs,
        FsTool::Mke2fs,
        FsTool::E2fsck,
        FsTool::Resize2fs,
        FsTool::Tune2fs,
    ];

    pub const ALL: [FsTool; 9] = [
        FsTool::Mke2fs,
        FsTool::E2fsck,
        FsTool::Resize2fs,
        FsTool::Tune2fs,
        FsTool::Mkntfs,
        FsTool::Ntfsresize,
        FsTool::Ntfsfix,
        FsTool::Ntfslabel,
        FsTool::Fatresize,
    ];

    /// The executable's file name in the bundle.
    pub fn file_name(self) -> &'static str {
        match self {
            FsTool::Mke2fs => "mke2fs",
            FsTool::E2fsck => "e2fsck",
            FsTool::Resize2fs => "resize2fs",
            FsTool::Tune2fs => "tune2fs",
            FsTool::Mkntfs => "mkntfs",
            FsTool::Ntfsresize => "ntfsresize",
            FsTool::Ntfsfix => "ntfsfix",
            FsTool::Ntfslabel => "ntfslabel",
            FsTool::Fatresize => "fatresize",
            FsTool::NewfsHfs => "newfs_hfs",
            FsTool::FsckHfs => "fsck_hfs",
        }
    }
}

/// What runs a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Diskutil,
    /// Our own partition-table writer inside `disk-io` (no external
    /// program), with start and size in bytes (see [`crate::table`]):
    /// `add <disk> <GPT|MBR> <start> <size> <kind> <name>` and
    /// `edit <disk> <GPT|MBR> <start> <new size|-> <kind|->`, and
    /// `move <disk> <GPT|MBR> <from> <to> <length> <fat|ntfs|->`: copies a
    /// partition's data block by block (verified), then moves its entry.
    PartitionTable,
    /// A tool bundled in the app; `disk-io` finds it inside the bundle.
    Bundled(FsTool),
    /// Windows' Storage Management cmdlets: one fixed PowerShell script per
    /// verb inside `disk-io` ([`windows::VERBS`]), arguments passed as
    /// environment variables, never as script text.
    WinStorage,
}

impl Program {
    /// Absolute path of a system tool: never looked up in `PATH`. `None`
    /// for in-process and bundled programs (`disk-io` resolves those).
    pub fn path(self) -> Option<&'static str> {
        match self {
            Program::Diskutil => Some("/usr/sbin/diskutil"),
            Program::PartitionTable | Program::Bundled(_) | Program::WinStorage => None,
        }
    }

    /// Name shown in dry runs and logs.
    pub fn name(self) -> &'static str {
        match self {
            Program::Diskutil => "diskutil",
            Program::PartitionTable => "fusabit-write-table",
            Program::Bundled(t) => t.file_name(),
            Program::WinStorage => "windows-storage",
        }
    }
}

/// A fully specified command line. Arguments are passed as an argument
/// vector (no shell), so names with spaces or quotes are safe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCommand {
    pub program: Program,
    pub args: Vec<String>,
    /// Text fed to the command's standard input (e.g. a "y" confirmation).
    pub stdin: Option<String>,
    /// Whole disk this command acts on, e.g. `disk5`.
    pub disk: String,
    /// False for read-only checks.
    pub writes: bool,
    /// A failure is reported but does not stop the queue (e.g. mounting
    /// the volumes again afterwards).
    pub optional: bool,
    /// Exit codes that mean success (e2fsck: 1 = errors were corrected).
    pub ok_exit: &'static [i32],
}

/// Placeholder for a partition that an earlier, not yet executed step
/// creates. Only appears in dry-run output; never executed.
pub const PLACEHOLDER_PREFIX: &str = "<";

const OFFSET_PLACEHOLDER: &str = "<partition at byte ";

/// Tools that write get the block device (`/dev/disk5s2`): they write
/// pieces smaller than a sector (e2fsck's superblock update, mkntfs),
/// which a raw device refuses with EINVAL; the disk is unmounted first, so
/// the block device is free. Read-only checks get the raw device
/// (`/dev/rdisk5s2`), which macOS does not keep busy while a volume is
/// mounted (it mounts NTFS read-only). `ntfsresize -i` is the exception:
/// it needs the block device.
pub const DEVICE_PREFIX: &str = "/dev/r";

fn device(id: &str) -> String {
    format!("{DEVICE_PREFIX}{id}")
}

fn block_device(id: &str) -> String {
    format!("/dev/{id}")
}

/// The identifier (or placeholder) inside a device path argument.
pub fn device_target(arg: &str) -> Option<&str> {
    let rest = arg.strip_prefix("/dev/")?;
    Some(match rest.strip_prefix('r') {
        Some(r) if r.starts_with("disk") || r.starts_with(PLACEHOLDER_PREFIX) => r,
        _ => rest,
    })
}

/// Stands for "the partition that starts at `offset`", resolved at Apply
/// time after a rescan (identifiers change when the table changes).
/// The partition number in an identifier (`disk4s3` → 3).
pub fn partition_number(id: &str) -> Option<u32> {
    let (_, n) = id.strip_prefix("disk")?.split_once('s')?;
    n.parse().ok()
}

pub fn offset_placeholder(offset: u64) -> String {
    format!("{OFFSET_PLACEHOLDER}{offset}>")
}

impl ToolCommand {
    fn new(disk: &str, writes: bool, args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::Diskutil,
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: None,
            disk: disk.to_string(),
            writes,
            optional: false,
            ok_exit: &[0],
        }
    }

    fn bundled(disk: &str, tool: FsTool, writes: bool, args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::Bundled(tool),
            ..ToolCommand::new(disk, writes, args)
        }
    }

    fn table(disk: &str, args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::PartitionTable,
            ..ToolCommand::new(disk, true, args)
        }
    }

    fn optional(mut self) -> ToolCommand {
        self.optional = true;
        self
    }

    /// The offset of an "at byte" placeholder in the arguments, if any:
    /// `(argument index, offset)`. The placeholder is the whole argument,
    /// or follows `/dev/r` in a device path.
    pub fn offset_placeholder(&self) -> Option<(usize, u64)> {
        self.args.iter().enumerate().find_map(|(i, a)| {
            device_target(a)
                .unwrap_or(a)
                .strip_prefix(OFFSET_PLACEHOLDER)?
                .strip_suffix('>')?
                .parse()
                .ok()
                .map(|o| (i, o))
        })
    }

    /// Replaces the "at byte" placeholder with the partition's identifier.
    pub fn resolve_placeholder(&mut self, offset: u64, id: &str) {
        let ph = offset_placeholder(offset);
        for a in &mut self.args {
            if a.contains(&ph) {
                *a = a.replace(&ph, id);
            }
        }
    }

    /// [`Self::change`], with what the command itself reported where it
    /// adds something: a move says how much it copied ("only the 12 MB
    /// that ext4 uses, of 23 GB").
    pub fn change_with_output(&self, output: &str) -> Option<String> {
        let change = self.change()?;
        let copied = output
            .split_once("(copied only the ")
            .and_then(|(_, rest)| rest.split_once(", read back"))
            .map(|(what, _)| what);
        Some(match copied {
            Some(what) if change.contains("data copied and verified") => change.replace(
                "data copied and verified",
                &format!("copied and verified only the {what}"),
            ),
            _ => change,
        })
    }

    /// What this command changed on the disk, in plain words, once it has
    /// run successfully; `None` for commands that change nothing on it
    /// (checks, unmounting, mounting). Used for the report after Apply,
    /// which lists every change also when a later command failed.
    pub fn change(&self) -> Option<String> {
        if !self.writes {
            return None;
        }
        let a: Vec<&str> = self.args.iter().map(String::as_str).collect();
        let size = |s: &str| {
            s.trim_end_matches('B')
                .parse::<u64>()
                .map_or(s.to_string(), crate::units::format_bytes)
        };
        let windows_bundled = matches!(self.program, Program::Bundled(_))
            && self
                .args
                .iter()
                .any(|a| windows::parse_device_arg(a).is_some());
        if self.program == Program::WinStorage || windows_bundled {
            return windows::change(self, |s| match s.parse::<u64>() {
                Ok(b) => format!(
                    "{} from the start of the disk",
                    crate::units::format_bytes(b)
                ),
                Err(_) => s.to_string(),
            });
        }
        let dev = |d: &str| device_target(d).unwrap_or(d).to_string();
        let last = a.last().copied().unwrap_or("");
        let text = match (self.program, a.as_slice()) {
            (Program::Diskutil, ["unmountDisk" | "unmount" | "mount" | "mountDisk", ..]) => {
                return None
            }
            (Program::Diskutil, ["eraseVolume", "free", _, p]) => format!("deleted partition {p}"),
            (Program::Diskutil, ["eraseVolume", fs, _, p]) => {
                format!("erased {p} and formatted it as {fs}")
            }
            (Program::Diskutil, ["addPartition", after, fs, _, sz]) => {
                format!("added a {fs} partition of {} after {after}", size(sz))
            }
            (Program::Diskutil, ["apfs", "deleteContainer", c, ..]) => {
                format!("deleted APFS container {c}")
            }
            (Program::Diskutil, ["apfs", "resizeContainer", p, sz]) => {
                format!("resized APFS container {p} to {}", size(sz))
            }
            (Program::Diskutil, ["resizeVolume", p, sz]) => format!("resized {p} to {}", size(sz)),
            (Program::Diskutil, ["repairVolume", p]) => format!("repaired {p}"),
            (Program::Diskutil, ["repairDisk", d]) => format!("repaired the partition map of {d}"),
            (Program::Diskutil, ["eraseDisk", .., d] | ["partitionDisk", d, ..]) => {
                format!("erased all partitions on {d} and wrote a new partition table")
            }
            (Program::PartitionTable, ["new", _, scheme]) => {
                format!("erased all partitions and wrote a new {scheme} partition table")
            }
            (Program::PartitionTable, ["add", d, _, start, sz, ..]) => format!(
                "added a partition table entry on {d} at byte {start} ({})",
                size(sz)
            ),
            (Program::PartitionTable, ["fat32", _, _, start, len, name]) => format!(
                "formatted the partition at {} from the start of the disk as FAT32 ({}), {}",
                start
                    .parse::<u64>()
                    .map_or(start.to_string(), crate::units::format_bytes),
                size(len),
                if name.is_empty() {
                    "no name".to_string()
                } else {
                    format!("named \u{201c}{name}\u{201d}")
                }
            ),
            (Program::PartitionTable, ["delete", d, _, start]) => {
                format!("deleted the partition on {d} at byte {start} (its table entry)")
            }
            (Program::PartitionTable, ["edit", d, _, start, sz, kind]) => {
                let mut what = Vec::new();
                if *sz != "-" {
                    what.push(format!("size {}", size(sz)));
                }
                if *kind != "-" {
                    what.push(format!("type {kind}"));
                }
                format!(
                    "changed the partition table entry on {d} at byte {start}: {}",
                    what.join(", ")
                )
            }
            (Program::PartitionTable, ["move", d, _, from, to, len, _]) => format!(
                "moved a partition on {d} ({}) from byte {from} to byte {to}: data copied and verified, table entry updated",
                size(len)
            ),
            (Program::PartitionTable, ["resume", d, _, from, to, len, _]) => format!(
                "finished the interrupted move of a partition on {d} ({}) from byte {from} to byte {to}: data copied and verified, table entry updated",
                size(len)
            ),
            (Program::Bundled(FsTool::Mke2fs), _) => {
                let kind = a
                    .iter()
                    .position(|x| *x == "-t")
                    .and_then(|i| a.get(i + 1))
                    .copied()
                    .unwrap_or("ext4");
                format!("made an {kind} file system on {}", dev(last))
            }
            (Program::Bundled(FsTool::Tune2fs), ["-L", name, d]) => {
                if name.is_empty() {
                    format!("removed the name of the ext file system on {}", dev(d))
                } else {
                    format!("renamed the ext file system on {} to “{name}”", dev(d))
                }
            }
            (Program::Bundled(FsTool::Ntfslabel), [d, name]) => {
                if name.is_empty() {
                    format!("removed the name of the NTFS file system on {}", dev(d))
                } else {
                    format!("renamed the NTFS file system on {} to “{name}”", dev(d))
                }
            }
            (Program::Diskutil, ["rename", p, name]) => format!("renamed {p} to “{name}”"),
            (Program::Bundled(FsTool::Mkntfs), _) => {
                format!("made an NTFS file system on {}", dev(last))
            }
            (Program::Bundled(FsTool::E2fsck), _) => {
                format!("checked and fixed the ext file system on {}", dev(last))
            }
            (Program::Bundled(FsTool::Resize2fs), [d]) => {
                format!("grew the ext file system on {} to fill its partition", dev(d))
            }
            (Program::Bundled(FsTool::Resize2fs), [d, sz]) => format!(
                "resized the ext file system on {} to {}",
                dev(d),
                size(&(sz.trim_end_matches('K').parse::<u64>().unwrap_or(0) * 1024).to_string())
            ),
            (Program::Bundled(FsTool::Ntfsresize), _) => match a.iter().position(|x| *x == "-s") {
                Some(i) => format!(
                    "resized the NTFS file system on {} to {}",
                    dev(last),
                    size(a.get(i + 1).copied().unwrap_or(""))
                ),
                None => format!("grew the NTFS file system on {} to fill its partition", dev(last)),
            },
            (Program::Bundled(FsTool::Ntfsfix), _) => format!(
                "checked the NTFS file system on {} and marked it clean",
                dev(last)
            ),
            (Program::Bundled(FsTool::Fatresize), _) => match a.iter().position(|x| *x == "-s") {
                Some(i) => format!(
                    "resized the FAT file system on {} to {}",
                    dev(last),
                    size(a.get(i + 1).copied().unwrap_or(""))
                ),
                None => format!("resized the FAT file system on {}", dev(last)),
            },
            _ => format!("ran {}", self.display()),
        };
        Some(text)
    }

    /// Shell-style rendering for dry runs and logs, e.g.
    /// `diskutil addPartition disk5s2 ExFAT 'My Data' 500000000B`.
    pub fn display(&self) -> String {
        let mut out = String::from(self.program.name());
        for a in &self.args {
            out.push(' ');
            out.push_str(&shell_quote(a));
        }
        if let Some(input) = &self.stdin {
            out = format!(
                "printf {} | {out}",
                shell_quote(&input.replace('\n', "\\n"))
            );
        }
        out
    }

    /// True if an argument still refers to a not-yet-created partition.
    pub fn has_placeholder(&self) -> bool {
        self.args.iter().any(|a| {
            device_target(a)
                .unwrap_or(a)
                .starts_with(PLACEHOLDER_PREFIX)
        })
    }
}

fn shell_quote(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./%".contains(c))
        && !s.starts_with(PLACEHOLDER_PREFIX);
    // Placeholders are shown as they are; they are never executed.
    if plain
        || device_target(s)
            .unwrap_or(s)
            .starts_with(PLACEHOLDER_PREFIX)
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

fn personality(fs: NewFs) -> &'static str {
    match fs {
        NewFs::Apfs => "APFS",
        NewFs::Exfat => "ExFAT",
        NewFs::Fat32 => "FAT32",
        NewFs::Fat16 => "MS-DOS FAT16",
        NewFs::HfsPlus => "JHFS+",
        // Never passed to diskutil (see `make_fs`); a neutral placeholder.
        NewFs::Ext4 | NewFs::Ext3 | NewFs::Ext2 | NewFs::Ntfs => "free",
    }
}

fn entry_kind(fs: NewFs) -> EntryKind {
    match fs {
        // An entry of APFS type is taken for an APFS physical store, which
        // `eraseVolume` refuses; from HFS+ it makes the APFS container (and
        // sets the APFS type itself).
        NewFs::Apfs => EntryKind::HfsPlus,
        NewFs::Exfat => EntryKind::BasicData,
        NewFs::Fat32 => EntryKind::Fat32,
        NewFs::Fat16 => EntryKind::Fat16,
        NewFs::HfsPlus => EntryKind::HfsPlus,
        NewFs::Ext4 | NewFs::Ext3 | NewFs::Ext2 => EntryKind::Linux,
        NewFs::Ntfs => EntryKind::BasicData,
    }
}

/// `ntfsfix -d` on the NTFS volume of `target` (identifier or
/// placeholder), as the last part of every operation that writes NTFS
/// (create, format, resize): it checks the volume, fixes what it safely
/// can and clears the "dirty" flag, so Windows never asks for chkdsk
/// because of our own change and a later resize is not blocked.
fn ntfs_clean(id: &str, target: &str) -> ToolCommand {
    ToolCommand::bundled(id, FsTool::Ntfsfix, true, &["-d", &block_device(target)])
}

/// Makes an ext2/3/4 or NTFS file system on partition `target` (an
/// identifier, or a placeholder for one) that starts at byte `start`.
/// NTFS ends with [`ntfs_clean`].
fn make_fs(
    id: &str,
    fs: NewFs,
    name: &str,
    target: &str,
    start: u64,
    block: u64,
) -> Vec<ToolCommand> {
    // An empty name means no label at all: neither tool is given -L.
    let label: Vec<&str> = if name.is_empty() {
        vec![]
    } else {
        vec!["-L", name]
    };
    match fs {
        NewFs::Ntfs => {
            let (sector, hidden) = (block.to_string(), (start / block).to_string());
            let dev = block_device(target);
            // -Q quick (no zeroing); -F because mkntfs does not
            // recognise macOS device nodes; -s/-p because it can't ask
            // macOS for the sector size and start.
            let mut args = vec![
                "-Q", "-F", "-s", &sector, "-p", &hidden, "-H", "255", "-S", "63",
            ];
            args.extend(&label);
            args.push(&dev);
            vec![
                ToolCommand::bundled(id, FsTool::Mkntfs, true, &args),
                ntfs_clean(id, target),
            ]
        }
        _ => {
            let dev = block_device(target);
            let kind = match fs {
                NewFs::Ext2 => "ext2",
                NewFs::Ext3 => "ext3",
                _ => "ext4",
            };
            // Quick format: the inode tables and the journal are not
            // zeroed now (Linux initialises the inode tables in the
            // background on first mount; uninitialised groups are
            // flagged, so nothing reads them as data). ext2 has neither
            // a journal nor flagged groups: its inode tables are written.
            let lazy = if fs == NewFs::Ext2 {
                "lazy_itable_init=0"
            } else {
                "lazy_itable_init=1,lazy_journal_init=1"
            };
            let mut args = vec!["-F", "-q", "-t", kind, "-E", lazy];
            args.extend(&label);
            args.push(&dev);
            vec![ToolCommand::bundled(id, FsTool::Mke2fs, true, &args)]
        }
    }
}

/// Block size used for table entries.
fn block_of(d: &Disk) -> u64 {
    d.block_size.filter(|&b| b >= 512).unwrap_or(512)
}

/// `edit` table command: new size and/or kind of the entry at `start`.
fn table_edit(
    d: &Disk,
    scheme: &str,
    start: u64,
    size: Option<u64>,
    kind: Option<EntryKind>,
) -> ToolCommand {
    let (start, size) = (
        start.to_string(),
        size.map_or("-".to_string(), |s| s.to_string()),
    );
    ToolCommand::table(
        &d.id,
        &[
            "edit",
            &d.id,
            scheme,
            &start,
            &size,
            kind.map_or("-", |k| k.arg()),
        ],
    )
}

fn disk_scheme(d: &Disk) -> Result<&'static str, String> {
    match d.scheme {
        crate::model::PartitionScheme::Gpt => Ok("GPT"),
        crate::model::PartitionScheme::Mbr => Ok("MBR"),
        _ => Err(format!("{} has no GPT or MBR partition table", d.id)),
    }
}

fn partition_offset(d: &Disk, partition: &str) -> Result<u64, String> {
    d.partitions
        .iter()
        .find(|p| p.id == partition)
        .and_then(|p| p.offset)
        .ok_or_else(|| format!("{} did not report where {partition} starts.", d.os_name()))
}

fn fs_of(d: &Disk, partition: &str) -> crate::FsKind {
    d.partitions
        .iter()
        .find(|p| p.id == partition)
        .map_or(crate::FsKind::Unknown, |p| p.fs)
}

/// FAT12, FAT16 and FAT32 (not exFAT).
pub fn is_fat(fs: crate::FsKind) -> bool {
    matches!(
        fs,
        crate::FsKind::Fat12 | crate::FsKind::Fat16 | crate::FsKind::Fat32
    )
}

/// FAT file systems the bundled fatresize resizes (not FAT12, not exFAT).
pub fn is_resizable_fat(fs: crate::FsKind) -> bool {
    matches!(fs, crate::FsKind::Fat16 | crate::FsKind::Fat32)
}

fn is_ext(fs: crate::FsKind) -> bool {
    matches!(
        fs,
        crate::FsKind::Ext2 | crate::FsKind::Ext3 | crate::FsKind::Ext4
    )
}

fn scheme_arg(s: SimScheme) -> Option<&'static str> {
    match s {
        SimScheme::Gpt => Some("GPT"),
        SimScheme::Mbr => Some("MBR"),
        _ => None,
    }
}

fn bytes(size: u64) -> String {
    format!("{size}B")
}

/// The APFS container stored on `partition`, if it is one.
fn container_of<'a>(d: &'a Disk, partition: &str) -> Option<&'a str> {
    d.partitions
        .iter()
        .find(|p| p.id == partition)
        .and_then(|p| p.apfs_container.as_ref())
        .map(|c| c.id.as_str())
}

/// Commands for one operation, given the simulated layout just before it
/// (`before`). When `before` comes from a fresh scan (as at Apply time),
/// the result never contains placeholders.
pub fn for_operation(
    op: &Operation,
    d: &Disk,
    before: &DiskPreview,
) -> Result<Vec<ToolCommand>, String> {
    if d.is_windows() {
        return windows::for_operation(op, d, before);
    }
    let id = d.id.as_str();
    match op {
        // A completely empty table, written by our own table writer (no
        // EFI System partition, unlike `diskutil eraseDisk`), so the disk
        // is exactly what the preview shows: free space only.
        Operation::NewPartitionTable { scheme, .. } => Ok(vec![
            ToolCommand::new(id, true, &["unmountDisk", id]),
            ToolCommand::table(
                id,
                &[
                    "new",
                    id,
                    match scheme {
                        TableScheme::Gpt => "GPT",
                        TableScheme::Mbr => "MBR",
                    },
                ],
            ),
        ]),

        Operation::CreatePartition {
            offset,
            size,
            fs,
            name,
            start,
            ..
        } => {
            let name = fs.normalise_name(name)?;
            let scheme = scheme_arg(before.scheme).ok_or("no partition table")?;
            let idx = before
                .regions
                .iter()
                .position(|r| {
                    matches!(r.content, RegionContent::Free)
                        && *offset >= r.offset.saturating_sub(16 * crate::units::MIB)
                        && *offset < r.offset + r.size
                })
                .ok_or("no free space at that position")?;
            let region = &before.regions[idx];
            // Always our own table entry, exactly where and as large as
            // the preview shows (`ops::created_extent`), then the file
            // system on it: `diskutil partitionDisk`/`addPartition` choose
            // their own start and size, and `partitionDisk` adds an EFI
            // System partition on GPT.
            let block = block_of(d);
            let (start, len) = crate::ops::created_extent(region, *start, *size, block)
                .ok_or("no room for the partition after alignment")?;
            let (start_arg, len_arg) = (start.to_string(), len.to_string());
            let target = offset_placeholder(start);
            let mut cmds = vec![
                ToolCommand::new(id, true, &["unmountDisk", id]),
                ToolCommand::table(
                    id,
                    &[
                        "add",
                        id,
                        scheme,
                        &start_arg,
                        &len_arg,
                        entry_kind(*fs).arg(),
                        &name,
                    ],
                ),
            ];
            if fs.bundled() {
                cmds.extend(make_fs(id, *fs, &name, &target, start, block));
            } else {
                cmds.push(ToolCommand::new(
                    id,
                    true,
                    &["eraseVolume", personality(*fs), &name, &target],
                ));
            }
            Ok(cmds)
        }

        // Our own table write removes exactly this entry: `diskutil
        // eraseVolume free` (and `apfs deleteContainer` without a name)
        // also remove a helper partition after it (Apple_Boot), which
        // the preview does not show. An APFS container is first turned
        // into a plain HFS+ volume (the entry stays), so macOS lets go of
        // the container before the entry goes.
        Operation::DeletePartition { partition, .. } => {
            let start = partition_offset(d, partition)?;
            let mut cmds = Vec::new();
            if let Some(container) = container_of(d, partition) {
                cmds.push(ToolCommand::new(
                    id,
                    true,
                    &["apfs", "deleteContainer", container, "Untitled"],
                ));
            }
            cmds.push(ToolCommand::new(id, true, &["unmountDisk", id]));
            cmds.push(ToolCommand::table(
                id,
                &["delete", id, disk_scheme(d)?, &start.to_string()],
            ));
            Ok(cmds)
        }

        Operation::FormatPartition {
            partition,
            fs,
            name,
            ..
        } => {
            let name = fs.normalise_name(name)?;
            if fs.bundled() {
                // ext4 / NTFS: set the partition type, then make the file
                // system with the bundled tool, with the disk unmounted.
                let start = partition_offset(d, partition)?;
                let mut cmds = Vec::new();
                if let Some(container) = container_of(d, partition) {
                    cmds.push(ToolCommand::new(
                        id,
                        true,
                        &["apfs", "deleteContainer", container, &name],
                    ));
                }
                cmds.extend([
                    ToolCommand::new(id, true, &["unmountDisk", id]),
                    table_edit(d, disk_scheme(d)?, start, None, Some(entry_kind(*fs))),
                ]);
                cmds.extend(make_fs(
                    id,
                    *fs,
                    &name,
                    &offset_placeholder(start),
                    start,
                    block_of(d),
                ));
                return Ok(cmds);
            }
            match container_of(d, partition) {
                // An APFS physical store: deleting the container leaves an
                // HFS+ volume with the new name, which is then erased as
                // the chosen file system (it keeps its identifier).
                Some(container) => {
                    let mut cmds = vec![ToolCommand::new(
                        id,
                        true,
                        &["apfs", "deleteContainer", container, &name],
                    )];
                    if *fs != NewFs::HfsPlus {
                        cmds.push(ToolCommand::new(
                            id,
                            true,
                            &["eraseVolume", personality(*fs), &name, partition],
                        ));
                    }
                    Ok(cmds)
                }
                None => Ok(vec![ToolCommand::new(
                    id,
                    true,
                    &["eraseVolume", personality(*fs), &name, partition],
                )]),
            }
        }

        Operation::ResizePartition {
            partition,
            size,
            new_start: Some(to),
            ..
        } if d
            .partitions
            .iter()
            .any(|p| p.id == *partition && p.offset.is_some_and(|o| o != *to)) =>
        {
            move_commands(d, before, partition, *size, *to)
        }
        Operation::ResizePartition {
            partition, size, ..
        } if is_ext(fs_of(d, partition)) || fs_of(d, partition) == crate::FsKind::Ntfs => {
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == *partition)
                .ok_or_else(|| format!("{partition} is not on this disk."))?;
            let start = p.offset.ok_or_else(|| {
                format!("{} did not report where {partition} starts.", d.os_name())
            })?;
            let block = block_of(d);
            let size = *size / block * block;
            let scheme = disk_scheme(d)?;
            let unmount = ToolCommand::new(id, true, &["unmountDisk", id]);
            let table = table_edit(d, scheme, start, Some(size), None);
            let ext = is_ext(p.fs);
            let fsck = |dev: &str| ToolCommand {
                ok_exit: &[0, 1],
                ..ToolCommand::bundled(id, FsTool::E2fsck, true, &["-f", "-y", dev])
            };
            // NTFS, like GParted: check first (read-only; exit 1 on real
            // errors, which stops the step before anything is written), then
            // resize. Both with -f, so the "scheduled for check" flag an
            // earlier resize (ours, or Windows') left never blocks it.
            let ntfs_check = |dev: &str| {
                ToolCommand::bundled(id, FsTool::Ntfsresize, false, &["-f", "-c", "-P", dev])
            };
            let ntfs_resize = |dev: &str, to: Option<u64>| {
                let to = to.map(|b| b.to_string());
                let mut args = vec!["-f", "-P"];
                if let Some(b) = &to {
                    args.extend(["-s", b.as_str()]);
                }
                args.push(dev);
                let mut c = ToolCommand::bundled(id, FsTool::Ntfsresize, true, &args);
                // "Are you sure you want to proceed (y/[n])?" The user
                // already confirmed in our dialog.
                c.stdin = Some("y\n".into());
                c
            };
            if size > p.size {
                // Grow: the entry first, then the file system fills it.
                let dev = block_device(&offset_placeholder(start));
                let mut cmds = vec![unmount, table];
                if ext {
                    cmds.push(fsck(&dev));
                    cmds.push(ToolCommand::bundled(id, FsTool::Resize2fs, true, &[&dev]));
                } else {
                    cmds.push(ntfs_check(&dev));
                    cmds.push(ntfs_resize(&dev, None));
                    cmds.push(ntfs_clean(id, &offset_placeholder(start)));
                }
                Ok(cmds)
            } else {
                // Shrink: the file system first, then the entry.
                let dev = block_device(partition);
                let mut cmds = vec![unmount];
                if ext {
                    let kib = format!("{}K", size / 1024);
                    cmds.push(fsck(&dev));
                    cmds.push(ToolCommand::bundled(
                        id,
                        FsTool::Resize2fs,
                        true,
                        &[&dev, &kib],
                    ));
                    cmds.push(table);
                } else {
                    cmds.push(ntfs_check(&dev));
                    cmds.push(ntfs_resize(&dev, Some(size)));
                    cmds.push(table);
                    // After the table change: ntfsfix also checks the
                    // backup boot sector at the end of the partition.
                    cmds.push(ntfs_clean(id, &offset_placeholder(start)));
                }
                Ok(cmds)
            }
        }
        Operation::ResizePartition {
            partition, size, ..
        } if is_resizable_fat(fs_of(d, partition)) => {
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == *partition)
                .ok_or_else(|| format!("{partition} is not on this disk."))?;
            let start = p.offset.ok_or_else(|| {
                format!("{} did not report where {partition} starts.", d.os_name())
            })?;
            let block = block_of(d);
            let size = *size / block * block;
            let scheme = disk_scheme(d)?;
            let table = table_edit(d, scheme, start, Some(size), None);
            // Read-only (fsck_msdos -n): a damaged FAT is never resized;
            // the failure stops the step before anything is written.
            let check = ToolCommand::new(id, false, &["verifyVolume", partition]);
            let fatresize = |dev: &str| {
                ToolCommand::bundled(
                    id,
                    FsTool::Fatresize,
                    true,
                    &["-f", "-s", &size.to_string(), dev],
                )
            };
            let mut cmds = vec![ToolCommand::new(id, true, &["unmountDisk", id]), check];
            if size > p.size {
                // Grow: the entry first, then the file system fills it.
                cmds.push(table);
                cmds.push(fatresize(&block_device(&offset_placeholder(start))));
            } else {
                // Shrink: the file system first, then the entry.
                cmds.push(fatresize(&block_device(partition)));
                cmds.push(table);
            }
            Ok(cmds)
        }
        Operation::ResizePartition {
            partition, size, ..
        } => Ok(vec![match container_of(d, partition) {
            Some(_) => ToolCommand::new(
                id,
                true,
                &["apfs", "resizeContainer", partition, &bytes(*size)],
            ),
            None => ToolCommand::new(id, true, &["resizeVolume", partition, &bytes(*size)]),
        }]),

        Operation::RenamePartition {
            partition, name, ..
        } => rename_commands(d, partition, name),

        Operation::Repair {
            partition: Some(p), ..
        } if is_ext(fs_of(d, p)) => Ok(vec![ToolCommand {
            ok_exit: &[0, 1],
            ..ToolCommand::bundled(id, FsTool::E2fsck, true, &["-f", "-y", &block_device(p)])
        }]),
        Operation::Repair {
            partition: Some(p), ..
        } if fs_of(d, p) == crate::FsKind::Ntfs => Ok(vec![
            // macOS mounts NTFS read-only; it must be unmounted to fix it.
            ToolCommand::new(id, true, &["unmount", p]).optional(),
            ToolCommand::bundled(id, FsTool::Ntfsfix, true, &[&block_device(p)]),
        ]),
        Operation::Repair {
            partition: Some(p), ..
        } => {
            let target = container_of(d, p).unwrap_or(p);
            Ok(vec![ToolCommand::new(id, true, &["repairVolume", target])])
        }
        Operation::Repair {
            partition: None, ..
        } => {
            let mut cmd = ToolCommand::new(id, true, &["repairDisk", id]);
            // repairDisk asks "Repairing the partition map might erase …,
            // proceed? (y/N)". The user already confirmed in our dialog.
            cmd.stdin = Some("y\n".into());
            Ok(vec![cmd])
        }
    }
}

/// Rename: the file system's own tool, on the partition as it is now.
/// - ext2/3/4: `tune2fs -L` (also `e2label`'s job), on the block device;
///   macOS never mounts ext;
/// - NTFS: `ntfslabel <device> <name>`, unmounted (macOS mounts NTFS
///   read-only, and ntfs-3g's tools refuse a mounted volume); the helper
///   mounts it again at the end if it was mounted;
/// - APFS, HFS+, exFAT, FAT: `diskutil rename`, which only works on a
///   mounted volume (tested on disk images: "Volume must be mounted"). A
///   volume that is not mounted is mounted for the rename and unmounted
///   again (the helper lets those mounts through), so it is left as it
///   was. APFS: the container's first volume that is not macOS's own.
fn rename_commands(d: &Disk, partition: &str, name: &str) -> Result<Vec<ToolCommand>, String> {
    let id = d.id.as_str();
    let p = d
        .partitions
        .iter()
        .find(|p| p.id == partition)
        .ok_or_else(|| format!("{partition} is not on this disk."))?;
    let name = crate::ops::rename_check(p.fs, name)?;
    if is_ext(p.fs) {
        return Ok(vec![ToolCommand::bundled(
            id,
            FsTool::Tune2fs,
            true,
            &["-L", &name, &block_device(partition)],
        )]);
    }
    if p.fs == crate::FsKind::Ntfs {
        let mut cmds = Vec::new();
        if p.mount_point.is_some() {
            cmds.push(ToolCommand::new(id, true, &["unmount", partition]));
        }
        cmds.push(ToolCommand::bundled(
            id,
            FsTool::Ntfslabel,
            true,
            &[&block_device(partition), &name],
        ));
        return Ok(cmds);
    }
    let (target, mounted) = match &p.apfs_container {
        Some(_) => {
            let v = p
                .renamable_volume()
                .ok_or("This APFS container has no volume to rename.")?;
            (v.id.as_str(), v.mount_point.is_some())
        }
        None => (partition, p.mount_point.is_some()),
    };
    let rename = ToolCommand::new(id, true, &["rename", target, &name]);
    Ok(if mounted {
        vec![rename]
    } else {
        vec![
            ToolCommand::new(id, true, &["mount", target]),
            rename,
            ToolCommand::new(id, true, &["unmount", target]),
        ]
    })
}

/// Move/Resize: shrink in place first (if smaller), check the file system
/// (read-only), copy its data to `to` and move the table entry (one
/// `move` command in `disk-io`, verified block by block), check the copy,
/// then grow in place at `to` (if larger).
fn move_commands(
    d: &Disk,
    before: &DiskPreview,
    partition: &str,
    size: u64,
    to: u64,
) -> Result<Vec<ToolCommand>, String> {
    let id = d.id.as_str();
    let p = d
        .partitions
        .iter()
        .find(|p| p.id == partition)
        .ok_or_else(|| format!("{partition} is not on this disk."))?;
    let from = p
        .offset
        .ok_or_else(|| format!("{} did not report where {partition} starts.", d.os_name()))?;
    let block = block_of(d);
    let size = size / block * block;
    let scheme = disk_scheme(d)?;
    let tag = move_tag(p.fs)?;
    let mut cmds = Vec::new();
    let mut len = p.size / block * block;
    if size < len {
        let shrink = Operation::ResizePartition {
            disk: id.into(),
            partition: partition.into(),
            offset: Some(from),
            size,
            new_start: None,
        };
        cmds.extend(for_operation(&shrink, d, before)?);
        len = size;
    }
    let source = if cmds.is_empty() {
        partition.to_string()
    } else {
        offset_placeholder(from)
    };
    cmds.push(ToolCommand::new(id, true, &["unmountDisk", id]));
    // Read-only: a damaged file system is never moved.
    cmds.push(fs_check(id, p.fs, &source));
    cmds.extend(move_tail(
        d, before, partition, "move", scheme, tag, from, to, len, size, p.fs,
    )?);
    Ok(cmds)
}

/// What `fusabit-write-table move` corrects in the boot sector.
pub(crate) fn move_tag(fs: crate::FsKind) -> Result<&'static str, String> {
    Ok(match fs {
        crate::FsKind::Fat16 | crate::FsKind::Fat32 => "fat",
        crate::FsKind::Ntfs => "ntfs",
        crate::FsKind::Exfat => "exfat",
        fs if is_ext(fs) || fs == crate::FsKind::HfsPlus => "-",
        fs => return Err(format!("{} partitions can't be moved.", fs.label())),
    })
}

/// Read-only check of a file system before and after a move.
fn fs_check(id: &str, fs: crate::FsKind, target: &str) -> ToolCommand {
    match fs {
        fs if is_ext(fs) => {
            ToolCommand::bundled(id, FsTool::E2fsck, false, &["-f", "-n", &device(target)])
        }
        crate::FsKind::Ntfs => ToolCommand::bundled(
            id,
            FsTool::Ntfsresize,
            false,
            &["-f", "-c", "-P", &block_device(target)],
        ),
        _ => ToolCommand::new(id, false, &["verifyVolume", target]),
    }
}

/// The copy (`verb` "move" or "resume"), the same check on the copy, then
/// growing at the new place when `size` is larger than the copied `len`.
#[allow(clippy::too_many_arguments)]
fn move_tail(
    d: &Disk,
    before: &DiskPreview,
    partition: &str,
    verb: &str,
    scheme: &str,
    tag: &str,
    from: u64,
    to: u64,
    len: u64,
    size: u64,
    fs: crate::FsKind,
) -> Result<Vec<ToolCommand>, String> {
    let id = d.id.as_str();
    let mut cmds = vec![ToolCommand::table(
        id,
        &[
            verb,
            id,
            scheme,
            &from.to_string(),
            &to.to_string(),
            &len.to_string(),
            tag,
        ],
    )];
    let moved = offset_placeholder(to);
    cmds.push(fs_check(id, fs, &moved));
    if size > len {
        // Grow at the new place, as if the partition had always been there.
        let mut d2 = d.clone();
        let q = d2
            .partitions
            .iter_mut()
            .find(|q| q.id == partition)
            .ok_or_else(|| format!("{partition} is not on this disk."))?;
        q.id = moved.clone();
        q.offset = Some(to);
        q.size = len;
        q.fs = fs;
        let grow = Operation::ResizePartition {
            disk: id.into(),
            partition: moved.clone(),
            offset: Some(to),
            size,
            new_start: None,
        };
        cmds.extend(for_operation(&grow, &d2, before)?);
    } else if fs == crate::FsKind::Ntfs {
        cmds.push(ntfs_clean(id, &moved));
    }
    Ok(cmds)
}

/// Finishes a move a disconnection interrupted: the copy goes on from its
/// progress record (`fusabit-write-table resume`), then the copy is
/// checked and, when the move also grew the partition, grown. The
/// partition is still listed at `from` (its table entry is moved last); its
/// file system `fs` comes from the record, since the data at `from` may be
/// partly overwritten. No check before: the source is half moved.
#[allow(clippy::too_many_arguments)]
pub fn resume_move(
    d: &Disk,
    before: &DiskPreview,
    from: u64,
    to: u64,
    len: u64,
    size: u64,
    fs: crate::FsKind,
) -> Result<Vec<ToolCommand>, String> {
    if d.is_windows() {
        return windows::resume_move(d, from, to, len, size, fs);
    }
    let id = d.id.as_str();
    let block = block_of(d);
    let scheme = disk_scheme(d)?;
    let tag = move_tag(fs)?;
    if len == 0 || len % block != 0 || size < len {
        return Err("The interrupted move's record is not valid.".into());
    }
    let p = d
        .partitions
        .iter()
        .find(|p| p.offset == Some(from) && p.size >= len)
        .ok_or_else(|| {
            format!("{id} has no partition at byte {from} any more: this is not the disk the move was interrupted on, or it was changed since.")
        })?;
    let mut cmds = vec![ToolCommand::new(id, true, &["unmountDisk", id])];
    cmds.extend(move_tail(
        d, before, &p.id, "resume", scheme, tag, from, to, len, size, fs,
    )?);
    Ok(cmds)
}

/// Read-only check of a partition (its file system) or of the whole disk
/// (its partition map). Runs immediately; never queued.
pub fn verify(d: &Disk, partition: Option<&str>) -> ToolCommand {
    match partition {
        Some(p) if is_ext(fs_of(d, p)) => {
            ToolCommand::bundled(&d.id, FsTool::E2fsck, false, &["-f", "-n", &device(p)])
        }
        Some(p) if fs_of(d, p) == crate::FsKind::Ntfs => {
            // Raw device: macOS keeps the block device of a mounted
            // (read-only) NTFS volume busy.
            ToolCommand::bundled(&d.id, FsTool::Ntfsfix, false, &["-n", &device(p)])
        }
        Some(p) => {
            let target = container_of(d, p).unwrap_or(p);
            ToolCommand::new(&d.id, false, &["verifyVolume", target])
        }
        None => ToolCommand::new(&d.id, false, &["verifyDisk", &d.id]),
    }
}

/// Read-only queries that tell how far an ext, NTFS or FAT16/32 file
/// system can shrink (and how much of it is in use). `None` for other
/// file systems.
/// `ntfsresize -i` needs the block device, so it only works while macOS
/// has not mounted the volume; when it has, the space in use comes from
/// macOS instead (see `disk-io`'s probe).
pub fn fs_limits(d: &Disk, partition: &str) -> Option<ToolCommand> {
    let fs = fs_of(d, partition);
    let dev = device(partition);
    if is_ext(fs) {
        Some(ToolCommand::bundled(
            &d.id,
            FsTool::Resize2fs,
            false,
            &["-P", &dev],
        ))
    } else if fs == crate::FsKind::Ntfs {
        Some(ToolCommand::bundled(
            &d.id,
            FsTool::Ntfsresize,
            false,
            // -f: a volume marked for a check (after a resize) still
            // reports its limits.
            &["-f", "-i", "-P", &block_device(partition)],
        ))
    } else if is_resizable_fat(fs) {
        // `fatresize -i`: "Min size: N" (the space in use, in bytes).
        Some(ToolCommand::bundled(
            &d.id,
            FsTool::Fatresize,
            false,
            &["-i", &dev],
        ))
    } else {
        None
    }
}

/// Mounts one partition again after Apply (only partitions that were
/// mounted before, or are new). Optional: macOS can't mount every file
/// system.
pub fn mount_partition(disk: &str, partition: &str) -> ToolCommand {
    ToolCommand::new(disk, true, &["mount", partition]).optional()
}

/// Mount (`mount`) or unmount a partition now, outside the queue (no
/// data changes). An APFS partition is its container: all its volumes.
/// Never forced: an unmount that apps prevent fails, and the caller says
/// which app.
pub fn mount_toggle(d: &Disk, partition: &str, mount: bool) -> Result<ToolCommand, String> {
    if d.is_windows() {
        return windows::mount_toggle(d, partition, mount);
    }
    let p = d
        .partitions
        .iter()
        .find(|p| p.id == partition)
        .ok_or_else(|| format!("{partition} is not on {}.", d.id))?;
    if p.fs == crate::FsKind::Unallocated {
        return Err("Free space can't be mounted.".into());
    }
    let mounted = p.mount_point.is_some()
        || p.apfs_container
            .as_ref()
            .is_some_and(|c| c.volumes.iter().any(|v| v.mount_point.is_some()));
    if mount && !mounted && !p.fs.mountable() {
        return Err(format!("macOS can't mount {} partitions.", p.fs.label()));
    }
    Ok(match (&p.apfs_container, mount) {
        (Some(c), true) => ToolCommand::new(&d.id, true, &["mountDisk", &c.id]),
        (Some(c), false) => ToolCommand::new(&d.id, true, &["unmountDisk", &c.id]),
        (None, true) => ToolCommand::new(&d.id, true, &["mount", partition]),
        (None, false) => ToolCommand::new(&d.id, true, &["unmount", partition]),
    })
}

/// Eject a whole disk now, outside the queue, like Eject in Finder or
/// Disk Utility: `diskutil eject` unmounts every volume (APFS containers
/// on it too) and detaches it; a disk image is detached from its file.
/// Never forced: apps that keep a volume busy make it fail, and the caller
/// says which. Refused for the internal disk.
pub fn eject_disk(d: &Disk) -> Result<ToolCommand, String> {
    if d.is_windows() {
        return windows::eject_disk(d);
    }
    if d.location == crate::Location::Internal {
        return Err("The internal disk can't be ejected.".into());
    }
    Ok(ToolCommand::new(&d.id, true, &["eject", &d.id]))
}

/// Read-only: the NTFS volume label (`ntfslabel <device>` prints it).
pub fn ntfs_label(d: &Disk, partition: &str) -> ToolCommand {
    ToolCommand::bundled(&d.id, FsTool::Ntfslabel, false, &[&device(partition)])
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;

/// Why `cmd` must not run on `d` because of a locked partition or table
/// (`Partition::locked`, `Disk::table_locked`), or `None`. `disk-io`
/// checks every writing command with it, after `ops::plan` refused the
/// operation already: nothing names a locked partition, replaces a locked
/// table, or writes a table entry that overlaps a locked partition.
pub fn locked_conflict(cmd: &ToolCommand, d: &Disk) -> Option<String> {
    if !cmd.writes {
        return None;
    }
    let locked: Vec<&Partition> = d.partitions.iter().filter(|p| p.locked.is_some()).collect();
    for a in &cmd.args {
        let id = device_target(a).unwrap_or(a);
        if let Some(p) = locked.iter().find(|p| p.id == id) {
            return Some(format!("{} is locked", p.id));
        }
    }
    let args: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
    let num = |s: &str| s.parse::<u64>().ok();
    let extents: Vec<(u64, u64)> = match (cmd.program, &args[..]) {
        (Program::WinStorage, [_, _, "all", ..]) => {
            return (!locked.is_empty() || d.table_locked.is_some())
                .then(|| format!("{} has locked partitions", d.id))
        }
        (Program::WinStorage, ["add", _, start, size, ..]) => {
            vec![(num(start)?, num(size)?.max(1))]
        }
        (Program::WinStorage, [_, _, start, ..]) => vec![(num(start)?, 1)],
        (Program::WinStorage, _) => return Some(format!("unknown command: {}", cmd.display())),
        (Program::PartitionTable, _) => match table_extents(cmd, d, &locked, &args) {
            Ok(v) => v,
            Err(r) => return r,
        },
        _ => return None,
    };
    for (start, len) in extents {
        for p in &locked {
            let Some(ps) = p.offset else {
                return Some(format!("{} is locked and its start is unknown", p.id));
            };
            if start < ps + p.size && ps < start.saturating_add(len) {
                return Some(format!(
                    "the change at byte {start} overlaps {}, which is locked",
                    p.id
                ));
            }
        }
    }
    None
}

/// The places a table command writes. `Err(r)`: `locked_conflict`
/// answers `r` at once (refused, or nothing to check).
fn table_extents(
    cmd: &ToolCommand,
    d: &Disk,
    locked: &[&Partition],
    args: &[&str],
) -> Result<Vec<(u64, u64)>, Option<String>> {
    let num = |s: &str| s.parse::<u64>().ok().ok_or(None);
    Ok(match args {
        ["new", ..] => {
            return Err(d
                .table_locked
                .as_ref()
                .map(|why| format!("the partition table of {} is locked: {why}", d.id)))
        }
        ["add", _, _, start, size, ..] | ["edit", _, _, start, size, _] => {
            let s = num(start)?;
            vec![(s, size.parse::<u64>().unwrap_or(1).max(1))]
        }
        ["delete", _, _, start] => vec![(num(start)?, 1)],
        ["fat32", _, _, start, len, _] => vec![(num(start)?, num(len)?.max(1))],
        ["move" | "resume", _, _, from, to, len, ..] => {
            let len = num(len)?.max(1);
            vec![(num(from)?, len), (num(to)?, len)]
        }
        _ => {
            return Err((!locked.is_empty()).then(|| {
                format!(
                    "unknown table command on a disk with locked partitions: {}",
                    cmd.display()
                )
            }))
        }
    })
}
