//! The helper's read-only tasks: reading partition details
//! ([`Task::Inspect`](crate::protocol::Task::Inspect)) and checking for
//! errors ([`Task::Check`](crate::protocol::Task::Check)).
//!
//! macOS lets only root read a physical disk, so for physical disks the
//! app starts the helper with administrator rights for these too, exactly
//! as for Apply. Every command here is read-only and goes through
//! `disk-io`, which checks it again. A check that can't read the device is
//! reported as "not checked", never as damage.

use fusabit_core::ops::Policy;
use fusabit_core::{check, commands, partition_display_name, Disk, FsKind, Partition};
use fusabit_disk_io::tool::{self as diskio, ToolError};

use crate::protocol::PartitionDetails;

/// What the scan (as root, so with `disk-io`'s probe) knows about the
/// partitions of `d` that a non-root scan can't read.
pub fn details(d: &Disk) -> Vec<PartitionDetails> {
    d.partitions
        .iter()
        .filter(|p| p.apfs_container.is_none())
        .map(|p| PartitionDetails {
            partition: p.id.clone(),
            offset: p.offset,
            size: p.size,
            fs: p.fs.key().into(),
            volume_name: p.volume_name.clone(),
            free_space: p.free_space,
            resize_limits: p.resize_limits,
            has_files: files(d, p),
        })
        .collect()
}

/// Whether the partition holds files. Windows: the scan listed mounted
/// volumes; unmounted ones are read from the device here, only when
/// details are reported (never during every scan of an Apply).
fn files(d: &Disk, p: &Partition) -> Option<bool> {
    #[cfg(windows)]
    {
        fusabit_disk_io::winprobe::has_files(d, p)
    }
    #[cfg(not(windows))]
    {
        let _ = d;
        p.has_files
    }
}

/// Puts details read earlier (by the helper, as root) into a fresh scan of
/// the same disk, for every partition that could not be read now and still
/// starts at the same place with the same size.
pub fn apply_details(d: &mut Disk, details: &[PartitionDetails]) {
    for p in &mut d.partitions {
        let Some(x) = details
            .iter()
            .find(|x| x.partition == p.id && x.offset == p.offset && x.size == p.size)
        else {
            continue;
        };
        if p.has_files.is_none() && p.mount_point.is_none() {
            p.has_files = x.has_files;
        }
        if !p.details_need_admin {
            continue;
        }
        if let Some(fs) = FsKind::from_key(&x.fs) {
            p.fs = fs;
        }
        p.volume_name = x.volume_name.clone().or(p.volume_name.take());
        p.free_space = p.free_space.or(x.free_space);
        p.resize_limits = x.resize_limits;
        p.details_need_admin = false;
        p.display_name = partition_display_name(p);
    }
}

/// Runs one read-only verify command and reads its result.
fn verify_item(d: &Disk, partition: Option<&Partition>, policy: Policy) -> check::CheckItem {
    let cmd = commands::verify(d, partition.map(|p| p.id.as_str()));
    let (status, message, output) = match diskio::run(&cmd, d, policy) {
        Ok(out) => {
            let text = out.text();
            let status = if partition.is_some() {
                check::volume_status(out.success, &text)
            } else {
                check::disk_status(out.success, &text)
            };
            (status, check::message_for(status, &text), text)
        }
        Err(ToolError::NeedsAdmin { output, .. }) => (
            check::CheckStatus::NotChecked,
            check::NOT_CHECKED_PERMISSION.into(),
            output,
        ),
        Err(ToolError::Busy { output, .. }) => (
            check::CheckStatus::NotChecked,
            check::NOT_CHECKED_BUSY.into(),
            output,
        ),
        Err(e) => (
            check::CheckStatus::NotChecked,
            format!("Not checked: {e}"),
            String::new(),
        ),
    };
    check::CheckItem {
        name: partition.map_or("Partition table".into(), |p| p.display_name.clone()),
        partition: partition.map(|p| p.id.clone()),
        status,
        message,
        command: Some(cmd.display()),
        output,
    }
}

/// A partition nothing can check (shown neutral, never as a failure).
fn not_checked(p: &Partition) -> check::CheckItem {
    check::CheckItem {
        name: p.display_name.clone(),
        partition: Some(p.id.clone()),
        status: check::CheckStatus::NotChecked,
        message: check::NOT_CHECKED_FS.into(),
        command: None,
        output: String::new(),
    }
}

