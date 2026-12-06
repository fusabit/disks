use super::*;
use crate::model::{ApfsContainer, Location, Partition, PartitionScheme};
use crate::ops::current_layout;
use crate::safety::Protection;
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
        apfs_container: None,
        resize_limits: None,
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
    };
    let cmds = for_operation(&op, &d, &layout).unwrap();
    assert_eq!(
        cmds[0].args,
        ["addPartition", "disk5s2", "FAT32", "PHOTOS", "100000000B"]
    );
}

#[test]
fn whole_free_region_on_empty_table_uses_rest_of_disk() {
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
    };
    let cmds = for_operation(&op, &d, &layout).unwrap();
    assert_eq!(
        cmds[0].args,
        ["partitionDisk", "disk5", "1", "GPT", "ExFAT", "ALL", "R"]
    );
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
fn mount_after_a_table_write_is_optional() {
    let mut d = disk();
    d.partitions.remove(0);
    let before = current_layout(&d);
    let op = Operation::CreatePartition {
        disk: "disk5".into(),
        offset: 17_408,
        size: 100_000_000,
        fs: NewFs::HfsPlus,
        name: "Mac".into(),
    };
    let cmds = for_operation(&op, &d, &before).unwrap();
    assert_eq!(cmds.len(), 4);
    assert_eq!(cmds[1].program, Program::PartitionTable);
    assert_eq!(cmds[1].args[5], "hfsplus");
    assert_eq!(cmds[2].args[1], "JHFS+");
    assert!(cmds.iter().all(|c| c.writes));
    assert!(cmds[3].optional && !cmds[0].optional && !cmds[2].optional);
}
