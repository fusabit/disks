use super::*;
use crate::model::ResizeLimits;
use crate::ops::tests::{
    create, delete, format, image_with_limits, inv, new_table, rename, resize,
    trailing_free_offset, usb_stick, RELEASE,
};
use crate::ops::{NewFs, TableScheme};
use crate::units::MIB;

/// The test image with FAT32 (disk5s3) readable, so it can move and resize.
fn image() -> Inventory {
    let mut d = image_with_limits();
    d.partitions[2].resize_limits = Some(ResizeLimits {
        min: 20 * MIB,
        max: 2 << 40,
        ..Default::default()
    });
    inv(vec![d])
}

/// Queue `ops` one by one, as the app does.
fn queue(inv: &Inventory, ops: &[Operation]) -> Simplified {
    let mut q = Simplified {
        ops: vec![],
        removed: 0,
        note: None,
    };
    for op in ops {
        let full: Vec<Operation> = q.ops.iter().cloned().chain([op.clone()]).collect();
        assert!(
            plan(inv, &full, RELEASE).error.is_none(),
            "{op:?} must plan"
        );
        q = add(inv, &q.ops, op.clone(), RELEASE);
    }
    q
}

fn moved(p: &str, size: u64, start: Option<u64>) -> Operation {
    match resize(p, size) {
        Operation::ResizePartition {
            disk,
            partition,
            offset,
            size,
            ..
        } => Operation::ResizePartition {
            disk,
            partition,
            offset,
            size,
            new_start: start,
        },
        _ => unreachable!(),
    }
}

const FAT_START: u64 = 1_099_956_224;
const FAT_SIZE: u64 = 399_507_456;

#[test]
fn a_new_partition_table_removes_every_earlier_change_to_the_disk() {
    let inv = image();
    let q = queue(
        &inv,
        &[
            format("disk5s2", NewFs::Fat32, "A"),
            delete("disk5s3"),
            new_table(TableScheme::Gpt),
        ],
    );
    assert_eq!(q.ops, vec![new_table(TableScheme::Gpt)]);
    assert_eq!(q.removed, 2);
    assert_eq!(
        q.note.as_deref(),
        Some("2 earlier changes removed because they no longer have any effect. Undo brings them back.")
    );
}

#[test]
fn delete_removes_earlier_changes_to_the_same_partition_only() {
    let inv = image();
    let q = queue(
        &inv,
        &[
            format("disk5s3", NewFs::Exfat, "X"),
            format("disk5s2", NewFs::Fat32, "KEEP"),
            delete("disk5s3"),
        ],
    );
    assert_eq!(
        q.ops,
        vec![format("disk5s2", NewFs::Fat32, "KEEP"), delete("disk5s3")]
    );
    assert_eq!(q.removed, 1);
    assert_eq!(
        q.note.as_deref(),
        Some("1 earlier change removed because it no longer has any effect. Undo brings it back.")
    );
}

#[test]
fn a_second_format_replaces_the_first() {
    let inv = image();
    let q = queue(
        &inv,
        &[
            format("disk5s3", NewFs::Exfat, "ONE"),
            format("disk5s3", NewFs::Fat32, "TWO"),
        ],
    );
    assert_eq!(q.ops, vec![format("disk5s3", NewFs::Fat32, "TWO")]);
    assert_eq!(q.removed, 1);
}