fn verify_partition(d: &Disk, p: &Partition, policy: Policy) -> check::CheckItem {
    if check::can_verify(p.fs) {
        verify_item(d, Some(p), policy)
    } else {
        not_checked(p)
    }
}

/// Where `verifyDisk` can't run (MBR disks): our own structure check of
/// the table, then every partition that can be verified.
fn check_each_partition(
    d: &Disk,
    verify_disk: check::CheckItem,
    policy: Policy,
) -> Vec<check::CheckItem> {
    let mut problems = check::layout_problems(d);
    let mut checked = "layout".to_string();
    if d.scheme == fusabit_core::PartitionScheme::Mbr {
        if let Ok(sector0) = fusabit_disk_io::raw::read_first_block(d) {
            let block = d.block_size.filter(|&b| b >= 512).unwrap_or(512);
            problems.extend(check::mbr_problems(&sector0, d.size / block));
            checked = "MBR structure and layout".into();
        }
    }
    let mut table = check::table_item(&problems, &format!("checked by Fusabit Disks: {checked}"));
    table.command = verify_disk.command;
    table.output = verify_disk.output;
    let mut items = vec![table];
    items.extend(d.partitions.iter().map(|p| verify_partition(d, p, policy)));
    items
}

/// Windows: one partition's read-only scan (`Repair-Volume -Scan` for
/// NTFS, chkdsk without changes for FAT and exFAT).
fn scan_partition_windows(d: &Disk, p: &Partition, policy: Policy) -> check::CheckItem {
    let cmd = match commands::windows::verify(d, &p.id) {
        Ok(Some(cmd)) => cmd,
        Ok(None) => {
            return check::CheckItem {
                message: check::NOT_CHECKED_FS_WINDOWS.into(),
                ..not_checked(p)
            }
        }
        Err(e) => {
            return check::CheckItem {
                message: format!("Not checked: {e}"),
                ..not_checked(p)
            }
        }
    };
    use fusabit_core::commands::{FsTool, Program};
    let bundled = match cmd.program {
        Program::Bundled(t) => Some(t),
        _ => None,
    };
    let ran = diskio::run(&cmd, d, policy);
    crate::log::io_stats(&cmd.display());
    let (success, output) = match ran {
        Ok(out) if bundled.is_some() => {
            // fsck_hfs -n, e2fsck -f -n: their exit codes say it.
            let text = out.text();
            let (status, message) = if bundled == Some(FsTool::E2fsck) {
                let s = check::e2fsck_status(out.code);
                (s, check::e2fsck_message(s, &text))
            } else {
                let s = check::fsck_hfs_status(out.code, &text);
                (s, check::fsck_hfs_message(s, &text))
            };
            return check::CheckItem {
                name: p.display_name.clone(),
                partition: Some(p.id.clone()),
                status,
                message,
                command: Some(cmd.display()),
                output: text,
            };
        }
        Ok(out) => (out.success, out.text()),
        Err(ToolError::Failed { output, .. }) => (false, output),
        Err(ToolError::Busy { output, .. }) => {
            return check::CheckItem {
                message: check::NOT_CHECKED_BUSY.into(),
                command: Some(cmd.display()),
                output,
                ..not_checked(p)
            }
        }
        Err(ToolError::NeedsAdmin { output, .. }) => {
            return check::CheckItem {
                message: check::NOT_CHECKED_PERMISSION.into(),
                command: Some(cmd.display()),
                output,
                ..not_checked(p)
            }
        }
        Err(e) => (false, e.to_string()),
    };
    let status = check::scan_status(success, &output);
    check::CheckItem {
        name: p.display_name.clone(),
        partition: Some(p.id.clone()),
        status,
        message: check::scan_message(status, &output),
        command: Some(cmd.display()),
        output,
    }
}

