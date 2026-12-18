//! Windows commands and rules, on a synthetic Windows disk.

use super::*;
use crate::model::{Location, Partition, PartitionScheme};
use crate::ops::{plan, Plan, Policy, TableScheme};
use crate::safety::{Protection, ProtectionReason};
use crate::units::MIB;
use crate::{Inventory, ResizeLimits};

const DISK: &str = "PhysicalDrive7";
const NTFS_AT: u64 = MIB;
const EXFAT_AT: u64 = 501 * MIB;
const FREE_AT: u64 = 801 * MIB;

fn part(n: u32, offset: u64, size: u64, fs: FsKind, mount: Option<&str>) -> Partition {
    Partition {
        id: format!("Harddisk7Partition{n}"),
        offset: Some(offset),
        size,
        type_name: Some("Basic data".into()),
        filesystem: None,
        fs,
        display_name: "Data".into(),
        volume_name: Some("Data".into()),
        mount_point: mount.map(str::to_string),
        free_space: None,
        fs_block_size: None,
        apfs_container: None,
        resize_limits: None,
        details_need_admin: false,
        has_files: None,
        locked: None,
    }
}

fn disk(scheme: PartitionScheme) -> Disk {
    let mut ntfs = part(1, NTFS_AT, 500 * MIB, FsKind::Ntfs, Some("E:\\"));
    ntfs.resize_limits = Some(ResizeLimits {
        min: 100 * MIB,
        max: 500 * MIB,
        estimated: true,
        ..Default::default()
    });
    let mut d = Disk {
        id: DISK.into(),
        device_node: r"\\.\PhysicalDrive7".into(),
        size: 2048 * MIB,
        media_name: None,
        scheme,
        bus: Some("Disk Image".into()),
        location: Location::External,
        is_virtual: true,
        image_path: None,
        removable: false,
        ejectable: true,
        block_size: Some(512),
        partitions: vec![ntfs, part(2, EXFAT_AT, 300 * MIB, FsKind::Exfat, None)],
        protection: Protection::default(),
        table_locked: None,
    };
    d.protection = crate::assess(&d);
    d
}

fn run(d: Disk, ops: &[Operation]) -> Plan {
    let inv = Inventory {
        disks: vec![d],
        unattached_containers: vec![],
        details_pending: false,
    };
    plan(&inv, ops, Policy::from_images_only(None))
}

fn commands(d: Disk, op: Operation) -> Vec<String> {
    let p = run(d, &[op]);
    assert_eq!(p.error, None);
    p.steps[0].commands.clone()
}

fn create(fs: NewFs, name: &str) -> Operation {
    Operation::CreatePartition {
        disk: DISK.into(),
        offset: FREE_AT,
        size: 300 * MIB,
        fs,
        name: name.into(),
        start: None,
    }
}

fn resize(n: u32, size: u64, new_start: Option<u64>) -> Operation {
    Operation::ResizePartition {
        disk: DISK.into(),
        partition: format!("Harddisk7Partition{n}"),
        offset: None,
        size,
        new_start,
    }
}

#[test]
fn create_is_new_partition_exactly_where_the_preview_puts_it() {
    let gpt = commands(disk(PartitionScheme::Gpt), create(NewFs::Ntfs, "Work"));
    assert_eq!(
        gpt,
        [
            // Our table writer on GPT too: New-Partition refused sizes it
            // can't align to 1 MiB ("Not enough available capacity").
            format!(
                "fusabit-write-table add {DISK} GPT {FREE_AT} {} basic Work",
                300 * MIB
            ),
            format!("windows-storage format 7 {FREE_AT} NTFS Work '{GPT_BASIC_DATA}'"),
        ]
    );
    // MBR: our own table writer, a primary entry of exactly this type
    // (New-Partition knows only six MBR types and makes a fourth
    // partition extended).
    let mbr = commands(disk(PartitionScheme::Mbr), create(NewFs::Fat32, "cam"));
    assert_eq!(
        mbr[0],
        format!(
            "fusabit-write-table add {DISK} MBR {FREE_AT} {} fat32 CAM",
            300 * MIB
        )
    );
    assert_eq!(
        mbr[1],
        format!("windows-storage format 7 {FREE_AT} FAT32 CAM 12")
    );
    let fat16 = commands(disk(PartitionScheme::Mbr), create(NewFs::Fat16, "old"));
    assert_eq!(
        fat16[0],
        format!(
            "fusabit-write-table add {DISK} MBR {FREE_AT} {} fat16 OLD",
            300 * MIB
        )
    );
    // 0x0E, the type our table writer gives FAT16: kept by the format.
    assert_eq!(
        fat16[1],
        format!("windows-storage format 7 {FREE_AT} FAT OLD 14")
    );
}

#[test]
fn delete_and_format_release_the_volume_first() {
    let del = Operation::DeletePartition {
        disk: DISK.into(),
        partition: "Harddisk7Partition2".into(),
        offset: None,
    };
    assert_eq!(
        commands(disk(PartitionScheme::Gpt), del),
        [
            format!("windows-storage release 7 {EXFAT_AT}"),
            format!("windows-storage delete 7 {EXFAT_AT}"),
        ]
    );
    let fmt = |n: u32| Operation::FormatPartition {
        disk: DISK.into(),
        partition: format!("Harddisk7Partition{n}"),
        offset: None,
        fs: NewFs::Exfat,
        name: "Photos".into(),
    };
    // No drive letter during the run, mounted or not (the guard gives
    // letters at the end).
    assert_eq!(
        commands(disk(PartitionScheme::Mbr), fmt(1)),
        [
            format!("windows-storage release 7 {NTFS_AT}"),
            format!("windows-storage format 7 {NTFS_AT} exFAT Photos 7"),
        ]
    );
    assert_eq!(commands(disk(PartitionScheme::Gpt), fmt(2)).len(), 2);
}

#[test]
fn rename_sets_the_volume_label() {
    let op = Operation::RenamePartition {
        disk: DISK.into(),
        partition: "Harddisk7Partition1".into(),
        offset: None,
        name: "Projects 2026".into(),
    };
    assert_eq!(
        commands(disk(PartitionScheme::Gpt), op),
        [format!("windows-storage label 7 {NTFS_AT} 'Projects 2026'")]
    );
}

#[test]
fn ntfs_resizes_natively_and_moves_with_our_copy() {
    assert_eq!(
        commands(disk(PartitionScheme::Gpt), resize(1, 300 * MIB, None)),
        [format!("windows-storage resize 7 {NTFS_AT} {}", 300 * MIB)]
    );
    // Delete the exFAT, then move the NTFS right while shrinking.
    let del = Operation::DeletePartition {
        disk: DISK.into(),
        partition: "Harddisk7Partition2".into(),
        offset: None,
    };
    let to = 600 * MIB;
    let p = run(
        disk(PartitionScheme::Gpt),
        &[del, resize(1, 300 * MIB, Some(to))],
    );
    assert_eq!(p.error, None);
    assert_eq!(
        p.steps[1].commands,
        [
            format!("windows-storage scan 7 {NTFS_AT}"),
            format!("windows-storage resize 7 {NTFS_AT} {}", 300 * MIB),
            format!(
                "fusabit-write-table move PhysicalDrive7 GPT {NTFS_AT} {to} {} ntfs",
                300 * MIB
            ),
            format!("windows-storage scan 7 {to}"),
        ]
    );
}

