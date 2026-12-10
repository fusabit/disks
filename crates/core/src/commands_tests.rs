use super::*;
use crate::model::{ApfsContainer, Location, Partition, PartitionScheme};
use crate::ops::current_layout;
use crate::safety::Protection;
use crate::units::MIB;
use crate::FsKind;

fn disk() -> Disk {
    let p = |id: &str, offset: u64, size: u64, name: &str| Partition {
        id: id.into(),
        offset: Some(offset),
        size,
        type_name: None,
        filesystem: None,
        fs: FsKind::Exfat,
        display_name: name.into(),
        volume_name: Some(name.into()),
        mount_point: None,
        free_space: None,
        fs_block_size: None,
        apfs_container: None,
        resize_limits: None,
        details_need_admin: false,
        has_files: None,
        locked: None,
    };
    let mut apfs = p("disk5s1", 20_480, 600_000_000, "APFS container");
    apfs.apfs_container = Some(ApfsContainer {
        id: "disk6".into(),
        size: 600_000_000,
        physical_stores: vec!["disk5s1".into()],
        volumes: vec![],
    });
    Disk {
        id: "disk5".into(),
        device_node: "/dev/disk5".into(),
        size: 2_147_483_648,
        media_name: None,
        scheme: PartitionScheme::Gpt,
        bus: Some("Disk Image".into()),
        location: Location::External,
        is_virtual: true,
        image_path: None,
        removable: false,
        ejectable: true,
        block_size: Some(512),
        partitions: vec![apfs, p("disk5s2", 600_020_480, 500_000_000, "Test exFAT")],
        protection: Protection::default(),
        table_locked: None,
    }
}

#[test]
fn display_quotes_only_what_needs_it() {
    let c = ToolCommand::new(
        "disk5",
        true,
        &["addPartition", "disk5s2", "ExFAT", "My 'Data'", "1B"],
    );
    assert_eq!(
        c.display(),
        r"diskutil addPartition disk5s2 ExFAT 'My '\''Data'\''' 1B"
    );
    assert!(!c.has_placeholder());
}

#[test]
fn absolute_program_path() {
    assert_eq!(Program::Diskutil.path(), Some("/usr/sbin/diskutil"));
    assert_eq!(Program::PartitionTable.path(), None);
}

#[test]
fn repair_disk_answers_the_prompt() {
    let d = disk();
    let cmds = for_operation(
        &Operation::Repair {
            disk: "disk5".into(),
            partition: None,
            offset: None,
        },
        &d,
        &current_layout(&d),
    )
    .unwrap();
    assert_eq!(cmds[0].args, ["repairDisk", "disk5"]);
    assert_eq!(cmds[0].stdin.as_deref(), Some("y\n"));
    assert_eq!(
        cmds[0].display(),
        r"printf 'y\n' | diskutil repairDisk disk5"
    );
    assert!(cmds[0].writes);
}

#[test]
fn repairing_apfs_targets_the_container() {
    let d = disk();
    let op = Operation::Repair {
        disk: "disk5".into(),
        partition: Some("disk5s1".into()),
        offset: None,
    };
    let cmds = for_operation(&op, &d, &current_layout(&d)).unwrap();
    assert_eq!(cmds[0].args, ["repairVolume", "disk6"]);
}

#[test]
fn verify_is_read_only() {
    let d = disk();
    let v = verify(&d, Some("disk5s1"));
    assert_eq!(v.args, ["verifyVolume", "disk6"]);
    assert!(!v.writes);
    let v = verify(&d, Some("disk5s2"));
    assert_eq!(v.args, ["verifyVolume", "disk5s2"]);
    let v = verify(&d, None);
    assert_eq!(v.args, ["verifyDisk", "disk5"]);
    assert_eq!(v.disk, "disk5");
}

#[test]
fn fat32_names_are_upper_cased_in_the_command() {
    let d = disk();
    let layout = current_layout(&d);
    let free = layout.regions.last().unwrap().offset;
    let op = Operation::CreatePartition {
        disk: "disk5".into(),
        offset: free,
        size: 100_000_000,
        fs: NewFs::Fat32,
        name: "photos".into(),
        start: None,
    };
    let cmds = for_operation(&op, &d, &layout).unwrap();
    assert_eq!(cmds[1].args[0], "add");
    assert_eq!(cmds[1].args[5..], ["fat32", "PHOTOS"]);
    assert_eq!(cmds[2].args[..3], ["eraseVolume", "FAT32", "PHOTOS"]);
}