/// Windows has no tool that checks a partition table: our own read-only
/// structure check (layout; MBR records, or both GPT headers and entry
/// arrays with their checksums), then every partition Windows can check.
/// A table can't be repaired on Windows, so none is offered.
fn check_windows(d: &Disk, policy: Policy) -> Vec<check::CheckItem> {
    let mut problems = check::layout_problems(d);
    let block = d.block_size.filter(|&b| b >= 512).unwrap_or(512);
    let checked = match d.scheme {
        fusabit_core::PartitionScheme::Mbr => match fusabit_disk_io::raw::read_first_block(d) {
            Ok(sector0) => {
                problems.extend(check::mbr_problems(&sector0, d.size / block));
                "MBR structure and layout"
            }
            Err(_) => "layout",
        },
        #[cfg(windows)]
        fusabit_core::PartitionScheme::Gpt => {
            let mut read = |lba: u64, len: u64| {
                fusabit_disk_io::raw::read_blocks(d, lba, len).map_err(|e| e.to_string())
            };
            problems.extend(check::gpt_problems(&mut read, d.size / block, block));
            "both GPT headers, entry arrays and layout"
        }
        _ => "layout",
    };
    let mut items = vec![check::table_item(
        &problems,
        &format!("checked by Fusabit Disks: {checked}"),
    )];
    items.extend(
        d.partitions
            .iter()
            .filter(|p| p.fs != FsKind::Unallocated)
            .map(|p| scan_partition_windows(d, p, policy)),
    );
    items
}

/// Checks `d`, or its partition `partition`, for errors (read-only).
/// Returns the lines to show and whether a repair of the partition map can
/// be queued.
pub fn check(
    d: &Disk,
    partition: Option<&str>,
    policy: Policy,
) -> Result<(Vec<check::CheckItem>, bool), String> {
    if d.is_windows() {
        if let Some(id) = partition {
            let p = d
                .partitions
                .iter()
                .find(|p| p.id == id)
                .ok_or_else(|| format!("{id} is no longer there. Refresh and try again."))?;
            return Ok((vec![scan_partition_windows(d, p, policy)], false));
        }
        return Ok((check_windows(d, policy), false));
    }
    if let Some(id) = partition {
        let p = d
            .partitions
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("{id} is no longer there. Refresh and try again."))?;
        return Ok((vec![verify_partition(d, p, policy)], false));
    }
    let whole = verify_item(d, None, policy);
    if whole.status == check::CheckStatus::NotChecked {
        return Ok((check_each_partition(d, whole, policy), false));
    }
    let repairable = whole.status == check::CheckStatus::Problems;
    Ok((vec![whole], repairable))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusabit_core::{Location, PartitionScheme, Protection, ResizeLimits};

    fn part(id: &str, offset: u64, size: u64) -> Partition {
        Partition {
            id: id.into(),
            offset: Some(offset),
            size,
            type_name: Some("Microsoft Basic Data".into()),
            filesystem: None,
            fs: FsKind::Unknown,
            display_name: "Unknown".into(),
            volume_name: None,
            mount_point: None,
            free_space: None,
            fs_block_size: None,
            apfs_container: None,
            resize_limits: None,
            details_need_admin: true,
            has_files: None,
            locked: None,
        }
    }

    fn disk(parts: Vec<Partition>) -> Disk {
        Disk {
            id: "disk4".into(),
            device_node: "/dev/disk4".into(),
            size: 8_000_000_000,
            media_name: None,
            scheme: PartitionScheme::Mbr,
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
        }
    }

    #[test]
    fn details_read_as_root_fill_in_the_same_partitions_only() {
        let mut root_view = disk(vec![
            part("disk4s1", 1 << 20, 4 << 30),
            part("disk4s2", 5 << 30, 1 << 30),
        ]);
        for p in &mut root_view.partitions {
            p.fs = FsKind::Ntfs;
            p.volume_name = Some("WIN".into());
            p.resize_limits = Some(ResizeLimits {
                min: 1 << 28,
                max: p.size,
                ..Default::default()
            });
            p.details_need_admin = false;
        }
        let read = details(&root_view);
        assert_eq!(read.len(), 2);
        // Round trip through JSON, as between helper and app.
        let read: Vec<PartitionDetails> =
            serde_json::from_str(&serde_json::to_string(&read).unwrap()).unwrap();

        // The user's scan: disk4s2 has changed size since.
        let mut user_view = disk(vec![
            part("disk4s1", 1 << 20, 4 << 30),
            part("disk4s2", 5 << 30, 2 << 30),
        ]);
        apply_details(&mut user_view, &read);
        let [a, b] = &user_view.partitions[..] else {
            panic!()
        };
        assert_eq!(a.fs, FsKind::Ntfs);
        assert_eq!(a.display_name, "WIN");
        assert_eq!(a.resize_limits.unwrap().min, 1 << 28);
        assert!(!a.details_need_admin);
        assert_eq!(
            b.fs,
            FsKind::Unknown,
            "a changed partition keeps needing a read"
        );
        assert!(b.details_need_admin && b.resize_limits.is_none());
    }
}