#[test]
fn windows_offers_only_what_it_can_do() {
    let e = |op: Operation| {
        run(disk(PartitionScheme::Gpt), &[op])
            .error
            .unwrap()
            .message
    };
    assert_eq!(
        e(create(NewFs::Apfs, "")),
        "APFS can't be made on Windows. Choose exFAT, FAT32, FAT16, NTFS, HFS+ or ext2/3/4."
    );
    let mut big = create(NewFs::Fat32, "BIG");
    if let Operation::CreatePartition { size, .. } = &mut big {
        *size = 33 * 1024 * MIB;
    }
    let mut d = disk(PartitionScheme::Gpt);
    d.size = 64 * 1024 * MIB;
    // Over 32 GB: our own FAT32 formatter, then chkdsk.
    let p = run(d, &[big]);
    assert_eq!(p.error, None);
    let c = &p.steps[0].commands;
    // Made with the Linux type (no offline volume), written, retyped.
    assert!(
        c[0].starts_with(&format!("fusabit-write-table add {DISK} GPT "))
            && c[0].contains(" linux "),
        "{c:?}"
    );
    assert!(
        c[1].starts_with(&format!("fusabit-write-table fat32 {DISK} GPT ")),
        "{c:?}"
    );
    assert!(
        c[2].starts_with(&format!("fusabit-write-table edit {DISK} GPT "))
            && c[2].ends_with(" - fat32"),
        "{c:?}"
    );
    assert!(c[3].starts_with("windows-storage scan 7 "), "{c:?}");
    assert!(e(Operation::Repair {
        disk: DISK.into(),
        partition: None,
        offset: None
    })
    .contains("partition table is not available on Windows"));
    // exFAT moves at its size on Windows; NTFS resizes and moves.
    let p = run(disk(PartitionScheme::Gpt), &[]);
    let info = |id: &str| {
        p.previews[0]
            .resize
            .iter()
            .find(|r| r.partition == id)
            .unwrap()
            .clone()
    };
    let exfat = info("Harddisk7Partition2");
    assert!(!exfat.supports.resize && exfat.supports.move_);
    assert_eq!(exfat.size_action, Some(crate::supported::SizeAction::Move));
    assert!(exfat.supports.check && exfat.supports.mount);
    let ntfs = info("Harddisk7Partition1");
    assert!(ntfs.supports.resize && ntfs.supports.move_ && ntfs.supports.rename);
    assert_eq!(NewFs::available(true), NewFs::WINDOWS);
    assert_eq!(NewFs::available(false), NewFs::ALL);
}

#[test]
fn locked_partitions_refuse_every_windows_command() {
    let mut d = disk(PartitionScheme::Gpt);
    d.partitions[0].locked = Some("Windows runs from it".into());
    d.table_locked = Some("Windows runs from this disk".into());
    let cmd = |args: &[&str]| ToolCommand {
        program: Program::WinStorage,
        ..ToolCommand::new(DISK, true, args)
    };
    let at = NTFS_AT.to_string();
    for args in [
        vec!["format", "7", &at, "NTFS", "", "7"],
        vec!["delete", "7", &at],
        vec!["release", "7", &at],
        vec!["release", "7", "all"],
        vec!["label", "7", &at, "x"],
        vec!["resize", "7", &at, "1"],
    ] {
        assert!(
            super::super::locked_conflict(&cmd(&args), &d).is_some(),
            "{args:?}"
        );
    }
    let add = |start: u64| ToolCommand {
        program: Program::PartitionTable,
        ..ToolCommand::new(
            DISK,
            true,
            &[
                "add",
                DISK,
                "GPT",
                &start.to_string(),
                "2097152",
                "basic",
                "x",
            ],
        )
    };
    assert!(super::super::locked_conflict(&add(NTFS_AT), &d).is_some());
    assert_eq!(super::super::locked_conflict(&add(FREE_AT), &d), None);
    let table = ToolCommand {
        program: Program::PartitionTable,
        ..ToolCommand::new(DISK, true, &["new", DISK, "GPT"])
    };
    assert!(super::super::locked_conflict(&table, &d).is_some());
    let _ = TableScheme::Gpt;
}

#[test]
fn the_report_says_what_changed() {
    let c = |args: &[&str]| {
        ToolCommand {
            program: Program::WinStorage,
            ..ToolCommand::new(DISK, true, args)
        }
        .change()
    };
    assert_eq!(c(&["release", "7", "all"]), None);
    assert_eq!(
        c(&["format", "7", "1048576", "NTFS", "Work", "7"]).unwrap(),
        "formatted the partition at 1.0 MB from the start of the disk as NTFS, named “Work”"
    );
    assert_eq!(
        c(&["delete", "7", "1048576"]).unwrap(),
        "deleted the partition at 1.0 MB from the start of the disk"
    );
}

#[test]
fn a_command_names_the_partition_it_changes_by_its_start() {
    // Cause of "not a change this disk allows: windows-storage format …"
    // after `add` in the same step: the helper must scan again before a
    // command naming a start its snapshot doesn't have.
    let cmds = super::for_operation(
        &create(NewFs::Fat16, "new"),
        &disk(PartitionScheme::Gpt),
        &crate::ops::current_layout(&disk(PartitionScheme::Gpt)),
    )
    .unwrap();
    assert_eq!(super::named_start(&cmds[0]), None, "add makes it");
    assert_eq!(
        super::named_start(&cmds[1]),
        Some(FREE_AT),
        "format names it"
    );
    let all = ToolCommand::new(DISK, true, &["release", "7", "all"]);
    let all = ToolCommand {
        program: Program::WinStorage,
        ..all
    };
    assert_eq!(super::named_start(&all), None);
}

#[test]
fn repair_releases_the_volume_then_fixes_it() {
    let repair = |n: u32| Operation::Repair {
        disk: DISK.into(),
        partition: Some(format!("Harddisk7Partition{n}")),
        offset: None,
    };
    let c = commands(disk(PartitionScheme::Gpt), repair(2));
    let at = EXFAT_AT.to_string();
    assert_eq!(
        c,
        vec![
            format!("windows-storage release 7 {at}"),
            format!("windows-storage repair 7 {at}"),
        ]
    );
    // Nothing on Windows repairs btrfs.
    let mut d = disk(PartitionScheme::Gpt);
    d.partitions[1].fs = FsKind::Btrfs;
    let p = run(d, &[repair(2)]);
    assert!(p
        .error
        .unwrap()
        .message
        .contains("btrfs partitions can't be repaired on Windows"));
}