#[test]
fn a_partition_on_an_empty_table_is_our_own_entry_from_1_mib() {
    let mut d = disk();
    d.partitions.clear();
    let layout = current_layout(&d);
    let r = &layout.regions[0];
    let op = Operation::CreatePartition {
        disk: "disk5".into(),
        offset: r.offset,
        size: r.size - 1000,
        fs: NewFs::Exfat,
        name: "ALL".into(),
        start: None,
    };
    let cmds = for_operation(&op, &d, &layout).unwrap();
    // Never partitionDisk: it would add an EFI System partition.
    let (start, len) = crate::ops::created_extent(r, None, r.size - 1000, 512).unwrap();
    assert_eq!(start, MIB);
    assert_eq!(
        cmds.iter().map(ToolCommand::display).collect::<Vec<_>>(),
        [
            "diskutil unmountDisk disk5".to_string(),
            format!("fusabit-write-table add disk5 GPT {MIB} {len} basic ALL"),
            format!("diskutil eraseVolume ExFAT ALL <partition at byte {MIB}>"),
        ]
    );
    assert!(start + len <= r.offset + r.size);
}

#[test]
fn offset_placeholders_round_trip() {
    let d = disk();
    let cmd = ToolCommand::new(
        "disk5",
        true,
        &["eraseVolume", "ExFAT", "X", &offset_placeholder(1_048_576)],
    );
    assert_eq!(cmd.offset_placeholder(), Some((3, 1_048_576)));
    assert!(cmd.has_placeholder());
    assert_eq!(verify(&d, None).offset_placeholder(), None);
}

#[test]
fn create_after_a_table_write_formats_with_diskutil() {
    let mut d = disk();
    d.partitions.remove(0);
    let before = current_layout(&d);
    let op = Operation::CreatePartition {
        disk: "disk5".into(),
        offset: 17_408,
        size: 100_000_000,
        fs: NewFs::HfsPlus,
        name: "Mac".into(),
        start: None,
    };
    let cmds = for_operation(&op, &d, &before).unwrap();
    assert_eq!(cmds.len(), 3);
    assert_eq!(cmds[1].program, Program::PartitionTable);
    assert_eq!(cmds[1].args[5], "hfsplus");
    assert_eq!(cmds[2].args[1], "JHFS+");
    assert!(cmds.iter().all(|c| c.writes && !c.optional));
}

// ---------------------------------------------------------- ext4 / NTFS

fn shown(cmds: &[ToolCommand]) -> Vec<String> {
    cmds.iter().map(ToolCommand::display).collect()
}

/// The test disk with its exFAT partition turned into `fs`.
fn disk_with(fs: FsKind) -> Disk {
    let mut d = disk();
    d.partitions[1].fs = fs;
    d
}

#[test]
fn create_ext4_and_ntfs_writes_the_entry_then_makes_the_file_system() {
    let d = disk();
    let before = current_layout(&d);
    let free = 600_020_480 + 500_000_000;
    let create = |fs, name: &str| Operation::CreatePartition {
        disk: "disk5".into(),
        offset: free,
        size: 300 * MIB,
        fs,
        name: name.into(),
        start: None,
    };
    let start = free.div_ceil(MIB) * MIB;
    let ext = for_operation(&create(NewFs::Ext4, "LINUX"), &d, &before).unwrap();
    assert_eq!(
        shown(&ext),
        vec![
            "diskutil unmountDisk disk5".to_string(),
            format!(
                "fusabit-write-table add disk5 GPT {start} {} linux LINUX",
                300 * MIB
            ),
            format!("mke2fs -F -q -t ext4 -E 'lazy_itable_init=1,lazy_journal_init=1' -L LINUX /dev/<partition at byte {start}>"),
        ]
    );
    assert_eq!(ext[2].program, Program::Bundled(FsTool::Mke2fs));
    assert_eq!(ext[2].offset_placeholder(), Some((8, start)));
    assert_eq!(device_target("/dev/rdisk5s2"), Some("disk5s2"));
    assert_eq!(device_target("/dev/disk5s2"), Some("disk5s2"));
    assert_eq!(
        device_target("/dev/<partition at byte 5>"),
        Some("<partition at byte 5>")
    );
    assert_eq!(device_target("disk5s2"), None);

    let ntfs = for_operation(&create(NewFs::Ntfs, "WIN"), &d, &before).unwrap();
    assert_eq!(ntfs[1].args[5], "basic");
    assert_eq!(
        ntfs[2].display(),
        format!(
            "mkntfs -Q -F -s 512 -p {} -H 255 -S 63 -L WIN /dev/<partition at byte {start}>",
            start / 512
        )
    );
    assert_eq!(
        ntfs[3].display(),
        format!("ntfsfix -d /dev/<partition at byte {start}>"),
        "a new NTFS volume is checked and left clean"
    );
    assert_eq!(
        ntfs.len(),
        4,
        "no mount: the helper remounts at the end of the run"
    );
}

