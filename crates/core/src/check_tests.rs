use super::*;
use crate::model::{Location, Partition, PartitionScheme};
use crate::safety::Protection;

// Real diskutil output, captured on MBR test images.
const VERIFY_DISK_MBR: &str = "Started partition map verification on disk5\n\
Unable to verify this whole disk: The target disk is too small for this operation (-69771)\n";
const VERIFY_DISK_69773: &str =
    "Error: -69773: The partition map needs to be GPT for this operation (-69773)\n";
const VERIFY_EXFAT_OK: &str = "Started file system verification on disk5s2 (TWO)\n\
Verifying file system\n\
Volume was successfully unmounted\n\
Performing fsck_exfat -n -x /dev/rdisk5s2\n\
The volume TWO appears to be OK\n\
File system check exit code is 0\n\
Restoring the original state found as unmounted\n\
Finished file system verification on disk5s2 (TWO)\n";
const VERIFY_LINUX: &str =
    "Error starting file system verification for disk5s2: Unrecognized file system (-69846)\n";
const VERIFY_BROKEN: &str = "Started file system verification on disk5s1 (ONE)\n\
Performing fsck_msdos -n /dev/rdisk5s1\n\
** Phase 1 - Preparing FAT\n\
FAT[0] is incorrect\n\
Invalid FAT entry, needs to be repaired\n\
File system check exit code is 8\n\
Error: -69845: File system verify or repair failed\n";

#[test]
fn verify_disk_unsupported_codes_are_not_failures() {
    assert_eq!(disk_status(false, VERIFY_DISK_MBR), CheckStatus::NotChecked);
    assert_eq!(
        disk_status(false, VERIFY_DISK_69773),
        CheckStatus::NotChecked
    );
    assert_eq!(
        disk_status(true, "Finished partition map verification on disk5"),
        CheckStatus::Ok
    );
    assert_eq!(
        disk_status(false, "Problems were found with the partition map which might prevent booting\nError: -69766: The partition map needs to be repaired"),
        CheckStatus::Problems
    );
}

const E2FSCK_BROKEN: &str = "e2fsck 1.47.4 (6-Mar-2025)\n\
Pass 1: Checking inodes, blocks, and sizes\n\
Pass 5: Checking group summary information\n\
Free blocks count wrong (59134, counted=59133).\n\
Fix? no\n\
\n\
LINUX: ********** WARNING: Filesystem still has errors **********\n";

#[test]
fn e2fsck_results() {
    assert_eq!(volume_status(false, E2FSCK_BROKEN), CheckStatus::Problems);
    let m = message_for(CheckStatus::Problems, E2FSCK_BROKEN);
    assert!(m.contains("still has errors"), "{m}");
}

#[test]
fn verify_volume_results() {
    assert_eq!(volume_status(true, VERIFY_EXFAT_OK), CheckStatus::Ok);
    assert_eq!(volume_status(false, VERIFY_LINUX), CheckStatus::NotChecked);
    assert_eq!(volume_status(false, VERIFY_BROKEN), CheckStatus::Problems);
}

#[test]
fn messages_are_plain_and_neutral_for_unsupported() {
    assert_eq!(
        message_for(CheckStatus::Ok, VERIFY_EXFAT_OK),
        "No problems found."
    );
    assert_eq!(
        message_for(CheckStatus::NotChecked, VERIFY_LINUX),
        "Not checked: macOS can't verify this file system"
    );
    let m = message_for(CheckStatus::Problems, VERIFY_BROKEN);
    assert!(m.starts_with("Problems found: "), "{m}");
    assert!(m.contains("-69845"), "{m}");
    assert!(message_for(CheckStatus::Problems, "").contains("could not finish"));
}

