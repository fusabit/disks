use fusabit_core::{FsKind, Location, PartitionScheme, ProtectionReason};

use super::*;

const SCAN: &str = include_str!("../../tests/fixtures/windows-scan.json");

fn inventory() -> fusabit_core::Inventory {
    build_inventory(&parse_scan(SCAN).unwrap())
}

fn disk(id: &str) -> fusabit_core::Disk {
    inventory().disks.into_iter().find(|d| d.id == id).unwrap()
}

fn system(what: &str) -> ProtectionReason {
    ProtectionReason::SystemVolumeMounted {
        mount_point: what.into(),
    }
}

#[test]
fn disks_are_in_windows_order_with_windows_identifiers() {
    let inv = inventory();
    let ids: Vec<_> = inv.disks.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "PhysicalDrive0",
            "PhysicalDrive1",
            "PhysicalDrive3",
            "PhysicalDrive4",
            "PhysicalDrive5",
            "PhysicalDrive6"
        ]
    );
    let d = &inv.disks[1];
    assert_eq!(d.device_node, "\\\\.\\PhysicalDrive1");
    let parts: Vec<_> = d.partitions.iter().map(|p| p.id.as_str()).collect();
    // By start, never renumbered.
    assert_eq!(
        parts,
        [
            "Harddisk1Partition1",
            "Harddisk1Partition2",
            "Harddisk1Partition3",
            "Harddisk1Partition4"
        ]
    );
    assert!(!inv.details_pending);
}

#[test]
fn file_systems_names_and_mount_points() {
    let d = disk("PhysicalDrive1");
    let kinds: Vec<_> = d.partitions.iter().map(|p| p.fs).collect();
    assert_eq!(
        kinds,
        [
            FsKind::Unknown,
            FsKind::Ntfs,
            FsKind::EfiSystem,
            FsKind::Recovery
        ]
    );
    let c = &d.partitions[1];
    assert_eq!(c.mount_point.as_deref(), Some("C:\\"));
    assert_eq!(c.display_name, "No name");
    assert_eq!(c.free_space, Some(816282484736));
    assert_eq!(c.fs_block_size, Some(4096));
    assert_eq!(c.type_name.as_deref(), Some("Microsoft Basic Data"));
    assert_eq!(c.offset, Some(17825792));
    // Microsoft Reserved: nothing to read; recovery: no letter, not mounted.
    assert!(!d.partitions[0].details_need_admin);
    assert_eq!(d.partitions[3].mount_point, None);
    assert_eq!(d.partitions[3].free_space, None);

    let stick = disk("PhysicalDrive3");
    assert_eq!(stick.partitions[1].fs, FsKind::Exfat);
    assert_eq!(stick.partitions[1].display_name, "STICK");
    // Linux partition: Windows mounts nothing, so only the device tells.
    assert_eq!(stick.partitions[2].fs, FsKind::Unknown);
    assert!(stick.partitions[2].details_need_admin);
    assert_eq!(
        stick.partitions[2].type_name.as_deref(),
        Some("Linux Filesystem")
    );

    let img = disk("PhysicalDrive4");
    assert_eq!(img.partitions[0].fs, FsKind::Fat32);
    // FAT's "NO NAME" is no name.
    assert_eq!(img.partitions[0].display_name, "No name");
    // Windows says only "FAT"; a small one is FAT12. Mounted in a folder.
    assert_eq!(img.partitions[1].fs, FsKind::Fat12);
    assert_eq!(
        img.partitions[1].mount_point.as_deref(),
        Some("C:\\Mounts\\Small\\")
    );
}

#[test]
fn schemes_buses_and_images() {
    assert_eq!(disk("PhysicalDrive0").scheme, PartitionScheme::Mbr);
    assert_eq!(disk("PhysicalDrive1").scheme, PartitionScheme::Gpt);
    assert_eq!(disk("PhysicalDrive5").scheme, PartitionScheme::None);

    let nvme = disk("PhysicalDrive1");
    assert_eq!(nvme.bus.as_deref(), Some("NVMe"));
    assert_eq!(nvme.location, Location::Internal);
    assert!(!nvme.removable);

    let usb = disk("PhysicalDrive3");
    assert_eq!(usb.bus.as_deref(), Some("USB"));
    assert_eq!(usb.location, Location::External);
    assert!(usb.removable && usb.ejectable && !usb.is_virtual);
    assert_eq!(usb.image_path, None);

    // Names instead of numbers (PowerShell may write either).
    let img = disk("PhysicalDrive4");
    assert_eq!(img.scheme, PartitionScheme::Mbr);
    assert_eq!(img.bus.as_deref(), Some("Disk Image"));
    assert!(img.is_virtual);
    assert_eq!(img.location, Location::External);
    assert_eq!(
        img.image_path.as_deref(),
        Some("C:\\Dev\\disks\\scratch\\fusabit-test.vhdx")
    );
}