#[test]
fn successive_resizes_and_moves_become_one() {
    let inv = image();
    // Shrink, then move right: one operation from the original place.
    let q = queue(
        &inv,
        &[
            resize("disk5s3", FAT_SIZE - 50 * MIB),
            moved(
                "disk5s3",
                FAT_SIZE - 50 * MIB,
                Some(FAT_START + 100 * MIB - FAT_START % MIB),
            ),
        ],
    );
    assert_eq!(q.removed, 1);
    assert_eq!(q.ops.len(), 1);
    // Move, then resize at the new place (no new start given): the move is kept.
    let to = FAT_START - FAT_START % MIB + 100 * MIB;
    let q = queue(
        &inv,
        &[
            moved("disk5s3", FAT_SIZE, Some(to)),
            resize("disk5s3", FAT_SIZE - 20 * MIB),
        ],
    );
    assert_eq!(q.ops, vec![moved("disk5s3", FAT_SIZE - 20 * MIB, Some(to))]);
    // Back where it was: nothing left.
    let q = queue(
        &inv,
        &[
            resize("disk5s3", FAT_SIZE - 50 * MIB),
            resize("disk5s3", FAT_SIZE),
        ],
    );
    assert!(q.ops.is_empty());
    assert_eq!(q.removed, 1);
}

#[test]
fn a_merge_that_would_change_the_result_is_not_made() {
    let inv = image();
    // Shrink FAT32, put a partition in the space it freed, then grow FAT32
    // into what is left: dropping the first resize would put the new
    // partition elsewhere, so the queue stays as it is.
    let ops = [
        resize("disk5s3", FAT_SIZE - 100 * MIB),
        Operation::CreatePartition {
            disk: "disk5".into(),
            offset: FAT_START + FAT_SIZE - 60 * MIB,
            size: 50 * MIB,
            fs: NewFs::Exfat,
            name: "MID".into(),
            start: Some((FAT_START + FAT_SIZE - 60 * MIB).div_ceil(MIB) * MIB),
        },
        resize("disk5s3", FAT_SIZE - 90 * MIB),
    ];
    let q = queue(&inv, &ops);
    assert_eq!(q.ops, ops.to_vec());
    assert_eq!(q.removed, 0);
    assert_eq!(q.note, None);
}

#[test]
fn a_created_then_deleted_partition_leaves_the_queue() {
    let inv = image();
    let at = trailing_free_offset();
    let ops = vec![
        format("disk5s2", NewFs::Fat32, "KEEP"),
        create(at, 100 * MIB, NewFs::Exfat, "GONE"),
    ];
    let q = remove_created(&inv, &ops, 1, RELEASE).unwrap();
    assert_eq!(q.ops, vec![format("disk5s2", NewFs::Fat32, "KEEP")]);
    assert_eq!(q.removed, 1);
    // A later partition placed right after it would move: refused.
    let ops = vec![
        create(at, 100 * MIB, NewFs::Exfat, "FIRST"),
        create(at + 200 * MIB, 100 * MIB, NewFs::Exfat, "SECOND"),
    ];
    assert!(remove_created(&inv, &ops, 0, RELEASE)
        .unwrap_err()
        .contains("Undo the later changes first"));
    assert!(remove_created(&inv, &ops, 1, RELEASE).is_ok());
    // Only new partitions.
    assert!(remove_created(&inv, &[delete("disk5s2")], 0, RELEASE).is_err());
}

#[test]
fn unrelated_changes_are_kept() {
    let inv = image();
    let ops = [
        format("disk5s2", NewFs::Fat32, "A"),
        resize("disk5s3", FAT_SIZE - 50 * MIB),
        create(trailing_free_offset(), 100 * MIB, NewFs::Exfat, "N"),
    ];
    let q = queue(&inv, &ops);
    assert_eq!(q.ops, ops.to_vec());
    assert_eq!(q.removed, 0);
}

fn stick_op(size: u64, start: Option<u64>) -> Operation {
    Operation::ResizePartition {
        disk: "disk4".into(),
        partition: "disk4s1".into(),
        offset: Some(MIB),
        size,
        new_start: start,
    }
}

fn stick_table(scheme: TableScheme) -> Operation {
    Operation::NewPartitionTable {
        disk: "disk4".into(),
        scheme,
    }
}

