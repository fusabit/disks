use super::*;
use crate::protocol::Task;
use fusabit_core::{
    ApfsContainer, ApfsVolume, Disk, FsKind, Location, Partition, PartitionScheme, Protection,
};

const GB: u64 = 1_000_000_000;
const RELEASE: Policy = Policy {
    allow_physical_writes: true,
};
const IMAGES_ONLY: Policy = Policy {
    allow_physical_writes: false,
};

fn part(id: &str, offset: u64, size: u64) -> Partition {
    Partition {
        id: id.into(),
        offset: Some(offset),
        size,
        type_name: Some("Microsoft Basic Data".into()),
        filesystem: Some("ExFAT".into()),
        fs: FsKind::Exfat,
        display_name: "DATA".into(),
        volume_name: Some("DATA".into()),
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

/// A USB stick: external, physical, one exFAT partition.
fn usb(id: &str) -> Disk {
    let mut d = Disk {
        id: id.into(),
        device_node: format!("/dev/{id}"),
        size: 4 * GB,
        media_name: Some("USB Stick".into()),
        scheme: PartitionScheme::Gpt,
        bus: Some("USB".into()),
        location: Location::External,
        is_virtual: false,
        image_path: None,
        removable: true,
        ejectable: true,
        block_size: Some(512),
        partitions: vec![part(&format!("{id}s1"), 1_048_576, GB)],
        protection: Protection::default(),
        table_locked: None,
    };
    d.protection = assess(&d);
    d
}

fn image(id: &str) -> Disk {
    let mut d = usb(id);
    d.bus = Some("Disk Image".into());
    d.is_virtual = true;
    d.media_name = Some("Disk Image".into());
    d.image_path = Some("/x/fusabit-test-disk.dmg".into());
    d
}

fn inv(disks: Vec<Disk>) -> Inventory {
    Inventory {
        disks,
        unattached_containers: vec![],
        details_pending: false,
    }
}

fn delete(disk: &str) -> Operation {
    Operation::DeletePartition {
        disk: disk.into(),
        partition: format!("{disk}s1"),
        offset: None,
    }
}

fn request(disks: &[&str], operations: Vec<Operation>) -> Request {
    Request {
        version: PROTOCOL_VERSION,
        task: Task::Apply,
        disks: disks.iter().map(|d| d.to_string()).collect(),
        operations,
        images_only: false,
    }
}

fn refused(r: Result<Vec<Operation>, String>) -> String {
    r.expect_err("expected the helper to refuse")
}

#[test]
fn accepts_a_usb_stick_and_pins_offsets() {
    let ops = validate(
        &request(&["disk4"], vec![delete("disk4")]),
        &inv(vec![usb("disk4")]),
        RELEASE,
    )
    .unwrap();
    assert_eq!(
        ops,
        vec![Operation::DeletePartition {
            disk: "disk4".into(),
            partition: "disk4s1".into(),
            offset: Some(1_048_576),
        }]
    );
}

#[test]
fn accepts_a_disk_image_in_images_only_mode() {
    validate(
        &request(&["disk5"], vec![delete("disk5")]),
        &inv(vec![image("disk5")]),
        IMAGES_ONLY,
    )
    .unwrap();
}

#[test]
fn refuses_an_internal_disk_even_if_the_scan_says_unprotected() {
    let mut d = usb("disk0");
    d.location = Location::Internal;
    // Whatever protection the scan carries is ignored and assessed again.
    d.protection = Protection::default();
    let e = refused(validate(
        &request(&["disk0"], vec![delete("disk0")]),
        &inv(vec![d]),
        RELEASE,
    ));
    assert_eq!(
        e,
        "disk0 is protected: it is an internal disk. Nothing was changed."
    );
}

#[test]
fn refuses_a_disk_of_unknown_location() {
    let mut d = usb("disk4");
    d.location = Location::Unknown;
    d.protection = Protection::default();
    let e = refused(validate(
        &request(&["disk4"], vec![delete("disk4")]),
        &inv(vec![d]),
        RELEASE,
    ));
    assert!(e.contains("does not say whether it is internal"), "{e}");
    // A Windows disk: Windows' own words, never macOS.
    let mut d = usb("disk4");
    d.location = Location::Unknown;
    d.protection = Protection::default();
    d.device_node = r"\\.\PhysicalDrive4".into();
    let e = refused(validate(
        &request(&["disk4"], vec![delete("disk4")]),
        &inv(vec![d]),
        RELEASE,
    ));
    assert!(
        e.contains("Windows does not say how it is connected") && !e.contains("macOS"),
        "{e}"
    );
}

#[test]
fn refuses_the_boot_disk() {
    let mut d = usb("disk4");
    d.partitions[0].mount_point = Some("/".into());
    d.protection = Protection::default();
    let e = refused(validate(
        &request(&["disk4"], vec![delete("disk4")]),
        &inv(vec![d]),
        RELEASE,
    ));
    assert_eq!(
        e,
        "disk4 is protected: it is the boot disk. Nothing was changed."
    );
}

#[test]
fn refuses_a_disk_with_a_mounted_system_volume() {
    let mut d = usb("disk4");
    d.partitions[0].apfs_container = Some(ApfsContainer {
        id: "disk7".into(),
        size: GB,
        physical_stores: vec!["disk4s1".into()],
        volumes: vec![ApfsVolume {
            id: "disk7s1".into(),
            name: Some("Data".into()),
            mount_point: Some("/System/Volumes/Data".into()),
            capacity_in_use: None,
            os_internal: false,
        }],
    });
    d.protection = Protection::default();
    let e = refused(validate(
        &request(&["disk4"], vec![delete("disk4")]),
        &inv(vec![d]),
        RELEASE,
    ));
    assert!(
        e.contains("mounted system volume (/System/Volumes/Data)"),
        "{e}"
    );
}

#[test]
fn refuses_an_operation_on_a_disk_not_in_the_request() {
    let e = refused(validate(
        &request(&["disk4"], vec![delete("disk4"), delete("disk6")]),
        &inv(vec![usb("disk4"), usb("disk6")]),
        RELEASE,
    ));
    assert_eq!(e, "disk6 is not one of the disks in the request.");
}

#[test]
fn refuses_a_listed_disk_no_operation_needs() {
    let e = refused(validate(
        &request(&["disk4", "disk6"], vec![delete("disk4")]),
        &inv(vec![usb("disk4"), usb("disk6")]),
        RELEASE,
    ));
    assert_eq!(e, "disk6 is in the request, but no operation changes it.");
}

#[test]
fn refuses_device_paths_partitions_and_duplicates() {
    let i = inv(vec![usb("disk4")]);
    for bad in [
        "/dev/disk4",
        "disk4s1",
        "rdisk4",
        "disk",
        "disk4 ",
        "disk0;rm",
    ] {
        let e = refused(validate(
            &request(&[bad], vec![delete("disk4")]),
            &i,
            RELEASE,
        ));
        assert!(e.contains("is not a whole-disk identifier"), "{bad}: {e}");
    }
    let e = refused(validate(
        &request(&["disk4", "disk4"], vec![delete("disk4")]),
        &i,
        RELEASE,
    ));
    assert_eq!(e, "disk4 is named twice.");
}

#[test]
fn refuses_a_disk_that_is_gone() {
    let e = refused(validate(
        &request(&["disk4"], vec![delete("disk4")]),
        &inv(vec![]),
        RELEASE,
    ));
    assert_eq!(e, "disk4 is no longer connected.");
}

#[test]
fn refuses_physical_disks_when_images_only() {
    let e = refused(validate(
        &request(&["disk4"], vec![delete("disk4")]),
        &inv(vec![usb("disk4")]),
        IMAGES_ONLY,
    ));
    assert!(e.contains("FUSABIT_IMAGES_ONLY=1"), "{e}");
}

#[test]
fn images_only_in_the_request_or_environment_only_tightens() {
    let mut r = request(&["disk4"], vec![delete("disk4")]);
    assert!(policy(&r, None).allow_physical_writes);
    assert!(!policy(&r, Some("1")).allow_physical_writes);
    r.images_only = true;
    assert!(!policy(&r, None).allow_physical_writes);
    assert!(!policy(&r, Some("0")).allow_physical_writes);
}

#[test]
fn refuses_what_core_refuses() {
    let e = refused(validate(
        &request(
            &["disk4"],
            vec![Operation::DeletePartition {
                disk: "disk4".into(),
                partition: "disk4s9".into(),
                offset: None,
            }],
        ),
        &inv(vec![usb("disk4")]),
        RELEASE,
    ));
    assert!(e.starts_with("Step 1: "), "{e}");
}

#[test]
fn refuses_other_versions_and_empty_or_huge_requests() {
    let i = inv(vec![usb("disk4")]);
    let mut r = request(&["disk4"], vec![delete("disk4")]);
    r.version = 2;
    assert!(refused(validate(&r, &i, RELEASE)).contains("protocol version"));
    assert_eq!(
        refused(validate(&request(&[], vec![]), &i, RELEASE)),
        "The request has no operations."
    );
    let many = vec![delete("disk4"); MAX_OPERATIONS + 1];
    assert!(refused(validate(&request(&["disk4"], many), &i, RELEASE)).contains("more than"));
}

#[test]
fn request_json_rejects_unknown_fields() {
    let ok = r#"{"version":1,"disks":["disk4"],"operations":[{"kind":"deletePartition","disk":"disk4","partition":"disk4s1"}]}"#;
    serde_json::from_str::<Request>(ok).unwrap();
    let with_command = r#"{"version":1,"disks":["disk4"],"operations":[],"commands":["rm -rf /"]}"#;
    assert!(serde_json::from_str::<Request>(with_command).is_err());
}

fn read_request(disks: &[&str], task: Task) -> Request {
    Request {
        task,
        ..request(disks, vec![])
    }
}

#[test]
fn read_only_requests_name_one_disk_and_no_operations() {
    let i = inv(vec![usb("disk4"), usb("disk5")]);
    let check = |p: Option<&str>| Task::Check {
        partition: p.map(Into::into),
    };
    assert_eq!(
        validate_read(&read_request(&["disk4"], Task::Inspect), &i, true)
            .unwrap()
            .id,
        "disk4"
    );
    assert!(validate_read(&read_request(&["disk4"], check(Some("disk4s1"))), &i, true).is_ok());
    assert!(validate_read(&read_request(&["disk4"], check(None)), &i, true).is_ok());

    let e = |r: Result<&Disk, String>| r.expect_err("expected a refusal");
    assert!(e(validate_read(
        &read_request(&["disk4", "disk5"], Task::Inspect),
        &i,
        true
    ))
    .contains("exactly one"));
    assert!(e(validate_read(&read_request(&[], Task::Inspect), &i, true)).contains("exactly one"));
    assert!(e(validate_read(
        &read_request(&["disk4"], check(Some("disk5s1"))),
        &i,
        true
    ))
    .contains("not a partition"));
    assert!(e(validate_read(
        &read_request(&["disk9"], Task::Inspect),
        &i,
        true
    ))
    .contains("no longer connected"));
    assert!(e(validate_read(
        &read_request(&["/dev/disk4"], Task::Inspect),
        &i,
        true
    ))
    .contains("whole-disk"));
    let with_ops = Request {
        task: Task::Inspect,
        ..request(&["disk4"], vec![delete("disk4")])
    };
    assert!(e(validate_read(&with_ops, &i, true)).contains("no operations"));
    // An Apply request is never taken as read-only, and the other way round.
    assert!(e(validate_read(
        &request(&["disk4"], vec![delete("disk4")]),
        &i,
        true
    ))
    .contains("not read-only"));
    assert!(refused(validate(
        &read_request(&["disk4"], Task::Inspect),
        &i,
        RELEASE
    ))
    .contains("does not apply"));
}

#[test]
fn read_only_requests_never_read_protected_disks_as_root() {
    let mut d = usb("disk0");
    d.location = Location::Internal;
    d.protection = Protection::default();
    let i = inv(vec![d]);
    let check = Task::Check { partition: None };
    assert!(validate_read(&read_request(&["disk0"], Task::Inspect), &i, false).is_err());
    assert!(validate_read(&read_request(&["disk0"], check.clone()), &i, true).is_err());
    // As the user, a protected disk may be checked (macOS decides what it
    // lets the user read).
    assert!(validate_read(&read_request(&["disk0"], check), &i, false).is_ok());
}

#[test]
fn request_json_without_a_task_is_an_apply() {
    let r: Request =
        serde_json::from_str(r#"{"version":1,"disks":["disk4"],"operations":[]}"#).unwrap();
    assert_eq!(r.task, Task::Apply);
    let r: Request = serde_json::from_str(
        r#"{"version":1,"task":{"kind":"check","partition":"disk4s1"},"disks":["disk4"],"operations":[]}"#,
    )
    .unwrap();
    assert_eq!(
        r.task,
        Task::Check {
            partition: Some("disk4s1".into())
        }
    );
    assert!(serde_json::from_str::<Request>(
        r#"{"version":1,"task":{"kind":"format"},"disks":["disk4"],"operations":[]}"#
    )
    .is_err());
}

#[test]
fn an_interrupted_move_is_resumed_or_discarded_only_on_an_unprotected_disk() {
    let mut internal = usb("disk0");
    internal.location = Location::Internal;
    let i = inv(vec![internal, usb("disk4"), image("disk7")]);
    for task in [Task::ResumeMove, Task::DiscardMove] {
        let r = |d: &str| read_request(&[d], task.clone());
        assert!(validate_one_disk_change(&r("disk0"), &i, RELEASE)
            .unwrap_err()
            .contains("protected"));
        assert!(validate_one_disk_change(&r("disk4"), &i, RELEASE).is_ok());
        assert!(validate_one_disk_change(&r("disk4"), &i, IMAGES_ONLY)
            .unwrap_err()
            .contains("disk image"));
        assert!(validate_one_disk_change(&r("disk7"), &i, IMAGES_ONLY).is_ok());
        assert!(validate_one_disk_change(&r("disk9"), &i, RELEASE).is_err());
        // Never through the read-only or the Apply path.
        assert!(validate_read(&r("disk4"), &i, true).is_err());
        assert!(validate(&r("disk4"), &i, RELEASE).is_err());
    }
    assert!(
        validate_one_disk_change(&read_request(&["disk4"], Task::Inspect), &i, RELEASE).is_err()
    );
}

#[cfg(unix)]
#[test]
fn a_move_record_matches_only_its_disk() {
    use crate::moves::MoveRecord;
    let d = image("disk7");
    let rec = MoveRecord {
        disk: "disk4".into(),
        disk_size: d.size,
        scheme: "GPT".into(),
        media_name: d.media_name.clone(),
        image_path: d.image_path.clone(),
        name: "DATA".into(),
        fs: "fat32".into(),
        from: 1_048_576,
        to: 2_097_152,
        len: GB,
        size: GB,
    };
    assert!(rec.matches(&d), "same image under another identifier");
    let mut other = d.clone();
    other.image_path = Some("/x/other.dmg".into());
    assert!(!rec.matches(&other));
    let mut moved = d.clone();
    moved.partitions[0].offset = Some(5 * GB);
    assert!(
        !rec.matches(&moved),
        "the partition is not where the move left it"
    );
    assert!(!rec.matches(&usb("disk7")));
}

#[test]
fn whole_disk_ids_are_macos_or_windows_disks_only() {
    for ok in ["disk4", "PhysicalDrive4"] {
        assert!(is_whole_disk_id(ok), "{ok}");
    }
    for bad in [
        "",
        "disk",
        "PhysicalDrive",
        "disk4s1",
        "PhysicalDrive1x",
        "Harddisk1Partition2",
        "physicaldrive1",
        "disk1234567",
    ] {
        assert!(!is_whole_disk_id(bad), "{bad}");
    }
}

#[test]
fn a_stale_partition_identifier_is_found_again_by_its_start() {
    // Windows renumbered the partitions after an earlier Apply (or the
    // identifier lost its number): the partition starting where the
    // request says is the target; an unknown identifier without a start
    // is still refused.
    let stale = Operation::DeletePartition {
        disk: "disk4".into(),
        partition: "disk4s".into(),
        offset: Some(1_048_576),
    };
    let ops = validate(
        &request(&["disk4"], vec![stale]),
        &inv(vec![usb("disk4")]),
        RELEASE,
    )
    .unwrap();
    assert!(
        matches!(&ops[0], Operation::DeletePartition { partition, .. } if partition == "disk4s1")
    );
    let unknown = Operation::DeletePartition {
        disk: "disk4".into(),
        partition: "disk4s".into(),
        offset: None,
    };
    assert!(refused(validate(
        &request(&["disk4"], vec![unknown]),
        &inv(vec![usb("disk4")]),
        RELEASE
    ))
    .contains("not on this disk"));
}

#[test]
fn mount_and_eject_change_one_unprotected_disk_and_no_locked_partition() {
    let mut internal = usb("disk0");
    internal.location = Location::Internal;
    let mut locked = usb("disk5");
    locked.partitions[0].locked = Some("Windows runs from it".into());
    let i = inv(vec![internal, usb("disk4"), locked, image("disk7")]);
    let first = |d: &Inventory, id: &str| {
        d.disks.iter().find(|x| x.id == id).unwrap().partitions[0]
            .id
            .clone()
    };
    let mount = |p: String| Task::Mount {
        partition: p,
        mount: true,
    };
    let r = |d: &str, t: Task| read_request(&[d], t);
    for task in [mount(first(&i, "disk4")), Task::Eject] {
        assert!(validate_one_disk_change(&r("disk4", task.clone()), &i, RELEASE).is_ok());
        assert!(validate_one_disk_change(&r("disk0", task.clone()), &i, RELEASE).is_err());
        assert!(
            validate_one_disk_change(&r("disk4", task.clone()), &i, IMAGES_ONLY)
                .unwrap_err()
                .contains("disk image")
        );
        assert!(validate(&r("disk4", task.clone()), &i, RELEASE).is_err());
        assert!(validate_read(&r("disk4", task), &i, true).is_err());
    }
    // A partition that is not on the disk, or locked.
    assert!(
        validate_one_disk_change(&r("disk4", mount("disk9s1".into())), &i, RELEASE)
            .unwrap_err()
            .contains("is not on disk4")
    );
    assert!(
        validate_one_disk_change(&r("disk5", mount(first(&i, "disk5"))), &i, RELEASE)
            .unwrap_err()
            .contains("locked")
    );
    assert!(
        validate_one_disk_change(&r("disk5", Task::Eject), &i, RELEASE)
            .unwrap_err()
            .contains("can't be ejected")
    );
    // On the wire.
    let t: Request = serde_json::from_str(
        r#"{"version":1,"task":{"kind":"mount","partition":"disk4s1","mount":false},"disks":["disk4"],"operations":[]}"#,
    )
    .unwrap();
    assert_eq!(
        t.task,
        Task::Mount {
            partition: "disk4s1".into(),
            mount: false
        }
    );
}

#[test]
fn identify_reads_named_unprotected_disks_only() {
    let mut internal = usb("disk0");
    internal.location = Location::Internal;
    internal.protection = Protection::default();
    let i = inv(vec![internal, usb("disk4"), image("disk7")]);
    let ids =
        |r: Result<Vec<&Disk>, String>| r.unwrap().iter().map(|d| d.id.clone()).collect::<Vec<_>>();
    assert_eq!(
        ids(validate_identify(
            &read_request(&["disk4", "disk7"], Task::Identify),
            &i
        )),
        ["disk4", "disk7"]
    );
    let e = |r: Result<Vec<&Disk>, String>| r.expect_err("expected a refusal");
    // Protected (whatever the scan carried: assessed again).
    assert!(e(validate_identify(
        &read_request(&["disk4", "disk0"], Task::Identify),
        &i
    ))
    .contains("protected"));
    assert!(e(validate_identify(&read_request(&[], Task::Identify), &i)).contains("1 to"));
    assert!(e(validate_identify(
        &read_request(&["disk4", "disk4"], Task::Identify),
        &i
    ))
    .contains("twice"));
    assert!(e(validate_identify(
        &read_request(&["disk9"], Task::Identify),
        &i
    ))
    .contains("no longer connected"));
    assert!(e(validate_identify(
        &read_request(&["/dev/disk4"], Task::Identify),
        &i
    ))
    .contains("not a whole-disk"));
    // Never with operations, never another task, never another version.
    assert!(e(validate_identify(
        &request(&["disk4"], vec![delete("disk4")]),
        &i
    ))
    .contains("not an identification"));
    let mut with_ops = read_request(&["disk4"], Task::Identify);
    with_ops.operations = vec![delete("disk4")];
    assert!(e(validate_identify(&with_ops, &i)).contains("no operations"));
    let mut old = read_request(&["disk4"], Task::Identify);
    old.version += 1;
    assert!(e(validate_identify(&old, &i)).contains("protocol version"));
    let many: Vec<String> = (0..65).map(|n| format!("disk{n}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert!(e(validate_identify(&read_request(&many, Task::Identify), &i)).contains("1 to"));
    // And it is never mistaken for a change or another read.
    assert!(!Task::Identify.changes_one_disk());
    assert!(validate_read(&read_request(&["disk4"], Task::Identify), &i, true).is_err());
}

#[test]
fn an_identify_request_parses_and_unknown_request_fields_are_refused() {
    let r: Request = serde_json::from_str(
        r#"{"version":1,"task":{"kind":"identify"},"disks":["PhysicalDrive2"],"operations":[]}"#,
    )
    .unwrap();
    assert_eq!(r.task, Task::Identify);
    assert!(serde_json::from_str::<Request>(
        r#"{"version":1,"task":{"kind":"identify"},"disks":["PhysicalDrive2"],"operations":[],"path":"C:\\"}"#
    )
    .is_err());
}
