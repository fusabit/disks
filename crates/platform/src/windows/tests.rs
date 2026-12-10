use fusabit_core::{FsKind, Location, PartitionScheme, ProtectionReason};

use super::protect;
use super::*;

const SCAN: &str = include_str!("../../tests/fixtures/windows-scan.json");

fn inventory() -> fusabit_core::Inventory {
    build_inventory(&parse_scan(SCAN).unwrap())
}

fn disk(id: &str) -> fusabit_core::Disk {
    inventory().disks.into_iter().find(|d| d.id == id).unwrap()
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

fn locks(d: &fusabit_core::Disk) -> Vec<Option<&str>> {
    d.partitions.iter().map(|p| p.locked.as_deref()).collect()
}

#[test]
fn the_windows_disk_locks_only_what_windows_needs() {
    let d = disk("PhysicalDrive1");
    // Internal, and Windows runs from it: the disk itself is not locked.
    assert!(!d.protection.is_protected, "{:?}", d.protection);
    assert_eq!(
        locks(&d),
        [
            Some(protect::NEEDED_TO_START),  // Microsoft Reserved
            Some(protect::RUNS_FROM_IT),     // C:
            Some(protect::SYSTEM_PARTITION), // EFI it started from
            Some(protect::NEEDED_TO_START),  // recovery
        ]
    );
    assert_eq!(d.table_locked.as_deref(), Some(protect::TABLE));
}

#[test]
fn page_and_hibernation_files_lock_their_partition_only() {
    let d = disk("PhysicalDrive0");
    assert!(!d.protection.is_protected);
    assert_eq!(locks(&d), [Some(protect::PAGE_FILE)]);
    assert!(d.table_locked.is_some());

    let inv = scan_with(|s| s.hibernation_files.push(r"h:\hiberfil.sys".into()));
    assert_eq!(locks(usb(&inv)), [Some(protect::HIBERNATION)]);
    let inv = scan_with(|s| s.page_files.push(r"H:\swapfile.sys".into()));
    assert_eq!(locks(usb(&inv)), [Some(protect::PAGE_FILE)]);
}

#[test]
fn every_other_disk_and_partition_is_free() {
    for id in [
        "PhysicalDrive3",
        "PhysicalDrive4",
        "PhysicalDrive5",
        "PhysicalDrive6",
    ] {
        let d = disk(id);
        assert!(!d.protection.is_protected, "{id}: {:?}", d.protection);
        assert!(locks(&d).iter().all(Option::is_none), "{id}");
        assert_eq!(d.table_locked, None, "{id}");
    }
    // An internal data disk too.
    let inv = scan_with(|s| s.disks[5].bus_type = Some(17.into()));
    assert_eq!(usb(&inv).location, Location::Internal);
    assert!(!usb(&inv).protection.is_protected);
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
fn windows_on_an_external_disk_locks_its_partitions() {
    let inv = scan_with(|s| s.system_root = Some(r"H:\Windows".into()));
    assert_eq!(locks(usb(&inv)), [Some(protect::RUNS_FROM_IT)]);
    assert!(usb(&inv).table_locked.is_some());
    // The system partition Windows started from, on any disk.
    let inv = scan_with(|s| s.partitions.last_mut().unwrap().is_system = Some(true));
    assert_eq!(locks(usb(&inv)), [Some(protect::SYSTEM_PARTITION)]);
}

#[test]
fn efi_msr_and_recovery_lock_only_on_the_windows_disk() {
    // macOS puts an EFI partition on every GPT stick: free.
    let d = disk("PhysicalDrive3");
    assert_eq!(d.partitions[0].fs, FsKind::EfiSystem);
    assert_eq!(d.partitions[0].locked, None);
    // A recovery partition on another disk: free too.
    let inv = scan_with(|s| {
        let p = s.partitions.last_mut().unwrap();
        p.gpt_type = None;
        p.mbr_type = Some(0x27);
    });
    assert_eq!(locks(usb(&inv)), [None]);
}

#[test]
fn a_boot_disk_without_a_known_windows_partition_is_locked_whole() {
    let inv = scan_with(|s| s.disks[5].is_boot = Some(true));
    assert_eq!(
        usb(&inv).protection.reasons,
        vec![ProtectionReason::BootDisk]
    );
}

#[test]
fn unknown_buses_are_locked_and_virtual_disks_are_internal() {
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
    assert!(scan.hibernation_files.is_empty());
}

#[test]
fn serialises_for_the_ui() {
    let json = serde_json::to_value(disk("PhysicalDrive3")).unwrap();
    assert_eq!(json["location"], "external");
    assert_eq!(json["partitions"][1]["fs"]["label"], "exFAT");
    assert_eq!(json["partitions"][1]["mountPoint"], "F:\\");
}
