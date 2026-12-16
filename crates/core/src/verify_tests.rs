use super::*;
use crate::model::{Inventory, Location, PartitionScheme};
use crate::ops::{plan, NewFs, Operation, Policy, TableScheme};
use crate::safety::{assess, Protection};

const SIZE: u64 = 7_807_696_896; // the 8 GB USB stick of the bug report
const POLICY: Policy = Policy {
    allow_physical_writes: true,
};

fn part(id: &str, offset: u64, size: u64, ty: &str, fs: FsKind) -> Partition {
    Partition {
        id: id.into(),
        offset: Some(offset),
        size,
        type_name: Some(ty.into()),
        filesystem: None,
        fs,
        display_name: String::new(),
        volume_name: None,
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

fn disk(scheme: PartitionScheme, parts: Vec<Partition>) -> Disk {
    let mut d = Disk {
        id: "disk4".into(),
        device_node: "/dev/disk4".into(),
        size: SIZE,
        media_name: Some("Stick".into()),
        scheme,
        bus: Some("USB".into()),
        location: Location::External,
        is_virtual: false,
        image_path: None,
        removable: true,
        ejectable: true,
        block_size: Some(512),
        partitions: parts,
        protection: Protection::default(),
        table_locked: None,
    };
    d.protection = assess(&d);
    d
}

/// The preview of `op` on `before`.
fn expected(before: &Disk, op: Operation) -> DiskPreview {
    let inv = Inventory {
        disks: vec![before.clone()],
        unattached_containers: vec![],
        details_pending: false,
    };
    let p = plan(&inv, &[op], POLICY);
    assert_eq!(p.error, None);
    p.previews.into_iter().next().unwrap()
}

fn fill(before: &Disk, fs: NewFs) -> (DiskPreview, u64, u64) {
    let free = crate::ops::current_layout(before).regions[0].clone();
    let size = crate::ops::max_new_partition_size(free.offset, free.size);
    let e = expected(
        before,
        Operation::CreatePartition {
            disk: "disk4".into(),
            offset: free.offset,
            size,
            fs,
            name: String::new(),
            start: None,
        },
    );
    (e, MIB, size)
}

const READ_NTFS: RealFs = &|_| Some(Some(FsKind::Ntfs));
const READ_NOTHING: RealFs = &|_| Some(None);
const UNREADABLE: RealFs = &|_| None;

#[test]
fn a_new_partition_must_hold_the_planned_file_system() {
    // The bug report: the entry is right, macOS still says "no file
    // system" (it looked before mkntfs ran), the bytes say NTFS.
    let before = disk(PartitionScheme::Gpt, vec![]);
    let (e, start, size) = fill(&before, NewFs::Ntfs);
    let after = disk(
        PartitionScheme::Gpt,
        vec![part(
            "disk4s1",
            start,
            size,
            "Microsoft Basic Data",
            FsKind::Unknown,
        )],
    );
    assert_eq!(verify_step(&e, &before, &after, READ_NTFS), Ok(()));
    assert_eq!(
        verify_step(&e, &before, &after, READ_NOTHING).unwrap_err(),
        "the partition at 1.0 MB holds no file system that can be recognised (NTFS planned)"
    );
    // Unreadable: macOS's word, which here is not NTFS.
    assert_eq!(
        verify_step(&e, &before, &after, UNREADABLE).unwrap_err(),
        "the partition at 1.0 MB holds Unknown instead of NTFS"
    );
    // Wrong partition type.
    let linux = disk(
        PartitionScheme::Gpt,
        vec![part(
            "disk4s1",
            start,
            size,
            "Linux Filesystem",
            FsKind::Ntfs,
        )],
    );
    assert!(verify_step(&e, &before, &linux, READ_NTFS)
        .unwrap_err()
        .contains("partition type “Linux Filesystem”"));
}

#[test]
fn start_size_and_extra_partitions_must_match_the_preview() {
    let before = disk(PartitionScheme::Gpt, vec![]);
    let (e, start, size) = fill(&before, NewFs::Ntfs);
    let p = |off, sz| part("disk4s1", off, sz, "Microsoft Basic Data", FsKind::Ntfs);
    let moved = disk(PartitionScheme::Gpt, vec![p(start + MIB, size - MIB)]);
    assert!(verify_step(&e, &before, &moved, READ_NTFS)
        .unwrap_err()
        .starts_with("there is no partition at 1.0 MB"));
    let small = disk(PartitionScheme::Gpt, vec![p(start, size - 2 * MIB)]);
    assert!(verify_step(&e, &before, &small, READ_NTFS)
        .unwrap_err()
        .contains("instead of"));
    // What diskutil eraseDisk did: an EFI System partition nobody asked for.
    let table = expected(
        &disk(
            PartitionScheme::Gpt,
            vec![part(
                "disk4s1",
                20_480,
                209_715_200,
                "EFI",
                FsKind::EfiSystem,
            )],
        ),
        Operation::NewPartitionTable {
            disk: "disk4".into(),
            scheme: TableScheme::Gpt,
        },
    );
    let with_efi = disk(
        PartitionScheme::Gpt,
        vec![part(
            "disk4s1",
            20_480,
            209_715_200,
            "EFI",
            FsKind::EfiSystem,
        )],
    );
    let empty = disk(PartitionScheme::Gpt, vec![]);
    assert_eq!(verify_step(&table, &with_efi, &empty, READ_NTFS), Ok(()));
    assert_eq!(
        verify_step(&table, &with_efi, &with_efi, READ_NTFS).unwrap_err(),
        "the partition at 20.5 KB is still there"
    );
    let efi_new = disk(
        PartitionScheme::Gpt,
        vec![part(
            "disk4s1",
            20_480,
            209_715_200,
            "EFI",
            FsKind::EfiSystem,
        )],
    );
    assert!(verify_step(&table, &empty, &efi_new, READ_NTFS)
        .unwrap_err()
        .contains("was not planned"));
}

#[test]
fn the_table_type_must_match() {
    let before = disk(PartitionScheme::Gpt, vec![]);
    let mbr = expected(
        &before,
        Operation::NewPartitionTable {
            disk: "disk4".into(),
            scheme: TableScheme::Mbr,
        },
    );
    assert_eq!(
        verify_step(
            &mbr,
            &before,
            &disk(PartitionScheme::None, vec![]),
            READ_NTFS
        )
        .unwrap_err(),
        "disk4 has no partition table instead of an MBR partition table"
    );
    assert_eq!(
        verify_step(
            &mbr,
            &before,
            &disk(PartitionScheme::Mbr, vec![]),
            READ_NTFS
        ),
        Ok(())
    );
}

#[test]
fn formats_and_resizes_keep_or_change_the_file_system_as_planned() {
    let before = disk(
        PartitionScheme::Gpt,
        vec![part(
            "disk4s1",
            MIB,
            1000 * MIB,
            "Microsoft Basic Data",
            FsKind::Fat32,
        )],
    );
    let fmt = expected(
        &before,
        Operation::FormatPartition {
            disk: "disk4".into(),
            partition: "disk4s1".into(),
            offset: Some(MIB),
            fs: NewFs::Ext4,
            name: String::new(),
        },
    );
    let ext = disk(
        PartitionScheme::Gpt,
        vec![part(
            "disk4s1",
            MIB,
            1000 * MIB,
            "Linux Filesystem",
            FsKind::Unknown,
        )],
    );
    assert_eq!(
        verify_step(&fmt, &before, &ext, &|_| Some(Some(FsKind::Ext4))),
        Ok(())
    );
    assert!(
        verify_step(&fmt, &before, &ext, &|_| Some(Some(FsKind::Fat32)))
            .unwrap_err()
            .contains("holds FAT32 instead of ext4")
    );

    let mut limited = before.clone();
    limited.partitions[0].resize_limits = Some(crate::ResizeLimits {
        min: 100 * MIB,
        max: 1000 * MIB,
        ..Default::default()
    });
    let shrink = expected(
        &limited,
        Operation::ResizePartition {
            disk: "disk4".into(),
            partition: "disk4s1".into(),
            offset: Some(MIB),
            size: 500 * MIB,
            new_start: None,
        },
    );
    let fat = |sz| {
        disk(
            PartitionScheme::Gpt,
            vec![part(
                "disk4s1",
                MIB,
                sz,
                "Microsoft Basic Data",
                FsKind::Fat32,
            )],
        )
    };
    let read_fat: RealFs = &|_| Some(Some(FsKind::Fat32));
    assert_eq!(
        verify_step(&shrink, &limited, &fat(500 * MIB), read_fat),
        Ok(())
    );
    assert!(verify_step(&shrink, &limited, &fat(1000 * MIB), read_fat).is_err());
    assert!(verify_step(&shrink, &limited, &fat(500 * MIB), READ_NOTHING).is_err());
}

#[test]
fn partition_types_fit_their_file_systems() {
    assert!(type_fits(FsKind::Ntfs, Some("Microsoft Basic Data")));
    assert!(type_fits(FsKind::Exfat, Some("Windows_NTFS")));
    assert!(type_fits(FsKind::Fat32, Some("DOS_FAT_32")));
    // Windows' names of MBR types.
    assert!(type_fits(FsKind::Exfat, Some("NTFS/exFAT")));
    assert!(type_fits(FsKind::Fat16, Some("FAT16")));
    assert!(!type_fits(FsKind::Ntfs, Some("FAT32")));
    assert!(type_fits(FsKind::Fat32, Some("Windows_FAT_32")));
    assert!(type_fits(FsKind::HfsPlus, Some("Apple_HFS")));
    assert!(type_fits(FsKind::Apfs, Some("Apple_APFS")));
    // Windows' names (GPT and MBR 0xAF): a new HFS+ partition was refused
    // as "Apple HFS does not fit HFS+".
    assert!(type_fits(FsKind::HfsPlus, Some("Apple HFS")));
    assert!(type_fits(FsKind::Apfs, Some("Apple APFS")));
    assert!(!type_fits(FsKind::HfsPlus, Some("Apple APFS")));
    assert!(!type_fits(FsKind::Apfs, Some("Apple HFS")));
    assert!(type_fits(FsKind::Ext4, Some("Linux Filesystem")));
    assert!(type_fits(FsKind::Ext4, Some("Linux")));
    assert!(type_fits(FsKind::Ext4, None));
    assert!(!type_fits(FsKind::Ext4, Some("Microsoft Basic Data")));
    assert!(!type_fits(FsKind::Apfs, Some("Apple_HFS")));
    assert!(!type_fits(FsKind::Ntfs, Some("Linux")));
}

#[test]
fn a_renamed_partition_must_have_its_new_name() {
    let mut p = part(
        "disk4s1",
        MIB,
        SIZE - 2 * MIB,
        "Microsoft Basic Data",
        FsKind::Exfat,
    );
    p.volume_name = Some("OLD".into());
    let before = disk(PartitionScheme::Gpt, vec![p]);
    let want = expected(
        &before,
        Operation::RenamePartition {
            disk: "disk4".into(),
            partition: "disk4s1".into(),
            offset: None,
            name: "New, name".into(),
        },
    );
    let none: RealFs = &|_| None;
    assert_eq!(
        verify_step(&want, &before, &before, none).unwrap_err(),
        "the partition at 1.0 MB has the name “OLD” instead of the name “New, name”"
    );
    let mut after = before.clone();
    after.partitions[0].volume_name = Some("New, name".into());
    assert_eq!(verify_step(&want, &before, &after, none), Ok(()));
}