#[test]
fn checks_are_read_only_and_only_for_what_windows_can_check() {
    let d = disk(PartitionScheme::Gpt);
    let c = verify(&d, "Harddisk7Partition1").unwrap().unwrap();
    assert!(!c.writes);
    assert_eq!(c.program, Program::WinStorage);
    assert_eq!(c.args, ["scan", "7", &NTFS_AT.to_string()]);
    let mut d = disk(PartitionScheme::Gpt);
    d.partitions[1].fs = FsKind::Btrfs;
    assert_eq!(verify(&d, "Harddisk7Partition2").unwrap(), None);
    assert!(verify(&d, "Harddisk7Partition9").is_err());
}

#[test]
fn mount_unmount_and_eject_are_storage_commands() {
    let d = disk(PartitionScheme::Gpt);
    let m = crate::commands::mount_toggle(&d, "Harddisk7Partition2", true).unwrap();
    assert_eq!(m.program, Program::WinStorage);
    assert_eq!(m.args, ["mount", "7", &EXFAT_AT.to_string()]);
    let u = crate::commands::mount_toggle(&d, "Harddisk7Partition1", false).unwrap();
    assert_eq!(u.args, ["unmount", "7", &NTFS_AT.to_string()]);
    assert!(u.writes && m.writes);
    let mut ext = disk(PartitionScheme::Gpt);
    ext.partitions[1].fs = FsKind::Ext4;
    assert!(
        crate::commands::mount_toggle(&ext, "Harddisk7Partition2", true)
            .unwrap_err()
            .contains("Windows can't mount ext4")
    );
    let e = crate::commands::eject_disk(&d).unwrap();
    assert_eq!(e.args, ["eject", "7", "all"]);
    assert_eq!(super::named_start(&e), None);
    let mut internal = disk(PartitionScheme::Gpt);
    internal.location = Location::Internal;
    internal.is_virtual = false;
    assert!(crate::commands::eject_disk(&internal).is_err());
}

#[test]
fn an_interrupted_ntfs_move_resumes_scans_and_grows() {
    let d = disk(PartitionScheme::Gpt);
    let to = FREE_AT;
    let cmds = crate::commands::resume_move(
        &d,
        &crate::ops::current_layout(&d),
        NTFS_AT,
        to,
        500 * MIB,
        600 * MIB,
        FsKind::Ntfs,
    )
    .unwrap();
    let shown: Vec<String> = cmds.iter().map(ToolCommand::display).collect();
    assert_eq!(
        shown,
        vec![
            format!(
                "fusabit-write-table resume {DISK} GPT {NTFS_AT} {to} {} ntfs",
                500 * MIB
            ),
            format!("windows-storage scan 7 {to}"),
            format!("windows-storage resize 7 {to} {}", 600 * MIB),
        ]
    );
    // Not the disk of the record: nothing at `from`.
    assert!(crate::commands::resume_move(
        &d,
        &crate::ops::current_layout(&d),
        7 * MIB,
        to,
        MIB,
        MIB,
        FsKind::Ntfs
    )
    .is_err());
}

#[test]
fn the_report_names_the_new_changes() {
    let c = |args: &[&str]| {
        ToolCommand {
            program: Program::WinStorage,
            ..ToolCommand::new(DISK, true, args)
        }
        .change()
        .unwrap()
    };
    assert_eq!(
        c(&["repair", "7", "1048576"]),
        "repaired the file system of the partition at 1.0 MB from the start of the disk"
    );
    assert_eq!(
        c(&["mount", "7", "1048576"]),
        "gave the partition at 1.0 MB from the start of the disk a drive letter"
    );
    assert_eq!(c(&["eject", "7", "all"]), "ejected disk 7");
}

/// The disk of the tests with an HFS+ partition instead of exFAT.
fn hfs_disk() -> Disk {
    let mut d = disk(PartitionScheme::Gpt);
    d.partitions[1].fs = FsKind::HfsPlus;
    d.partitions[1].type_name = Some("Apple HFS".into());
    d
}

#[test]
fn hfs_is_made_and_checked_by_the_bundled_tools_on_one_partition_only() {
    let dev = |start: u64, len: u64| format!(r"\\.\PhysicalDrive7@{start}+{len}");
    // Create: our table entry with the HFS+ type, then newfs_hfs on
    // exactly its bytes.
    let c = commands(
        disk(PartitionScheme::Gpt),
        create(NewFs::HfsPlus, "Mac Data"),
    );
    assert_eq!(
        c,
        vec![
            format!(
                "fusabit-write-table add {DISK} GPT {FREE_AT} {} hfsplus 'Mac Data'",
                300 * MIB
            ),
            format!("newfs_hfs -J -v 'Mac Data' '{}'", dev(FREE_AT, 300 * MIB)),
        ]
    );
    // MBR: type 0xAF, by our table writer.
    let c = commands(disk(PartitionScheme::Mbr), create(NewFs::HfsPlus, ""));
    assert!(
        c[0].starts_with(&format!("fusabit-write-table add {DISK} MBR {FREE_AT} "))
            && c[0].contains(" hfsplus "),
        "{c:?}"
    );
    assert!(c[1].contains("-v Untitled"), "{c:?}");
    // Format: release, the entry made again where it was with the HFS+
    // type (Windows gives an Apple type no volume to lock), newfs_hfs.
    let c = commands(
        disk(PartitionScheme::Gpt),
        Operation::FormatPartition {
            disk: DISK.into(),
            partition: "Harddisk7Partition2".into(),
            offset: None,
            fs: NewFs::HfsPlus,
            name: "H".into(),
        },
    );
    assert_eq!(
        c,
        vec![
            format!("windows-storage release 7 {EXFAT_AT}"),
            format!("windows-storage delete 7 {EXFAT_AT}"),
            format!(
                "fusabit-write-table add {DISK} GPT {EXFAT_AT} {} hfsplus H",
                300 * MIB
            ),
            format!("newfs_hfs -J -v H '{}'", dev(EXFAT_AT, 300 * MIB)),
        ]
    );
    // Check is read-only (-n); repair writes (-y), after a release.
    let d = hfs_disk();
    let check = verify(&d, "Harddisk7Partition2").unwrap().unwrap();
    assert!(!check.writes);
    assert_eq!(
        check.program,
        Program::Bundled(crate::commands::FsTool::FsckHfs)
    );
    assert_eq!(check.args, ["-n", "-f", &dev(EXFAT_AT, 300 * MIB)]);
    let c = commands(
        hfs_disk(),
        Operation::Repair {
            disk: DISK.into(),
            partition: Some("Harddisk7Partition2".into()),
            offset: None,
        },
    );
    assert_eq!(
        c[1],
        format!("fsck_hfs -y -f '{}'", dev(EXFAT_AT, 300 * MIB))
    );
    // The command names its partition by start, for the rescan.
    assert_eq!(super::named_start(&check), Some(EXFAT_AT));
    assert_eq!(parse_device_arg(&dev(EXFAT_AT, 1)), Some((7, EXFAT_AT, 1)));
    assert_eq!(parse_device_arg(r"\\.\PhysicalDrive7"), None);
    assert_eq!(parse_device_arg(r"\\.\PhysicalDrive7@1+x"), None);
}

