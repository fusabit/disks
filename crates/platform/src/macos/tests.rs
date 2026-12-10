use std::collections::HashMap;

use fusabit_core::{Location, PartitionScheme, ProtectionReason};

use super::*;

const LIST: &[u8] = include_bytes!("../../tests/fixtures/list.plist");

macro_rules! info_fixtures {
    ($($id:literal),* $(,)?) => {
        [$(($id, include_bytes!(concat!("../../tests/fixtures/info/", $id, ".plist")) as &[u8])),*]
    };
}

const INFOS: [(&str, &[u8]); 10] = info_fixtures!(
    "disk0", "disk0s1", "disk0s2", "disk4", "disk4s1", "disk4s2", "disk4s3", "disk5", "disk5s1",
    "disk6",
);

fn all_infos() -> HashMap<String, DiskutilInfo> {
    INFOS
        .iter()
        .map(|(id, bytes)| (id.to_string(), parse_info(bytes).expect(id)))
        .collect()
}

fn fixture_inventory() -> fusabit_core::Inventory {
    build_inventory(&parse_list(LIST).unwrap(), &all_infos(), &HashMap::new())
}

#[test]
fn parses_list_plist() {
    let list = parse_list(LIST).unwrap();
    assert_eq!(
        list.whole_disks,
        ["disk0", "disk1", "disk3", "disk4", "disk5", "disk6"]
    );
    assert_eq!(list.all_disks_and_partitions.len(), 6);
    let disk4 = &list.all_disks_and_partitions[3];
    assert_eq!(disk4.device_identifier, "disk4");
    assert_eq!(disk4.size, 1_000_204_886_016);
    assert_eq!(disk4.partitions.len(), 3);
    assert_eq!(
        disk4.partitions[1].mount_point.as_deref(),
        Some("/Volumes/BACKUP")
    );
    let disk3 = &list.all_disks_and_partitions[2];
    assert!(disk3.is_apfs_container());
    assert_eq!(disk3.apfs_volumes.len(), 4);
}

#[test]
fn parses_info_plist_and_ignores_unknown_keys() {
    let infos = all_infos();
    let d0 = &infos["disk0"];
    assert_eq!(d0.internal, Some(true));
    assert_eq!(d0.bus_protocol.as_deref(), Some("Apple Fabric"));
    assert_eq!(d0.device_block_size, Some(4096));
    let s2 = &infos["disk4s2"];
    assert_eq!(s2.filesystem_user_visible_name.as_deref(), Some("ExFAT"));
    assert_eq!(s2.mount_point.as_deref(), Some("/Volumes/BACKUP"));
}

#[test]
fn rejects_garbage() {
    assert!(parse_list(b"not a plist").is_err());
    assert!(parse_info(b"<plist version=\"1.0\"><array/></plist>").is_err());
}

#[test]
fn ids_needing_info_skips_apfs_containers() {
    let ids = ids_needing_info(&parse_list(LIST).unwrap());
    assert_eq!(
        ids,
        [
            "disk0", "disk0s1", "disk0s2", "disk4", "disk4s1", "disk4s2", "disk4s3", "disk5",
            "disk5s1", "disk6"
        ]
    );
}

#[test]
fn lists_only_physical_whole_disks_at_top_level() {
    let inv = fixture_inventory();
    let ids: Vec<_> = inv.disks.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(ids, ["disk0", "disk4", "disk5", "disk6"]);
    assert!(inv.unattached_containers.is_empty());
}

