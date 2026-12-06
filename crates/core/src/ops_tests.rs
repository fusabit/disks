use super::*;
use crate::model::{ApfsContainer, Location};
use crate::safety::{assess, Protection};
use crate::units::MIB;

const DISK_SIZE: u64 = 2_147_483_648;
const RELEASE: Policy = Policy {
    allow_physical_writes: true,
};
const DEV: Policy = Policy {
    allow_physical_writes: false,
};

fn part(id: &str, offset: u64, size: u64, fs: FsKind, name: &str) -> Partition {
    Partition {
        id: id.into(),
        offset: Some(offset),
        size,
        type_name: Some("Microsoft Basic Data".into()),
        filesystem: None,
        fs,
        display_name: name.into(),
        volume_name: Some(name.into()),
        mount_point: None,
        free_space: None,
        apfs_container: None,
    }
}

/// The layout scripts/make-test-disk.sh produces (offsets as reported by
/// macOS for that image).
fn test_image() -> Disk {
    let mut apfs = part(
        "disk5s1",
        20_480,
        600_813_568,
        FsKind::Apfs,
        "APFS container",
    );
    apfs.volume_name = None;
    apfs.apfs_container = Some(ApfsContainer {
        id: "disk6".into(),
        size: 600_813_568,
        physical_stores: vec!["disk5s1".into()],
        volumes: vec![],
    });
    let mut d = Disk {
        id: "disk5".into(),
        device_node: "/dev/disk5".into(),
        size: DISK_SIZE,
        media_name: Some("Disk Image".into()),
        scheme: PartitionScheme::Gpt,
        bus: Some("Disk Image".into()),
        location: Location::External,
        is_virtual: true,
        image_path: Some("/x/fusabit-test-disk.dmg".into()),
        removable: false,
        ejectable: true,
        block_size: Some(512),
        partitions: vec![
            apfs,
            part(
                "disk5s2",
                600_834_048,
                499_122_176,
                FsKind::Exfat,
                "Test exFAT",
            ),
            part(
                "disk5s3",
                1_099_956_224,
                399_507_456,
                FsKind::Fat32,
                "TEST FAT32",
            ),
        ],
        protection: Protection::default(),
    };
    d.protection = assess(&d);
    d
}

fn inv(disks: Vec<Disk>) -> Inventory {
    Inventory {
        disks,
        unattached_containers: vec![],
        details_pending: false,
    }
}

fn free_regions(p: &DiskPreview) -> Vec<(u64, u64)> {
    p.regions
        .iter()
        .filter(|r| matches!(r.content, RegionContent::Free))
        .map(|r| (r.offset, r.size))
        .collect()
}

fn trailing_free_offset() -> u64 {
    1_099_956_224 + 399_507_456
}

fn create(offset: u64, size: u64, fs: NewFs, name: &str) -> Operation {
    Operation::CreatePartition {
        disk: "disk5".into(),
        offset,
        size,
        fs,
        name: name.into(),
    }
}

fn delete(p: &str) -> Operation {
    Operation::DeletePartition {
        disk: "disk5".into(),
        partition: p.into(),
    }
}

fn new_table(scheme: TableScheme) -> Operation {
    Operation::NewPartitionTable {
        disk: "disk5".into(),
        scheme,
    }
}

fn err(plan: &Plan) -> &str {
    &plan.error.as_ref().expect("expected an error").message
}

#[test]
fn current_layout_shows_trailing_free_space_and_ignores_alignment_gaps() {
    let layout = current_layout(&test_image());
    // The 20 KB before the first partition is GPT header space, not free.
    assert_eq!(layout.regions.len(), 4);
    let end = DISK_SIZE - 33 * 512;
    assert_eq!(
        free_regions(&layout),
        vec![(trailing_free_offset(), end - trailing_free_offset())]
    );
    assert!(layout.offsets_known);
}

#[test]
fn create_in_free_space_splits_it() {
    let i = inv(vec![test_image()]);
    let plan = plan(
        &i,
        &[create(
            trailing_free_offset(),
            500_000_000,
            NewFs::Exfat,
            "DATA",
        )],
        DEV,
    );
    assert_eq!(plan.error, None);
    assert_eq!(
        plan.steps[0].summary,
        "disk5: create exFAT partition DATA, 500 MB"
    );
    assert_eq!(
        plan.steps[0].commands,
        vec!["diskutil addPartition disk5s3 ExFAT DATA 500000000B"]
    );
    let p = &plan.previews[0];
    let new = p
        .regions
        .iter()
        .find(|r| matches!(r.content, RegionContent::New { .. }))
        .unwrap();
    assert_eq!(
        (new.offset, new.size),
        (trailing_free_offset(), 500_000_000)
    );
    assert_eq!(free_regions(p).len(), 1);
}

