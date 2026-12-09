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

/// The size menu item a partition gets, if any: "Resize…" (the
/// Move/Resize dialog), or "Move…" for a file system that can only move
/// at its own size (exFAT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SizeAction {
    Resize,
    Move,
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

/// The size item to offer for a partition with these limits, or `None`
/// to show none: its file system can neither resize nor move, or it can
/// only move (exFAT) and there is no free space next to it or it can't
/// move from where it is. A file system that can resize always gets
/// "Resize…", disabled by the app when there is no room.
pub fn size_action(s: Supported, info: &ResizeInfo) -> Option<SizeAction> {
    if s.resize {
        return Some(SizeAction::Resize);
    }
    let room = info.min_start < info.start || info.max_end > info.start + info.current;
    (s.move_ && info.move_reason.is_none() && room).then_some(SizeAction::Move)
}

#[cfg(test)]
mod tests;