#[test]
fn internal_boot_disk_has_apfs_containers_and_is_protected() {
    let inv = fixture_inventory();
    let d0 = &inv.disks[0];
    assert_eq!(d0.scheme, PartitionScheme::Gpt);
    assert_eq!(d0.location, Location::Internal);
    assert_eq!(d0.media_name.as_deref(), Some("APPLE SSD AP0512Z"));
    assert_eq!(d0.partitions.len(), 2);

    let main = &d0.partitions[1];
    assert_eq!(main.filesystem.as_deref(), Some("APFS"));
    let c = main.apfs_container.as_ref().unwrap();
    assert_eq!(c.id, "disk3");
    // The sealed snapshot disk3s1s1 is folded into Macintosh HD.
    let names: Vec<_> = c
        .volumes
        .iter()
        .map(|v| v.name.as_deref().unwrap())
        .collect();
    assert_eq!(names, ["Macintosh HD", "Preboot", "Data"]);
    assert_eq!(c.volumes[0].mount_point.as_deref(), Some("/"));

    assert!(d0.protection.is_protected);
    assert_eq!(d0.protection.reasons[0], ProtectionReason::BootDisk);
    assert!(d0.protection.reasons.contains(&ProtectionReason::Internal));
    assert!(d0
        .protection
        .reasons
        .contains(&ProtectionReason::SystemVolumeMounted {
            mount_point: "/System/Volumes/Data".into()
        }));
}