#[test]
fn hfs_moves_at_its_size_and_is_checked_before_and_after() {
    let to = FREE_AT;
    let c = commands(hfs_disk(), resize(2, 300 * MIB, Some(to)));
    assert_eq!(
        c,
        vec![
            format!(
                r"fsck_hfs -n -f '\\.\PhysicalDrive7@{EXFAT_AT}+{}'",
                300 * MIB
            ),
            format!(
                "fusabit-write-table move {DISK} GPT {EXFAT_AT} {to} {} -",
                300 * MIB
            ),
            format!(r"fsck_hfs -n -f '\\.\PhysicalDrive7@{to}+{}'", 300 * MIB),
        ]
    );
    let p = run(hfs_disk(), &[resize(2, 200 * MIB, Some(to))]);
    assert!(p
        .error
        .unwrap()
        .message
        .contains("can't be resized on Windows"));
    let p = run(hfs_disk(), &[]);
    let info = p.previews[0]
        .resize
        .iter()
        .find(|r| r.partition == "Harddisk7Partition2")
        .unwrap()
        .clone();
    assert!(info.supports.move_ && !info.supports.resize && !info.supports.rename);
    assert!(info.supports.check && info.supports.format);
}

#[test]
fn apfs_on_windows_can_only_be_deleted() {
    let mut d = disk(PartitionScheme::Gpt);
    d.partitions[1].fs = FsKind::Apfs;
    let part = "Harddisk7Partition2".to_string();
    let e = |op: Operation| run(d.clone(), &[op]).error.map(|e| e.message);
    assert_eq!(
        e(Operation::FormatPartition {
            disk: DISK.into(),
            partition: part.clone(),
            offset: None,
            fs: NewFs::Ntfs,
            name: "".into(),
        })
        .as_deref(),
        Some(crate::ops::APFS_ON_WINDOWS)
    );
    assert!(e(Operation::RenamePartition {
        disk: DISK.into(),
        partition: part.clone(),
        offset: None,
        name: "x".into(),
    })
    .is_some());
    assert!(e(resize(2, 200 * MIB, None)).is_some());
    assert_eq!(
        e(Operation::DeletePartition {
            disk: DISK.into(),
            partition: part,
            offset: None,
        }),
        None
    );
    let s = crate::supported::supported_on_windows(FsKind::Apfs);
    assert!(!s.format && !s.rename && !s.resize && !s.move_ && !s.check && !s.mount);
}

/// exFAT moves at its size on Windows: chkdsk (scan) before and after our
/// verified copy, which sets its partition offset; any other size is
/// refused.
#[test]
fn exfat_moves_at_its_size_with_chkdsk_before_and_after() {
    let to = FREE_AT;
    let (fs, tag) = (FsKind::Exfat, "exfat");
    {
        let mut d = disk(PartitionScheme::Gpt);
        d.partitions[1].fs = fs;
        let c = commands(d.clone(), resize(2, 300 * MIB, Some(to)));
        assert_eq!(
            c,
            vec![
                format!("windows-storage scan 7 {EXFAT_AT}"),
                format!(
                    "fusabit-write-table move {DISK} GPT {EXFAT_AT} {to} {} {tag}",
                    300 * MIB
                ),
                format!("windows-storage scan 7 {to}"),
            ],
            "{fs:?}"
        );
        let e = run(d.clone(), &[resize(2, 400 * MIB, Some(to))])
            .error
            .unwrap()
            .message;
        assert!(
            e.contains("can be moved") || e.contains("moved at their size"),
            "{fs:?}: {e}"
        );
        let p = run(d, &[]);
        let info = p.previews[0]
            .resize
            .iter()
            .find(|r| r.partition == "Harddisk7Partition2")
            .unwrap()
            .clone();
        assert!(info.supports.move_ && !info.supports.resize, "{fs:?}");
        assert!(info.move_reason.is_none(), "{fs:?}");
        assert_eq!(info.size_action, Some(crate::supported::SizeAction::Move));
        assert!(info.size_reason.is_some());
    }
}

#[test]
fn interrupted_fat_exfat_and_hfs_moves_resume_and_are_checked() {
    let to = FREE_AT;
    for (fs, tag, check) in [
        (
            FsKind::Exfat,
            "exfat",
            format!("windows-storage scan 7 {to}"),
        ),
        (
            FsKind::HfsPlus,
            "-",
            format!(r"fsck_hfs -n -f '\\.\PhysicalDrive7@{to}+{}'", 300 * MIB),
        ),
    ] {
        let mut d = disk(PartitionScheme::Gpt);
        d.partitions[1].fs = fs;
        let cmds = crate::commands::resume_move(
            &d,
            &crate::ops::current_layout(&d),
            EXFAT_AT,
            to,
            300 * MIB,
            300 * MIB,
            fs,
        )
        .unwrap();
        let shown: Vec<String> = cmds.iter().map(ToolCommand::display).collect();
        assert_eq!(
            shown,
            vec![
                format!(
                    "fusabit-write-table resume {DISK} GPT {EXFAT_AT} {to} {} {tag}",
                    300 * MIB
                ),
                check,
            ],
            "{fs:?}"
        );
        // A record that says it grew is not one of ours for these.
        assert!(crate::commands::resume_move(
            &d,
            &crate::ops::current_layout(&d),
            EXFAT_AT,
            to,
            300 * MIB,
            400 * MIB,
            fs
        )
        .is_err());
    }
}

fn with_fat(fs: FsKind, cluster: u64) -> Disk {
    let mut d = disk(PartitionScheme::Gpt);
    d.partitions[1].fs = fs;
    let info = crate::probe::FatInfo {
        kind: fs,
        cluster_size: cluster,
        size: 300 * MIB,
        sector_size: 512,
        reserved_sectors: if fs == FsKind::Fat32 { 32 } else { 1 },
        fats: 2,
        root_entries: if fs == FsKind::Fat32 { 0 } else { 512 },
    };
    d.partitions[1].resize_limits = crate::probe::fat_limits(&info, 20 * MIB);
    d
}

