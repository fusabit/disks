//! Where a volume is mounted for a moment while a Windows command needs
//! it (format, rename, check, repair, resize: `winstorage`).
//!
//! - **Fixed disks:** a new, empty folder `%ProgramData%\Fusabit Disks\
//!   Mount\<random>` (never a drive letter, so Explorer opens nothing).
//!   [`remove_mount_folder`] takes it away again in every case: the mount
//!   point first (`DeleteVolumeMountPointW`), then the folder, only once it
//!   is an ordinary empty folder (never recursive, never a folder that is
//!   still a mount point: the volume's files are never touched).
//! - **Removable media** (USB sticks, SD cards): Windows allows no mount
//!   folders there ("Add-PartitionAccessPath : Not Supported"). The volume
//!   gets a temporary drive letter instead ([`TempLetter`]), the highest
//!   free one, hidden from Explorer (`NoDrives`) and from AutoPlay
//!   (`NoDriveAutoRun`) while it has it, and removed again afterwards;
//!   only the policy bits this run added are taken away again
//!   (`winpolicy`).
//!
//! What a temporary letter changed is written first to a record in the
//! helper's guard folder (`Letter-X.json`), so the next helper run puts
//! things back after a crash ([`recover`], called by `winguard::recover`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileAttributesW, GetVolumeNameForVolumeMountPointW, RemoveDirectoryW,
};

use crate::winpolicy::{self, Bits};

/// `%ProgramData%\Fusabit Disks`.
pub fn data_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("Fusabit Disks")
}

/// Where the helper keeps what it must put back (`winguard` too).
pub fn guard_dir() -> PathBuf {
    data_dir().join("Guard")
}

/// The folder new mount folders are made in.
pub fn mount_base() -> PathBuf {
    data_dir().join("Mount")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// A new mount folder's path (not made yet: the command's script makes it
/// and checks that nothing on the way is a link).
pub fn new_mount_folder() -> Result<PathBuf, String> {
    let mut r = [0u8; 16];
    crate::win::random(&mut r).map_err(|e| e.to_string())?;
    let name: String = r.iter().map(|b| format!("{b:02x}")).collect();
    Ok(mount_base().join(name))
}

const REPARSE_POINT: u32 = 0x400;
const DIRECTORY: u32 = 0x10;
const INVALID: u32 = u32::MAX;

/// The volume (`\\?\Volume{…}\`) mounted at `mp` (ends with `\`).
fn volume_at_path(mp: &str) -> Option<String> {
    let w = wide(mp);
    let mut buf = [0u16; 64];
    // SAFETY: a valid string and our buffer with its length.
    let ok = unsafe { GetVolumeNameForVolumeMountPointW(w.as_ptr(), buf.as_mut_ptr(), 64) } != 0;
    ok.then(|| {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    })
}

/// Takes a mount folder away again: its mount point, then the folder
/// itself once it is an ordinary empty folder. Only folders directly in
/// [`mount_base`] are touched. Returns what could not be done.
pub fn remove_mount_folder(dir: &Path) -> Option<String> {
    if dir.parent() != Some(mount_base().as_path()) {
        return Some(format!("{} is not a mount folder of ours", dir.display()));
    }
    let path = dir.to_string_lossy().trim_end_matches('\\').to_string();
    let attrs = |p: &str| {
        let w = wide(p);
        // SAFETY: a valid string.
        unsafe { GetFileAttributesW(w.as_ptr()) }
    };
    let a = attrs(&path);
    if a == INVALID {
        return None;
    }
    if a & DIRECTORY == 0 {
        return Some(format!("{path} is not a folder; left alone"));
    }
    if a & REPARSE_POINT != 0 {
        let mp = format!("{path}\\");
        if volume_at_path(&mp).is_some() && !crate::winguard::remove_path(&mp) {
            return Some(format!(
                "could not remove the mount point {mp}: {}",
                std::io::Error::last_os_error()
            ));
        }
        let a = attrs(&path);
        if a != INVALID && a & REPARSE_POINT != 0 {
            return Some(format!("{mp} is still a mount point; left alone"));
        }
    }
    let w = wide(&path);
    // SAFETY: a valid string; removes only an empty folder.
    if unsafe { RemoveDirectoryW(w.as_ptr()) } == 0 {
        return Some(format!(
            "could not remove the mount folder {path}: {}",
            std::io::Error::last_os_error()
        ));
    }
    None
}

/// Every mount folder an earlier run left (a crash): taken away like
/// [`remove_mount_folder`].
pub fn sweep_mount_folders() {
    let Ok(entries) = std::fs::read_dir(mount_base()) else {
        return;
    };
    for e in entries.flatten() {
        if let Some(why) = remove_mount_folder(&e.path()) {
            eprintln!("fusabit-helper: {why}");
        }
    }
}

/// What a temporary letter changed, kept until it is put back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LetterRecord {
    pub disk: u32,
    /// `Z:`.
    pub letter: String,
    pub policies: Vec<Bits>,
}

