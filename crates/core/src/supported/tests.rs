use super::*;
use crate::ops::tests::{delete, inv, test_image, RELEASE};
use crate::ops::{plan, ResizeInfo};
use crate::units::MIB;

/// (fs, format, rename, resize, move, mount, check) for every kind.
const TABLE: [(FsKind, bool, bool, bool, bool, bool, bool); 17] = [
    (FsKind::Apfs, true, true, true, false, true, true),
    (FsKind::HfsPlus, true, true, true, true, true, true),
    (FsKind::Ntfs, true, true, true, true, true, true),
    (FsKind::Exfat, true, true, false, true, true, true),
    (FsKind::Fat32, true, true, true, true, true, true),
    (FsKind::Fat16, true, true, true, true, true, true),
    (FsKind::Fat12, true, true, false, false, true, true),
    (FsKind::Ext2, true, true, true, true, false, true),
    (FsKind::Ext3, true, true, true, true, false, true),
    (FsKind::Ext4, true, true, true, true, false, true),
    (FsKind::Btrfs, true, false, false, false, false, false),
    (FsKind::Xfs, true, false, false, false, false, false),
    (FsKind::LinuxSwap, true, false, false, false, false, false),
    (FsKind::EfiSystem, false, false, false, false, true, true),
    (FsKind::Recovery, false, false, false, false, true, true),
    (FsKind::Unallocated, false, false, false, false, false, false),
    (FsKind::Unknown, true, false, false, false, false, false),
];

#[test]
fn every_file_system_supports_what_its_tools_can_do() {
    assert_eq!(TABLE.len(), FsKind::ALL.len());
    for (fs, format, rename, resize, move_, mount, check) in TABLE {
        let s = supported(fs, false);
        assert_eq!(
            s,
            Supported {
                format,
                rename,
                resize,
                move_,
                mount,
                check
            },
            "{fs:?}"
        );
        // Agrees with the rules that refuse the operation itself.
        assert_eq!(s.rename, crate::ops::rename_check(fs, "A").is_ok(), "{fs:?}");
        assert_eq!(s.mount, fs.mountable(), "{fs:?}");
        assert_eq!(s.check, crate::check::can_verify(fs), "{fs:?}");
        // Reading as root changes nothing for a known file system.
        if fs != FsKind::Unknown {
            assert_eq!(supported(fs, true), s, "{fs:?}");
        }
    }
}

#[test]
fn an_unread_unknown_partition_is_read_first() {
    let s = supported(FsKind::Unknown, true);
    assert!(s.rename && s.resize && s.move_ && s.check && s.format);
    assert!(!s.mount);
}

fn info(start: u64, current: u64, min_start: u64, max_end: u64) -> ResizeInfo {
    ResizeInfo {
        partition: "disk9s2".into(),
        current,
        min: current,
        max: current,
        reason: None,
        start,
        min_start,
        max_end,
        edge_min_start: start,
        edge_max_start: start,
        move_reason: None,
        needs_admin: false,
        supports: Supported::default(),
        size_action: None,
    }
}

#[test]
fn size_action_for_every_file_system() {
    let room = info(100 * MIB, 100 * MIB, 50 * MIB, 300 * MIB);
    let full = info(100 * MIB, 100 * MIB, 100 * MIB, 200 * MIB);
    for fs in FsKind::ALL {
        let s = supported(fs, false);
        let want = |has_room: bool| {
            if s.resize {
                Some(SizeAction::Resize)
            } else if fs == FsKind::Exfat && has_room {
                Some(SizeAction::Move)
            } else {
                None
            }
        };
        assert_eq!(size_action(s, &room), want(true), "{fs:?}");
        assert_eq!(size_action(s, &full), want(false), "{fs:?}");
    }
}

#[test]
fn exfat_moves_only_with_free_space_next_to_it_and_where_it_can_move() {
    let s = supported(FsKind::Exfat, false);
    assert_eq!(size_action(s, &info(100 * MIB, 10 * MIB, 100 * MIB, 110 * MIB)), None);
    assert_eq!(
        size_action(s, &info(100 * MIB, 10 * MIB, 99 * MIB, 110 * MIB)),
        Some(SizeAction::Move)
    );
    assert_eq!(
        size_action(s, &info(100 * MIB, 10 * MIB, 100 * MIB, 111 * MIB)),
        Some(SizeAction::Move)
    );
    let mut logical = info(100 * MIB, 10 * MIB, 50 * MIB, 200 * MIB);
    logical.move_reason = Some("Partitions inside an extended partition can't be moved yet.".into());
    assert_eq!(size_action(s, &logical), None);
}

#[test]
fn the_plan_gives_every_partition_its_supported_operations() {
    let i = inv(vec![test_image()]);
    let of = |p: &crate::ops::Plan, id: &str| {
        p.previews[0]
            .resize
            .iter()
            .find(|r| r.partition == id)
            .cloned()
            .unwrap()
    };
    let now = plan(&i, &[], RELEASE);
    // APFS resizes, exFAT between two partitions offers nothing, FAT32 resizes.
    assert_eq!(of(&now, "disk5s1").size_action, Some(SizeAction::Resize));
    assert_eq!(of(&now, "disk5s1").supports, supported(FsKind::Apfs, false));
    assert_eq!(of(&now, "disk5s2").size_action, None);
    assert_eq!(of(&now, "disk5s2").supports, supported(FsKind::Exfat, false));
    assert_eq!(of(&now, "disk5s3").size_action, Some(SizeAction::Resize));
    // Free space after exFAT once FAT32 is deleted: it can move.
    let after = plan(&i, &[delete("disk5s3")], RELEASE);
    assert_eq!(after.error, None);
    assert_eq!(of(&after, "disk5s2").size_action, Some(SizeAction::Move));
}