/// FAT16 and FAT32 resize on Windows with the bundled fatresize, like on
/// the Mac: chkdsk without changes (scan) first; shrink: the file system,
/// then the entry; grow: the entry, then the file system; chkdsk again
/// at the end. Never the partition table through fatresize.
#[test]
fn fat_resizes_with_fatresize_checked_before_and_after() {
    let dev = |len: u64| format!(r"'\\.\PhysicalDrive7@{EXFAT_AT}+{len}'");
    for (fs, cluster) in [(FsKind::Fat32, 4096), (FsKind::Fat16, 8192)] {
        let d = with_fat(fs, cluster);
        let shrink = commands(d.clone(), resize(2, 280 * MIB, None));
        assert_eq!(
            shrink,
            vec![
                format!("windows-storage scan 7 {EXFAT_AT}"),
                format!("fatresize -f -s {} {}", 280 * MIB, dev(300 * MIB)),
                format!(
                    "fusabit-write-table edit {DISK} GPT {EXFAT_AT} {} -",
                    280 * MIB
                ),
                format!("windows-storage scan 7 {EXFAT_AT}"),
            ],
            "{fs:?}"
        );
        let grow = commands(d.clone(), resize(2, 400 * MIB, None));
        assert_eq!(
            grow,
            vec![
                format!("windows-storage scan 7 {EXFAT_AT}"),
                format!(
                    "fusabit-write-table edit {DISK} GPT {EXFAT_AT} {} -",
                    400 * MIB
                ),
                format!("fatresize -f -s {} {}", 400 * MIB, dev(400 * MIB)),
                format!("windows-storage scan 7 {EXFAT_AT}"),
            ],
            "{fs:?}"
        );
        assert!(grow.iter().chain(&shrink).all(|c| !c.contains(" -n ")));
        let info = run(d, &[]).previews[0]
            .resize
            .iter()
            .find(|r| r.partition == "Harddisk7Partition2")
            .unwrap()
            .clone();
        assert!(info.supports.resize && info.supports.move_, "{fs:?}");
        assert_eq!(
            info.size_action,
            Some(crate::supported::SizeAction::ResizeMove)
        );
        assert!(info.size_reason.is_none(), "{fs:?}");
    }
}

/// A FAT move on Windows: checked, shrunk first, our verified copy (hidden
/// sectors set to the new start), checked again, grown last.
#[test]
fn fat_moves_and_resizes_like_on_the_mac() {
    let to = FREE_AT;
    let d = with_fat(FsKind::Fat32, 4096);
    assert_eq!(
        commands(d.clone(), resize(2, 300 * MIB, Some(to))),
        vec![
            format!("windows-storage scan 7 {EXFAT_AT}"),
            format!(
                "fusabit-write-table move {DISK} GPT {EXFAT_AT} {to} {} fat",
                300 * MIB
            ),
            format!("windows-storage scan 7 {to}"),
        ]
    );
    assert_eq!(
        commands(d.clone(), resize(2, 400 * MIB, Some(to))),
        vec![
            format!("windows-storage scan 7 {EXFAT_AT}"),
            format!(
                "fusabit-write-table move {DISK} GPT {EXFAT_AT} {to} {} fat",
                300 * MIB
            ),
            format!("windows-storage scan 7 {to}"),
            format!("fusabit-write-table edit {DISK} GPT {to} {} -", 400 * MIB),
            format!(
                r"fatresize -f -s {} '\\.\PhysicalDrive7@{to}+{}'",
                400 * MIB,
                400 * MIB
            ),
            format!("windows-storage scan 7 {to}"),
        ]
    );
    // An interrupted move that also grew: resumed, checked, grown, checked.
    let cmds = crate::commands::resume_move(
        &d,
        &crate::ops::current_layout(&d),
        EXFAT_AT,
        to,
        300 * MIB,
        400 * MIB,
        FsKind::Fat32,
    )
    .unwrap();
    let shown: Vec<String> = cmds.iter().map(ToolCommand::display).collect();
    assert_eq!(shown.len(), 5, "{shown:?}");
    assert!(shown[1] == format!("windows-storage scan 7 {to}"));
    assert!(shown[3].starts_with("fatresize -f -s "));
}

/// A FAT32 with 512-byte clusters (fatresize can't resize it) only moves,
/// as on the Mac; a size change is refused with the reason.
#[test]
fn fat_with_tiny_clusters_only_moves_on_windows() {
    let d = with_fat(FsKind::Fat32, 512);
    let e = run(d.clone(), &[resize(2, 280 * MIB, None)])
        .error
        .unwrap()
        .message;
    assert!(e.contains("clusters"), "{e}");
    let info = run(d, &[]).previews[0]
        .resize
        .iter()
        .find(|r| r.partition == "Harddisk7Partition2")
        .unwrap()
        .clone();
    assert_eq!(info.size_action, Some(crate::supported::SizeAction::Move));
}

/// FAT32 over 32 GB, which Windows refuses: our own formatter on exactly
/// the partition (created, or formatted after a release and the type),
/// then a read-only chkdsk; at most 32 GB stays Windows' Format-Volume.
#[test]
fn fat32_over_32_gb_uses_our_formatter_and_chkdsk() {
    let mut d = disk(PartitionScheme::Gpt);
    d.size = 64 * 1024 * MIB;
    d.partitions[1].size = 40 * 1024 * MIB;
    let big = 40 * 1024 * MIB;
    let c = commands(
        d.clone(),
        Operation::FormatPartition {
            disk: DISK.into(),
            partition: "Harddisk7Partition2".into(),
            offset: None,
            fs: NewFs::Fat32,
            name: "big".into(),
        },
    );
    assert_eq!(
        c,
        vec![
            // Windows would give a basic-data entry an offline volume
            // (automount off) and refuse our writes to it ("The device is
            // not ready"): made again with the Linux type, which gets no
            // volume, written, then typed FAT32 by our table writer.
            format!("windows-storage release 7 {EXFAT_AT}"),
            format!("windows-storage delete 7 {EXFAT_AT}"),
            format!("fusabit-write-table add {DISK} GPT {EXFAT_AT} {big} linux BIG"),
            format!("fusabit-write-table fat32 {DISK} GPT {EXFAT_AT} {big} BIG"),
            format!("fusabit-write-table edit {DISK} GPT {EXFAT_AT} - fat32"),
            format!("windows-storage scan 7 {EXFAT_AT}"),
        ]
    );
    // The fat32 command names its partition by its start, is a writing
    // table command, and is refused over a locked partition.
    let p = run(d.clone(), &[]);
    let _ = p;
    let cmd = ToolCommand {
        program: Program::PartitionTable,
        ..ToolCommand::new(
            DISK,
            true,
            &[
                "fat32",
                DISK,
                "GPT",
                &EXFAT_AT.to_string(),
                &big.to_string(),
                "BIG",
            ],
        )
    };
    assert_eq!(named_start(&cmd), Some(EXFAT_AT));
    let mut locked = d.clone();
    locked.partitions[1].locked = Some("test".into());
    assert!(super::super::locked_conflict(&cmd, &locked).is_some());
    assert!(super::super::locked_conflict(&cmd, &d).is_none());
    assert!(cmd.change().unwrap().contains("as FAT32"));
    // 32 GB or less: Windows formats it.
    let mut small = disk(PartitionScheme::Gpt);
    small.partitions[1].size = 300 * MIB;
    let c = commands(
        small,
        Operation::FormatPartition {
            disk: DISK.into(),
            partition: "Harddisk7Partition2".into(),
            offset: None,
            fs: NewFs::Fat32,
            name: "".into(),
        },
    );
    assert!(c[1].starts_with("windows-storage format 7 "), "{c:?}");
}

fn ext_disk(scheme: PartitionScheme) -> Disk {
    let mut d = disk(scheme);
    let p = &mut d.partitions[1];
    p.fs = FsKind::Ext4;
    p.type_name = Some("Linux filesystem".into());
    p.mount_point = None;
    p.resize_limits = Some(ResizeLimits {
        min: 100 * MIB,
        max: 300 * MIB,
        estimated: true,
        ..Default::default()
    });
    d
}