/// The record's file for `letter` (`Z:`).
fn record_path(dir: &Path, letter: &str) -> PathBuf {
    dir.join(format!("Letter-{}.json", letter.trim_end_matches(':')))
}

/// Whether a guard-folder file is a letter record.
pub fn is_record(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("Letter-") && n.ends_with(".json"))
}

/// The highest free letter from Z down to D, as `Z:`: away from the
/// letters Windows gives next.
pub fn highest_free_letter(in_use: u32) -> Option<String> {
    (3..26u32)
        .rev()
        .find(|i| in_use & (1 << i) == 0)
        .map(|i| format!("{}:", (b'A' + i as u8) as char))
}

fn letter_bit(letter: &str) -> u32 {
    let c = letter.as_bytes()[0].to_ascii_uppercase();
    1 << (c - b'A')
}

fn write_record(path: &Path, r: &LetterRecord) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::File::create(path)?;
    f.write_all(&serde_json::to_vec_pretty(r).map_err(std::io::Error::other)?)?;
    f.sync_all()
}

/// A drive letter reserved for one command on a volume of a removable
/// disk, hidden from Explorer and AutoPlay. The command's script mounts
/// the volume there; [`TempLetter::release`] (or dropping it) removes the
/// letter if it still names a volume of that disk, and puts the policies
/// back.
pub struct TempLetter {
    pub letter: String,
    record: LetterRecord,
    path: PathBuf,
    done: bool,
}

impl TempLetter {
    /// Reserves the highest free letter for a volume of disk `n`.
    pub fn take(n: u32) -> Result<TempLetter, String> {
        Self::take_in(n, &guard_dir())
    }

    fn take_in(n: u32, dir: &Path) -> Result<TempLetter, String> {
        let letter = highest_free_letter(crate::winguard::letters_in_use())
            .ok_or("No drive letter is free.")?;
        let bit = letter_bit(&letter);
        let mut policies = Vec::new();
        for name in [winpolicy::NO_DRIVES, winpolicy::NO_DRIVE_AUTORUN] {
            policies.push(
                winpolicy::plan(name, bit, 0)
                    .map_err(|e| format!("could not read the {name} policy: {e}"))?,
            );
        }
        let record = LetterRecord {
            disk: n,
            letter: letter.clone(),
            policies,
        };
        let path = record_path(dir, &letter);
        // The record first: whatever happens next can be put back.
        write_record(&path, &record).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut t = TempLetter {
            letter,
            record,
            path,
            done: false,
        };
        for b in t.record.policies.clone() {
            if let Err(e) = winpolicy::apply(&b, 0) {
                t.release();
                return Err(format!(
                    "could not hide {} from Explorer ({}): {e}",
                    t.letter, b.name
                ));
            }
        }
        Ok(t)
    }