#[test]
fn resolving_a_device_placeholder_keeps_the_device_prefix() {
    let mut c = ToolCommand::bundled(
        "disk5",
        FsTool::Mke2fs,
        true,
        &["-L", "X", &device(&offset_placeholder(1_048_576))],
    );
    assert!(c.has_placeholder());
    c.resolve_placeholder(1_048_576, "disk5s3");
    assert_eq!(c.args[2], "/dev/rdisk5s3");
    assert!(!c.has_placeholder());
}

#[test]
fn format_as_ext4_sets_the_linux_type_first() {
    let d = disk();
    let op = Operation::FormatPartition {
        disk: "disk5".into(),
        partition: "disk5s2".into(),
        offset: None,
        fs: NewFs::Ext4,
        name: "DATA".into(),
    };
    assert_eq!(
        shown(&for_operation(&op, &d, &current_layout(&d)).unwrap()),
        vec![
            "diskutil unmountDisk disk5",
            "fusabit-write-table edit disk5 GPT 600020480 - linux",
            "mke2fs -F -q -t ext4 -E 'lazy_itable_init=1,lazy_journal_init=1' -L DATA /dev/<partition at byte 600020480>",
        ]
    );
    // An APFS store loses its container first.
    let apfs = Operation::FormatPartition {
        disk: "disk5".into(),
        partition: "disk5s1".into(),
        offset: None,
        fs: NewFs::Ntfs,
        name: "WIN".into(),
    };
    let cmds = for_operation(&apfs, &d, &current_layout(&d)).unwrap();
    assert_eq!(cmds[0].display(), "diskutil apfs deleteContainer disk6 WIN");
    assert_eq!(
        cmds[2].display(),
        "fusabit-write-table edit disk5 GPT 20480 - basic"
    );
}

fn resize_cmds(fs: FsKind, size: u64) -> Vec<String> {
    let d = disk_with(fs);
    let op = Operation::ResizePartition {
        disk: "disk5".into(),
        partition: "disk5s2".into(),
        offset: None,
        size,
        new_start: None,
    };
    shown(&for_operation(&op, &d, &current_layout(&d)).unwrap())
}

#[test]
fn growing_ext4_moves_the_entry_then_fills_it() {
    assert_eq!(
        resize_cmds(FsKind::Ext4, 600 * MIB),
        vec![
            "diskutil unmountDisk disk5".to_string(),
            format!(
                "fusabit-write-table edit disk5 GPT 600020480 {} -",
                600 * MIB
            ),
            "e2fsck -f -y /dev/<partition at byte 600020480>".to_string(),
            "resize2fs /dev/<partition at byte 600020480>".to_string(),
        ]
    );
}

#[test]
fn shrinking_ext4_shrinks_the_file_system_first() {
    assert_eq!(
        resize_cmds(FsKind::Ext4, 300 * MIB),
        vec![
            "diskutil unmountDisk disk5".to_string(),
            "e2fsck -f -y /dev/disk5s2".to_string(),
            "resize2fs /dev/disk5s2 307200K".to_string(),
            format!(
                "fusabit-write-table edit disk5 GPT 600020480 {} -",
                300 * MIB
            ),
        ]
    );
}

