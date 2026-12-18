use super::*;
use crate::model::{ApfsContainer, Location, ResizeLimits};
use crate::safety::{assess, Protection};
use crate::units::MIB;

const DISK_SIZE: u64 = 2_147_483_648;
pub(crate) const RELEASE: Policy = Policy {
    allow_physical_writes: true,
};
const DEV: Policy = Policy {
    allow_physical_writes: false,
};

pub(crate) fn part(id: &str, offset: u64, size: u64, fs: FsKind, name: &str) -> Partition {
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
        fs_block_size: None,
        apfs_container: None,
        resize_limits: None,
        details_need_admin: false,
        has_files: None,
        locked: None,
    }
}

/// The layout scripts/make-test-disk.sh produces (offsets as reported by
/// macOS for that image).
pub(crate) fn test_image() -> Disk {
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
        table_locked: None,
    };
    d.protection = assess(&d);
    d
}

pub(crate) fn inv(disks: Vec<Disk>) -> Inventory {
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

pub(crate) fn trailing_free_offset() -> u64 {
    1_099_956_224 + 399_507_456
}

pub(crate) fn create(offset: u64, size: u64, fs: NewFs, name: &str) -> Operation {
    Operation::CreatePartition {
        disk: "disk5".into(),
        offset,
        size,
        fs,
        name: name.into(),
        start: None,
    }
}

pub(crate) fn delete(p: &str) -> Operation {
    Operation::DeletePartition {
        disk: "disk5".into(),
        partition: p.into(),
        offset: None,
    }
}

pub(crate) fn format(p: &str, fs: NewFs, name: &str) -> Operation {
    Operation::FormatPartition {
        disk: "disk5".into(),
        partition: p.into(),
        offset: None,
        fs,
        name: name.into(),
    }
}

pub(crate) fn resize(p: &str, size: u64) -> Operation {
    Operation::ResizePartition {
        disk: "disk5".into(),
        partition: p.into(),
        offset: None,
        size,
        new_start: None,
    }
}

/// The test image with resize limits as macOS reports them.
pub(crate) fn image_with_limits() -> Disk {
    let mut d = test_image();
    d.partitions[0].resize_limits = Some(ResizeLimits {
        min: 34_393_292,
        max: 600_813_568,
        ..Default::default()
    });
    d
}

pub(crate) fn new_table(scheme: TableScheme) -> Operation {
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
        vec![
            "diskutil unmountDisk disk5".to_string(),
            format!(
                "fusabit-write-table add disk5 GPT {} 499999744 basic DATA",
                trailing_free_offset()
            ),
            format!(
                "diskutil eraseVolume ExFAT DATA <partition at byte {}>",
                trailing_free_offset()
            ),
        ]
    );
    let p = &plan.previews[0];
    let new = p
        .regions
        .iter()
        .find(|r| matches!(r.content, RegionContent::New { .. }))
        .unwrap();
    assert_eq!(
        (new.offset, new.size),
        (trailing_free_offset(), 499_999_744),
        "exactly what the commands make: whole blocks"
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
    // Our own table write removes exactly that entry (eraseVolume free
    // would also remove an Apple_Boot after it).
    assert_eq!(
        plan.steps[0].commands,
        vec![
            "diskutil unmountDisk disk5".to_string(),
            format!(
                "fusabit-write-table delete disk5 GPT {}",
                i.disks[0]
                    .partitions
                    .iter()
                    .find(|p| p.id == "disk5s3")
                    .unwrap()
                    .offset
                    .unwrap()
            ),
        ]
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
    let at = i.disks[0].partitions[0].offset.unwrap();
    assert_eq!(
        plan.steps[0].commands,
        vec![
            "diskutil apfs deleteContainer disk6 Untitled".to_string(),
            "diskutil unmountDisk disk5".to_string(),
            format!("fusabit-write-table delete disk5 GPT {at}"),
        ]
    );
}

#[test]
fn create_after_a_queued_create_refers_to_that_step() {
    let i = inv(vec![test_image()]);
    let first = create(trailing_free_offset(), 100_000_000, NewFs::Fat16, "one");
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
        "disk5: create FAT16 partition ONE, 100 MB"
    );
    assert_eq!(
        plan.steps[1].commands,
        vec![
            "diskutil unmountDisk disk5",
            "fusabit-write-table add disk5 GPT 1600126976 99999744 basic Two",
            "diskutil eraseVolume ExFAT Two <partition at byte 1600126976>"
        ]
    );
}

#[test]
fn free_space_before_the_first_partition_is_written_directly() {
    let i = inv(vec![test_image()]);
    let plan = plan(
        &i,
        &[
            delete("disk5s1"),
            create(20_480, 100_000_000, NewFs::Exfat, "X"),
        ],
        DEV,
    );
    assert_eq!(plan.error, None);
    assert_eq!(
        plan.steps[1].summary,
        "disk5: create exFAT partition X, 100 MB"
    );
    assert_eq!(
        plan.steps[1].commands,
        vec![
            "diskutil unmountDisk disk5",
            "fusabit-write-table add disk5 GPT 1048576 99999744 basic X",
            "diskutil eraseVolume ExFAT X <partition at byte 1048576>",
        ]
    );
}

#[test]
fn sizes_are_checked() {
    let i = inv(vec![test_image()]);
    let off = trailing_free_offset();
    let free = DISK_SIZE - 33 * 512 - off;
    assert_eq!(
        err(&plan(&i, &[create(off, MIB, NewFs::Fat32, "A")], DEV)),
        "FAT32 needs at least 274 MB, so that it can be resized later; this one would have 1.0 MB."
    );
    let too_big = plan(&i, &[create(off, free + MIB, NewFs::Exfat, "A")], DEV);
    assert!(err(&too_big).starts_with("At most "), "{}", err(&too_big));
    let max = max_new_partition_size(off, free);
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
    // An empty name is fine: the file system's default is used.
    assert_eq!(p(NewFs::Exfat, "  ").error, None);
    assert_eq!(
        err(&p(NewFs::Exfat, "-rf")),
        "The name can't start with \"-\"."
    );
    assert_eq!(
        err(&p(NewFs::Exfat, "a/b")),
        "exFAT names can't contain : / * ? \\ \" < > or |."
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
            "diskutil unmountDisk disk5",
            "fusabit-write-table new disk5 MBR"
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
        vec![
            "diskutil unmountDisk disk5",
            "fusabit-write-table add disk5 MBR 1048576 299999744 fat32 A",
            "diskutil eraseVolume FAT32 A <partition at byte 1048576>"
        ]
    );
    assert_eq!(two.error, None, "MBR partitions can go next to others");
    assert_eq!(
        two.steps[2].commands[1],
        "fusabit-write-table add disk5 MBR 301989888 299999744 fat32 B"
    );
}

#[test]
fn mbr_disks_hold_at_most_four_partitions() {
    let i = inv(vec![test_image()]);
    let mut ops = vec![new_table(TableScheme::Mbr)];
    for n in 0..4u64 {
        ops.push(create(
            512 + n * 200_000_000,
            100_000_000,
            NewFs::Exfat,
            "P",
        ));
    }
    let four = plan(&i, &ops, DEV);
    assert_eq!(four.error, None);
    assert_eq!(
        four.previews[0].new_partition_blocked.as_deref(),
        Some(MBR_FULL)
    );
    ops.push(create(900_000_000, 100_000_000, NewFs::Exfat, "P"));
    assert_eq!(err(&plan(&i, &ops, DEV)), MBR_FULL);
    assert_eq!(plan(&i, &[], DEV).previews[0].new_partition_blocked, None);
}

#[test]
fn format_is_queued_with_a_warning_summary() {
    let i = inv(vec![test_image()]);
    let p = plan(&i, &[format("disk5s2", NewFs::Exfat, "Data")], DEV);
    assert_eq!(p.error, None);
    assert_eq!(
        p.steps[0].summary,
        "disk5: format partition Test exFAT as exFAT, named “Data” (all data on it will be erased)"
    );
    assert_eq!(
        p.steps[0].commands,
        vec!["diskutil eraseVolume ExFAT Data disk5s2"]
    );
    assert_eq!(
        p.previews[0].formats,
        vec![FormatPreview {
            partition: "disk5s2".into(),
            fs: FsKind::Exfat,
            name: "Data".into()
        }]
    );
}

#[test]
fn formatting_apfs_deletes_the_container_first() {
    let i = inv(vec![test_image()]);
    let p = plan(&i, &[format("disk5s1", NewFs::Fat32, "new")], DEV);
    assert_eq!(
        p.steps[0].commands,
        vec![
            "diskutil apfs deleteContainer disk6 NEW",
            "diskutil eraseVolume FAT32 NEW disk5s1"
        ]
    );
    let hfs = plan(&i, &[format("disk5s1", NewFs::HfsPlus, "Mac")], DEV);
    assert_eq!(
        hfs.steps[0].commands,
        vec!["diskutil apfs deleteContainer disk6 Mac"]
    );
}

#[test]
fn format_rules_are_checked() {
    let i = inv(vec![test_image()]);
    let e = |ops: &[Operation]| err(&plan(&i, ops, DEV)).to_string();
    assert_eq!(
        e(&[format("disk5s2", NewFs::Fat32, "far too long")]),
        "FAT32 names can have at most 11 characters."
    );
    assert_eq!(
        e(&[format("disk5s2", NewFs::Exfat, "sixteen chars xx")]),
        "exFAT names can have at most 11 characters."
    );
    assert_eq!(
        e(&[delete("disk5s2"), format("disk5s2", NewFs::Exfat, "A")]),
        "This partition is removed by an earlier change."
    );
    // APFS is refused on MBR disks.
    let mut mbr = test_image();
    mbr.scheme = PartitionScheme::Mbr;
    let i = inv(vec![mbr]);
    assert_eq!(
        err(&plan(&i, &[format("disk5s2", NewFs::Apfs, "A")], DEV)),
        "APFS needs a GPT partition table."
    );
}

#[test]
fn format_refuses_fat32_on_huge_partitions_and_efi() {
    let mut d = test_image();
    d.size = 8 * 1024 * 1024 * MIB;
    d.partitions[2].size = 3 * 1024 * 1024 * MIB;
    d.partitions[1].fs = FsKind::EfiSystem;
    let i = inv(vec![d]);
    assert_eq!(
        err(&plan(&i, &[format("disk5s3", NewFs::Fat32, "A")], DEV)),
        "FAT32 can be at most 2.2 TB (its sector count is 32 bits); this one has 3.3 TB. Choose exFAT for a partition this large."
    );
    assert_eq!(
        err(&plan(&i, &[format("disk5s2", NewFs::Exfat, "A")], DEV)),
        "EFI System partitions can't be formatted here."
    );
}

#[test]
fn safe_minimum_adds_headroom() {
    assert_eq!(safe_minimum(0), 32 * MIB);
    assert_eq!(safe_minimum(34_393_292), 65 * MIB);
    assert_eq!(safe_minimum(1000 * MIB), 1100 * MIB);
}

#[test]
fn resize_range_comes_from_limits_and_free_space() {
    let i = inv(vec![image_with_limits()]);
    let p = plan(&i, &[], DEV);
    let info = &p.previews[0].resize;
    assert_eq!(info[0].partition, "disk5s1");
    assert_eq!(info[0].reason, None);
    assert_eq!(info[0].min, 65 * MIB);
    assert_eq!(info[0].max, 600_813_568, "no free space after it");
    // exFAT: moved at the same size, never resized.
    assert_eq!(info[1].reason, None);
    assert_eq!(info[1].move_reason, None);
    assert_eq!(
        (info[1].min, info[1].max),
        (info[1].current, info[1].current)
    );
    // FAT32 is resized with fatresize, once its limits are read.
    assert!(info[2]
        .reason
        .as_deref()
        .unwrap()
        .starts_with("This FAT partition can't be resized"));

    // Deleting the next partition makes room to grow.
    let p = plan(&i, &[delete("disk5s2")], DEV);
    assert_eq!(p.previews[0].resize[0].max, 600_813_568 + 499_122_176);
}

#[test]
fn shrink_and_grow_apfs() {
    let i = inv(vec![image_with_limits()]);
    let shrink = plan(&i, &[resize("disk5s1", 300_000_000)], DEV);
    assert_eq!(shrink.error, None);
    assert_eq!(
        shrink.steps[0].summary,
        "disk5: shrink partition APFS container from 601 MB to 300 MB"
    );
    assert_eq!(
        shrink.steps[0].commands,
        vec!["diskutil apfs resizeContainer disk5s1 300000000B"]
    );
    assert_eq!(
        free_regions(&shrink.previews[0])[0],
        (20_480 + 300_000_000, 600_813_568 - 300_000_000)
    );
    assert_eq!(shrink.previews[0].resized, vec!["disk5s1"]);

    // Grow back into the space just freed.
    let grow = plan(
        &i,
        &[
            resize("disk5s1", 300_000_000),
            resize("disk5s1", 500_000_000),
        ],
        DEV,
    );
    assert_eq!(grow.error, None);
    assert_eq!(
        grow.steps[1].summary,
        "disk5: grow partition APFS container from 300 MB to 500 MB"
    );
}

#[test]
fn resize_limits_are_enforced() {
    let i = inv(vec![image_with_limits()]);
    let e = |ops: &[Operation]| err(&plan(&i, ops, DEV)).to_string();
    assert_eq!(
        e(&[resize("disk5s1", 40 * MIB)]),
        "The smallest safe size is 68.2 MB (the space in use plus a safety margin)."
    );
    assert_eq!(
        e(&[resize("disk5s1", 700_000_000)]),
        "There is no free space right after this partition to grow into."
    );
    assert_eq!(
        e(&[resize("disk5s1", 600_813_568)]),
        "The partition already has this size and place."
    );
    assert_eq!(
        e(&[resize("disk5s2", 300_000_000)]),
        "exFAT partitions can be moved but not resized: no tool can resize exFAT. Keep the size at 499 MB."
    );
    assert_eq!(
        e(&[
            format("disk5s1", NewFs::Apfs, "A"),
            resize("disk5s1", 300_000_000)
        ]),
        "This partition is queued for formatting. Apply that first, then resize it."
    );
    // Without limits from macOS nothing is resized.
    let i = inv(vec![test_image()]);
    assert_eq!(
        err(&plan(&i, &[resize("disk5s1", 300_000_000)], DEV)),
        "macOS did not report how far this partition can be resized. Rescan and try again."
    );
}

#[test]
fn hfs_plus_resizes_with_resize_volume() {
    let mut d = image_with_limits();
    d.partitions[0].apfs_container = None;
    d.partitions[0].fs = FsKind::HfsPlus;
    let i = inv(vec![d]);
    let p = plan(&i, &[resize("disk5s1", 300_000_000)], DEV);
    assert_eq!(
        p.steps[0].commands,
        vec!["diskutil resizeVolume disk5s1 300000000B"]
    );
}

#[test]
fn rebind_finds_partitions_by_where_they_start() {
    let mut d = test_image();
    let mut op = delete("disk5s2");
    op.pin_offset(&d);
    assert!(matches!(
        op,
        Operation::DeletePartition {
            offset: Some(600_834_048),
            ..
        }
    ));

    // macOS renumbered the partitions; the start is still the same.
    d.partitions[1].id = "disk5s7".into();
    op.rebind(&d).unwrap();
    assert!(matches!(&op, Operation::DeletePartition { partition, .. } if partition == "disk5s7"));

    // Reformatting moved the start of the first partition to 1 MiB.
    let mut f = format("disk5s1", NewFs::Exfat, "A");
    f.pin_offset(&test_image());
    d.partitions[0].id = "disk5s4".into();
    d.partitions[0].offset = Some(MIB);
    f.rebind(&d).unwrap();
    assert!(matches!(&f, Operation::FormatPartition { partition, .. } if partition == "disk5s4"));

    // Gone: an error, never another partition.
    d.partitions.remove(0);
    let err = f.rebind(&d).unwrap_err();
    assert!(err.contains("can't be found"), "{err}");

    // Operations on whole disks are left alone.
    let mut t = new_table(TableScheme::Gpt);
    t.rebind(&d).unwrap();
}

#[test]
fn resolve_finds_the_partition_by_its_start_and_size() {
    // Windows renumbered the partitions (or the queue's identifier lost
    // its number): the partition starting there with the planned size is
    // the target.
    let mut d = test_image();
    let mut op = delete("disk5s2");
    op.pin_offset(&d);
    let size = d.partitions[1].size;
    d.partitions[1].id = "Harddisk4Partition3".into();
    let mut stale = op.clone();
    if let Operation::DeletePartition { partition, .. } = &mut stale {
        *partition = "Harddisk4Partition".into();
    }
    assert_eq!(stale.resolve(&d, Some(size)), Ok(true));
    assert!(
        matches!(&stale, Operation::DeletePartition { partition, .. } if partition == "Harddisk4Partition3")
    );
    assert_eq!(op.resolve(&d, None), Ok(true));

    // Same start, another size: not the planned partition.
    let mut other = op.clone();
    let err = other.resolve(&d, Some(size + 10 * MIB)).unwrap_err();
    assert!(err.contains("as planned"), "{err}");

    // Nothing starts exactly there: left to `rebind`.
    d.partitions[1].offset = Some(d.partitions[1].offset.unwrap() + MIB);
    assert_eq!(op.clone().resolve(&d, Some(size)), Ok(false));

    // Whole-disk operations need nothing.
    assert_eq!(new_table(TableScheme::Gpt).resolve(&d, None), Ok(true));
}

#[test]
fn new_gpt_table_is_empty_and_the_first_partition_starts_at_1_mib() {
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
        vec![
            "diskutil unmountDisk disk5",
            "fusabit-write-table new disk5 GPT"
        ]
    );
    assert_eq!(
        plan.steps[1].commands,
        vec![
            "diskutil unmountDisk disk5",
            "fusabit-write-table add disk5 GPT 1048576 499999744 hfsplus Mac",
            "diskutil eraseVolume APFS Mac <partition at byte 1048576>"
        ]
    );
    let new = plan.previews[0]
        .regions
        .iter()
        .find(|r| matches!(r.content, RegionContent::New { .. }))
        .unwrap();
    assert_eq!((new.offset, new.size), (1_048_576, 499_999_744));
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
        offset: None,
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
fn images_only_mode_needs_exactly_one() {
    assert_eq!(Policy::from_images_only(Some("1")), DEV);
    assert_eq!(Policy::from_images_only(None), RELEASE);
    assert_eq!(Policy::from_images_only(Some("0")), RELEASE);
}

#[test]
fn images_only_mode_never_changes_physical_disks() {
    let mut d = test_image();
    d.is_virtual = false;
    d.bus = Some("USB".into());
    d.media_name = Some("DataTraveler 2.0".into());
    let i = inv(vec![d]);
    assert_eq!(
        err(&plan(&i, &[delete("disk5s2")], DEV)),
        "Only disk images can be changed while FUSABIT_IMAGES_ONLY=1 is set."
    );
    // Normally physical disks may be changed.
    let release = plan(&i, &[delete("disk5s2")], RELEASE);
    assert_eq!(release.error, None);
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

#[test]
fn ext4_and_ntfs_names_follow_their_limits() {
    assert_eq!(
        NewFs::Ext4.normalise_name("linux-data").unwrap(),
        "linux-data"
    );
    assert!(NewFs::Ext4
        .normalise_name("seventeen-chars-x")
        .unwrap_err()
        .contains("16 bytes"));
    assert!(
        NewFs::Ext4.normalise_name("ÄÄÄÄÄÄÄÄÄ").is_err(),
        "9 × 2 bytes"
    );
    assert_eq!(
        NewFs::Ntfs.normalise_name("Windows Data").unwrap(),
        "Windows Data"
    );
    assert!(NewFs::Ntfs
        .normalise_name(&"x".repeat(33))
        .unwrap_err()
        .contains("32"));
    assert!(NewFs::Ntfs.normalise_name("a*b").is_err());
    assert!(NewFs::Ext4.bundled() && NewFs::Ntfs.bundled() && !NewFs::Exfat.bundled());
}

#[test]
fn ext4_and_ntfs_can_be_resized_with_known_limits() {
    for fs in [FsKind::Ext4, FsKind::Ntfs] {
        let mut d = test_image();
        d.partitions[2].fs = fs;
        d.partitions[2].resize_limits = None;
        let p = plan(
            &inv(vec![d.clone()]),
            &[resize("disk5s3", 300 * MIB)],
            RELEASE,
        );
        assert!(err(&p).contains("space in use"), "{}", err(&p));
        d.partitions[2].resize_limits = Some(ResizeLimits {
            min: 50 * MIB,
            max: 0,
            ..Default::default()
        });
        let p = plan(&inv(vec![d]), &[resize("disk5s3", 300 * MIB)], RELEASE);
        assert!(p.error.is_none(), "{fs:?}: {:?}", p.error);
    }
}

#[test]
fn fat16_and_fat32_resize_within_their_type() {
    let mut d = test_image();
    d.partitions[2].resize_limits = Some(ResizeLimits {
        min: 111 * MIB,
        max: 0x0fff_fff0 * 4096,
        smallest: Some(257 * MIB),
        move_only: false,
        ..Default::default()
    });
    let p = plan(&inv(vec![d.clone()]), &[], RELEASE);
    let info = &p.previews[0].resize[2];
    assert_eq!(info.reason, None);
    // FAT32 keeps at least 65,520 clusters of 4 KiB, more than the space
    // in use plus headroom here: its own smallest size.
    assert_eq!(info.min, 257 * MIB);
    assert_eq!(info.floor, 257 * MIB);
    assert!(info.max > 399_507_456, "grows into the free space after it");

    let shrink = plan(
        &inv(vec![d.clone()]),
        &[resize("disk5s3", 300 * MIB)],
        RELEASE,
    );
    assert!(shrink.error.is_none(), "{:?}", shrink.error);
    assert!(shrink.steps[0]
        .commands
        .contains(&format!("fatresize -f -s {} /dev/disk5s3", 300 * MIB)));
    let too_small = plan(
        &inv(vec![d.clone()]),
        &[resize("disk5s3", 200 * MIB)],
        RELEASE,
    );
    assert!(
        err(&too_small).contains("The smallest size for this FAT32 partition is 269 MB"),
        "{}",
        err(&too_small)
    );

    // FAT16: at most 65,520 clusters of its cluster size (8 KiB here).
    d.partitions[2].fs = FsKind::Fat16;
    d.partitions[2].resize_limits = Some(ResizeLimits {
        min: 5 * MIB,
        max: 0xfff0 * 8192,
        ..Default::default()
    });
    let p = plan(&inv(vec![d.clone()]), &[], RELEASE);
    let info = &p.previews[0].resize[2];
    assert_eq!(info.min, safe_minimum(5 * MIB));
    assert_eq!(info.max, 0xfff0 * 8192);
    assert!(plan(
        &inv(vec![d.clone()]),
        &[resize("disk5s3", 500 * MIB)],
        RELEASE
    )
    .error
    .is_none());
    let too_big = plan(
        &inv(vec![d.clone()]),
        &[resize("disk5s3", 600 * MIB)],
        RELEASE,
    );
    assert!(
        err(&too_big)
            .contains("At most 537 MB: FAT16 with this cluster size can't hold more clusters."),
        "{}",
        err(&too_big)
    );

    // FAT12 is never resized.
    d.partitions[2].fs = FsKind::Fat12;
    let p = plan(&inv(vec![d]), &[], RELEASE);
    assert_eq!(
        p.previews[0].resize[2].reason.as_deref(),
        Some("FAT12 partitions can't be resized.")
    );
}

/// On a physical disk the app can't read ext4/NTFS partitions without
/// administrator rights, and never asks for them before Apply: their
/// limits are estimated (the helper checks the real ones at Apply), so
/// the map has handles and a resize can be queued, marked as checked at
/// Apply. Once the limits are known, shrinking works without any free
/// space after the partition, on GPT and MBR.
#[test]
fn unread_partitions_are_estimated_and_shrink_without_free_space() {
    let mut d = test_image();
    d.partitions[0].fs = FsKind::Unknown;
    d.partitions[0].apfs_container = None;
    d.partitions[0].resize_limits = None;
    d.partitions[0].details_need_admin = true;
    let p = plan(&inv(vec![d.clone()]), &[], RELEASE);
    let info = &p.previews[0].resize[0];
    assert!(info.estimated);
    assert_eq!(info.reason, None);
    assert_eq!(info.unavailable, None);
    // Space in use unknown: down to the smallest of what it could be plus
    // the margin; the move range from the layout, whatever macOS calls it.
    assert_eq!(info.min, safe_minimum(0).max(crate::probe::UNREAD_SMALLEST));
    assert_eq!(info.move_reason, None);
    assert_eq!(info.min_start, info.start);
    let regions = &p.previews[0].regions;
    let i = regions
        .iter()
        .position(|r| matches!(&r.content, RegionContent::Existing { partition } if partition == "disk5s1"))
        .unwrap();
    let after = match regions.get(i + 1) {
        Some(r) if matches!(r.content, RegionContent::Free) => r.size,
        _ => 0,
    };
    assert_eq!(info.max_end, info.start + info.current + after);
    let queued = plan(
        &inv(vec![d.clone()]),
        &[resize("disk5s1", 300 * MIB)],
        RELEASE,
    );
    assert!(queued.error.is_none(), "{:?}", queued.error);
    assert!(queued.steps[0].summary.ends_with(ESTIMATED_NOTE));
    // A name that suits ext and NTFS alike; the helper checks the real one.
    let rename = |name: &str| Operation::RenamePartition {
        disk: "disk5".into(),
        partition: "disk5s1".into(),
        offset: None,
        name: name.into(),
    };
    assert!(plan(&inv(vec![d.clone()]), &[rename("Data")], RELEASE)
        .error
        .is_none());
    assert!(err(&plan(
        &inv(vec![d.clone()]),
        &[rename("A name of 17 chars")],
        RELEASE
    ))
    .contains("16"));

    for scheme in [PartitionScheme::Gpt, PartitionScheme::Mbr] {
        for fs in [FsKind::Ntfs, FsKind::Ext4] {
            let mut d = d.clone();
            d.scheme = scheme.clone();
            d.partitions[0].fs = fs;
            d.partitions[0].resize_limits = Some(ResizeLimits {
                min: 20 * MIB,
                max: 0,
                ..Default::default()
            });
            let p = plan(&inv(vec![d.clone()]), &[], RELEASE);
            let info = &p.previews[0].resize[0];
            assert!(
                !info.estimated && info.reason.is_none(),
                "{:?}",
                info.reason
            );
            assert_eq!(info.max, info.current, "{fs:?}: no free space after it");
            assert!(info.min < info.current);
            let p = plan(&inv(vec![d]), &[resize("disk5s1", 300 * MIB)], RELEASE);
            assert!(p.error.is_none(), "{scheme:?} {fs:?}: {:?}", p.error);
        }
    }
}

#[test]
fn ext4_and_ntfs_partitions_can_be_created_on_mbr() {
    let mut d = test_image();
    d.scheme = PartitionScheme::Mbr;
    d.partitions.remove(0);
    let off = trailing_free_offset();
    for fs in [NewFs::Ext4, NewFs::Ntfs] {
        let p = plan(
            &inv(vec![d.clone()]),
            &[create(off, 200 * MIB, fs, "LIN")],
            RELEASE,
        );
        assert!(p.error.is_none(), "{fs:?}: {:?}", p.error);
    }
}

/// What `diskutil eraseVolume` / `addPartition` accepted and refused, tested
/// on disk images (macOS 26), name by name.
#[test]
fn names_follow_what_diskutil_accepts() {
    let ok = |fs: NewFs, n: &str| {
        fs.normalise_name(n)
            .unwrap_or_else(|e| panic!("{n:?}: {e}"))
    };
    let bad =
        |fs: NewFs, n: &str| assert!(fs.normalise_name(n).is_err(), "{n:?} should be refused");

    // exFAT: 11 characters and 23 UTF-8 bytes; case kept; no : / * ? \ " < > |
    assert_eq!(ok(NewFs::Exfat, "ABCDEFGHIJK"), "ABCDEFGHIJK");
    assert_eq!(ok(NewFs::Exfat, "abc.d,e;f=g"), "abc.d,e;f=g");
    assert_eq!(ok(NewFs::Exfat, "日日日日日日日é"), "日日日日日日日é");
    assert_eq!(ok(NewFs::Exfat, "ééééééééééé"), "ééééééééééé");
    bad(NewFs::Exfat, "Helper exFAT"); // 12 characters: the one diskutil refused
    bad(NewFs::Exfat, "日日日日日日日日"); // 24 bytes
    bad(NewFs::Exfat, "😀😀😀😀😀😀"); // 12 UTF-16 units
    for c in [":", "/", "*", "?", "\\", "\"", "<", ">", "|"] {
        bad(NewFs::Exfat, &format!("a{c}b"));
    }

    // FAT32: upper case, 11 characters, ASCII only, no . , ; [ ] = + and the
    // exFAT set (diskutil accepts = and + but stores "NO NAME").
    assert_eq!(ok(NewFs::Fat32, "helper"), "HELPER");
    assert_eq!(
        ok(NewFs::Fat32, "a!#$%&'()-@^_`{}~"[..11].trim()),
        "A!#$%&'()-@"
    );
    assert_eq!(ok(NewFs::Fat32, "a b"), "A B");
    for n in [
        "abcdefghijkl",
        "a.b",
        "a,b",
        "a;b",
        "a[b]",
        "a=b",
        "a+b",
        "é",
        "日本",
        "a:b",
        "a|b",
    ] {
        bad(NewFs::Fat32, n);
    }

    // HFS+: 255 characters, no : or /.
    assert_eq!(
        ok(NewFs::HfsPlus, "Helper exFAT *?\"<>|"),
        "Helper exFAT *?\"<>|"
    );
    ok(NewFs::HfsPlus, &"A".repeat(255));
    bad(NewFs::HfsPlus, &"A".repeat(256));
    bad(NewFs::HfsPlus, "a:b");
    bad(NewFs::HfsPlus, "a/b");

    // APFS: 255 characters; ":" and "/" are fine.
    assert_eq!(ok(NewFs::Apfs, "a:b/c"), "a:b/c");
    ok(NewFs::Apfs, &"日".repeat(255));
    bad(NewFs::Apfs, &"日".repeat(256));

    // Never a leading hyphen or control characters, in any file system.
    for fs in [
        NewFs::Apfs,
        NewFs::Exfat,
        NewFs::Fat32,
        NewFs::HfsPlus,
        NewFs::Ext4,
        NewFs::Ntfs,
    ] {
        bad(fs, "-x");
        bad(fs, "a\tb");
    }
}

#[test]
fn an_empty_name_gets_the_default_or_no_label() {
    for (fs, default) in [
        (NewFs::Apfs, "Untitled"),
        (NewFs::Exfat, "Untitled"),
        (NewFs::HfsPlus, "Untitled"),
        (NewFs::Fat32, "UNTITLED"),
        (NewFs::Ext4, ""),
        (NewFs::Ntfs, ""),
    ] {
        assert_eq!(fs.normalise_name("").unwrap(), default);
        assert_eq!(fs.normalise_name("   ").unwrap(), default);
        assert_eq!(fs.default_name(), default);
    }
}

#[test]
fn empty_names_show_in_the_summary_and_the_commands() {
    let i = inv(vec![test_image()]);
    let off = trailing_free_offset();
    let p = |fs, name: &str| plan(&i, &[create(off, 100_000_000, fs, name)], DEV);
    // diskutil needs a name: the default is used and shown.
    let exfat = p(NewFs::Exfat, "");
    assert_eq!(exfat.error, None);
    assert!(
        exfat.steps[0]
            .summary
            .contains("create exFAT partition Untitled,"),
        "{}",
        exfat.steps[0].summary
    );
    assert!(
        exfat.steps[0].commands[2].contains("ExFAT Untitled"),
        "{:?}",
        exfat.steps[0].commands
    );
    let fat = p(NewFs::Fat16, "");
    assert!(
        fat.steps[0].commands[2].contains("UNTITLED"),
        "{:?}",
        fat.steps[0].commands
    );
    // The bundled tools get no label at all.
    for (fs, tool) in [(NewFs::Ext4, "mke2fs"), (NewFs::Ntfs, "mkntfs")] {
        let q = p(fs, "");
        assert_eq!(q.error, None);
        assert!(
            q.steps[0].summary.contains("(no name)"),
            "{}",
            q.steps[0].summary
        );
        let cmds = q.steps[0].commands.join("\n");
        assert!(cmds.contains(tool) && !cmds.contains("-L"), "{cmds}");
    }
    // Format: the name used is part of the summary.
    let f = plan(&i, &[format("disk5s2", NewFs::Exfat, "")], DEV);
    assert_eq!(
        f.steps[0].summary,
        "disk5: format partition Test exFAT as exFAT, named “Untitled” (all data on it will be erased)"
    );
    let f = plan(&i, &[format("disk5s2", NewFs::Ntfs, "")], DEV);
    assert!(
        f.steps[0].summary.contains("as NTFS, no name"),
        "{}",
        f.steps[0].summary
    );
}

fn move_to(p: &str, start: u64, size: u64) -> Operation {
    Operation::ResizePartition {
        disk: "disk5".into(),
        partition: p.into(),
        offset: None,
        size,
        new_start: Some(start),
    }
}

/// disk5s2 deleted: free space before the ext4 partition disk5s3.
fn ext4_after_free_space() -> (Disk, Vec<Operation>) {
    let mut d = test_image();
    d.partitions[2].fs = FsKind::Ext4;
    d.partitions[2].resize_limits = Some(ResizeLimits {
        min: 50 * MIB,
        max: 0,
        ..Default::default()
    });
    (d, vec![delete("disk5s2")])
}

#[test]
fn a_partition_moves_left_into_free_space_before_it() {
    let (d, mut ops) = ext4_after_free_space();
    let p = plan(&inv(vec![d.clone()]), &ops, RELEASE);
    let info = p.previews[0]
        .resize
        .iter()
        .find(|r| r.partition == "disk5s3")
        .unwrap();
    assert_eq!(info.start, 1_099_956_224);
    assert_eq!(
        info.min_start, 600_834_048,
        "the start of the free space, on a MiB"
    );
    assert!(info.max_end > info.start + info.current);
    assert_eq!(info.move_reason, None);

    // Move left and grow over the whole span.
    let size = info.max_end - info.min_start;
    ops.push(move_to("disk5s3", info.min_start, size));
    let p = plan(&inv(vec![d.clone()]), &ops, RELEASE);
    assert!(p.error.is_none(), "{:?}", p.error);
    let s = &p.steps[1].summary;
    assert!(
        s.contains("move partition") && s.contains("to the left") && s.contains("grow"),
        "{s}"
    );
    let r = p.previews[0]
        .regions
        .iter()
        .find(|r| matches!(&r.content, RegionContent::Existing { partition } if partition == "disk5s3"))
        .unwrap();
    assert_eq!((r.offset, r.size), (info.min_start, size));

    // Move only: same size, free space after it.
    let mut only = ops[..1].to_vec();
    only.push(move_to("disk5s3", info.min_start, 399_507_456));
    let p = plan(&inv(vec![d.clone()]), &only, RELEASE);
    assert!(p.error.is_none(), "{:?}", p.error);
    assert!(!p.steps[1].summary.contains("grow"));
    let free = free_regions(&p.previews[0]);
    assert!(free.iter().any(|&(o, _)| o == info.min_start + 399_507_456));
}

#[test]
fn moves_are_checked() {
    let (d, ops) = ext4_after_free_space();
    let with = |op: Operation| {
        let mut all = ops.clone();
        all.push(op);
        plan(&inv(vec![d.clone()]), &all, RELEASE)
    };
    // Not on a whole MiB, before the free space, past the end, too small.
    assert!(err(&with(move_to("disk5s3", 600_834_048 + 4096, 300 * MIB))).contains("whole MiB"));
    assert!(err(&with(move_to("disk5s3", 500 * MIB, 300 * MIB))).contains("earliest"));
    assert!(err(&with(move_to("disk5s3", 600_834_048, DISK_SIZE))).contains("At most"));
    assert!(err(&with(move_to("disk5s3", 600_834_048, 10 * MIB))).contains("smallest"));
    // No free space before it.
    let p = plan(
        &inv(vec![d.clone()]),
        &[move_to("disk5s3", 600_834_048, 300 * MIB)],
        RELEASE,
    );
    assert!(
        err(&p).contains("no free space right before"),
        "{}",
        err(&p)
    );
    // APFS can't move, exFAT can't even resize.
    let mut d2 = test_image();
    d2.partitions[0].resize_limits = Some(ResizeLimits {
        min: 34_393_292,
        max: 600_813_568,
        ..Default::default()
    });
    let p = plan(&inv(vec![d2]), &[], RELEASE);
    assert!(p.previews[0].resize[0]
        .move_reason
        .as_deref()
        .unwrap()
        .contains("APFS"));
    // Logical MBR partitions can't move.
    let mut mbr = d.clone();
    mbr.scheme = PartitionScheme::Mbr;
    mbr.partitions[2].id = "disk5s5".into();
    let p = plan(&inv(vec![mbr]), &[delete("disk5s2")], RELEASE);
    let info = p.previews[0]
        .resize
        .iter()
        .find(|r| r.partition == "disk5s5")
        .unwrap();
    assert!(info.move_reason.as_deref().unwrap().contains("extended"));
    assert_eq!(info.min_start, info.start);
}

#[test]
fn exfat_moves_at_the_same_size() {
    let d = test_image();
    let current = d.partitions[1].size;
    let from = d.partitions[1].offset.unwrap();
    let i = inv(vec![d]);
    let p = plan(
        &i,
        &[delete("disk5s1"), move_to("disk5s2", MIB, current)],
        RELEASE,
    );
    assert_eq!(p.error, None);
    let cmds = p.steps[1].commands.join("\n");
    assert!(
        cmds.contains(&format!(
            "fusabit-write-table move disk5 GPT {from} {MIB} {} exfat",
            current / 512 * 512
        )),
        "{cmds}"
    );
    assert!(cmds.contains("diskutil verifyVolume"), "{cmds}");
    let p = plan(
        &i,
        &[delete("disk5s1"), move_to("disk5s2", MIB, current + MIB)],
        RELEASE,
    );
    assert!(
        err(&p).starts_with("exFAT partitions can be moved but not resized"),
        "{}",
        err(&p)
    );
}

/// "Recreate empty": delete, then create the same file system and name at
/// a start inside the free space that leaves.
#[test]
fn a_new_partition_can_start_inside_free_space() {
    let d = test_image();
    let from = d.partitions[1].offset.unwrap();
    let to = (from / MIB + 64) * MIB;
    let i = inv(vec![d]);
    let mut create = create(to, 200 * MIB, NewFs::Exfat, "Test exFAT");
    if let Operation::CreatePartition { start, .. } = &mut create {
        *start = Some(to);
    }
    let p = plan(&i, &[delete("disk5s2"), create.clone()], RELEASE);
    assert_eq!(p.error, None);
    let cmds = p.steps[1].commands.join("\n");
    assert!(
        cmds.contains(&format!("add disk5 GPT {to} {} basic", 200 * MIB)),
        "{cmds}"
    );
    let new = p.previews[0]
        .regions
        .iter()
        .find(|r| matches!(r.content, RegionContent::New { .. }))
        .unwrap();
    assert_eq!((new.offset, new.size), (to, 200 * MIB));
    // Not on a whole MiB, or outside the free space: refused.
    if let Operation::CreatePartition { start, .. } = &mut create {
        *start = Some(to + 4096);
    }
    let p = plan(&i, &[delete("disk5s2"), create.clone()], RELEASE);
    assert_eq!(err(&p), "A new partition must start on a whole MiB.");
    if let Operation::CreatePartition { start, offset, .. } = &mut create {
        *start = Some(MIB);
        *offset = MIB;
    }
    let p = plan(&i, &[delete("disk5s2"), create], RELEASE);
    assert!(p.error.is_some());
}

/// A USB stick: one NTFS partition from 1 MiB to the end of the disk, no
/// free space before or after it (the owner's case).
pub(crate) fn usb_stick() -> Disk {
    let size = 8_000_000_000u64;
    let mut ntfs = part("disk4s1", MIB, 0, FsKind::Ntfs, "STICK");
    ntfs.size = (size - MIB) / 512 * 512;
    ntfs.resize_limits = Some(ResizeLimits {
        min: 1_000_000_000,
        max: ntfs.size,
        ..Default::default()
    });
    let mut d = Disk {
        id: "disk4".into(),
        device_node: "/dev/disk4".into(),
        size,
        media_name: Some("USB Stick".into()),
        scheme: PartitionScheme::Mbr,
        bus: Some("USB".into()),
        location: Location::External,
        is_virtual: false,
        image_path: None,
        removable: true,
        ejectable: true,
        block_size: Some(512),
        partitions: vec![ntfs],
        protection: Protection::default(),
        table_locked: None,
    };
    d.protection = assess(&d);
    d
}

fn edge_move(disk: &str, p: &str, offset: u64, start: u64, size: u64) -> Operation {
    Operation::ResizePartition {
        disk: disk.into(),
        partition: p.into(),
        offset: Some(offset),
        size,
        new_start: Some(start),
    }
}

/// The map's handles and the Move/Resize dialog take their limits only
/// from `ResizeInfo` (start edge: `edge_min_start..=edge_max_start` with
/// the end kept; end edge: `min..=max` with the start kept). The plan must
/// accept both ends of each range and refuse one MiB beyond them, so the
/// map and the dialog can never allow what the other (or Apply) refuses.
fn assert_edges_match_plan(i: &Inventory) {
    let p = plan(i, &[], RELEASE);
    assert_eq!(p.error, None);
    let mut checked = 0;
    for pv in &p.previews {
        for info in pv.resize.iter().filter(|r| r.reason.is_none()) {
            let (d, id) = (pv.disk.as_str(), info.partition.as_str());
            let (start, end) = (info.start, info.start + info.current);
            let at = |s: u64| plan(i, &[edge_move(d, id, start, s, end - s)], RELEASE);
            let ok = |s: u64| {
                let p = at(s);
                assert_eq!(p.error, None, "{id}: start {s} in the edge range");
            };
            let refused = |s: u64| {
                assert!(
                    at(s).error.is_some(),
                    "{id}: start {s} outside the edge range"
                );
            };
            assert!(info.edge_min_start <= start && start <= info.edge_max_start);
            if info.edge_min_start != start {
                assert_eq!(info.edge_min_start % MIB, 0, "{id}");
            }
            if info.edge_max_start != start {
                assert_eq!(info.edge_max_start % MIB, 0, "{id}");
                ok(info.edge_max_start);
                checked += 1;
            }
            if info.edge_min_start != start {
                ok(info.edge_min_start);
                checked += 1;
            }
            if info.move_reason.is_none() && info.min < info.max {
                refused(info.edge_max_start + MIB);
                if info.edge_min_start >= MIB {
                    refused(info.edge_min_start - MIB);
                }
            }
            // The end edge, start kept.
            let size = |n: u64| plan(i, &[resize_on(d, id, start, n)], RELEASE);
            if info.min < info.current {
                assert_eq!(size(info.min).error, None, "{id}: smallest size");
                assert!(size(info.min - MIB).error.is_some(), "{id}");
            }
            if info.max > info.current {
                assert_eq!(size(info.max).error, None, "{id}: largest size");
                assert!(size(info.max + MIB).error.is_some(), "{id}");
            }
        }
    }
    assert!(checked > 0, "no edge was checked");
}

fn resize_on(disk: &str, p: &str, offset: u64, size: u64) -> Operation {
    Operation::ResizePartition {
        disk: disk.into(),
        partition: p.into(),
        offset: Some(offset),
        size,
        new_start: None,
    }
}

#[test]
fn a_partition_at_the_start_of_the_disk_can_shrink_from_the_left() {
    let i = inv(vec![usb_stick()]);
    let p = plan(&i, &[], RELEASE);
    let info = &p.previews[0].resize[0];
    assert_eq!(info.move_reason, None);
    // No free space before or after it, yet its start can move right.
    assert_eq!((info.min_start, info.start), (MIB, MIB));
    assert_eq!(info.edge_min_start, MIB);
    let end = info.start + info.current;
    assert_eq!(info.edge_max_start, (end - info.min) / MIB * MIB);
    assert!(info.edge_max_start > info.start);
    // Shrinking from the left leaves free space at the start.
    let to = 1000 * MIB;
    let p = plan(
        &i,
        &[edge_move("disk4", "disk4s1", MIB, to, end - to)],
        RELEASE,
    );
    assert_eq!(p.error, None);
    let r = &p.previews[0].regions;
    assert!(matches!(r[0].content, RegionContent::Free));
    assert_eq!((r[1].offset, r[1].offset + r[1].size), (to, end));
    assert_edges_match_plan(&i);
}

#[test]
fn edge_ranges_are_exactly_what_the_plan_accepts() {
    // The test image (APFS can't move; exFAT moves at its size; FAT32
    // readable here), free space after the last partition.
    let mut d = image_with_limits();
    d.partitions[2].resize_limits = Some(ResizeLimits {
        min: 20 * MIB,
        max: 2 << 40,
        ..Default::default()
    });
    assert_edges_match_plan(&inv(vec![d.clone()]));
    // Free space before and after FAT32 (exFAT deleted first).
    let p = plan(&inv(vec![d.clone()]), &[delete("disk5s2")], RELEASE);
    assert_eq!(p.error, None);
    let mut freed = d.clone();
    freed.partitions.remove(1);
    let i = inv(vec![freed]);
    let info = plan(&i, &[], RELEASE).previews[0].resize[1].clone();
    assert!(info.edge_min_start < info.start && info.edge_max_start > info.start);
    assert_edges_match_plan(&i);
    // FAT16 can't grow past 65,520 clusters, also not to the left.
    let mut fat16 = d.clone();
    fat16.partitions.remove(1);
    fat16.partitions[1].fs = FsKind::Fat16;
    fat16.partitions[1].resize_limits = Some(ResizeLimits {
        min: 5 * MIB,
        max: 0xfff0 * 8192,
        ..Default::default()
    });
    let i = inv(vec![fat16]);
    let info = plan(&i, &[], RELEASE).previews[0].resize[1].clone();
    let end = info.start + info.current;
    assert!(info.edge_min_start > info.min_start);
    assert!(end - info.edge_min_start <= 0xfff0 * 8192);
    assert_edges_match_plan(&i);
    // The stick.
    assert_edges_match_plan(&inv(vec![usb_stick()]));
}

pub(crate) fn rename(p: &str, name: &str) -> Operation {
    Operation::RenamePartition {
        disk: "disk5".into(),
        partition: p.into(),
        offset: None,
        name: name.into(),
    }
}

#[test]
fn every_file_system_can_be_made_with_its_own_tool() {
    let i = inv(vec![test_image()]);
    let off = trailing_free_offset();
    let cmd = |fs, name: &str| {
        let p = plan(&i, &[create(off, 100 * MIB, fs, name)], DEV);
        assert_eq!(p.error, None, "{fs:?}");
        p.steps[0].commands.clone()
    };
    assert_eq!(
        cmd(NewFs::Fat16, "Old"),
        vec![
            "diskutil unmountDisk disk5",
            "fusabit-write-table add disk5 GPT 1499463680 104857600 fat16 OLD",
            "diskutil eraseVolume 'MS-DOS FAT16' OLD <partition at byte 1499463680>",
        ]
    );
    let ext2 = cmd(NewFs::Ext2, "");
    assert_eq!(
        ext2[2],
        "mke2fs -F -q -t ext2 -E 'lazy_itable_init=0' /dev/<partition at byte 1499463680>"
    );
    assert!(ext2[1].ends_with(" linux ''"), "{}", ext2[1]);
    let ext3 = cmd(NewFs::Ext3, "Logs");
    assert_eq!(
        ext3[2],
        "mke2fs -F -q -t ext3 -E 'lazy_itable_init=1,lazy_journal_init=1' -L Logs /dev/<partition at byte 1499463680>"
    );
    // Every file system has a label, a kind and is offered.
    for fs in NewFs::ALL {
        assert_eq!(NewFs::of_kind(fs.kind()), Some(fs));
    }
}

#[test]
fn size_limits_explain_what_fits() {
    // FAT16: 33 MiB (what fatresize can still resize) to 65,524 clusters
    // of 32 KiB (`FAT16_MAX_SIZE`).
    assert_eq!(NewFs::Fat16.size_problem(33 * MIB), None);
    assert_eq!(NewFs::Fat16.size_problem(FAT16_MAX_SIZE), None);
    assert_eq!(
        NewFs::Fat16.size_problem(FAT16_MAX_SIZE + 512).unwrap(),
        "FAT16 can be at most 2,147,401,728 bytes (more would need over 65,524 clusters of 32 KiB, which makes it FAT32); this one would have 2,147,402,240 bytes. Choose FAT32 or exFAT for a partition this large."
    );
    assert_eq!(
        NewFs::Fat16.size_problem(3000 * MIB).unwrap(),
        "FAT16 can be at most 2.1 GB (more would need over 65,524 clusters of 32 KiB, which makes it FAT32); this one would have 3.1 GB. Choose FAT32 or exFAT for a partition this large."
    );
    assert_eq!(
        NewFs::Fat16.size_problem(4 * MIB).unwrap(),
        "FAT16 needs at least 34.6 MB, so that it can be resized later; this one would have 4.2 MB."
    );
    let tib = 1024 * 1024 * MIB;
    assert!(NewFs::Ext2
        .size_problem(20 * tib)
        .unwrap()
        .contains("Choose ext4"));
    assert!(NewFs::Ext3.size_problem(16 * tib).is_none());
    assert!(NewFs::Ext4.size_problem(20 * tib).is_none());
    // Format says it about the partition as it is.
    let mut small = test_image();
    small.partitions[2].size = 5 * MIB;
    let i = inv(vec![small]);
    assert_eq!(
        err(&plan(&i, &[format("disk5s3", NewFs::Ext2, "")], DEV)),
        "ext2 needs at least 41.9 MB, so that it can be resized later; this one has 5.2 MB."
    );
    // A 3 GB free space can't take FAT16 at full size.
    let mut d = test_image();
    d.size = 8 * 1024 * MIB;
    let i = inv(vec![d]);
    let e = err(&plan(
        &i,
        &[create(trailing_free_offset(), 3000 * MIB, NewFs::Fat16, "")],
        DEV,
    ))
    .to_string();
    assert!(e.starts_with("FAT16 can be at most"), "{e}");
}

#[test]
fn rename_names_follow_each_file_system_and_every_os() {
    use FsKind::*;
    // Characters that cause trouble on macOS, Windows or Linux.
    for c in ["\\", "/", ":", "*", "?", "\"", "<", ">", "|"] {
        for fs in [Apfs, HfsPlus, Exfat, Fat32, Ntfs, Ext4] {
            let e = rename_check(fs, &format!("A{c}B")).unwrap_err();
            assert!(e.contains("cause problems"), "{fs:?} {c}: {e}");
        }
    }
    assert!(rename_check(Exfat, "a\tb").is_err());
    // Commas are fine, except where the file system refuses them (FAT).
    assert_eq!(rename_check(Exfat, "a,b").unwrap(), "a,b");
    assert_eq!(rename_check(Ntfs, "Data, old").unwrap(), "Data, old");
    assert_eq!(rename_check(Ext3, "a,b").unwrap(), "a,b");
    assert!(rename_check(Fat32, "A,B")
        .unwrap_err()
        .contains("no commas"));
    // Each file system's own rules: FAT in upper case, lengths.
    assert_eq!(rename_check(Fat16, "photos").unwrap(), "PHOTOS");
    assert_eq!(rename_check(Fat12, "old").unwrap(), "OLD");
    assert!(rename_check(Fat32, "TWELVE CHARS").is_err());
    assert!(rename_check(Exfat, "twelve chars").is_err());
    assert!(rename_check(Ext2, "seventeen letters").is_err());
    assert!(rename_check(Ntfs, &"x".repeat(33)).is_err());
    assert!(rename_check(Apfs, &"x".repeat(256)).is_err());
    // Names: ext and NTFS can have none, diskutil needs one.
    assert_eq!(rename_check(Ext4, "  ").unwrap(), "");
    assert_eq!(rename_check(Ntfs, "").unwrap(), "");
    assert_eq!(
        rename_check(Exfat, "").unwrap_err(),
        "exFAT partitions need a name."
    );
    assert!(rename_check(EfiSystem, "X").is_err());
    assert!(rename_check(Unknown, "X").unwrap_err().contains("unknown"));
    assert!(rename_check(Exfat, "disk3s1")
        .unwrap_err()
        .contains("identifier"));
}

#[test]
fn rename_is_queued_and_uses_the_right_tool() {
    let mut d = test_image();
    d.partitions[2].mount_point = Some("/Volumes/TEST FAT32".into());
    let mut ext = part(
        "disk5s4",
        trailing_free_offset(),
        100 * MIB,
        FsKind::Ext4,
        "",
    );
    ext.volume_name = None;
    ext.type_name = Some("Linux Filesystem".into());
    let mut ntfs = part(
        "disk5s5",
        trailing_free_offset() + 100 * MIB,
        100 * MIB,
        FsKind::Ntfs,
        "Win",
    );
    ntfs.mount_point = Some("/Volumes/Win".into());
    d.partitions.extend([ext, ntfs]);
    let i = inv(vec![d]);
    let one = |op: Operation| {
        let p = plan(&i, &[op], DEV);
        assert_eq!(p.error, None);
        (
            p.steps[0].summary.clone(),
            p.steps[0].commands.clone(),
            p.previews[0].renames.clone(),
        )
    };
    // Not mounted: mounted for diskutil rename, unmounted again.
    let (summary, cmds, renames) = one(rename("disk5s2", "Backup, old"));
    assert_eq!(
        summary,
        "disk5: rename partition Test exFAT to “Backup, old”"
    );
    assert_eq!(
        cmds,
        vec![
            "diskutil mount disk5s2",
            "diskutil rename disk5s2 'Backup, old'",
            "diskutil unmount disk5s2",
        ]
    );
    assert_eq!(
        renames,
        vec![RenamePreview {
            partition: "disk5s2".into(),
            name: "Backup, old".into()
        }]
    );
    // Mounted: renamed as it is; FAT in upper case.
    let (_, cmds, _) = one(rename("disk5s3", "camera"));
    assert_eq!(cmds, vec!["diskutil rename disk5s3 CAMERA"]);
    // ext: tune2fs -L; NTFS: unmounted, then ntfslabel.
    let (summary, cmds, _) = one(rename("disk5s4", "linux"));
    assert_eq!(summary, "disk5: rename partition ext4 (no name) to “linux”");
    assert_eq!(cmds, vec!["tune2fs -L linux /dev/disk5s4"]);
    let (summary, cmds, _) = one(rename("disk5s5", ""));
    assert_eq!(summary, "disk5: remove the name of partition Win");
    assert_eq!(
        cmds,
        vec!["diskutil unmount disk5s5", "ntfslabel /dev/disk5s5 ''"]
    );
    // The same name again is refused; APFS without volumes can't be renamed.
    assert_eq!(
        err(&plan(&i, &[rename("disk5s3", "test fat32")], DEV)),
        "The partition is already named “TEST FAT32”."
    );
    assert!(err(&plan(&i, &[rename("disk5s1", "X")], DEV)).contains("no volume"));
    // After a format, the new file system's rules apply.
    let p = plan(
        &i,
        &[format("disk5s2", NewFs::Fat32, "A"), rename("disk5s2", "b")],
        DEV,
    );
    assert_eq!(p.error, None);
    assert_eq!(p.previews[0].renames[0].name, "B");
    // A deleted partition can't be renamed.
    assert!(err(&plan(&i, &[delete("disk5s2"), rename("disk5s2", "X")], DEV)).contains("removed"));
}

#[test]
fn rename_of_an_apfs_container_renames_its_volume() {
    let mut d = test_image();
    d.partitions[0].apfs_container.as_mut().unwrap().volumes = vec![
        crate::model::ApfsVolume {
            id: "disk6s2".into(),
            name: Some("Preboot".into()),
            mount_point: None,
            capacity_in_use: None,
            os_internal: true,
        },
        crate::model::ApfsVolume {
            id: "disk6s1".into(),
            name: Some("Photos".into()),
            mount_point: Some("/Volumes/Photos".into()),
            capacity_in_use: None,
            os_internal: false,
        },
    ];
    let i = inv(vec![d]);
    let p = plan(&i, &[rename("disk5s1", "Pictures: 2026")], DEV);
    assert!(err(&p).contains("cause problems"));
    let p = plan(&i, &[rename("disk5s1", "Pictures")], DEV);
    assert_eq!(p.error, None);
    assert_eq!(
        p.steps[0].summary,
        "disk5: rename partition Photos to “Pictures”"
    );
    assert_eq!(
        p.steps[0].commands,
        vec!["diskutil rename disk6s1 Pictures"]
    );
}

// ---------------------------------------------------------------- new partition placement

fn create_at(offset: u64, start: u64, size: u64) -> Operation {
    Operation::CreatePartition {
        disk: "disk5".into(),
        offset,
        size,
        fs: NewFs::Exfat,
        name: "X".into(),
        start: Some(start),
    }
}

/// (start, size) of the new partition, and the free regions around it.
fn placed(p: &Plan) -> ((u64, u64), Vec<(u64, u64)>) {
    let d = &p.previews[0];
    let new = d
        .regions
        .iter()
        .find(|r| matches!(r.content, RegionContent::New { .. }))
        .map(|r| (r.offset, r.size))
        .unwrap();
    (new, free_regions(d))
}

#[test]
fn new_placement_is_whole_mib_inside_the_free_space() {
    // A region that starts and ends off a MiB: whole-MiB starts, the end
    // exactly at the region's end.
    let p = new_placement(10 * MIB + 512, 100 * MIB).unwrap();
    assert_eq!(p.min_start, 11 * MIB);
    assert_eq!(p.max_end, 110 * MIB + 512);
    assert_eq!(p.max_size_at(11 * MIB), 99 * MIB + 512);
    assert_eq!(p.max_size_at(60 * MIB), 50 * MIB + 512);
    assert_eq!(p.max_size_at(10 * MIB), 0, "before the first MiB");
    assert_eq!(p.max_size_at(60 * MIB + 4096), 0, "not a whole MiB");
    assert_eq!(p.max_size_at(110 * MIB), 512);
    assert_eq!(p.last_start(20 * MIB), Some(90 * MIB));
    assert_eq!(
        p.last_start(20 * MIB + 1024),
        Some(89 * MIB),
        "rounded down to a MiB"
    );
    assert_eq!(p.last_start(99 * MIB + 512), Some(11 * MIB));
    assert_eq!(p.last_start(99 * MIB + 1024), None);
    // An aligned region: the whole region fits, nothing is kept free.
    let a = new_placement(100 * MIB, 50 * MIB).unwrap();
    assert_eq!((a.min_start, a.max_end), (100 * MIB, 150 * MIB));
    assert_eq!(a.max_size_at(a.min_start), 50 * MIB);
    assert_eq!(max_new_partition_size(100 * MIB, 50 * MIB), 50 * MIB);
    assert_eq!(
        max_new_partition_size(10 * MIB + 512, 100 * MIB),
        99 * MIB + 512
    );
    // Too small for anything.
    assert_eq!(new_placement(100 * MIB + 1, MIB), None);
    assert_eq!(max_new_partition_size(100 * MIB + 1, MIB), 0);
}

#[test]
fn a_new_partition_goes_at_the_start_the_end_or_between() {
    let i = inv(vec![test_image()]);
    let now = plan(&i, &[], RELEASE);
    let (off, size) = *free_regions(&now.previews[0]).last().unwrap();
    let pl = new_placement(off, size).unwrap();
    let n = 100 * MIB;

    // At the start: free space after it only.
    let p = plan(&i, &[create_at(off, pl.min_start, n)], RELEASE);
    assert_eq!(p.error, None);
    let ((s, len), _) = placed(&p);
    assert_eq!((s, len), (pl.min_start, n));

    // At the end: as far right as it goes, free space before it.
    let last = pl.last_start(n).unwrap();
    let p = plan(&i, &[create_at(off, last, n)], RELEASE);
    assert_eq!(p.error, None);
    let ((s, len), free) = placed(&p);
    assert_eq!((s, len), (last, n));
    assert!(
        free.iter().any(|&(o, sz)| o == off && o + sz == last),
        "{free:?}"
    );
    // As far right as a whole-MiB start allows (the disk's end is not on
    // a MiB).
    assert!(s + len <= pl.max_end && pl.max_end - (s + len) < MIB);

    // In the middle: free space on both sides.
    let mid = (pl.min_start + last) / 2 / MIB * MIB;
    let p = plan(&i, &[create_at(off, mid, n)], RELEASE);
    assert_eq!(p.error, None);
    let ((s, _), free) = placed(&p);
    assert_eq!(s, mid);
    assert!(free.iter().any(|&(o, _)| o == off));
    assert!(free.iter().any(|&(o, _)| o == mid + n));

    // The largest size at every one of those starts is accepted, a MiB
    // more is not.
    for start in [pl.min_start, mid, last] {
        let max = pl.max_size_at(start);
        assert_eq!(
            plan(&i, &[create_at(off, start, max)], RELEASE).error,
            None,
            "{start}"
        );
        let e = plan(&i, &[create_at(off, start, max + MIB)], RELEASE)
            .error
            .unwrap();
        assert!(e.message.starts_with("At most"), "{}", e.message);
    }
}

#[test]
fn a_new_partition_must_start_on_a_whole_mib_inside_the_free_space() {
    let i = inv(vec![test_image()]);
    let now = plan(&i, &[], RELEASE);
    let (off, size) = *free_regions(&now.previews[0]).last().unwrap();
    let pl = new_placement(off, size).unwrap();
    let msg = |start: u64| {
        plan(&i, &[create_at(off, start, 50 * MIB)], RELEASE)
            .error
            .map(|e| e.message)
    };
    assert_eq!(msg(pl.min_start + 3 * MIB), None);
    assert_eq!(
        msg(pl.min_start + 3 * MIB + 512).as_deref(),
        Some("A new partition must start on a whole MiB.")
    );
    assert_eq!(
        msg(pl.min_start - MIB).as_deref(),
        Some("That start is not in this free space.")
    );
    assert_eq!(
        msg((off + size).div_ceil(MIB) * MIB).as_deref(),
        Some("That start is not in this free space.")
    );
    // Past the last start for its size: it would not fit.
    assert!(msg(pl.last_start(50 * MIB).unwrap() + MIB)
        .unwrap()
        .starts_with("At most"));
}

/// disk5s3 as a partition of `fs` with `size` bytes, nearly empty.
fn image_with(fs: FsKind, size: u64) -> Disk {
    let mut d = test_image();
    let p = &mut d.partitions[2];
    p.fs = fs;
    p.size = size;
    p.resize_limits = Some(ResizeLimits {
        min: MIB,
        // FAT's own largest size: far away here.
        max: 1 << 40,
        smallest: crate::probe::fat_as_diskutil_makes(fs)
            .and_then(|f| crate::probe::fat_smallest(&f)),
        move_only: false,
        ..Default::default()
    });
    d
}

fn moved_to(p: &str, size: u64, start: u64) -> Operation {
    Operation::ResizePartition {
        disk: "disk5".into(),
        partition: p.into(),
        offset: None,
        size,
        new_start: Some(start),
    }
}

#[test]
fn new_partitions_can_always_be_resized_later() {
    // One minimum for New Partition, Format and Resize/Move.
    for fs in NewFs::ALL {
        assert_eq!(fs.min_size(), smallest_size(fs.kind()), "{fs:?}");
        assert!(fs.size_problem(fs.min_size()).is_none(), "{fs:?}");
        assert!(fs.size_problem(fs.min_size() - MIB).is_some(), "{fs:?}");
    }
    // FAT32 from 261 MiB: diskutil uses 4 KiB clusters only above
    // 260 MiB, and fatresize can't resize smaller ones.
    assert_eq!(NewFs::Fat32.min_size(), 261 * MIB);
    assert_eq!(NewFs::Fat16.min_size(), 33 * MIB);
    let start = 1_099_956_224;
    for fs in NewFs::ALL {
        let kind = fs.kind();
        if matches!(kind, FsKind::Apfs | FsKind::Exfat) {
            continue;
        }
        let min = fs.min_size();
        // Made at its smallest size: it can grow and move; it shrinks no
        // further (FAT32 a little: to its own smallest size, 257 MiB).
        let i = inv(vec![image_with(kind, min)]);
        let info = &plan(&i, &[], RELEASE).previews[0].resize[2];
        assert_eq!(info.reason, None, "{fs:?}");
        assert_eq!(info.min, info.floor, "{fs:?}");
        assert_eq!(
            info.min,
            if fs == NewFs::Fat32 { 257 * MIB } else { min },
            "{fs:?}"
        );
        assert!(info.max > min, "{fs:?} can grow");
        assert_eq!(info.size_reason, None, "{fs:?}");
        for op in [
            resize("disk5s3", min + 64 * MIB),
            moved_to("disk5s3", min, start + 10 * MIB),
        ] {
            let p = plan(&i, &[op], RELEASE);
            assert!(p.error.is_none(), "{fs:?}: {:?}", p.error);
        }
        let shrink = plan(&i, &[resize("disk5s3", info.min - MIB)], RELEASE);
        assert!(
            err(&shrink).contains("can't be smaller than")
                || err(&shrink).contains("too few clusters"),
            "{fs:?}: {}",
            err(&shrink)
        );
        // Grown, it shrinks back to its smallest size.
        let i = inv(vec![image_with(kind, min + 64 * MIB)]);
        let p = plan(&i, &[resize("disk5s3", min)], RELEASE);
        assert!(p.error.is_none(), "{fs:?}: {:?}", p.error);
        let floor = plan(&i, &[], RELEASE).previews[0].resize[2].floor;
        let p = plan(&i, &[resize("disk5s3", floor - MIB)], RELEASE);
        assert!(p.error.is_some(), "{fs:?} below its smallest size");
    }
}

#[test]
fn partitions_below_the_minimum_grow_and_move_but_never_shrink() {
    // A 16 MiB ext4 partition made by another tool.
    let i = inv(vec![image_with(FsKind::Ext4, 16 * MIB)]);
    let info = &plan(&i, &[], RELEASE).previews[0].resize[2];
    assert_eq!(info.min, 16 * MIB);
    assert!(info.max > 16 * MIB);
    assert_eq!(
        info.size_action,
        Some(crate::supported::SizeAction::ResizeMove)
    );
    assert!(plan(&i, &[resize("disk5s3", 100 * MIB)], RELEASE)
        .error
        .is_none());
    assert!(plan(
        &i,
        &[moved_to("disk5s3", 16 * MIB, 1_099_956_224 + 5 * MIB)],
        RELEASE
    )
    .error
    .is_none());
    assert_eq!(
        err(&plan(&i, &[resize("disk5s3", 15 * MIB)], RELEASE)),
        "ext4 partitions can't be smaller than 67.1 MB, and this one is 16.8 MB already: it can grow and move, not shrink."
    );
}

#[test]
fn fat_with_tiny_clusters_moves_at_its_size() {
    // 239 MB FAT32 with 512-byte clusters (what diskutil makes up to
    // 260 MiB): fatresize can't resize it, but it can move.
    let mut d = test_image();
    let size = 238_026_752;
    d.partitions[2].size = size;
    d.partitions[2].resize_limits = Some(ResizeLimits {
        min: size,
        max: size,
        smallest: None,
        move_only: true,
        ..Default::default()
    });
    let i = inv(vec![d]);
    let info = &plan(&i, &[], RELEASE).previews[0].resize[2];
    assert_eq!((info.min, info.max), (size, size));
    assert_eq!(info.reason, None);
    assert!(info
        .size_reason
        .as_deref()
        .unwrap()
        .contains("clusters are smaller"));
    assert_eq!(info.size_action, Some(crate::supported::SizeAction::Move));
    assert_eq!(info.size_title, Some("Move Partition"));
    assert!(plan(
        &i,
        &[moved_to("disk5s3", size, 1_099_956_224 + 10 * MIB)],
        RELEASE
    )
    .error
    .is_none());
    let grow = plan(&i, &[resize("disk5s3", size + 10 * MIB)], RELEASE);
    assert!(err(&grow).contains("Keep the size at"), "{}", err(&grow));
}

/// A FAT32 on a USB stick (only root can read it): mounted, macOS reports
/// its cluster size (`statfs`), so a 512-byte-cluster FAT32 is known to be
/// move-only without any password, and every refusal names that cause,
/// never "no room to grow" when there is free space next to it.
#[test]
fn unread_fat_uses_what_macos_reports_and_says_the_real_cause() {
    let mut d = test_image();
    d.is_virtual = false;
    d.bus = Some("USB".into());
    let p = &mut d.partitions[2];
    p.resize_limits = None;
    p.details_need_admin = true;
    p.mount_point = Some("/Volumes/TEST".into());
    p.free_space = Some(300 * MIB);
    p.fs_block_size = Some(512);
    let current = p.size;
    let pl = plan(&inv(vec![d.clone()]), &[], RELEASE);
    let info = &pl.previews[0].resize[2];
    let cause = "This FAT32 partition uses 512-byte clusters, so it can only be moved, not resized";
    assert!(
        info.size_reason.as_deref().unwrap().starts_with(cause),
        "{info:?}"
    );
    assert_eq!((info.min, info.max), (current, current));
    assert_eq!(info.unavailable, None, "free space after it: it can move");
    assert_eq!(info.size_action, Some(crate::supported::SizeAction::Move));
    let e = plan(
        &inv(vec![d.clone()]),
        &[resize("disk5s3", current + 100 * MIB)],
        RELEASE,
    );
    assert!(err(&e).starts_with(cause), "{}", err(&e));
    // No free space next to it: the cause, then why it can't move either.
    let mut full = d.clone();
    full.size = 1_099_956_224 + 399_507_456 + 20_480;
    let info = &plan(&inv(vec![full]), &[], RELEASE).previews[0].resize[2];
    let why = info.unavailable.as_deref().unwrap();
    assert!(
        why.starts_with(cause) && why.contains("no free space next to it"),
        "{why}"
    );

    // 4 KiB clusters: resizable, from the space in use macOS reports;
    // checked again at Apply.
    d.partitions[2].fs_block_size = Some(4096);
    let pl = plan(&inv(vec![d.clone()]), &[], RELEASE);
    let info = &pl.previews[0].resize[2];
    assert!(info.estimated && info.size_reason.is_none() && info.max > current);
    let ok = plan(
        &inv(vec![d.clone()]),
        &[resize("disk5s3", current + 100 * MIB)],
        RELEASE,
    );
    assert!(ok.error.is_none(), "{:?}", ok.error);
    assert!(ok.steps[0].summary.ends_with(ESTIMATED_NOTE));
    // Unmounted: nothing known but its size; resizable clusters assumed.
    let p = &mut d.partitions[2];
    p.mount_point = None;
    p.free_space = None;
    p.fs_block_size = None;
    let info = &plan(&inv(vec![d]), &[], RELEASE).previews[0].resize[2];
    assert!(info.estimated && info.size_reason.is_none() && info.unavailable.is_none());
}

/// Nothing possible: the message says why it can't shrink and why it
/// can't grow, never a generic "no room".
#[test]
fn a_partition_that_can_do_nothing_says_why() {
    let mut d = test_image();
    d.size = 1_099_956_224 + 399_507_456 + 20_480;
    d.partitions[2].resize_limits = Some(ResizeLimits {
        min: 399_507_456,
        max: 1 << 40,
        ..Default::default()
    });
    let info = &plan(&inv(vec![d]), &[], RELEASE).previews[0].resize[2];
    let why = info.unavailable.as_deref().unwrap();
    assert!(
        why.contains("can't be smaller") && why.contains("no free space next to it"),
        "{why}"
    );
}

/// The test image as Windows would lock it: the exFAT partition in the
/// middle is one Windows needs, so the table is locked too.
fn locked_image() -> Inventory {
    let mut d = test_image();
    d.partitions[1].locked = Some("Windows runs from it".into());
    d.table_locked = Some("Windows runs from this disk".into());
    inv(vec![d])
}

#[test]
fn locked_partitions_are_never_changed() {
    let i = locked_image();
    let p = Policy::from_images_only(None);
    for op in [
        delete("disk5s2"),
        format("disk5s2", NewFs::Exfat, "X"),
        resize("disk5s2", 400 * MIB),
        Operation::RenamePartition {
            disk: "disk5".into(),
            partition: "disk5s2".into(),
            offset: None,
            name: "X".into(),
        },
        Operation::Repair {
            disk: "disk5".into(),
            partition: Some("disk5s2".into()),
            offset: None,
        },
    ] {
        let plan = plan(&i, std::slice::from_ref(&op), p);
        assert_eq!(
            err(&plan),
            "This partition is locked: Windows runs from it.",
            "{op:?}"
        );
    }
    // No handles: nothing is possible, and it says why.
    let plan = plan(&i, &[], p);
    let info = plan.previews[0]
        .resize
        .iter()
        .find(|r| r.partition == "disk5s2")
        .unwrap();
    assert!(info.unavailable.as_deref().unwrap().contains("locked"));
}

#[test]
fn a_locked_table_is_never_replaced_or_repaired() {
    let i = locked_image();
    let p = Policy::from_images_only(None);
    for op in [
        new_table(TableScheme::Gpt),
        new_table(TableScheme::Mbr),
        Operation::Repair {
            disk: "disk5".into(),
            partition: None,
            offset: None,
        },
    ] {
        let plan = plan(&i, &[op], p);
        assert!(
            err(&plan).starts_with("The partition table of this disk can't be replaced or repaired: Windows runs from this disk."),
            "{}",
            err(&plan)
        );
    }
}

#[test]
fn other_partitions_on_a_locked_disk_stay_editable_but_never_overlap() {
    let i = locked_image();
    let p = Policy::from_images_only(None);
    // The FAT32 after it: format, delete, then a new one in the space.
    let ok = plan(
        &i,
        &[
            format("disk5s3", NewFs::Exfat, "DATA"),
            delete("disk5s1"),
            create(20_480, 500 * MIB, NewFs::Exfat, "NEW"),
        ],
        p,
    );
    assert!(ok.error.is_none(), "{:?}", ok.error);
    // The freed space before the locked partition ends where it starts.
    let too_big = plan(
        &i,
        &[
            delete("disk5s1"),
            create(20_480, 700 * MIB, NewFs::Exfat, "BIG"),
        ],
        p,
    );
    assert!(err(&too_big).starts_with("At most"), "{}", err(&too_big));
    // The partition after it can't move left into it.
    let moved = plan(
        &i,
        &[Operation::ResizePartition {
            disk: "disk5".into(),
            partition: "disk5s3".into(),
            offset: None,
            size: 399_507_456,
            new_start: Some(1_000 * MIB),
        }],
        p,
    );
    assert!(moved.error.is_some());
}

/// A at 1 MiB (100 MiB), 100 MiB free, B at 201 MiB (200 MiB), 100 MiB
/// free, C at 501 MiB (100 MiB), then free space up to a disk end that is
/// not on a MiB. ext4 and NTFS with known limits, so each can grow,
/// shrink and move.
fn gaps_disk(scheme: PartitionScheme) -> Disk {
    let mut d = test_image();
    d.scheme = scheme;
    d.size = 1024 * MIB + 7 * 512;
    let limits = Some(ResizeLimits {
        min: 10 * MIB,
        max: 0,
        ..Default::default()
    });
    let mut a = part("disk5s1", MIB, 100 * MIB, FsKind::Ext4, "A");
    let mut b = part("disk5s2", 201 * MIB, 200 * MIB, FsKind::Ntfs, "B");
    let mut c = part("disk5s3", 501 * MIB, 100 * MIB, FsKind::Ext4, "C");
    for p in [&mut a, &mut b, &mut c] {
        p.resize_limits = limits;
    }
    d.partitions = vec![a, b, c];
    d.protection = assess(&d);
    d
}

/// Where the free space at the end of `gaps_disk` ends: the last usable
/// sector (GPT keeps its backup header and entries after it).
fn last_usable(d: &Disk) -> u64 {
    match d.scheme {
        PartitionScheme::Gpt => d.size - 33 * 512,
        _ => d.size,
    }
}

fn layout_of(p: &Plan) -> Vec<(u64, u64, bool)> {
    p.previews[0]
        .regions
        .iter()
        .map(|r| (r.offset, r.size, matches!(r.content, RegionContent::Free)))
        .collect()
}

/// `op` plans, and the region at `start` ends exactly at `end`; `over`
/// (the same with one sector more, or a MiB further) is refused.
fn fits_exactly(i: &Inventory, op: Operation, over: Operation, start: u64, end: u64) {
    let p = plan(i, std::slice::from_ref(&op), RELEASE);
    assert_eq!(p.error.as_ref().map(|e| &e.message), None, "{op:?}");
    let l = layout_of(&p);
    assert!(
        l.iter()
            .any(|&(o, s, free)| !free && o == start && o + s == end),
        "{op:?}: {l:?}"
    );
    let e = plan(i, std::slice::from_ref(&over), RELEASE)
        .error
        .unwrap_or_else(|| panic!("{over:?} was accepted"));
    assert!(
        e.message.starts_with("At most") || e.message.starts_with("It can start at"),
        "{over:?}: {}",
        e.message
    );
}

#[test]
fn partitions_fill_free_space_exactly_on_gpt_and_mbr() {
    for scheme in [PartitionScheme::Gpt, PartitionScheme::Mbr] {
        let d = gaps_disk(scheme.clone());
        let end = last_usable(&d);
        let i = inv(vec![d.clone()]);
        let now = plan(&i, &[], RELEASE);
        assert_eq!(now.error, None, "{scheme:?}");

        // The ranges the UI gets reach the next partition exactly.
        let info = |id: &str| {
            now.previews[0]
                .resize
                .iter()
                .find(|r| r.partition == id)
                .unwrap()
                .clone()
        };
        let b = info("disk5s2");
        assert_eq!(
            (b.min_start, b.max_end, b.max),
            (101 * MIB, 501 * MIB, 300 * MIB)
        );
        let c = info("disk5s3");
        assert_eq!((c.max_end, c.max), (end, end - 501 * MIB));
        let pl = new_placement(101 * MIB, 100 * MIB).unwrap();
        assert_eq!((pl.min_start, pl.max_end), (101 * MIB, 201 * MIB));

        // New partition: the whole gap (both ends), at its start with
        // free space after, ending at the next partition with free space
        // before, and filling the space at the end of the disk.
        let at = |start: Option<u64>, size: u64, off: u64| Operation::CreatePartition {
            disk: "disk5".into(),
            offset: off,
            size,
            fs: NewFs::Ext4,
            name: "N".into(),
            start,
        };
        fits_exactly(
            &i,
            at(None, 100 * MIB, 101 * MIB),
            at(None, 100 * MIB + 512, 101 * MIB),
            101 * MIB,
            201 * MIB,
        );
        fits_exactly(
            &i,
            at(Some(101 * MIB), 100 * MIB, 101 * MIB),
            at(Some(101 * MIB), 100 * MIB + 512, 101 * MIB),
            101 * MIB,
            201 * MIB,
        );
        fits_exactly(
            &i,
            at(Some(131 * MIB), 70 * MIB, 101 * MIB),
            at(Some(131 * MIB), 70 * MIB + 512, 101 * MIB),
            131 * MIB,
            201 * MIB,
        );
        let tail = end - 601 * MIB;
        fits_exactly(
            &i,
            at(None, tail, 601 * MIB),
            at(None, tail + 512, 601 * MIB),
            601 * MIB,
            end,
        );
        fits_exactly(
            &i,
            at(Some(700 * MIB), end - 700 * MIB, 601 * MIB),
            at(Some(700 * MIB), end - 700 * MIB + 512, 601 * MIB),
            700 * MIB,
            end,
        );

        // Grow up to the next partition, and up to the last usable sector.
        let rs = |id: &str, size: u64, start: Option<u64>| Operation::ResizePartition {
            disk: "disk5".into(),
            partition: id.into(),
            offset: None,
            size,
            new_start: start,
        };
        fits_exactly(
            &i,
            rs("disk5s2", 300 * MIB, None),
            rs("disk5s2", 300 * MIB + 512, None),
            201 * MIB,
            501 * MIB,
        );
        fits_exactly(
            &i,
            rs("disk5s1", 200 * MIB, None),
            rs("disk5s1", 200 * MIB + 512, None),
            MIB,
            201 * MIB,
        );
        fits_exactly(
            &i,
            rs("disk5s3", end - 501 * MIB, None),
            rs("disk5s3", end - 501 * MIB + 512, None),
            501 * MIB,
            end,
        );

        // Move right at the same size, ending at the next partition.
        fits_exactly(
            &i,
            rs("disk5s2", 200 * MIB, Some(301 * MIB)),
            rs("disk5s2", 200 * MIB, Some(302 * MIB)),
            301 * MIB,
            501 * MIB,
        );
        // Move left at the same size, starting where the one before ends.
        fits_exactly(
            &i,
            rs("disk5s2", 200 * MIB, Some(101 * MIB)),
            rs("disk5s2", 200 * MIB, Some(100 * MIB)),
            101 * MIB,
            301 * MIB,
        );
        // Shrink and move right, ending at the next partition.
        fits_exactly(
            &i,
            rs("disk5s2", 150 * MIB, Some(351 * MIB)),
            rs("disk5s2", 150 * MIB + 512, Some(351 * MIB)),
            351 * MIB,
            501 * MIB,
        );
        // Move left while growing over both free spaces.
        fits_exactly(
            &i,
            rs("disk5s2", 400 * MIB, Some(101 * MIB)),
            rs("disk5s2", 400 * MIB + 512, Some(101 * MIB)),
            101 * MIB,
            501 * MIB,
        );
        // Move right while growing, ending at the last usable sector.
        fits_exactly(
            &i,
            rs("disk5s3", end - 601 * MIB, Some(601 * MIB)),
            rs("disk5s3", end - 601 * MIB + 512, Some(601 * MIB)),
            601 * MIB,
            end,
        );
        // Move left at the same size into free space after a deleted
        // partition, ending where B starts.
        let p = plan(
            &i,
            &[delete("disk5s1"), rs("disk5s2", 200 * MIB, Some(MIB))],
            RELEASE,
        );
        assert_eq!(p.error, None, "{scheme:?}");
        // After a shrink, grow back to exactly where it was.
        let p = plan(
            &i,
            &[
                rs("disk5s2", 100 * MIB, None),
                rs("disk5s2", 300 * MIB, None),
            ],
            RELEASE,
        );
        assert_eq!(p.error, None, "{scheme:?}");
    }
}

/// FAT16's largest size, exactly: with the smallest layout any formatter
/// writes (1 reserved sector, 512 root entries, two FATs just covering
/// every cluster) and 32 KiB clusters, `FAT16_MAX_SIZE` gives 65,524
/// clusters and one sector more 65,525 (FAT32 to every reader). Windows
/// made 65,535 clusters of a 2,147,466,752-byte partition.
#[test]
fn fat16_max_size_is_exactly_65524_clusters_of_32_kib() {
    assert_eq!(FAT16_MAX_SIZE, 2_147_401_728);
    assert_eq!(FAT16_MAX_SIZE, NewFs::Fat16.max_size());
    assert_eq!(FAT16_MAX_SIZE % 512, 0);
    let clusters = |bytes: u64| {
        let sectors = bytes / 512;
        // Each FAT: 65,526 entries of 2 bytes in 256 sectors.
        assert_eq!(((FAT16_MAX_CLUSTERS + 2) * 2).div_ceil(512), 256);
        (sectors - 1 - 32 - 2 * 256) / 64
    };
    assert_eq!(clusters(FAT16_MAX_SIZE), 65_524);
    assert_eq!(clusters(FAT16_MAX_SIZE + 512), 65_525);
    assert!(crate::probe::fat_kind_of_clusters(65_524) == FsKind::Fat16);
    assert!(crate::probe::fat_kind_of_clusters(65_525) == FsKind::Fat32);
    assert!(clusters(2_147_466_752) > FAT16_MAX_CLUSTERS);
    // 4 KiB sectors: the same limit (more overhead, but a whole cluster
    // less one 4 KiB sector stays unused).
    assert_eq!(fat16_max_size(4096, FAT16_MAX_CLUSTER), FAT16_MAX_SIZE);
}

/// The planner, the dialogs (`size_problem`, `max_size`) and the helper
/// (which plans again with core) use the same FAT16 limit: create and
/// format at it are accepted, one sector more is refused, and a FAT16
/// with 32 KiB clusters never grows past it.
#[test]
fn fat16_is_never_made_or_grown_past_its_largest_size() {
    for scheme in [PartitionScheme::Gpt, PartitionScheme::Mbr] {
        let mut d = test_image();
        d.scheme = scheme.clone();
        d.size = 4096 * MIB;
        let i = inv(vec![d.clone()]);
        let mk = |size: u64| Operation::CreatePartition {
            disk: d.id.clone(),
            offset: MIB,
            size,
            fs: NewFs::Fat16,
            name: "".into(),
            start: Some(MIB),
        };
        let table = Operation::NewPartitionTable {
            disk: d.id.clone(),
            scheme: match scheme {
                PartitionScheme::Gpt => TableScheme::Gpt,
                _ => TableScheme::Mbr,
            },
        };
        let ok = plan(&i, &[table.clone(), mk(FAT16_MAX_SIZE)], RELEASE);
        assert_eq!(ok.error, None, "{scheme:?}");
        let past = plan(&i, &[table.clone(), mk(FAT16_MAX_SIZE + 512)], RELEASE);
        assert!(
            past.error.is_some() && err(&past).contains("65,524 clusters"),
            "{scheme:?}: {:?}",
            past.error
        );
    }
    // Format: a partition one sector too large is refused, at it accepted.
    for (size, ok) in [(FAT16_MAX_SIZE, true), (FAT16_MAX_SIZE + 512, false)] {
        let mut d = test_image();
        d.size = 4096 * MIB;
        d.partitions[2].size = size;
        let p = plan(
            &inv(vec![d]),
            &[Operation::FormatPartition {
                disk: "disk5".into(),
                partition: "disk5s3".into(),
                offset: None,
                fs: NewFs::Fat16,
                name: "".into(),
            }],
            RELEASE,
        );
        assert_eq!(p.error.is_none(), ok, "{size}: {:?}", p.error);
    }
    // Grow: fatresize's limit for 32 KiB clusters stays below it.
    let info = crate::probe::FatInfo {
        kind: FsKind::Fat16,
        cluster_size: FAT16_MAX_CLUSTER,
        size: 1024 * MIB,
        ..crate::probe::fat_as_diskutil_makes(FsKind::Fat16).unwrap()
    };
    let l = crate::probe::fat_limits(&info, 10 * MIB).unwrap();
    assert!(l.max <= FAT16_MAX_SIZE, "{}", l.max);
}
