use super::*;
use crate::model::ResizeLimits;
use crate::ops::tests::{
    create, delete, format, image_with_limits, inv, new_table, resize, trailing_free_offset,
    RELEASE,
};
use crate::ops::{NewFs, TableScheme};
use crate::units::MIB;

/// The test image with FAT32 (disk5s3) readable, so it can move and resize.
fn image() -> Inventory {
    let mut d = image_with_limits();
    d.partitions[2].resize_limits = Some(ResizeLimits {
        min: 20 * MIB,
        max: 2 << 40,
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
