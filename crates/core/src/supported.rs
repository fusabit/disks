//! Which operations a partition's file system supports: the one rule for
//! the context menu, the Partition menu, the map's handles, the details
//! panel and the dialogs. An operation the file system doesn't support is
//! not offered at all; one it supports but that is not possible right now
//! (a locked disk, no room) is shown disabled by the app, with the reason.

use serde::Serialize;

use crate::fs_kind::FsKind;
use crate::ops::{NewFs, ResizeInfo};

/// What a partition's file system supports. Unmount is not listed: it is
/// offered whenever a partition is mounted, whatever its file system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Supported {
    /// Format… (every partition but EFI System and Recovery).
    pub format: bool,
    /// Rename… (`ops::rename_check` knows its rules).
    pub rename: bool,
    /// Its size can change (`resize2fs`, `ntfsresize`, `fatresize`,
    /// `diskutil`).
    pub resize: bool,
    /// It can be moved (copied block by block, `raw::copy_verified`).
    #[serde(rename = "move")]
    pub move_: bool,
    /// macOS can mount it ([`FsKind::mountable`]).
    pub mount: bool,
    /// Check for errors (`check::can_verify`).
    pub check: bool,
}

/// The size menu item a partition gets, if any, named like GParted's:
/// "Resize/Move…" for a file system that can do both, "Resize…" for one
/// that can only be resized (APFS), "Move…" for one that can only move at
/// its own size (exFAT, or FAT with clusters too small for the resizer:
/// `ResizeInfo::size_reason`). All open the Move/Resize dialog, titled to
/// match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SizeAction {
    ResizeMove,
    Resize,
    Move,
}

impl SizeAction {
    /// The menu item (context menu and Partition menu).
    pub fn label(self) -> &'static str {
        match self {
            SizeAction::ResizeMove => "Resize/Move…",
            SizeAction::Resize => "Resize…",
            SizeAction::Move => "Move…",
        }
    }

    /// The dialog's title: the menu item without its ellipsis.
    pub fn title(self) -> &'static str {
        match self {
            SizeAction::ResizeMove => "Resize/Move Partition",
            SizeAction::Resize => "Resize Partition",
            SizeAction::Move => "Move Partition",
        }
    }
}

/// What a partition with file system `fs` supports. `unread`: a partition
/// on a physical disk whose file system only root can read (`Partition::
/// details_need_admin`); an unknown one there may be ext, NTFS or FAT, so
/// Rename, Resize and Check are offered and read it first.
pub fn supported(fs: FsKind, unread: bool) -> Supported {
    if unread && fs == FsKind::Unknown {
        return Supported {
            format: true,
            rename: true,
            resize: true,
            move_: true,
            mount: false,
            check: true,
        };
    }
    use FsKind::*;
    let resize = matches!(
        fs,
        Apfs | HfsPlus | Ntfs | Fat32 | Fat16 | Ext2 | Ext3 | Ext4
    );
    // APFS can't move (macOS keeps containers open); exFAT moves at its
    // own size.
    let move_ = matches!(
        fs,
        HfsPlus | Ntfs | Exfat | Fat32 | Fat16 | Ext2 | Ext3 | Ext4
    );
    let rename_as = if fs == Fat12 { Fat16 } else { fs };
    Supported {
        format: !matches!(fs, EfiSystem | Recovery | Unallocated),
        rename: NewFs::of_kind(rename_as).is_some(),
        resize,
        move_,
        mount: fs.mountable(),
        check: crate::check::can_verify(fs),
    }
}

/// What a partition on a Windows disk supports so far: Format (to exFAT,
/// FAT32, FAT16, NTFS, HFS+ or ext2/3/4: `NewFs::WINDOWS`), Rename (what
/// `Set-Volume` names: NTFS, FAT, exFAT; ext2/3/4 with tune2fs), Resize
/// (NTFS, ext2/3/4, FAT16/32) and Move (those; HFS+ and exFAT at their
/// size),
/// Mount (what
/// Windows mounts: `commands::windows::mountable_on_windows`) and Check
/// (`check::can_verify_on_windows`).
pub fn supported_on_windows(fs: FsKind) -> Supported {
    use FsKind::*;
    Supported {
        // APFS: delete only (Windows can't make, check or change it).
        format: !matches!(fs, EfiSystem | Recovery | Unallocated | Apfs),
        rename: matches!(
            fs,
            Ntfs | Exfat | Fat32 | Fat16 | Fat12 | Ext2 | Ext3 | Ext4
        ),
        resize: matches!(fs, Ntfs | Ext2 | Ext3 | Ext4 | Fat32 | Fat16),
        // HFS+ and exFAT move at their size (our verified copy, fsck_hfs
        // or chkdsk before and after).
        move_: matches!(
            fs,
            Ntfs | Ext2 | Ext3 | Ext4 | HfsPlus | Fat32 | Fat16 | Exfat
        ),
        mount: crate::commands::windows::mountable_on_windows(fs),
        check: crate::check::can_verify_on_windows(fs),
    }
}

/// The size item to offer for a partition with these limits, or `None`
/// to show none: its file system can neither resize nor move, or it can
/// only move (exFAT) and there is no free space next to it or it can't
/// move from where it is. A file system that can resize always gets
/// "Resize/Move…" (or "Resize…" if it can't move), disabled by the app
/// when there is no room. Whether it can move is the file system's
/// support, not where it is now: the name stays the same on every disk.
pub fn size_action(s: Supported, info: &ResizeInfo) -> Option<SizeAction> {
    // Its size can't change (exFAT, FAT with tiny clusters): Move only.
    if s.resize && info.size_reason.is_none() {
        return Some(if s.move_ {
            SizeAction::ResizeMove
        } else {
            SizeAction::Resize
        });
    }
    let room = info.min_start < info.start || info.max_end > info.start + info.current;
    (s.move_ && info.move_reason.is_none() && room).then_some(SizeAction::Move)
}

#[cfg(test)]
mod tests;