    /// Removes the letter (if it still names a volume of the disk) and
    /// puts the policies back. Returns what could not be done.
    pub fn release(&mut self) -> Vec<String> {
        if self.done {
            return Vec::new();
        }
        self.done = true;
        let notes = put_back(&self.record);
        let _ = std::fs::remove_file(&self.path);
        notes
    }
}

impl Drop for TempLetter {
    fn drop(&mut self) {
        for n in self.release() {
            eprintln!("fusabit-helper: {n}");
        }
    }
}

/// Whether volume `v` (`\\?\Volume{…}\`) lies on disk `n`.
fn on_disk(v: &str, n: u32) -> bool {
    let v = v.trim_end_matches('\\');
    crate::win::volumes()
        .into_iter()
        .any(|(path, ex)| path == v && !ex.is_empty() && ex.iter().all(|&(d, _, _)| d == n))
}

fn put_back(r: &LetterRecord) -> Vec<String> {
    let mut notes = Vec::new();
    let mp = format!("{}\\", r.letter);
    if let Some(v) = volume_at_path(&mp) {
        // A letter Windows gave another disk meanwhile is not ours.
        if on_disk(&v, r.disk) && !crate::winguard::remove_path(&mp) {
            notes.push(format!(
                "could not remove the temporary drive letter {}: {}",
                r.letter,
                std::io::Error::last_os_error()
            ));
        }
    }
    for b in r.policies.iter().rev() {
        if let Err(e) = winpolicy::undo(b, 0) {
            notes.push(format!(
                "could not put the {} policy back for {}: {e}",
                b.name, r.letter
            ));
        }
    }
    notes
}

/// Puts back what a temporary letter of a run that ended without
/// releasing it (a crash) changed.
pub fn recover(path: &Path) {
    if let Ok(r) = std::fs::read(path)
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice::<LetterRecord>(&b).map_err(|e| e.to_string()))
    {
        for n in put_back(&r) {
            eprintln!("fusabit-helper: {n}");
        }
    }
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_letters_come_from_the_top() {
        assert_eq!(highest_free_letter(0).as_deref(), Some("Z:"));
        // Z and Y taken.
        assert_eq!(
            highest_free_letter(1 << 25 | 1 << 24).as_deref(),
            Some("X:")
        );
        // Only A–C free: none (A–C are never used).
        assert_eq!(highest_free_letter(!0b111), None);
        assert_eq!(letter_bit("Z:"), 1 << 25);
        assert_eq!(letter_bit("d:"), 1 << 3);
    }

    #[test]
    fn removable_media_is_read_from_the_descriptor() {
        let mut d = [0u8; 40];
        assert!(!crate::win::removable_from_descriptor(&d).unwrap());
        d[10] = 1;
        assert!(crate::win::removable_from_descriptor(&d).unwrap());
        assert!(crate::win::removable_from_descriptor(&d[..8]).is_err());
    }

    #[test]
    fn letter_records_are_told_apart_from_guard_records() {
        let dir = Path::new(r"C:\x");
        assert!(is_record(&record_path(dir, "Z:")));
        assert!(!is_record(Path::new(r"C:\x\PhysicalDrive4.json")));
        let r = LetterRecord {
            disk: 4,
            letter: "Z:".into(),
            policies: vec![Bits {
                name: winpolicy::NO_DRIVES.into(),
                added: 1 << 25,
                existed: false,
            }],
        };
        let back: LetterRecord = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }

    /// Only folders directly in the mount base are ever removed, and a
    /// missing one is fine.
    #[test]
    fn only_our_own_mount_folders_are_removed() {
        assert!(remove_mount_folder(Path::new(r"C:\Windows")).is_some());
        assert!(remove_mount_folder(&mount_base().join("a").join("b")).is_some());
        assert!(remove_mount_folder(&mount_base().join("no-such-folder-fusabit")).is_none());
        let f = new_mount_folder().unwrap();
        assert_eq!(f.parent(), Some(mount_base().as_path()));
        assert_eq!(f.file_name().unwrap().len(), 32);
    }
}