#[test]
fn the_windows_disk_is_protected_for_every_reason() {
    let d = disk("PhysicalDrive1");
    assert!(d.protection.is_protected);
    assert_eq!(
        d.protection.reasons,
        vec![
            ProtectionReason::BootDisk,
            ProtectionReason::Internal,
            system("System partition Windows starts from"),
            system("Windows recovery partition"),
        ]
    );
}

#[test]
fn internal_and_page_file_disks_are_protected() {
    let d = disk("PhysicalDrive0");
    assert_eq!(
        d.protection.reasons,
        vec![ProtectionReason::Internal, system("D:\\ (page file)")]
    );
}

#[test]
fn external_disks_and_images_are_not_protected() {
    for id in [
        "PhysicalDrive3",
        "PhysicalDrive4",
        "PhysicalDrive5",
        "PhysicalDrive6",
    ] {
        let d = disk(id);
        assert!(!d.protection.is_protected, "{id}: {:?}", d.protection);
    }
}

fn scan_with(f: impl FnOnce(&mut Scan)) -> fusabit_core::Inventory {
    let mut scan = parse_scan(SCAN).unwrap();
    f(&mut scan);
    build_inventory(&scan)
}

fn usb(inv: &fusabit_core::Inventory) -> &fusabit_core::Disk {
    inv.disks.iter().find(|d| d.id == "PhysicalDrive6").unwrap()
}

#[test]
fn an_external_disk_with_anything_windows_needs_is_protected() {
    // Windows running from it.
    let inv = scan_with(|s| s.system_root = Some("H:\\Windows".into()));
    assert_eq!(
        usb(&inv).protection.reasons,
        vec![ProtectionReason::BootDisk]
    );
    let inv = scan_with(|s| s.disks[5].is_boot = Some(true));
    assert_eq!(
        usb(&inv).protection.reasons,
        vec![ProtectionReason::BootDisk]
    );
    // Another Windows installation on it.
    let inv = scan_with(|s| s.windows_installs.push("H:\\".into()));
    assert_eq!(
        usb(&inv).protection.reasons,
        vec![system("H:\\ (a Windows installation)")]
    );
    // Windows was started from its system partition.
    let inv = scan_with(|s| s.partitions.last_mut().unwrap().is_system = Some(true));
    assert_eq!(
        usb(&inv).protection.reasons,
        vec![system("System partition Windows starts from")]
    );
    let inv = scan_with(|s| s.disks[5].is_system = Some(true));
    assert!(usb(&inv).protection.is_protected);
    // A page file on it.
    let inv = scan_with(|s| s.page_files.push("h:\\pagefile.sys".into()));
    assert_eq!(
        usb(&inv).protection.reasons,
        vec![system("H:\\ (page file)")]
    );
    // A Windows recovery partition on it (MBR type 0x27).
    let inv = scan_with(|s| {
        let p = s.partitions.last_mut().unwrap();
        p.gpt_type = None;
        p.mbr_type = Some(0x27);
    });
    assert_eq!(
        usb(&inv).protection.reasons,
        vec![system("Windows recovery partition")]
    );
}

#[test]
fn an_efi_partition_alone_does_not_lock_a_usb_stick() {
    // macOS puts one on every GPT disk it erases.
    let d = disk("PhysicalDrive3");
    assert_eq!(d.partitions[0].fs, FsKind::EfiSystem);
    assert!(!d.protection.is_protected);
}

#[test]
fn unknown_or_virtual_buses_are_protected() {
    let inv = scan_with(|s| s.disks[5].bus_type = None);
    assert_eq!(
        usb(&inv).protection.reasons,
        vec![ProtectionReason::LocationUnknown]
    );
    let inv = scan_with(|s| s.disks[5].bus_type = Some(0.into()));
    assert_eq!(usb(&inv).location, Location::Unknown);
    // A Hyper-V or Storage Spaces disk is not an image file.
    let inv = scan_with(|s| s.disks[5].bus_type = Some(14.into()));
    assert_eq!(usb(&inv).location, Location::Internal);
    assert!(usb(&inv).protection.is_protected);
    assert_ne!(usb(&inv).bus.as_deref(), Some("Disk Image"));
}

#[test]
fn single_values_and_odd_drive_letters_are_accepted() {
    let scan = parse_scan(
        "\u{feff}{\"disks\":{\"Number\":2,\"Size\":100,\"BusType\":7},\
         \"partitions\":{\"DiskNumber\":2,\"PartitionNumber\":1,\"Offset\":0,\"Size\":50,\
         \"DriveLetter\":\"\\u0000\",\"AccessPaths\":null},\"volumes\":null,\"pageFiles\":null}",
    )
    .unwrap();
    let inv = build_inventory(&scan);
    assert_eq!(inv.disks.len(), 1);
    assert_eq!(inv.disks[0].partitions[0].mount_point, None);
    assert!(scan.windows_installs.is_empty());
}

#[test]
fn serialises_for_the_ui() {
    let json = serde_json::to_value(disk("PhysicalDrive3")).unwrap();
    assert_eq!(json["location"], "external");
    assert_eq!(json["partitions"][1]["fs"]["label"], "exFAT");
    assert_eq!(json["partitions"][1]["mountPoint"], "F:\\");
}
