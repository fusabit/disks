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
fn a_chain_around_a_new_partition_in_its_freed_space_merges_before_it() {
    let inv = image();
    // Shrink FAT32, put a partition in the space it freed, then grow FAT32
    // into what is left: one resize to the final size, before the new
    // partition (which still fits after it).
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
    assert_eq!(q.ops, vec![ops[2].clone(), ops[1].clone()]);
    assert_eq!(q.removed, 1);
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
    // The merged step stays where the first of them was.
    assert_eq!(
        q.ops,
        vec![
            moved("disk5s3", FAT_SIZE - 30 * MIB, Some(to)),
            format("disk5s2", NewFs::Fat32, "OTHER"),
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

// ---- Resize/Move chains on a Windows USB stick (estimated or exact limits)

use crate::model::PartitionScheme;
use crate::FsKind;

const STICK_START: u64 = 2048 * MIB;
/// Not a whole MiB, as found on a stick (an NTFS resize on Windows rounds
/// a new size down to whole MiB).
const STICK_SIZE: u64 = 1024 * MIB + 3 * 512;
const STICK_ID: &str = "Harddisk3Partition2";

/// A Windows USB stick: exFAT at 1 MiB, free space, then `fs` (2 GiB in,
/// 1 GiB plus 3 sectors), then free space to the end; its limits estimated
/// as the app has them on a physical disk, or exact.
fn win_stick(fs: FsKind, estimated: bool, scheme: PartitionScheme) -> Inventory {
    let mut d = usb_stick();
    d.id = "PhysicalDrive3".into();
    d.device_node = r"\\.\PhysicalDrive3".into();
    d.scheme = scheme;
    let exfat =
        crate::ops::tests::part("Harddisk3Partition1", MIB, 512 * MIB, FsKind::Exfat, "DATA");
    let mut p = crate::ops::tests::part(STICK_ID, STICK_START, STICK_SIZE, fs, "linux");
    p.free_space = Some(900 * MIB);
    p.resize_limits = if estimated {
        crate::probe::estimated_limits(&p)
    } else {
        Some(ResizeLimits {
            min: 150 * MIB,
            max: STICK_SIZE,
            ..Default::default()
        })
    };
    assert_eq!(p.resize_limits.is_some_and(|l| l.estimated), estimated);
    d.partitions = vec![exfat, p];
    d.protection = crate::assess(&d);
    inv(vec![d])
}

fn stick_resize(size: u64, start: Option<u64>) -> Operation {
    Operation::ResizePartition {
        disk: "PhysicalDrive3".into(),
        partition: STICK_ID.into(),
        offset: Some(STICK_START),
        size,
        new_start: start,
    }
}

/// What the app sends for a drag to `(size, start)` from where the queue
/// left the partition (`resizeOp` in main.ts: `offset` is its scanned
/// start, `newStart` only when it differs from where the preview has it).
fn drag(inv: &Inventory, queue: &[Operation], size: u64, start: u64) -> Operation {
    let now = plan(inv, queue, RELEASE).previews[0]
        .resize
        .iter()
        .find(|r| r.partition == STICK_ID)
        .expect("resize info")
        .start;
    stick_resize(size, (start != now).then_some(start))
}

/// Queue the drags one by one, as the app does.
fn drags(inv: &Inventory, steps: &[(u64, u64)]) -> Simplified {
    let mut q = Simplified {
        ops: vec![],
        removed: 0,
        note: None,
    };
    for &(size, start) in steps {
        let op = drag(inv, &q.ops, size, start);
        let full: Vec<Operation> = q.ops.iter().cloned().chain([op.clone()]).collect();
        let p = plan(inv, &full, RELEASE);
        assert!(p.error.is_none(), "{op:?} must plan: {:?}", p.error);
        q = add(inv, &q.ops, op, RELEASE);
    }
    q
}

/// Every stick: ext4 and NTFS, exact and estimated limits, GPT and MBR.
fn sticks() -> Vec<(String, Inventory)> {
    let mut out = Vec::new();
    for fs in [FsKind::Ext4, FsKind::Ntfs] {
        for estimated in [false, true] {
            for scheme in [PartitionScheme::Gpt, PartitionScheme::Mbr] {
                out.push((
                    format!("{fs:?}, estimated {estimated}, {scheme:?}"),
                    win_stick(fs, estimated, scheme.clone()),
                ));
            }
        }
    }
    out
}

#[test]
fn drags_out_and_back_leave_nothing_with_exact_or_estimated_limits() {
    let (s, z) = (STICK_START, STICK_SIZE);
    for (what, inv) in sticks() {
        let cases: [(&str, Vec<(u64, u64)>); 6] = [
            ("end edge in and back", vec![(z - 300 * MIB, s), (z, s)]),
            ("end edge out and back", vec![(z + 300 * MIB, s), (z, s)]),
            (
                "start edge in and back",
                vec![(z - 200 * MIB, s + 200 * MIB), (z, s)],
            ),
            (
                "start edge out and back",
                vec![(z + 300 * MIB, s - 300 * MIB), (z, s)],
            ),
            ("move and move back", vec![(z, s + 500 * MIB), (z, s)]),
            (
                "five drags back to the start",
                vec![
                    (z - 100 * MIB, s),
                    (z - 100 * MIB, s + 300 * MIB),
                    (z + 200 * MIB, s - 200 * MIB),
                    (z, s + 100 * MIB),
                    (z, s),
                ],
            ),
        ];
        for (case, steps) in cases {
            let q = drags(&inv, &steps);
            assert!(q.ops.is_empty(), "{what}, {case}: {:?}", q.ops);
            // The last drag removed the one merged change before it.
            assert_eq!(q.removed, 1, "{what}, {case}");
            assert!(q.note.is_some(), "{what}, {case}");
        }
    }
}

#[test]
fn drags_that_end_elsewhere_become_one_from_the_original_place() {
    let (s, z) = (STICK_START, STICK_SIZE);
    for (what, inv) in sticks() {
        let ntfs = inv.disks[0].partitions[1].fs == FsKind::Ntfs;
        // NTFS on Windows: a new size in whole MiB, as planned.
        let sized = |n: u64| if ntfs { n / MIB * MIB } else { n };
        // Shrink, then grow past the original: one resize to the final size.
        let q = drags(&inv, &[(z - 300 * MIB, s), (z + 400 * MIB, s)]);
        assert_eq!(
            q.ops,
            vec![stick_resize(sized(z + 400 * MIB), None)],
            "{what}"
        );
        // Grow, then shrink below the original.
        let q = drags(&inv, &[(z + 400 * MIB, s), (z - 200 * MIB, s)]);
        assert_eq!(
            q.ops,
            vec![stick_resize(sized(z - 200 * MIB), None)],
            "{what}"
        );
        // Move, shrink at the new place, move again: one move.
        let q = drags(
            &inv,
            &[
                (z, s + 500 * MIB),
                (z - 100 * MIB, s + 500 * MIB),
                (z - 100 * MIB, s + 100 * MIB),
            ],
        );
        assert_eq!(
            q.ops,
            vec![stick_resize(sized(z - 100 * MIB), Some(s + 100 * MIB))],
            "{what}"
        );
    }
}

#[test]
fn a_chain_around_a_new_partition_where_it_was_merges_before_it() {
    let (s, z) = (STICK_START, STICK_SIZE);
    for (what, inv) in sticks() {
        // The partition moves left, a new one goes where it was, then the
        // partition moves a little right: one move to the final place,
        // before the new partition, which still fits after it.
        let first = drag(&inv, &[], z, s - 1100 * MIB);
        let create = Operation::CreatePartition {
            disk: "PhysicalDrive3".into(),
            offset: s,
            size: 100 * MIB,
            fs: NewFs::Exfat,
            name: "NEW".into(),
            start: Some(s),
        };
        let q = queue(&inv, &[first.clone(), create.clone()]);
        assert_eq!(q.ops, vec![first.clone(), create.clone()], "{what}");
        let last = drag(&inv, &q.ops, z, s - 1050 * MIB);
        let ops: Vec<Operation> = q.ops.iter().cloned().chain([last.clone()]).collect();
        assert!(plan(&inv, &ops, RELEASE).error.is_none(), "{what}");
        let q = add(&inv, &q.ops, last.clone(), RELEASE);
        let merged = match (&first, &last) {
            (
                Operation::ResizePartition { offset, .. },
                Operation::ResizePartition {
                    size, new_start, ..
                },
            ) => Operation::ResizePartition {
                disk: "PhysicalDrive3".into(),
                partition: STICK_ID.into(),
                offset: *offset,
                size: *size,
                new_start: *new_start,
            },
            _ => unreachable!(),
        };
        assert_eq!(q.ops, vec![merged, create], "{what}");
        assert_eq!(q.removed, 1, "{what}");
    }
}

#[test]
fn format_rename_and_delete_chains_on_the_stick_still_simplify() {
    for (what, inv) in sticks() {
        let fs = if inv.disks[0].partitions[1].fs == FsKind::Ntfs {
            NewFs::Ntfs
        } else {
            NewFs::Ext4
        };
        let fmt = |name: &str| Operation::FormatPartition {
            disk: "PhysicalDrive3".into(),
            partition: STICK_ID.into(),
            offset: Some(STICK_START),
            fs,
            name: name.into(),
        };
        let ren = |name: &str| Operation::RenamePartition {
            disk: "PhysicalDrive3".into(),
            partition: STICK_ID.into(),
            offset: Some(STICK_START),
            name: name.into(),
        };
        let del = Operation::DeletePartition {
            disk: "PhysicalDrive3".into(),
            partition: STICK_ID.into(),
            offset: Some(STICK_START),
        };
        assert_eq!(
            queue(&inv, &[fmt("a"), fmt("b")]).ops,
            vec![fmt("b")],
            "{what}"
        );
        assert_eq!(
            queue(&inv, &[ren("a"), ren("b")]).ops,
            vec![ren("b")],
            "{what}"
        );
        assert!(
            queue(&inv, &[ren("a"), ren("linux")]).ops.is_empty(),
            "{what}"
        );
        let moved = stick_resize(STICK_SIZE, Some(STICK_START + 300 * MIB));
        assert_eq!(
            queue(&inv, &[moved, ren("a"), del.clone()]).ops,
            vec![del],
            "{what}"
        );
    }
}

// ---- Resize/Move chains with another partition's change between them

const P4: &str = "Harddisk3Partition1";
const P2: &str = "Harddisk3Partition2";

/// A Windows stick: ext4 (about 4.7 GB, not a whole MiB) at 1 MiB, ext2
/// (238 MB) right after it, free space to the end; limits estimated as
/// the app has them on a physical disk (or exact).
fn ext4_ext2(estimated: bool) -> Inventory {
    let mut d = usb_stick();
    d.id = "PhysicalDrive3".into();
    d.device_node = r"\\.\PhysicalDrive3".into();
    d.scheme = PartitionScheme::Gpt;
    let mut ext4 = crate::ops::tests::part(P4, MIB, 4480 * MIB + 1536, FsKind::Ext4, "big");
    ext4.free_space = Some(2400 * MIB);
    let mut ext2 =
        crate::ops::tests::part(P2, MIB + 4480 * MIB + MIB, 227 * MIB, FsKind::Ext2, "small");
    ext2.free_space = Some(150 * MIB);
    for p in [&mut ext4, &mut ext2] {
        p.resize_limits = if estimated {
            crate::probe::estimated_limits(p)
        } else {
            Some(ResizeLimits {
                min: (p.size - p.free_space.unwrap()) + 50 * MIB,
                max: p.size,
                ..Default::default()
            })
        };
    }
    d.partitions = vec![ext4, ext2];
    d.protection = crate::assess(&d);
    inv(vec![d])
}

fn rs(p: &str, offset: u64, size: u64, start: Option<u64>) -> Operation {
    Operation::ResizePartition {
        disk: "PhysicalDrive3".into(),
        partition: p.into(),
        offset: Some(offset),
        size,
        new_start: start,
    }
}

/// Queue each operation as the app does (each must plan first).
fn queue_all(inv: &Inventory, ops: &[Operation]) -> Simplified {
    queue(inv, ops)
}

#[test]
fn ext4_edits_around_an_ext2_move_into_its_freed_space_become_one_before_it() {
    for estimated in [false, true] {
        let inv = ext4_ext2(estimated);
        let e4 = MIB;
        let e2 = MIB + 4481 * MIB;
        // The queue from the report, as the app sends it.
        let ext2_move = rs(P2, e2, 1526 * MIB, Some(e4 + 3240 * MIB));
        let ops = [
            // 1. shrink ext4 from 4.7 GB to 3.2 GB;
            rs(P4, e4, 3052 * MIB, None),
            // 2. move ext2 1.3 GB left and grow it to 1.6 GB, into that space;
            ext2_move.clone(),
            // 3. grow ext4 from 3.2 GB to 3.4 GB;
            rs(P4, e4, 3240 * MIB, None),
            // 4. move ext4 252 MB right and shrink it to 3.1 GB;
            rs(P4, e4, 2956 * MIB, Some(e4 + 240 * MIB)),
            // 5. move ext4 252 MB left and grow it to 3.4 GB.
            rs(P4, e4, 3240 * MIB, Some(e4)),
        ];
        let q = queue_all(&inv, &ops);
        assert_eq!(
            q.ops,
            vec![rs(P4, e4, 3240 * MIB, None), ext2_move],
            "estimated {estimated}"
        );
    }
}

#[test]
fn edits_on_both_edges_around_a_neighbour_using_the_freed_space_become_one() {
    for estimated in [false, true] {
        let inv = ext4_ext2(estimated);
        let e4 = MIB;
        let end4 = e4 + 4480 * MIB + 1536;
        let ext2_move = rs(P2, MIB + 4481 * MIB, 1000 * MIB, Some(e4 + 3400 * MIB));
        let ops = [
            // ext4: start edge in by 300 MiB (end kept: a move).
            rs(P4, e4, end4 - (e4 + 300 * MIB), Some(e4 + 300 * MIB)),
            // ext4: end edge in, to 3000 MiB.
            rs(P4, e4, 3000 * MIB, None),
            // ext2: moves left into the space ext4's end freed, and grows.
            ext2_move.clone(),
            // ext4: start edge back out to where it was (end kept).
            rs(P4, e4, 3300 * MIB, Some(e4)),
            // ext4: end edge out a little, still clear of ext2.
            rs(P4, e4, 3350 * MIB, None),
        ];
        let q = queue_all(&inv, &ops);
        assert_eq!(
            q.ops,
            vec![rs(P4, e4, 3350 * MIB, None), ext2_move],
            "estimated {estimated}"
        );
    }
}

#[test]
fn a_chain_whose_final_place_needs_a_later_change_merges_after_it() {
    for estimated in [false, true] {
        let inv = ext4_ext2(estimated);
        let e4 = MIB;
        let e2 = MIB + 4481 * MIB;
        // ext2 shrinks, ext2... instead: ext4 is deleted-free test: ext2
        // grows left only after ext4 shrank; then ext2 itself shrinks back
        // and moves: its first and last steps can't both go first, since
        // the ext4 shrink must happen before ext2's final place exists.
        let ops = [
            rs(P2, e2, 200 * MIB, None),
            rs(P4, e4, 3052 * MIB, None),
            rs(P2, e2, 200 * MIB, Some(e4 + 3100 * MIB)),
            rs(P2, e2, 300 * MIB, Some(e4 + 3200 * MIB)),
        ];
        let q = queue_all(&inv, &ops);
        // ext2's three steps become one, after the ext4 shrink it needs.
        assert_eq!(
            q.ops,
            vec![
                rs(P4, e4, 3052 * MIB, None),
                rs(P2, e2, 300 * MIB, Some(e4 + 3200 * MIB))
            ],
            "estimated {estimated}"
        );
    }
}

#[test]
fn dragged_back_where_it_was_stays_when_a_later_change_uses_the_freed_space() {
    let inv = ext4_ext2(true);
    let e4 = MIB;
    let e2 = MIB + 4481 * MIB;
    // ext4 shrinks, ext2 moves into the space, ext4 can't go back: the
    // planner refuses the overlap, so the shrink stays with the move.
    let ops = [
        rs(P4, e4, 3052 * MIB, None),
        rs(P2, e2, 227 * MIB, Some(e4 + 3100 * MIB)),
    ];
    let q = queue_all(&inv, &ops);
    assert_eq!(q.ops, ops.to_vec());
    let back = [ops.to_vec(), vec![rs(P4, e4, 4480 * MIB + 1536, None)]].concat();
    assert!(plan(&inv, &back, RELEASE).error.is_some());
}

/// [`ext4_ext2`] with an exFAT (100 MiB) right after ext2.
fn ext4_ext2_exfat(estimated: bool) -> Inventory {
    let mut inv = ext4_ext2(estimated);
    let d = &mut inv.disks[0];
    let f = crate::ops::tests::part(
        "Harddisk3Partition3",
        4709 * MIB,
        100 * MIB,
        FsKind::Exfat,
        "F",
    );
    d.partitions.push(f);
    d.protection = crate::assess(d);
    inv
}

#[test]
fn a_chain_that_fits_neither_before_nor_after_the_changes_between_stays_separate() {
    for estimated in [false, true] {
        let inv = ext4_ext2_exfat(estimated);
        let (e4, e2) = (MIB, 4482 * MIB);
        let ops = [
            // ext2 shrinks, freeing the space before the exFAT.
            rs(P2, e2, 165 * MIB, None),
            // ext4 shrinks, freeing the space before ext2.
            rs(P4, e4, 3052 * MIB, None),
            // The exFAT moves left into what ext2 freed.
            rs(
                "Harddisk3Partition3",
                4709 * MIB,
                100 * MIB,
                Some(4650 * MIB),
            ),
            // ext2 moves left into what ext4 freed.
            rs(P2, e2, 165 * MIB, Some(3100 * MIB)),
        ];
        // Merged first, ext2 would move before ext4 freed that space;
        // merged last, the exFAT would move into ext2's full size.
        let q = queue_all(&inv, &ops);
        assert_eq!(q.ops, ops.to_vec(), "estimated {estimated}");
        assert_eq!(q.removed, 0, "estimated {estimated}");
    }
}