#[test]
fn ntfs_resize_checks_forces_and_cleans_in_both_directions() {
    let at = "/dev/<partition at byte 600020480>";
    assert_eq!(
        resize_cmds(FsKind::Ntfs, 600 * MIB),
        vec![
            "diskutil unmountDisk disk5".to_string(),
            format!(
                "fusabit-write-table edit disk5 GPT 600020480 {} -",
                600 * MIB
            ),
            format!("ntfsresize -f -c -P {at}"),
            format!("printf 'y\\n' | ntfsresize -f -P {at}"),
            format!("ntfsfix -d {at}"),
        ]
    );
    assert_eq!(
        resize_cmds(FsKind::Ntfs, 300 * MIB),
        vec![
            "diskutil unmountDisk disk5".to_string(),
            "ntfsresize -f -c -P /dev/disk5s2".to_string(),
            format!(
                "printf 'y\\n' | ntfsresize -f -P -s {} /dev/disk5s2",
                300 * MIB
            ),
            format!(
                "fusabit-write-table edit disk5 GPT 600020480 {} -",
                300 * MIB
            ),
            format!("ntfsfix -d {at}"),
        ]
    );
    // The check is read-only; a failure (real errors) stops the step
    // before anything is written.
    let d = disk_with(FsKind::Ntfs);
    let op = Operation::ResizePartition {
        disk: "disk5".into(),
        partition: "disk5s2".into(),
        offset: None,
        size: 300 * MIB,
        new_start: None,
    };
    let cmds = for_operation(&op, &d, &current_layout(&d)).unwrap();
    assert!(!cmds[1].writes && !cmds[1].optional);
    assert!(cmds[2].writes);
}

#[test]
fn fat_resize_checks_then_resizes_only_the_file_system() {
    for fs in [FsKind::Fat32, FsKind::Fat16] {
        assert_eq!(
            resize_cmds(fs, 600 * MIB),
            vec![
                "diskutil unmountDisk disk5".to_string(),
                "diskutil verifyVolume disk5s2".to_string(),
                format!(
                    "fusabit-write-table edit disk5 GPT 600020480 {} -",
                    600 * MIB
                ),
                format!(
                    "fatresize -f -s {} /dev/<partition at byte 600020480>",
                    600 * MIB
                ),
            ]
        );
        assert_eq!(
            resize_cmds(fs, 300 * MIB),
            vec![
                "diskutil unmountDisk disk5".to_string(),
                "diskutil verifyVolume disk5s2".to_string(),
                format!("fatresize -f -s {} /dev/disk5s2", 300 * MIB),
                format!(
                    "fusabit-write-table edit disk5 GPT 600020480 {} -",
                    300 * MIB
                ),
            ]
        );
    }
    // The check is read-only and not optional: errors stop the step
    // before anything is written. The size is whole sectors.
    let d = disk_with(FsKind::Fat32);
    let op = Operation::ResizePartition {
        disk: "disk5".into(),
        partition: "disk5s2".into(),
        offset: None,
        size: 300 * MIB + 100,
        new_start: None,
    };
    let cmds = for_operation(&op, &d, &current_layout(&d)).unwrap();
    assert!(!cmds[1].writes && !cmds[1].optional);
    assert_eq!(cmds[2].program, Program::Bundled(FsTool::Fatresize));
    assert!(cmds[2].writes);
    assert_eq!(cmds[2].args[2], (300 * MIB).to_string());
    assert!(cmds.iter().all(|c| !c.optional));
    // exFAT and FAT12 are not resized with fatresize.
    for fs in [FsKind::Exfat, FsKind::Fat12] {
        assert!(!resize_cmds(fs, 300 * MIB)
            .iter()
            .any(|c| c.starts_with("fatresize")));
    }
}

#[test]
fn e2fsck_counts_corrected_errors_as_success() {
    let d = disk_with(FsKind::Ext4);
    let repair = Operation::Repair {
        disk: "disk5".into(),
        partition: Some("disk5s2".into()),
        offset: None,
    };
    let cmds = for_operation(&repair, &d, &current_layout(&d)).unwrap();
    assert_eq!(cmds[0].display(), "e2fsck -f -y /dev/disk5s2");
    assert_eq!(cmds[0].ok_exit, &[0, 1]);
}