#[test]
fn ext_is_made_renamed_checked_and_repaired_by_e2fsprogs_on_one_partition_only() {
    let dev = |start: u64, len: u64| format!(r"\\.\PhysicalDrive7@{start}+{len}");
    // Create: our entry typed Linux, then mke2fs (quick) on its bytes.
    let c = commands(disk(PartitionScheme::Gpt), create(NewFs::Ext4, "linux"));
    assert_eq!(
        c,
        vec![
            format!(
                "fusabit-write-table add {DISK} GPT {FREE_AT} {} linux linux",
                300 * MIB
            ),
            format!(
                "mke2fs -F -q -t ext4 -E 'lazy_itable_init=1,lazy_journal_init=1' -L linux '{}'",
                dev(FREE_AT, 300 * MIB)
            ),
        ]
    );
    // MBR: type 0x83; no name, no -L; ext2 writes its inode tables.
    let c = commands(disk(PartitionScheme::Mbr), create(NewFs::Ext2, ""));
    assert!(
        c[0].starts_with(&format!("fusabit-write-table add {DISK} MBR {FREE_AT} "))
            && c[0].contains(" linux"),
        "{c:?}"
    );
    assert_eq!(
        c[1],
        format!(
            "mke2fs -F -q -t ext2 -E 'lazy_itable_init=0' '{}'",
            dev(FREE_AT, 300 * MIB)
        )
    );
    // Format NTFS as ext3: released, the entry made again typed Linux.
    let c = commands(
        disk(PartitionScheme::Gpt),
        Operation::FormatPartition {
            disk: DISK.into(),
            partition: "Harddisk7Partition2".into(),
            offset: None,
            fs: NewFs::Ext3,
            name: "".into(),
        },
    );
    let at = EXFAT_AT.to_string();
    assert_eq!(
        c[..3],
        [
            format!("windows-storage release 7 {at}"),
            format!("windows-storage delete 7 {at}"),
            format!(
                "fusabit-write-table add {DISK} GPT {at} {} linux ''",
                300 * MIB
            ),
        ]
    );
    assert!(c[3].starts_with("mke2fs -F -q -t ext3 "), "{c:?}");
    // Rename, check, repair.
    let c = commands(
        ext_disk(PartitionScheme::Gpt),
        Operation::RenamePartition {
            disk: DISK.into(),
            partition: "Harddisk7Partition2".into(),
            offset: None,
            name: "home".into(),
        },
    );
    assert_eq!(
        c,
        vec![format!("tune2fs -L home '{}'", dev(EXFAT_AT, 300 * MIB))]
    );
    let d = ext_disk(PartitionScheme::Gpt);
    let v = verify(&d, "Harddisk7Partition2").unwrap().unwrap();
    assert!(!v.writes);
    assert_eq!(
        v.display(),
        format!("e2fsck -f -n '{}'", dev(EXFAT_AT, 300 * MIB))
    );
    let c = commands(
        ext_disk(PartitionScheme::Gpt),
        Operation::Repair {
            disk: DISK.into(),
            partition: Some("Harddisk7Partition2".into()),
            offset: None,
        },
    );
    assert_eq!(c[1], format!("e2fsck -f -y '{}'", dev(EXFAT_AT, 300 * MIB)));
}

#[test]
fn ext_resizes_with_the_table_writer_and_resize2fs_like_on_the_mac() {
    let dev = |start: u64, len: u64| format!(r"\\.\PhysicalDrive7@{start}+{len}");
    let at = EXFAT_AT;
    // Grow: the entry first, then e2fsck and resize2fs on the new range.
    let c = commands(ext_disk(PartitionScheme::Gpt), resize(2, 400 * MIB, None));
    assert_eq!(
        c,
        vec![
            format!("fusabit-write-table edit {DISK} GPT {at} {} -", 400 * MIB),
            format!("e2fsck -f -y '{}'", dev(at, 400 * MIB)),
            format!("resize2fs '{}'", dev(at, 400 * MIB)),
        ]
    );
    // Shrink: the file system first, then the entry.
    let c = commands(ext_disk(PartitionScheme::Gpt), resize(2, 200 * MIB, None));
    assert_eq!(
        c,
        vec![
            format!("e2fsck -f -y '{}'", dev(at, 300 * MIB)),
            format!("resize2fs '{}' 204800K", dev(at, 300 * MIB)),
            format!("fusabit-write-table edit {DISK} GPT {at} {} -", 200 * MIB),
        ]
    );
    // Move right while shrinking: check, shrink, copy, check the copy.
    let to = at + 100 * MIB;
    let c = commands(
        ext_disk(PartitionScheme::Gpt),
        resize(2, 200 * MIB, Some(to)),
    );
    assert_eq!(
        c,
        vec![
            format!("e2fsck -f -n '{}'", dev(at, 300 * MIB)),
            format!("e2fsck -f -y '{}'", dev(at, 300 * MIB)),
            format!("resize2fs '{}' 204800K", dev(at, 300 * MIB)),
            format!("fusabit-write-table edit {DISK} GPT {at} {} -", 200 * MIB),
            format!(
                "fusabit-write-table move {DISK} GPT {at} {to} {} -",
                200 * MIB
            ),
            format!("e2fsck -f -n '{}'", dev(to, 200 * MIB)),
        ]
    );
    // The grow after a move names the entry at its new start: checked on
    // a fresh scan.
    let cmd = super::super::table_edit(&ext_disk(PartitionScheme::Gpt), "GPT", to, Some(MIB), None);
    assert_eq!(named_start(&cmd), Some(to));
}

#[test]
fn interrupted_ext_moves_resume_check_and_grow() {
    let d = ext_disk(PartitionScheme::Gpt);
    let to = FREE_AT;
    let c: Vec<String> = resume_move(&d, EXFAT_AT, to, 300 * MIB, 400 * MIB, FsKind::Ext4)
        .unwrap()
        .iter()
        .map(ToolCommand::display)
        .collect();
    assert_eq!(c.len(), 5, "{c:?}");
    assert!(c[0].starts_with("fusabit-write-table resume "), "{c:?}");
    assert!(c[0].ends_with(" -"), "{c:?}");
    assert_eq!(
        c[1],
        format!(r"e2fsck -f -n '\\.\PhysicalDrive7@{to}+{}'", 300 * MIB)
    );
    assert!(c[2].starts_with("fusabit-write-table edit "), "{c:?}");
    assert!(c[4].starts_with("resize2fs "), "{c:?}");
}