#[test]
fn delete_frees_and_merges_space() {
    let i = inv(vec![test_image()]);
    let plan = plan(&i, &[delete("disk5s3")], DEV);
    assert_eq!(plan.error, None);
    assert_eq!(
        plan.steps[0].summary,
        "disk5: delete partition TEST FAT32 (400 MB)"
    );
    assert_eq!(
        plan.steps[0].commands,
        vec!["diskutil eraseVolume free none disk5s3"]
    );
    let p = &plan.previews[0];
    assert_eq!(p.deleted, vec!["disk5s3"]);
    // The freed partition and the trailing free space become one region.
    assert_eq!(
        free_regions(p),
        vec![(1_099_956_224, DISK_SIZE - 33 * 512 - 1_099_956_224)]
    );
}

#[test]
fn deleting_apfs_deletes_its_container() {
    let i = inv(vec![test_image()]);
    let plan = plan(&i, &[delete("disk5s1")], DEV);
    assert_eq!(
        plan.steps[0].commands,
        vec!["diskutil apfs deleteContainer disk6"]
    );
}

#[test]
fn create_after_a_queued_create_refers_to_that_step() {
    let i = inv(vec![test_image()]);
    let first = create(trailing_free_offset(), 100_000_000, NewFs::Fat32, "one");
    let second = create(
        trailing_free_offset() + 100_000_000,
        100_000_000,
        NewFs::Exfat,
        "Two",
    );
    let plan = plan(&i, &[first, second], DEV);
    assert_eq!(plan.error, None);
    assert_eq!(
        plan.steps[0].summary,
        "disk5: create FAT32 partition ONE, 100 MB"
    );
    assert_eq!(
        plan.steps[1].commands,
        vec!["diskutil addPartition <partition created by step 1> ExFAT Two 100000000B"]
    );
}

#[test]
fn free_space_before_the_first_partition_is_refused_for_now() {
    let i = inv(vec![test_image()]);
    let plan = plan(
        &i,
        &[
            delete("disk5s1"),
            create(20_480, 100_000_000, NewFs::Exfat, "X"),
        ],
        DEV,
    );
    assert_eq!(
        err(&plan),
        "Free space before the first partition can't be used yet."
    );
    assert_eq!(plan.error.as_ref().unwrap().step, 1);
    assert_eq!(plan.steps.len(), 1, "the valid first step is kept");
}

#[test]
fn sizes_are_checked() {
    let i = inv(vec![test_image()]);
    let off = trailing_free_offset();
    let free = DISK_SIZE - 33 * 512 - off;
    assert_eq!(
        err(&plan(&i, &[create(off, MIB, NewFs::Fat32, "A")], DEV)),
        "FAT32 partitions must be at least 41.9 MB."
    );
    let too_big = plan(&i, &[create(off, free, NewFs::Exfat, "A")], DEV);
    assert!(err(&too_big).starts_with("At most "), "{}", err(&too_big));
    let max = max_new_partition_size(free);
    assert_eq!(
        plan(&i, &[create(off, max, NewFs::Exfat, "A")], DEV).error,
        None
    );
}

#[test]
fn names_are_checked() {
    let i = inv(vec![test_image()]);
    let off = trailing_free_offset();
    let p = |fs, name: &str| plan(&i, &[create(off, 100_000_000, fs, name)], DEV);
    assert_eq!(
        err(&p(NewFs::Fat32, "MUCH TOO LONG")),
        "FAT32 names can have at most 11 characters."
    );
    assert_eq!(err(&p(NewFs::Exfat, "  ")), "Enter a name.");
    assert_eq!(
        err(&p(NewFs::Exfat, "-rf")),
        "The name can't start with \"-\"."
    );
    assert_eq!(
        err(&p(NewFs::Exfat, "a/b")),
        "The name can't contain \":\", \"/\" or control characters."
    );
    assert_eq!(p(NewFs::Exfat, "My Data").error, None);
}

#[test]
fn new_mbr_table_erases_everything_and_limits_what_follows() {
    let i = inv(vec![test_image()]);
    let off = 512;
    let mbr = plan(&i, &[new_table(TableScheme::Mbr)], DEV);
    assert_eq!(
        mbr.steps[0].summary,
        "disk5: new MBR partition table, erasing all 3 partitions"
    );
    assert_eq!(
        mbr.steps[0].commands,
        vec![
            "diskutil partitionDisk disk5 1 MBR FAT32 FUSATMP R",
            "diskutil eraseVolume free none disk5s1"
        ]
    );
    assert_eq!(
        mbr.previews[0].deleted,
        vec!["disk5s1", "disk5s2", "disk5s3"]
    );
    assert_eq!(free_regions(&mbr.previews[0]), vec![(512, DISK_SIZE - 512)]);

    let apfs = plan(
        &i,
        &[
            new_table(TableScheme::Mbr),
            create(off, 300_000_000, NewFs::Apfs, "A"),
        ],
        DEV,
    );
    assert_eq!(err(&apfs), "APFS needs a GPT partition table.");

    let two = plan(
        &i,
        &[
            new_table(TableScheme::Mbr),
            create(off, 300_000_000, NewFs::Fat32, "A"),
            create(off + 300_000_000, 300_000_000, NewFs::Fat32, "B"),
        ],
        DEV,
    );
    assert_eq!(
        two.steps[1].commands,
        vec!["diskutil partitionDisk disk5 2 MBR FAT32 A 300000000B free none R"]
    );
    assert_eq!(
        err(&two),
        "On MBR disks a partition can only be added while the disk is empty (for now)."
    );
}