#[test]
fn file_systems_nothing_can_check_are_skipped() {
    for fs in [
        FsKind::LinuxSwap,
        FsKind::Btrfs,
        FsKind::Xfs,
        FsKind::Unknown,
    ] {
        assert!(!can_verify(fs), "{fs:?}");
    }
    for fs in [
        FsKind::Fat32,
        FsKind::Exfat,
        FsKind::Apfs,
        FsKind::Ntfs,
        FsKind::Ext4,
    ] {
        assert!(can_verify(fs), "{fs:?}");
    }
}

fn mbr(entries: &[(u8, u8, u32, u32)]) -> Vec<u8> {
    let mut s = vec![0u8; 512];
    s[510] = 0x55;
    s[511] = 0xAA;
    for (i, (flag, ty, start, n)) in entries.iter().enumerate() {
        let e = &mut s[446 + i * 16..446 + (i + 1) * 16];
        e[0] = *flag;
        e[4] = *ty;
        e[8..12].copy_from_slice(&start.to_le_bytes());
        e[12..16].copy_from_slice(&n.to_le_bytes());
    }
    s
}

#[test]
fn a_good_mbr_has_no_problems() {
    let s = mbr(&[(0, 0x0C, 2048, 600_000), (0x80, 0x07, 602_112, 600_000)]);
    assert!(mbr_problems(&s, 2_097_152).is_empty());
    // A protective MBR of a GPT disk is fine too.
    assert!(mbr_problems(&mbr(&[(0, 0xEE, 1, u32::MAX)]), 2_097_152).is_empty());
}

#[test]
fn mbr_structure_problems_are_found() {
    let mut s = mbr(&[]);
    s[511] = 0;
    assert!(mbr_problems(&s, 1000)[0].contains("signature"));

    let overlap = mbr(&[(0, 0x0C, 2048, 10_000), (0, 0x07, 5000, 10_000)]);
    assert_eq!(
        mbr_problems(&overlap, 1 << 21),
        vec!["Entries 1 and 2 overlap."]
    );

    let past_end = mbr(&[(0, 0x0C, 2048, 10_000)]);
    assert!(mbr_problems(&past_end, 5000)[0].contains("past the end"));

    let bad_flag = mbr(&[(0x12, 0x0C, 2048, 100)]);
    assert!(mbr_problems(&bad_flag, 1 << 21)[0].contains("boot flag"));

    assert!(mbr_problems(&[0u8; 100], 1000)[0].contains("could not be read"));
}

fn disk(parts: &[(u64, u64)]) -> Disk {
    Disk {
        id: "disk5".into(),
        device_node: "/dev/disk5".into(),
        size: 1_000_000,
        media_name: None,
        scheme: PartitionScheme::Mbr,
        bus: None,
        location: Location::External,
        is_virtual: true,
        image_path: None,
        removable: false,
        ejectable: true,
        block_size: Some(512),
        partitions: parts
            .iter()
            .enumerate()
            .map(|(i, (o, s))| Partition {
                id: format!("disk5s{}", i + 1),
                offset: Some(*o),
                size: *s,
                type_name: None,
                filesystem: None,
                fs: FsKind::Fat32,
                display_name: "X".into(),
                volume_name: None,
                mount_point: None,
                free_space: None,
                fs_block_size: None,
                apfs_container: None,
                resize_limits: None,
                details_need_admin: false,
                has_files: None,
                locked: None,
            })
            .collect(),
        protection: Protection::default(),
        table_locked: None,
    }
}

#[test]
fn layout_problems_find_overlaps_and_overruns() {
    assert!(layout_problems(&disk(&[(1000, 1000), (2000, 1000)])).is_empty());
    assert_eq!(
        layout_problems(&disk(&[(1000, 2000), (2000, 1000)])),
        vec!["disk5s1 and disk5s2 overlap."]
    );
    assert_eq!(
        layout_problems(&disk(&[(900_000, 200_000)])),
        vec!["disk5s1 reaches past the end of the disk."]
    );
}