#[test]
fn ntfs_repair_unmounts_before_ntfsfix() {
    let d = disk_with(FsKind::Ntfs);
    let repair = Operation::Repair {
        disk: "disk5".into(),
        partition: Some("disk5s2".into()),
        offset: None,
    };
    let cmds = for_operation(&repair, &d, &current_layout(&d)).unwrap();
    assert_eq!(
        shown(&cmds),
        vec!["diskutil unmount disk5s2", "ntfsfix /dev/disk5s2",]
    );
    assert!(cmds[0].optional && !cmds[1].optional);
}

#[test]
fn checks_and_limits_of_ext4_and_ntfs_are_read_only() {
    let ext = disk_with(FsKind::Ext4);
    let c = verify(&ext, Some("disk5s2"));
    assert_eq!(c.display(), "e2fsck -f -n /dev/rdisk5s2");
    assert!(!c.writes);
    let l = fs_limits(&ext, "disk5s2").unwrap();
    assert_eq!(l.display(), "resize2fs -P /dev/rdisk5s2");
    assert!(!l.writes);

    let ntfs = disk_with(FsKind::Ntfs);
    assert_eq!(
        verify(&ntfs, Some("disk5s2")).display(),
        "ntfsfix -n /dev/rdisk5s2"
    );
    assert_eq!(
        fs_limits(&ntfs, "disk5s2").unwrap().display(),
        "ntfsresize -f -i -P /dev/disk5s2"
    );
    assert_eq!(
        ntfs_label(&ntfs, "disk5s2").display(),
        "ntfslabel /dev/rdisk5s2"
    );
    assert!(fs_limits(&disk(), "disk5s2").is_none());

    let fat = disk_with(FsKind::Fat32);
    let l = fs_limits(&fat, "disk5s2").unwrap();
    assert_eq!(l.display(), "fatresize -i /dev/rdisk5s2");
    assert!(!l.writes);
    assert_eq!(
        verify(&fat, Some("disk5s2")).display(),
        "diskutil verifyVolume disk5s2"
    );
}

fn move_cmds(fs: FsKind, size: u64) -> Vec<String> {
    let mut d = disk_with(fs);
    // Free space before disk5s2: the APFS partition is gone.
    d.partitions.remove(0);
    d.partitions[0].size = 500 * MIB;
    let op = Operation::ResizePartition {
        disk: "disk5".into(),
        partition: "disk5s2".into(),
        offset: None,
        size,
        new_start: Some(MIB),
    };
    shown(&for_operation(&op, &d, &current_layout(&d)).unwrap())
}

#[test]
fn a_move_checks_copies_and_checks_again() {
    let len = 500 * MIB;
    assert_eq!(
        move_cmds(FsKind::Ext4, len),
        vec![
            "diskutil unmountDisk disk5".to_string(),
            "e2fsck -f -n /dev/rdisk5s2".into(),
            format!("fusabit-write-table move disk5 GPT 600020480 1048576 {len} -"),
            "e2fsck -f -n /dev/r<partition at byte 1048576>".into(),
        ]
    );
    let ntfs = move_cmds(FsKind::Ntfs, len);
    assert_eq!(
        ntfs[2],
        format!("fusabit-write-table move disk5 GPT 600020480 1048576 {len} ntfs")
    );
    assert_eq!(
        ntfs.last().unwrap(),
        "ntfsfix -d /dev/<partition at byte 1048576>"
    );
    let fat = move_cmds(FsKind::Fat32, len);
    assert_eq!(fat[1], "diskutil verifyVolume disk5s2");
    assert!(fat[2].ends_with(" fat"));
    assert_eq!(fat[3], "diskutil verifyVolume <partition at byte 1048576>");
}