/// The owner's case: a move-and-shrink of the NTFS partition on a USB
/// stick, then a new partition table on the same disk. Only the table is
/// left, so Apply never copies anything.
#[test]
fn a_new_table_after_a_queued_move_and_shrink_leaves_only_the_table() {
    let inv = inv(vec![usb_stick()]);
    let end = MIB + usb_stick().partitions[0].size;
    let to = 2000 * MIB;
    for scheme in [TableScheme::Gpt, TableScheme::Mbr] {
        let q = queue(&inv, &[stick_op(end - to, Some(to)), stick_table(scheme)]);
        assert_eq!(q.ops, vec![stick_table(scheme)]);
        assert_eq!(q.removed, 1);
        assert_eq!(
            q.note.as_deref(),
            Some("1 earlier change removed because it no longer has any effect. Undo brings it back.")
        );
    }
    // Queued as a shrink and then a move, too.
    let q = queue(
        &inv,
        &[
            stick_op(5000 * MIB, None),
            stick_op(5000 * MIB - 100 * MIB, Some(101 * MIB)),
            stick_table(TableScheme::Mbr),
        ],
    );
    assert_eq!(q.ops, vec![stick_table(TableScheme::Mbr)]);
    // Even when the latest scan no longer has the partition's details (the
    // move no longer plans): what a new table erases is gone either way.
    let mut unread = usb_stick();
    unread.partitions[0].resize_limits = None;
    unread.partitions[0].details_need_admin = false;
    let stale = crate::ops::tests::inv(vec![unread]);
    let q = add(
        &stale,
        &[stick_op(end - to, Some(to))],
        stick_table(TableScheme::Gpt),
        RELEASE,
    );
    assert_eq!(q.ops, vec![stick_table(TableScheme::Gpt)]);
    assert_eq!(q.removed, 1);
    // A delete in that state is not certain, so nothing is dropped.
    let del = Operation::DeletePartition {
        disk: "disk4".into(),
        partition: "disk4s1".into(),
        offset: Some(MIB),
    };
    let q = add(&stale, &[stick_op(end - to, Some(to))], del, RELEASE);
    assert_eq!(q.removed, 0);
}

#[test]
fn a_new_table_keeps_what_comes_after_it_and_other_disks() {
    let mut other = usb_stick();
    other.partitions[0].resize_limits = Some(ResizeLimits {
        min: 1_000_000_000,
        max: other.partitions[0].size,
        ..Default::default()
    });
    let inv = inv(vec![image_with_limits(), other]);
    let at = trailing_free_offset();
    let first = create(at, 100 * MIB, NewFs::Exfat, "GONE");
    let stick = stick_op(5000 * MIB, None);
    let after = Operation::CreatePartition {
        disk: "disk5".into(),
        offset: MIB,
        size: 100 * MIB,
        fs: NewFs::Exfat,
        name: "NEW".into(),
        start: None,
    };
    let q = queue(
        &inv,
        &[
            first,
            stick.clone(),
            delete("disk5s2"),
            new_table(TableScheme::Gpt),
            after.clone(),
        ],
    );
    assert_eq!(q.ops, vec![stick, new_table(TableScheme::Gpt), after]);
}

#[test]
fn delete_removes_every_earlier_change_to_the_partition_in_any_order() {
    let inv = image();
    let repair = Operation::Repair {
        disk: "disk5".into(),
        partition: Some("disk5s3".into()),
        offset: None,
    };
    let orders = [
        vec![
            repair.clone(),
            resize("disk5s3", FAT_SIZE - 50 * MIB),
            format("disk5s3", NewFs::Exfat, "X"),
        ],
        vec![format("disk5s3", NewFs::Fat32, "X"), repair.clone()],
        vec![resize("disk5s3", FAT_SIZE - 50 * MIB), repair.clone()],
    ];
    for earlier in orders {
        let n = earlier.len();
        let mut ops = earlier;
        ops.push(delete("disk5s3"));
        let q = queue(&inv, &ops);
        assert_eq!(q.ops, vec![delete("disk5s3")], "{ops:?}");
        assert_eq!(q.removed, n);
        assert!(q.note.unwrap().starts_with(&format!("{n} earlier change")));
    }
}