#[test]
fn new_gpt_table_then_first_partition_uses_partition_disk() {
    let i = inv(vec![test_image()]);
    let plan = plan(
        &i,
        &[
            new_table(TableScheme::Gpt),
            create(34 * 512, 500_000_000, NewFs::Apfs, "Mac"),
        ],
        DEV,
    );
    assert_eq!(plan.error, None);
    assert_eq!(
        plan.steps[0].commands,
        vec!["diskutil eraseDisk free none GPT disk5"]
    );
    assert_eq!(
        plan.steps[1].commands,
        vec!["diskutil partitionDisk disk5 2 GPT APFS Mac 500000000B free none R"]
    );
}

#[test]
fn cannot_delete_twice_or_repair_what_is_gone() {
    let i = inv(vec![test_image()]);
    assert_eq!(
        err(&plan(&i, &[delete("disk5s2"), delete("disk5s2")], DEV)),
        "This partition is already being removed."
    );
    let repair = Operation::Repair {
        disk: "disk5".into(),
        partition: Some("disk5s2".into()),
    };
    assert_eq!(
        err(&plan(&i, &[delete("disk5s2"), repair.clone()], DEV)),
        "This partition is removed by an earlier change."
    );
    let ok = plan(&i, &[repair], DEV);
    assert_eq!(ok.steps[0].summary, "disk5: repair partition Test exFAT");
    assert_eq!(ok.steps[0].commands, vec!["diskutil repairVolume disk5s2"]);
}

#[test]
fn locked_disks_are_refused_with_the_reason() {
    let mut d = test_image();
    d.location = Location::Internal;
    d.protection = assess(&d);
    let plan = plan(&inv(vec![d]), &[delete("disk5s2")], RELEASE);
    assert_eq!(err(&plan), "This disk is locked: it is an internal disk.");
    assert!(plan.steps.is_empty());
}

#[test]
fn nothing_is_planned_while_details_are_loading() {
    let mut i = inv(vec![test_image()]);
    i.details_pending = true;
    assert_eq!(
        err(&plan(&i, &[delete("disk5s2")], RELEASE)),
        "Disk details are still loading. Try again in a moment."
    );
}

#[test]
fn development_builds_never_change_physical_disks() {
    let mut d = test_image();
    d.is_virtual = false;
    d.bus = Some("USB".into());
    d.media_name = Some("DataTraveler 2.0".into());
    let i = inv(vec![d]);
    assert_eq!(
        err(&plan(&i, &[delete("disk5s2")], DEV)),
        "This is a development build: it only changes disk images, never physical disks."
    );
    // The shipped app may, but only with the disk's name typed in.
    let release = plan(&i, &[delete("disk5s2")], RELEASE);
    assert_eq!(release.error, None);
    assert_eq!(
        release.confirmations,
        vec![TypedConfirmation {
            disk: "disk5".into(),
            name: "DataTraveler 2.0".into()
        }]
    );
}

#[test]
fn disk_images_need_no_typed_name() {
    let plan = plan(&inv(vec![test_image()]), &[delete("disk5s2")], DEV);
    assert!(plan.confirmations.is_empty());
}

#[test]
fn unknown_disk_is_an_error() {
    let plan = plan(&inv(vec![]), &[delete("disk5s2")], DEV);
    assert_eq!(err(&plan), "disk5 is no longer connected.");
}

#[test]
fn operations_have_a_stable_json_shape() {
    let op = create(1, 2, NewFs::Exfat, "DATA");
    let json = serde_json::to_string(&op).unwrap();
    assert_eq!(
        json,
        r#"{"kind":"createPartition","disk":"disk5","offset":1,"size":2,"fs":"exfat","name":"DATA"}"#
    );
    assert_eq!(serde_json::from_str::<Operation>(&json).unwrap(), op);
    let t: Operation =
        serde_json::from_str(r#"{"kind":"newPartitionTable","disk":"disk5","scheme":"mbr"}"#)
            .unwrap();
    assert_eq!(t, new_table(TableScheme::Mbr));
}