#[test]
fn an_interrupted_move_resumes_from_its_record() {
    let mut d = disk_with(FsKind::Unknown);
    d.partitions.remove(0);
    d.partitions[0].size = 500 * MIB;
    let from = d.partitions[0].offset.unwrap();
    let len = 500 * MIB;
    // The file system comes from the record: the source may be overwritten.
    let cmds =
        shown(&resume_move(&d, &current_layout(&d), from, MIB, len, len, FsKind::Ntfs).unwrap());
    assert_eq!(
        cmds,
        vec![
            "diskutil unmountDisk disk5".to_string(),
            format!("fusabit-write-table resume disk5 GPT {from} 1048576 {len} ntfs"),
            "ntfsresize -f -c -P /dev/<partition at byte 1048576>".into(),
            "ntfsfix -d /dev/<partition at byte 1048576>".into(),
        ]
    );
    // A move that also grew: grown after the copy.
    let big = shown(
        &resume_move(
            &d,
            &current_layout(&d),
            from,
            MIB,
            len,
            800 * MIB,
            FsKind::Ext4,
        )
        .unwrap(),
    );
    assert!(big[1].starts_with("fusabit-write-table resume"));
    assert!(big
        .iter()
        .any(|c| c.starts_with("resize2fs /dev/<partition at byte 1048576>")));
    // Not the disk of the record: no partition at the old start.
    assert!(resume_move(
        &d,
        &current_layout(&d),
        from + MIB,
        MIB,
        len,
        len,
        FsKind::Ntfs
    )
    .is_err());
    let resume = resume_move(&d, &current_layout(&d), from, MIB, len, len, FsKind::Fat32).unwrap();
    assert_eq!(resume[1].change().unwrap(), format!("finished the interrupted move of a partition on disk5 (524 MB) from byte {from} to byte 1048576: data copied and verified, table entry updated"));
}

#[test]
fn a_move_shrinks_before_and_grows_after() {
    // Smaller: the file system shrinks in place first, then only the new
    // size is copied.
    let small = move_cmds(FsKind::Ext4, 300 * MIB);
    let i = small
        .iter()
        .position(|c| c.contains("write-table move"))
        .unwrap();
    assert!(small[..i]
        .iter()
        .any(|c| c.starts_with("resize2fs /dev/disk5s2")));
    assert!(small[i].contains(&format!(" {} -", 300 * MIB)));
    assert_eq!(
        small[i - 1],
        "e2fsck -f -n /dev/r<partition at byte 600020480>"
    );
    // Larger: copy the current size, then grow at the new start.
    let big = move_cmds(FsKind::Ntfs, 1_000 * MIB);
    let i = big
        .iter()
        .position(|c| c.contains("write-table move"))
        .unwrap();
    assert!(big[i].ends_with(&format!(" {} ntfs", 500 * MIB)));
    assert!(big[i + 1..].iter().any(|c| c
        == &format!(
            "fusabit-write-table edit disk5 GPT 1048576 {} -",
            1_000 * MIB
        )));
    assert!(big[i + 1..]
        .iter()
        .any(|c| c.contains("ntfsresize -f -P /dev/<partition at byte 1048576>")));
    // HFS+ grows with diskutil at the new place.
    let hfs = move_cmds(FsKind::HfsPlus, 1_000 * MIB);
    assert_eq!(
        hfs.last().unwrap(),
        &format!(
            "diskutil resizeVolume <partition at byte 1048576> {}B",
            1_000 * MIB
        )
    );
}

#[test]
fn mount_and_unmount_now_never_force() {
    let d = disk_with(FsKind::Fat32);
    let shown1 = |c: ToolCommand| c.display();
    assert_eq!(
        shown1(mount_toggle(&d, "disk5s2", true).unwrap()),
        "diskutil mount disk5s2"
    );
    assert_eq!(
        shown1(mount_toggle(&d, "disk5s2", false).unwrap()),
        "diskutil unmount disk5s2"
    );
    // APFS: the container (all its volumes).
    let mut a = d.clone();
    a.partitions[0].apfs_container = Some(crate::ApfsContainer {
        id: "disk9".into(),
        size: a.partitions[0].size,
        physical_stores: vec![a.partitions[0].id.clone()],
        volumes: vec![],
    });
    let id = a.partitions[0].id.clone();
    assert_eq!(
        shown1(mount_toggle(&a, &id, false).unwrap()),
        "diskutil unmountDisk disk9"
    );
    assert_eq!(
        shown1(mount_toggle(&a, &id, true).unwrap()),
        "diskutil mountDisk disk9"
    );
    assert!(!shown1(mount_toggle(&d, "disk5s2", false).unwrap()).contains("force"));
    assert!(mount_toggle(&d, "disk5s9", true).is_err());
}