/// Nothing a Windows user reads names macOS or the Mac: the whole plan
/// (previews, reasons, commands, errors) for a disk whose partition
/// positions are unknown, for a protected one and for usual operations.
#[test]
fn windows_messages_never_name_macos() {
    let no_mac = |p: &Plan, what: &str| {
        let text = serde_json::to_string(p).unwrap();
        assert!(
            !text.contains("macOS") && !text.contains("Mac "),
            "{what}: {text}"
        );
    };
    // Positions unknown: every reason says Windows did not report them.
    let mut d = disk(PartitionScheme::Gpt);
    for p in &mut d.partitions {
        p.offset = None;
    }
    let p = run(d.clone(), &[create(NewFs::Exfat, "X")]);
    let err = p.error.clone().map(|e| e.message).unwrap_or_default();
    assert!(err.contains("Windows did not report"), "{err}");
    no_mac(&p, "create without positions");
    no_mac(&run(d, &[]), "previews without positions");
    // A protected disk: Windows' own words for each reason.
    for reason in [
        ProtectionReason::BootDisk,
        ProtectionReason::LocationUnknown,
        ProtectionReason::SystemVolumeMounted {
            mount_point: "C:\\".into(),
        },
    ] {
        let mut d = disk(PartitionScheme::Gpt);
        d.protection = Protection {
            is_protected: true,
            reasons: vec![reason.clone()],
        };
        no_mac(&run(d.clone(), &[]), &format!("{reason:?}"));
        no_mac(
            &run(d, &[create(NewFs::Exfat, "X")]),
            &format!("{reason:?}"),
        );
    }
    // Usual operations.
    no_mac(
        &run(disk(PartitionScheme::Gpt), &[create(NewFs::Ext4, "x")]),
        "ext4",
    );
    no_mac(
        &run(disk(PartitionScheme::Mbr), &[create(NewFs::Fat16, "X")]),
        "MBR",
    );
}

/// Four primary partitions of mixed types on MBR, as one queue: every
/// entry is written by our table writer (never New-Partition, which turned
/// the fourth into an extended partition with a logical one inside, typed
/// 0x05), each a primary entry of exactly its file system's type, and
/// the table those commands write is the one the preview shows.
#[test]
fn four_primary_partitions_of_mixed_types_on_mbr_match_the_preview() {
    let mut d = disk(PartitionScheme::Mbr);
    d.partitions.clear();
    let at = |mib: u64| mib * MIB;
    let make = |fs: NewFs, name: &str, start: u64, size: u64| Operation::CreatePartition {
        disk: DISK.into(),
        offset: start,
        size,
        fs,
        name: name.into(),
        start: Some(start),
    };
    let ops = [
        make(NewFs::Ntfs, "Win", at(1), at(300)),
        make(NewFs::Fat32, "CAM", at(301), at(300)),
        make(NewFs::Ext4, "linux", at(601), at(100)),
        make(NewFs::HfsPlus, "Mac", at(701), at(100)),
    ];
    let p = run(d.clone(), &ops);
    assert_eq!(p.error, None);

    // The table the commands write, on an empty MBR in memory.
    let sectors = d.size / 512;
    let mut mbr = vec![0u8; 512];
    mbr[510] = 0x55;
    mbr[511] = 0xAA;
    for step in &p.steps {
        assert!(
            !step
                .commands
                .iter()
                .any(|c| c.starts_with("windows-storage add")),
            "{:?}",
            step.commands
        );
        let add: Vec<&str> = step.commands[0].split(' ').collect();
        assert_eq!(
            &add[..4],
            ["fusabit-write-table", "add", DISK, "MBR"],
            "{add:?}"
        );
        let (start, len): (u64, u64) = (add[4].parse().unwrap(), add[5].parse().unwrap());
        let kind = crate::table::EntryKind::from_arg(add[6]).unwrap();
        mbr = crate::table::mbr_add(&mbr, sectors, start / 512, len / 512, kind).unwrap();
    }
    let entries: Vec<(u8, u64, u64)> = (0..4)
        .map(|i| {
            let e = &mbr[446 + i * 16..446 + (i + 1) * 16];
            let u = |o: usize| u64::from(u32::from_le_bytes(e[o..o + 4].try_into().unwrap()));
            (e[4], u(8) * 512, u(12) * 512)
        })
        .collect();
    // Four primary entries, the asked types, no extended one.
    assert_eq!(
        entries,
        [
            (0x07, at(1), at(300)),
            (0x0C, at(301), at(300)),
            (0x83, at(601), at(100)),
            (0xAF, at(701), at(100)),
        ]
    );
    // The preview shows exactly those partitions.
    let planned: Vec<(u64, u64)> = p.previews[0]
        .regions
        .iter()
        .filter(|r| !matches!(r.content, RegionContent::Free))
        .map(|r| (r.offset, r.size))
        .collect();
    let written: Vec<(u64, u64)> = entries.iter().map(|&(_, s, l)| (s, l)).collect();
    assert_eq!(planned, written);

    // A fifth primary partition does not fit an MBR: refused, never made
    // extended behind the user's back.
    let mut five = ops.to_vec();
    five.push(make(NewFs::Exfat, "MORE", at(801), at(100)));
    assert!(run(d, &five).error.is_some());
}

/// No resize or move of an existing partition changes its table type,
/// not even for a moment: a temporary type would stay behind if the step
/// failed (or the helper was killed) before it was set back. Every table
/// `edit` of a resize or move changes the size only (`-` as the kind).
#[test]
fn resizes_and_moves_never_change_a_partition_type() {
    let check = |what: &str, cmds: &[String]| {
        for c in cmds {
            if c.starts_with("fusabit-write-table edit ") {
                assert!(c.ends_with(" -"), "{what}: {c}");
            }
            assert!(!c.contains(" linux"), "{what}: {c}");
        }
    };
    let ops = |cur: u64| {
        [
            ("shrink", cur - 20 * MIB, None),
            ("grow", cur + 100 * MIB, None),
            ("move right", cur, Some(FREE_AT)),
            ("move right and grow", cur + 100 * MIB, Some(FREE_AT)),
            ("move right and shrink", cur - 20 * MIB, Some(FREE_AT)),
        ]
    };
    for scheme in [PartitionScheme::Gpt, PartitionScheme::Mbr] {
        let mut disks = vec![
            ("FAT32", with_fat(FsKind::Fat32, 4096)),
            ("FAT16", with_fat(FsKind::Fat16, 8192)),
            ("ext4", ext_disk(scheme.clone())),
        ];
        for (_, d) in &mut disks {
            d.scheme = scheme.clone();
            d.protection = crate::assess(d);
        }
        for (name, d) in disks {
            let cur = d.partitions[1].size;
            for (what, size, to) in ops(cur) {
                let p = run(d.clone(), &[resize(2, size, to)]);
                if let Some(e) = &p.error {
                    panic!("{name} {what} on {scheme:?}: {}", e.message);
                }
                let shown: Vec<String> = p.steps.iter().flat_map(|s| s.commands.clone()).collect();
                check(&format!("{name} {what} on {scheme:?}"), &shown);
            }
            // An interrupted move that also grew, resumed.
            let fs = d.partitions[1].fs;
            let cmds = crate::commands::resume_move(
                &d,
                &crate::ops::current_layout(&d),
                EXFAT_AT,
                FREE_AT,
                cur,
                cur + 100 * MIB,
                fs,
            )
            .unwrap();
            let shown: Vec<String> = cmds.iter().map(ToolCommand::display).collect();
            check(&format!("{name} resumed on {scheme:?}"), &shown);
        }
    }
    // NTFS grows and moves natively or with our copy: no type change.
    for (what, size, to) in ops(500 * MIB) {
        let p = run(
            disk(PartitionScheme::Gpt),
            &[resize(1, size.min(500 * MIB), to.map(|_| 1100 * MIB))],
        );
        if p.error.is_none() {
            let shown: Vec<String> = p.steps.iter().flat_map(|s| s.commands.clone()).collect();
            check(&format!("NTFS {what}"), &shown);
        }
    }
}