#[test]
fn table_item_summarises_structure_checks() {
    let ok = table_item(&[], "MBR structure");
    assert_eq!(ok.status, CheckStatus::Ok);
    assert_eq!(ok.message, "No problems found. (MBR structure)");
    let bad = table_item(&["Entries 1 and 2 overlap.".into()], "MBR structure");
    assert_eq!(bad.status, CheckStatus::Problems);
    assert_eq!(bad.message, "Entries 1 and 2 overlap.");
}

/// What `ntfsfix -n` prints when it may not open a physical disk (run
/// without administrator rights): a permission problem, never corruption.
const NTFSFIX_NO_PERMISSION: &str =
    "Mounting volume... Error opening '/dev/rdisk4s1': Permission denied\n\
FAILED\n\
Attempting to correct errors... \n\
Error opening '/dev/rdisk4s1': Permission denied\n\
Volume is corrupt. You should run chkdsk.\n";

#[test]
fn permission_failures_are_never_reported_as_corruption() {
    assert!(says_no_permission(NTFSFIX_NO_PERMISSION));
    assert_eq!(
        volume_status(false, NTFSFIX_NO_PERMISSION),
        CheckStatus::NotChecked
    );
    assert_eq!(
        message_for(CheckStatus::NotChecked, NTFSFIX_NO_PERMISSION),
        NOT_CHECKED_PERMISSION
    );
    assert_eq!(
        volume_status(
            false,
            "e2fsck: Operation not permitted while trying to open /dev/rdisk4s2"
        ),
        CheckStatus::NotChecked
    );
    assert!(!says_no_permission(VERIFY_BROKEN));
    assert!(!says_no_permission(E2FSCK_BROKEN));
}

/// What ntfsfix printed on the USB stick when macOS had remounted it.
const NTFSFIX_BUSY: &str =
    "Error opening '/dev/disk6s1': Resource busy\nVolume is corrupt. You should run chkdsk.";

#[test]
fn a_busy_device_is_never_reported_as_damage() {
    assert!(says_busy(NTFSFIX_BUSY));
    assert_eq!(volume_status(false, NTFSFIX_BUSY), CheckStatus::NotChecked);
    assert_eq!(
        message_for(CheckStatus::NotChecked, NTFSFIX_BUSY),
        NOT_CHECKED_BUSY
    );
    assert!(!says_busy(VERIFY_BROKEN));
}

#[test]
fn windows_scan_results_are_read_like_chkdsk_means_them() {
    assert_eq!(scan_status(true, "NoErrorsFound\n"), CheckStatus::Ok);
    for bad in [
        "SpotFixNeeded",
        "FullRepairNeeded",
        "ScanNeeded",
        "ErrorsFound",
    ] {
        assert_eq!(scan_status(false, bad), CheckStatus::Problems, "{bad}");
    }
    assert!(scan_message(CheckStatus::Problems, "FullRepairNeeded").contains("full repair"));
    // Could not run: never shown as damage.
    let busy = "Repair-Volume : The process cannot access the file because it is being used by another process.";
    assert_eq!(scan_status(false, busy), CheckStatus::NotChecked);
    assert!(scan_message(CheckStatus::NotChecked, busy).contains("in use"));
    assert_eq!(
        scan_message(CheckStatus::NotChecked, "Access is denied."),
        NOT_CHECKED_PERMISSION
    );
    assert!(can_verify_on_windows(FsKind::Exfat) && !can_verify_on_windows(FsKind::Btrfs));
    assert!(can_verify_on_windows(FsKind::Ext4));
}