#[test]
fn a_move_reports_how_much_it_copied() {
    let cmd = ToolCommand::table(
        "disk5",
        &[
            "move",
            "disk5",
            "GPT",
            "1048576",
            "2097152",
            "104857600",
            "-",
        ],
    );
    let out = "Moved 104857600 bytes from byte 1048576 to byte 2097152 on disk5 (copied only the 8.4 MB that ext4 uses, of 105 MB, read back and verified) and moved its GPT table entry";
    assert_eq!(
        cmd.change_with_output(out).unwrap(),
        "moved a partition on disk5 (105 MB) from byte 1048576 to byte 2097152: copied and verified only the 8.4 MB that ext4 uses, of 105 MB, table entry updated"
    );
    assert_eq!(cmd.change_with_output("").unwrap(), cmd.change().unwrap());
}

#[test]
fn eject_detaches_the_whole_disk_never_forced_never_internal() {
    let d = disk_with(FsKind::Fat32);
    let c = eject_disk(&d).unwrap();
    assert_eq!(c.display(), format!("diskutil eject {}", d.id));
    assert!(c.writes && !c.display().contains("force"));
    let mut internal = d.clone();
    internal.location = crate::Location::Internal;
    assert!(eject_disk(&internal).is_err());
}

#[test]
fn nothing_writes_to_a_locked_partition_or_table() {
    let mut d = disk();
    d.partitions[1].locked = Some("Windows runs from it".into());
    d.table_locked = Some("Windows runs from this disk".into());
    let cmd = |program, args: &[&str], writes| ToolCommand {
        program,
        args: args.iter().map(|s| s.to_string()).collect(),
        stdin: None,
        disk: "disk5".into(),
        writes,
        optional: false,
        ok_exit: &[0],
    };
    let t = Program::PartitionTable;
    let refused = [
        cmd(
            Program::Diskutil,
            &["eraseVolume", "ExFAT", "X", "disk5s2"],
            true,
        ),
        cmd(
            Program::Bundled(FsTool::Mkntfs),
            &["-Q", "/dev/disk5s2"],
            true,
        ),
        cmd(t, &["new", "disk5", "GPT"], true),
        cmd(t, &["delete", "disk5", "GPT", "600020480"], true),
        cmd(t, &["edit", "disk5", "GPT", "600020480", "1000", "-"], true),
        // Overlaps: an entry growing into it, a move onto it.
        cmd(
            t,
            &["edit", "disk5", "GPT", "20480", "700000000", "-"],
            true,
        ),
        cmd(
            t,
            &[
                "add",
                "disk5",
                "GPT",
                "1000000000",
                "200000000",
                "exfat",
                "X",
            ],
            true,
        ),
        cmd(
            t,
            &[
                "move",
                "disk5",
                "GPT",
                "20480",
                "500000000",
                "600000000",
                "-",
            ],
            true,
        ),
    ];
    for c in &refused {
        assert!(locked_conflict(c, &d).is_some(), "{}", c.display());
    }
    let allowed = [
        // Reading it is fine; the APFS partition before it is not locked.
        cmd(Program::Diskutil, &["verifyVolume", "disk5s2"], false),
        cmd(
            Program::Diskutil,
            &["eraseVolume", "ExFAT", "X", "disk5s1"],
            true,
        ),
        cmd(
            t,
            &["edit", "disk5", "GPT", "20480", "500000000", "-"],
            true,
        ),
        cmd(t, &["delete", "disk5", "GPT", "20480"], true),
        cmd(
            t,
            &[
                "add",
                "disk5",
                "GPT",
                "1100020480",
                "200000000",
                "exfat",
                "X",
            ],
            true,
        ),
    ];
    for c in &allowed {
        assert_eq!(locked_conflict(c, &d), None, "{}", c.display());
    }
    // Without locks (every Mac disk), nothing changes.
    assert_eq!(locked_conflict(&refused[2], &disk()), None);
    assert_eq!(locked_conflict(&refused[0], &disk()), None);
}