#[test]
fn external_usb_disk_is_described_and_not_protected() {
    let inv = fixture_inventory();
    let d4 = &inv.disks[1];
    assert_eq!(d4.device_node, "/dev/disk4");
    assert_eq!(d4.location, Location::External);
    assert_eq!(d4.bus.as_deref(), Some("USB"));
    assert_eq!(d4.block_size, Some(512));
    assert!(!d4.is_virtual);
    assert!(!d4.protection.is_protected, "{:?}", d4.protection);

    let p: Vec<_> = d4
        .partitions
        .iter()
        .map(|p| {
            (
                p.id.as_str(),
                p.type_name.as_deref(),
                p.filesystem.as_deref(),
                p.volume_name.as_deref(),
                p.mount_point.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        p,
        [
            (
                "disk4s1",
                Some("EFI"),
                Some("MS-DOS FAT32"),
                Some("EFI"),
                None
            ),
            (
                "disk4s2",
                Some("Microsoft Basic Data"),
                Some("ExFAT"),
                Some("BACKUP"),
                Some("/Volumes/BACKUP")
            ),
            ("disk4s3", Some("Linux Filesystem"), None, None, None),
        ]
    );
    assert_eq!(
        d4.unpartitioned_bytes(),
        1_000_204_886_016 - 209_715_200 - 600_000_000_000 - 399_790_088_192
    );
}

#[test]
fn mbr_stick_and_blank_disk_image() {
    let inv = fixture_inventory();
    let d5 = &inv.disks[2];
    assert_eq!(d5.scheme, PartitionScheme::Mbr);
    assert!(d5.removable);
    assert_eq!(d5.partitions[0].filesystem.as_deref(), Some("MS-DOS FAT32"));

    let d6 = &inv.disks[3];
    assert_eq!(d6.scheme, PartitionScheme::None);
    assert!(d6.is_virtual);
    assert!(d6.partitions.is_empty());
    assert!(!d6.protection.is_protected);
}

#[test]
fn an_empty_gpt_is_named_by_diskutil_info() {
    // `diskutil list` gives an empty Content for a GPT without partitions.
    let mut list = parse_list(LIST).unwrap();
    let entry = list
        .all_disks_and_partitions
        .iter_mut()
        .find(|e| e.device_identifier == "disk6")
        .unwrap();
    entry.content = Some(String::new());
    let mut infos = all_infos();
    infos.get_mut("disk6").unwrap().content = Some("GUID_partition_scheme".into());
    let inv = build_inventory(&list, &infos, &HashMap::new());
    let d6 = inv.disks.iter().find(|d| d.id == "disk6").unwrap();
    assert_eq!(d6.scheme, PartitionScheme::Gpt);
    assert!(d6.partitions.is_empty());
}

#[test]
fn missing_info_makes_disk_protected() {
    let mut infos = all_infos();
    infos.remove("disk4");
    let inv = build_inventory(&parse_list(LIST).unwrap(), &infos, &HashMap::new());
    let d4 = &inv.disks[1];
    assert_eq!(d4.location, Location::Unknown);
    assert_eq!(d4.device_node, "/dev/disk4");
    assert!(d4.protection.is_protected);
    assert_eq!(d4.protection.reasons, [ProtectionReason::LocationUnknown]);
}

#[test]
fn container_without_listed_store_is_kept() {
    let mut list = parse_list(LIST).unwrap();
    list.all_disks_and_partitions[1].apfs_physical_stores[0].device_identifier = "disk99s2".into();
    let inv = build_inventory(&list, &all_infos(), &HashMap::new());
    assert_eq!(inv.unattached_containers.len(), 1);
    assert_eq!(inv.unattached_containers[0].id, "disk1");
    assert!(inv.disks[0].partitions[0].apfs_container.is_none());
}

#[test]
fn whole_disk_file_system_becomes_single_partition() {
    let list = br#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>AllDisksAndPartitions</key><array><dict>
  <key>Content</key><string>Windows_FAT_32</string>
  <key>DeviceIdentifier</key><string>disk7</string>
  <key>MountPoint</key><string>/Volumes/OLDSTICK</string>
  <key>Size</key><integer>2000000000</integer>
  <key>VolumeName</key><string>OLDSTICK</string>
</dict></array>
<key>WholeDisks</key><array><string>disk7</string></array>
</dict></plist>"#;
    let inv = build_inventory(&parse_list(list).unwrap(), &HashMap::new(), &HashMap::new());
    let d = &inv.disks[0];
    assert_eq!(d.scheme, PartitionScheme::None);
    assert_eq!(d.partitions.len(), 1);
    assert_eq!(d.partitions[0].id, "disk7");
    assert_eq!(
        d.partitions[0].mount_point.as_deref(),
        Some("/Volumes/OLDSTICK")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn device_id_validation() {
    for ok in ["disk0", "disk4s2", "disk3s1s1", "disk12s10"] {
        assert!(is_valid_device_id(ok), "{ok}");
    }
    for bad in [
        "",
        "disk",
        "disks1",
        "disk1s",
        "/dev/disk1",
        "disk1 ",
        "disk1;rm",
        "-plist",
        "rdisk1",
        "disk1s1x",
        "eraseDisk",
    ] {
        assert!(!is_valid_device_id(bad), "{bad}");
    }
}

#[test]
fn free_space_only_for_mounted_file_systems() {
    let inv = fixture_inventory();
    let d4 = &inv.disks[1];
    // Mounted exFAT volume: diskutil's FreeSpace is used.
    assert_eq!(d4.partitions[1].free_space, Some(412_000_000_000));
    assert_eq!(
        d4.partitions[1].used_space(),
        Some(600_000_000_000 - 412_000_000_000)
    );
    // Unmounted EFI and Linux partitions report 0, which means "unknown".
    assert_eq!(d4.partitions[0].free_space, None);
    assert_eq!(d4.partitions[2].free_space, None);
    // APFS partitions: usage comes from the container's volumes instead.
    let d0 = &inv.disks[0];
    assert_eq!(d0.partitions[1].free_space, None);
    let c = d0.partitions[1].apfs_container.as_ref().unwrap();
    assert_eq!(
        c.used_space(),
        12_000_000_000 + 8_000_000_000 + 150_000_000_000
    );
}

#[test]
fn free_space_ignored_when_info_says_mounted_elsewhere_but_list_does_not() {
    // Mount point missing everywhere -> no free space even if info has one.
    let mut infos = all_infos();
    infos.get_mut("disk4s3").unwrap().free_space = Some(123);
    let inv = build_inventory(&parse_list(LIST).unwrap(), &infos, &HashMap::new());
    assert_eq!(inv.disks[1].partitions[2].free_space, None);
}

#[test]
fn partitions_get_neutral_kinds_and_display_names() {
    use fusabit_core::FsKind;
    let inv = fixture_inventory();
    let got: Vec<(&str, FsKind, &str)> = inv
        .disks
        .iter()
        .flat_map(|d| d.partitions.iter())
        .map(|p| (p.id.as_str(), p.fs, p.display_name.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            // APFS: the name of its first volume that is not macOS's own
            // (only macOS's own in the iSC container: the first one).
            ("disk0s1", FsKind::Apfs, "iSCPreboot"),
            ("disk0s2", FsKind::Apfs, "Macintosh HD"),
            ("disk4s1", FsKind::EfiSystem, "EFI"),
            ("disk4s2", FsKind::Exfat, "BACKUP"),
            // No name, whatever the file system.
            ("disk4s3", FsKind::Unknown, "No name"),
            ("disk5s1", FsKind::Fat32, "STICK"),
        ]
    );
}

#[test]
fn hdiutil_info_maps_whole_disks_to_image_files() {
    let info =
        parse_hdiutil_info(include_bytes!("../../tests/fixtures/hdiutil-info.plist")).unwrap();
    let paths = info.image_paths();
    assert_eq!(
        paths.len(),
        1,
        "slices and images without a path are skipped"
    );
    assert_eq!(
        paths["disk5"],
        "/Users/someone/scratch/fusabit-test-disk.dmg"
    );

    let mut images = HashMap::new();
    images.insert("disk6".to_string(), "/tmp/x.dmg".to_string());
    let inv = build_inventory(&parse_list(LIST).unwrap(), &all_infos(), &images);
    let blank = inv.disks.iter().find(|d| d.id == "disk6").unwrap();
    assert_eq!(blank.image_path.as_deref(), Some("/tmp/x.dmg"));
}

#[test]
fn layout_without_details_protects_every_disk() {
    // What discover_quick() builds: list only, no `diskutil info`.
    let inv = build_inventory(&parse_list(LIST).unwrap(), &HashMap::new(), &HashMap::new());
    assert!(!inv.disks.is_empty());
    for d in &inv.disks {
        assert!(
            d.protection.is_protected,
            "{} must be locked without details",
            d.id
        );
        assert_eq!(d.location, Location::Unknown);
    }
}

#[test]
fn the_kernel_mount_table_decides_what_is_mounted() {
    let mut inv = fixture_inventory();
    let find = |inv: &fusabit_core::Inventory, id: &str| {
        inv.disks
            .iter()
            .flat_map(|d| d.partitions.iter())
            .find(|p| p.id == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(
        find(&inv, "disk4s2").mount_point.as_deref(),
        Some("/Volumes/BACKUP")
    );
    let table = vec![
        // An exFAT volume diskutil did not report mounted, and the root
        // volume, mounted from a snapshot of disk3s1.
        (
            "/dev/disk4s3".to_string(),
            "/Volumes/Linux?".to_string(),
            1000,
            512,
        ),
        ("/dev/disk3s1s1".to_string(), "/".to_string(), 0, 4096),
        (
            "/dev/disk40s1".to_string(),
            "/Volumes/Other".to_string(),
            0,
            4096,
        ),
    ];
    apply_mount_table(&mut inv, &table);
    // Not in the table: not mounted, whatever diskutil said.
    assert_eq!(find(&inv, "disk4s2").mount_point, None);
    let s3 = find(&inv, "disk4s3");
    assert_eq!(s3.mount_point.as_deref(), Some("/Volumes/Linux?"));
    assert_eq!(s3.free_space, Some(1000));
    assert_eq!(s3.fs_block_size, Some(512));
    let root = inv
        .disks
        .iter()
        .flat_map(|d| d.partitions.iter())
        .filter_map(|p| p.apfs_container.as_ref())
        .flat_map(|c| c.volumes.iter())
        .find(|v| v.id == "disk3s1")
        .unwrap();
    assert_eq!(root.mount_point.as_deref(), Some("/"));
}

#[test]
fn an_empty_table_is_what_diskutil_info_says() {
    // A GPT just written on a disk image, listed by `diskutil list` as
    // "Apple_partition_scheme".
    let mut list = parse_list(LIST).unwrap();
    let entry = list
        .all_disks_and_partitions
        .iter_mut()
        .find(|d| d.device_identifier == "disk5")
        .unwrap();
    entry.partitions.clear();
    entry.content = Some("Apple_partition_scheme".into());
    let mut infos = all_infos();
    infos.get_mut("disk5").unwrap().content = Some("GUID_partition_scheme".into());
    let inv = build_inventory(&list, &infos, &HashMap::new());
    let d = inv.disks.iter().find(|d| d.id == "disk5").unwrap();
    assert_eq!(d.scheme, PartitionScheme::Gpt);
    assert!(d.partitions.is_empty());
}