/// e2fsck -f -n: 0 clean, 4 problems it was not allowed to fix, 8 and up
/// not checked (with its last line as the reason).
#[test]
fn e2fsck_results_are_read_by_exit_code() {
    assert_eq!(e2fsck_status(Some(0)), CheckStatus::Ok);
    assert_eq!(e2fsck_status(Some(4)), CheckStatus::Problems);
    assert_eq!(e2fsck_status(Some(8)), CheckStatus::NotChecked);
    assert_eq!(e2fsck_status(Some(12)), CheckStatus::NotChecked);
    assert_eq!(e2fsck_status(None), CheckStatus::NotChecked);
    let bad = "e2fsck 1.47.4 (6-Mar-2025)\nBad magic number in super-block\n";
    assert_eq!(
        e2fsck_message(CheckStatus::NotChecked, bad),
        "Not checked: Bad magic number in super-block"
    );
    assert!(e2fsck_message(CheckStatus::Problems, "").contains("Queue a repair"));
}

/// A small, valid GPT on a disk of `blocks` 512-byte blocks.
fn gpt_disk(blocks: u64) -> Vec<u8> {
    let t = crate::table::new_table(crate::table::NewScheme::Gpt, blocks, 512, [7; 16]).unwrap();
    let mut disk = vec![0u8; (blocks * 512) as usize];
    for (lba, data) in t {
        let at = (lba * 512) as usize;
        disk[at..at + data.len()].copy_from_slice(&data);
    }
    disk
}

#[test]
fn a_valid_gpt_has_no_problems_and_damage_is_named() {
    let blocks = 8192;
    let mut disk = gpt_disk(blocks);
    let read = |d: &Vec<u8>| {
        let d = d.clone();
        move |lba: u64, len: u64| -> Result<Vec<u8>, String> {
            let at = (lba * 512) as usize;
            d.get(at..at + len as usize)
                .map(<[u8]>::to_vec)
                .ok_or_else(|| "beyond the disk".to_string())
        }
    };
    assert!(gpt_problems(&mut read(&disk), blocks, 512).is_empty());
    // The primary entry array changed behind the header's back.
    disk[2 * 512 + 100] ^= 0xFF;
    let p = gpt_problems(&mut read(&disk), blocks, 512);
    assert_eq!(p, vec!["The primary GPT entry array's checksum is wrong."]);
    // A broken header.
    disk[512 + 20] ^= 0xFF;
    let p = gpt_problems(&mut read(&disk), blocks, 512);
    assert!(p[0].starts_with("The GPT header"), "{p:?}");
    assert!(p[0].ends_with('.'));
    assert!(!gpt_problems(&mut read(&vec![0u8; 4096]), blocks, 512).is_empty());
}

/// What the bundled fsck_hfs printed on a partition without HFS+ (exit 8)
/// was shown as the reason: "Not checked: Executing fsck_hfs (…)".
#[test]
fn fsck_hfs_banner_is_never_the_reason() {
    let none = "** \\\\.\\PhysicalDrive4@16777216+524288000 (NO WRITE)\n   Executing fsck_hfs (version 540.1-Linux).\n";
    let s = fsck_hfs_status(Some(8), none);
    assert_eq!(s, CheckStatus::NotChecked);
    assert_eq!(
        fsck_hfs_message(s, none),
        "Not checked: there is no HFS+ volume on this partition."
    );
    let ok = "** x (NO WRITE)\n   Executing fsck_hfs (version 540.1-Linux).\n** Checking HFS Plus volume.\n** The volume Mac HFS appears to be OK.\n";
    assert_eq!(fsck_hfs_status(Some(0), ok), CheckStatus::Ok);
    assert_eq!(fsck_hfs_message(CheckStatus::Ok, ok), NO_PROBLEMS);
    let odd = "** x (NO WRITE)\n   Executing fsck_hfs (version 540.1-Linux).\nCan't open x: Permission denied\n";
    assert_eq!(
        fsck_hfs_message(fsck_hfs_status(Some(8), odd), odd),
        "Not checked: Can't open x: Permission denied"
    );
    let bad = "** Checking HFS Plus volume.\n   Invalid volume free block count\n** The volume Mac HFS was found corrupt and needs to be repaired.\n";
    assert_eq!(fsck_hfs_status(Some(8), bad), CheckStatus::Problems);
}