#[test]
fn a_second_format_replaces_the_first_with_other_changes_between() {
    let inv = image();
    let shrink = resize("disk5s3", FAT_SIZE - 50 * MIB);
    let q = queue(
        &inv,
        &[
            shrink.clone(),
            format("disk5s3", NewFs::Exfat, "ONE"),
            format("disk5s2", NewFs::Fat32, "OTHER"),
            format("disk5s3", NewFs::Fat32, "TWO"),
        ],
    );
    assert_eq!(
        q.ops,
        vec![
            shrink,
            format("disk5s2", NewFs::Fat32, "OTHER"),
            format("disk5s3", NewFs::Fat32, "TWO"),
        ]
    );
    assert_eq!(q.removed, 1);
}

#[test]
fn resizes_with_other_changes_between_become_one() {
    let inv = image();
    let to = FAT_START - FAT_START % MIB + 100 * MIB;
    let q = queue(
        &inv,
        &[
            moved("disk5s3", FAT_SIZE, Some(to)),
            format("disk5s2", NewFs::Fat32, "OTHER"),
            resize("disk5s3", FAT_SIZE - 20 * MIB),
            resize("disk5s3", FAT_SIZE - 30 * MIB),
        ],
    );
    assert_eq!(
        q.ops,
        vec![
            format("disk5s2", NewFs::Fat32, "OTHER"),
            moved("disk5s3", FAT_SIZE - 30 * MIB, Some(to)),
        ]
    );
    // Each add counts what it removed: the last one, one earlier change.
    assert_eq!(q.removed, 1);
    // Moved away and back again, size unchanged: nothing left of it.
    let q = queue(
        &inv,
        &[
            moved("disk5s3", FAT_SIZE, Some(to)),
            moved("disk5s3", FAT_SIZE, Some(FAT_START)),
        ],
    );
    assert!(q.ops.is_empty());
    assert_eq!(q.removed, 1);
}

#[test]
fn a_created_partition_before_a_new_table_leaves_with_it() {
    let inv = image();
    let at = trailing_free_offset();
    let q = queue(
        &inv,
        &[
            create(at, 100 * MIB, NewFs::Exfat, "A"),
            create(at + 200 * MIB, 100 * MIB, NewFs::Fat16, "B"),
            new_table(TableScheme::Mbr),
        ],
    );
    assert_eq!(q.ops, vec![new_table(TableScheme::Mbr)]);
    assert_eq!(q.removed, 2);
}

#[test]
fn renames_replace_each_other_and_go_when_the_name_comes_back() {
    let i = image();
    // A second rename replaces the first.
    let q = queue(&i, &[rename("disk5s2", "One"), rename("disk5s2", "Two")]);
    assert_eq!(q.ops, vec![rename("disk5s2", "Two")]);
    assert_eq!(q.removed, 1);
    // Back to the name it has: nothing is left.
    let q = queue(
        &i,
        &[rename("disk5s2", "One"), rename("disk5s2", "Test exFAT")],
    );
    assert_eq!(q.ops, vec![]);
    // Renames of other partitions stay.
    let q = queue(&i, &[rename("disk5s2", "One"), rename("disk5s3", "TWO")]);
    assert_eq!(q.ops.len(), 2);
    // A format names the partition: an earlier rename goes; a delete takes
    // everything earlier with it.
    let q = queue(
        &i,
        &[
            rename("disk5s2", "One"),
            format("disk5s2", NewFs::Exfat, "X"),
        ],
    );
    assert_eq!(q.ops, vec![format("disk5s2", NewFs::Exfat, "X")]);
    let q = queue(&i, &[rename("disk5s3", "ONE"), delete("disk5s3")]);
    assert_eq!(q.ops, vec![delete("disk5s3")]);
    // A rename after a format stays (it names the new file system).
    let q = queue(
        &i,
        &[format("disk5s2", NewFs::Exfat, "X"), rename("disk5s2", "Y")],
    );
    assert_eq!(q.ops.len(), 2);
}