/// A new table plus one partition filling the disk, for every file system
/// Windows makes, on GPT and MBR, with a size that is no whole number of
/// MiB (up to the last usable sector): the entry is our table writer's
/// `add` with exactly the preview's start and size. Windows'
/// New-Partition refused such a size ("Not enough available capacity").
#[test]
fn a_partition_filling_the_disk_is_added_exactly_by_our_table_writer() {
    for (scheme, name, extra) in [
        (TableScheme::Gpt, "GPT", 0),
        (TableScheme::Gpt, "GPT", 7 * 512),
        (TableScheme::Mbr, "MBR", 7 * 512),
    ] {
        let mut d = disk(PartitionScheme::Gpt);
        d.size = 2048 * MIB + extra;
        let end = match scheme {
            TableScheme::Gpt => d.size - 33 * 512,
            TableScheme::Mbr => d.size,
        };
        let len = end - MIB;
        assert_ne!(len % MIB, 0, "{name} {extra}");
        for fs in NewFs::WINDOWS {
            let p = run(
                d.clone(),
                &[
                    Operation::NewPartitionTable {
                        disk: DISK.into(),
                        scheme,
                    },
                    Operation::CreatePartition {
                        disk: DISK.into(),
                        offset: MIB,
                        size: len,
                        fs,
                        name: "".into(),
                        start: None,
                    },
                ],
            );
            assert_eq!(p.error, None, "{name} {fs:?}");
            let r = &p.previews[0].regions;
            assert!(
                r.iter().any(|r| r.offset == MIB
                    && r.size == len
                    && !matches!(r.content, RegionContent::Free)),
                "{name} {fs:?}: {r:?}"
            );
            let c = &p.steps[1].commands;
            let add = format!("fusabit-write-table add {DISK} {name} {MIB} {len} ");
            assert!(c[0].starts_with(&add), "{name} {fs:?}: {c:?}");
            assert!(
                !c.iter().any(|c| c.starts_with("windows-storage add")),
                "{c:?}"
            );
            // Every later command names exactly that partition.
            for cmd in &c[1..] {
                if let Some(dev) = cmd.split('\'').find_map(parse_device_arg) {
                    assert_eq!((dev.1, dev.2), (MIB, len), "{cmd}");
                }
            }
        }
    }
}

/// NTFS is resized by Windows (Resize-Partition), which aligns sizes to
/// 1 MiB: every size it is given is a whole number of MiB, in the preview
/// and the commands alike, also when growing up to the last usable
/// sector, after a move, and when a move is resumed.
#[test]
fn ntfs_is_resized_by_windows_to_whole_mib_only() {
    let mut d = disk(PartitionScheme::Gpt);
    d.partitions.truncate(1);
    d.size = 2048 * MIB + 7 * 512;
    let last = d.size - 33 * 512;
    let p = run(d.clone(), &[]);
    let info = p.previews[0]
        .resize
        .iter()
        .find(|r| r.partition == "Harddisk7Partition1")
        .unwrap()
        .clone();
    assert_eq!(info.max % MIB, 0);
    assert!(info.max > last - NTFS_AT - MIB);
    // Grow to the last usable sector: rounded down to a whole MiB.
    let grow = run(d.clone(), &[resize(1, last - NTFS_AT, None)]);
    assert_eq!(grow.error, None);
    let want = (last - NTFS_AT) / MIB * MIB;
    assert_eq!(
        grow.steps[0].commands,
        vec![format!("windows-storage resize 7 {NTFS_AT} {want}")]
    );
    assert!(grow.previews[0]
        .regions
        .iter()
        .any(|r| r.offset == NTFS_AT && r.size == want));
    // Shrink to an odd size: whole MiB too.
    let shrink = run(d.clone(), &[resize(1, 300 * MIB + 4096, None)]);
    assert_eq!(shrink.error, None);
    assert_eq!(
        shrink.steps[0].commands,
        vec![format!("windows-storage resize 7 {NTFS_AT} {}", 300 * MIB)]
    );
    // Move right and grow to the end: the grow after the copy is whole MiB.
    let mv = run(d.clone(), &[resize(1, last - 101 * MIB, Some(101 * MIB))]);
    assert_eq!(mv.error, None);
    let c = &mv.steps[0].commands;
    let grow_to = (last - 101 * MIB) / MIB * MIB;
    assert_eq!(
        c.last().unwrap(),
        &format!("windows-storage resize 7 {} {grow_to}", 101 * MIB)
    );
    for cmd in c.iter().filter(|c| c.starts_with("windows-storage resize")) {
        let size: u64 = cmd.rsplit(' ').next().unwrap().parse().unwrap();
        assert_eq!(size % MIB, 0, "{cmd}");
    }
    // An interrupted move that also grew: the grow after the resume too.
    let r = resume_move(
        &d,
        NTFS_AT,
        101 * MIB,
        500 * MIB,
        last - 101 * MIB,
        FsKind::Ntfs,
    )
    .unwrap();
    assert_eq!(
        r.last().unwrap().display(),
        format!("windows-storage resize 7 {} {grow_to}", 101 * MIB)
    );
    // Less than a MiB more: nothing to do.
    assert!(run(d, &[resize(1, 500 * MIB + 4096, None)]).error.is_some());
}

/// A FAT shrink reports both changes in the order they happen: the file
/// system first (fatresize, on the partition's current, larger range),
/// then the table entry; a grow the entry first, then the file system.
#[test]
fn fat_resizes_report_the_file_system_and_the_entry_in_order() {
    let d = with_fat(FsKind::Fat32, 4096);
    let changes = |size: u64| -> Vec<String> {
        let op = resize(2, size, None);
        for_operation(&op, &d, &crate::ops::current_layout(&d))
            .unwrap()
            .iter()
            .filter_map(|c| c.change())
            .collect()
    };
    let shrink = changes(280 * MIB);
    assert_eq!(shrink.len(), 2, "{shrink:?}");
    assert!(
        shrink[0].starts_with("shrank the FAT file system of the partition at ")
            && shrink[0].contains("from 315 MB to 294 MB (before its partition)"),
        "{shrink:?}"
    );
    assert!(
        shrink[1].starts_with("changed the partition table entry"),
        "{shrink:?}"
    );
    let grow = changes(400 * MIB);
    assert_eq!(grow.len(), 2, "{grow:?}");
    assert!(
        grow[0].starts_with("changed the partition table entry"),
        "{grow:?}"
    );
    assert!(
        grow[1].starts_with("grew the FAT file system of the partition at ")
            && grow[1].ends_with("to 419 MB"),
        "{grow:?}"
    );
}
