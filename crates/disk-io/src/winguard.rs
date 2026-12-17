//! Windows: keeps a disk's volumes out of the way for a whole Apply, like
//! the Mac's mount guard.
//!
//! - **No drive letters during the run.** The disk's volumes lose their
//!   drive letters and mount folders (`DeleteVolumeMountPointW`), and the
//!   mount manager's automount is turned off (it is a system-wide setting:
//!   `IOCTL_MOUNTMGR_SET_AUTO_MOUNT`), so a partition made or formatted
//!   during the run gets no letter, and Explorer never opens one half
//!   made ("H:\ is not accessible", "You need to format the disk").
//! - **Locked and dismounted between commands.** Every volume of the disk
//!   is held locked (`FSCTL_LOCK_VOLUME`, never forced: one an app keeps
//!   open is left alone, and the step that needs it then stops with "in
//!   use") and dismounted. [`Guard::pause`] lets go while a command or a
//!   scan runs (they open the volume themselves); [`Guard::resume`] takes
//!   them again, new volumes included.
//! - **Restored at the end** ([`Guard::restore`]): the helper says which
//!   partition (by start, moves followed) gets which paths back, and which
//!   new partitions get a free letter.
//!
//! What it changed is written first to a record in the helper's folder
//! (`%ProgramData%\Fusabit Disks\Guard\`): if the helper ends without
//! restoring (a crash), the next helper run puts automount and the letters
//! back ([`recover`]). Nothing is written to the disk itself.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{
    DeleteVolumeMountPointW, GetLogicalDrives, GetVolumePathNamesForVolumeNameW,
    SetVolumeMountPointW,
};

use crate::win;

/// `CTL_CODE(MOUNTMGRCONTROLTYPE 0x6D, 15, METHOD_BUFFERED, FILE_ANY_ACCESS)`.
const IOCTL_MOUNTMGR_QUERY_AUTO_MOUNT: u32 = (0x6D << 16) | (15 << 2);
/// `CTL_CODE(0x6D, 16, METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS)`.
const IOCTL_MOUNTMGR_SET_AUTO_MOUNT: u32 = (0x6D << 16) | (3 << 14) | (16 << 2);

/// What a guard changed, kept on disk until it is put back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Saved {
    pub disk: u32,
    /// Automount was on, and this guard turned it off.
    pub automount_off: bool,
    pub paths: Vec<SavedPaths>,
    /// Policy bits this guard set (removable media: no AutoPlay for
    /// removable drives while the run lasts).
    #[serde(default)]
    pub policies: Vec<crate::winpolicy::Bits>,
}

/// A volume's drive letters and mount folders before the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedPaths {
    /// Where its partition started on the disk.
    pub start: u64,
    /// `\\?\Volume{…}\`.
    pub volume: String,
    /// `E:\`, `C:\mnt\data\`.
    pub paths: Vec<String>,
}

/// One partition's access paths at the end of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restore {
    /// The paths it had (each only if still free).
    Paths(Vec<String>),
    /// A new partition: the first free drive letter.
    NewLetter,
}

struct State {
    held: Option<win::Held>,
    saved: Saved,
    done: bool,
}

/// How many guards this process holds: while one does, an Apply runs and
/// no volume it changes may be reached by a drive letter (`winstorage`).
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// True while an Apply's guard holds a disk in this process.
pub fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst) > 0
}

pub struct Guard {
    marker: PathBuf,
    state: Mutex<State>,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// `PhysicalDrive4` → 4.
pub fn disk_number(id: &str) -> Option<u32> {
    id.strip_prefix("PhysicalDrive")
        .filter(|n| !n.is_empty() && n.len() <= 6 && n.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse().ok())
}

/// The record's file for disk `n`.
pub fn marker_path(dir: &Path, n: u32) -> PathBuf {
    dir.join(format!("PhysicalDrive{n}.json"))
}

fn mount_manager() -> std::io::Result<std::os::windows::io::OwnedHandle> {
    win::open_volume(
        r"\\.\MountPointManager",
        win::GENERIC_READ | win::GENERIC_WRITE,
    )
}

/// Whether the mount manager gives new volumes letters by itself.
pub fn automount_enabled() -> std::io::Result<bool> {
    let h = mount_manager()?;
    let mut state = 0i32;
    win::ioctl_in(
        &h,
        IOCTL_MOUNTMGR_QUERY_AUTO_MOUNT,
        &[],
        &mut state as *mut i32 as *mut core::ffi::c_void,
        4,
    )?;
    Ok(state == 1)
}

fn set_automount(on: bool) -> std::io::Result<()> {
    let h = mount_manager()?;
    let state: i32 = i32::from(on);
    win::ioctl_in(
        &h,
        IOCTL_MOUNTMGR_SET_AUTO_MOUNT,
        &state.to_ne_bytes(),
        std::ptr::null_mut(),
        0,
    )
    .map(|_| ())
}

/// Splits a list of NUL-terminated strings ending with an empty one.
pub fn split_multi(buf: &[u16]) -> Vec<String> {
    buf.split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// A volume's drive letters and mount folders (`volume` ends with `\`).
pub(crate) fn paths_of(volume: &str) -> Vec<String> {
    let w = wide(volume);
    let mut buf = vec![0u16; 1024];
    let mut len = 0u32;
    // SAFETY: valid strings and our buffer with its length.
    let ok = unsafe {
        GetVolumePathNamesForVolumeNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, &mut len)
    } != 0;
    if ok {
        split_multi(&buf)
    } else {
        Vec::new()
    }
}

pub(crate) fn remove_path(path: &str) -> bool {
    let w = wide(path);
    // SAFETY: a valid wide string.
    unsafe { DeleteVolumeMountPointW(w.as_ptr()) != 0 }
}

pub(crate) fn set_path(path: &str, volume: &str) -> bool {
    let (p, v) = (wide(path), wide(volume));
    // SAFETY: valid wide strings.
    unsafe { SetVolumeMountPointW(p.as_ptr(), v.as_ptr()) != 0 }
}

/// Drive letters in use now, as a bit mask (A = bit 0).
pub(crate) fn letters_in_use() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetLogicalDrives() }
}

/// The first free letter from D on (A–C are left alone), as `X:\`.
pub fn free_letter(in_use: u32) -> Option<String> {
    (3..26u32)
        .find(|i| in_use & (1 << i) == 0)
        .map(|i| format!("{}:\\", (b'A' + i as u8) as char))
}

/// Whether `path` is a drive letter (`E:\`) that is taken now.
fn letter_taken(path: &str, in_use: u32) -> bool {
    let b = path.as_bytes();
    b.len() == 3
        && b[1] == b':'
        && b[0].is_ascii_alphabetic()
        && in_use & (1 << (b[0].to_ascii_uppercase() - b'A')) != 0
}

/// The disk's volumes as (`\\?\Volume{…}\`, start of its partition).
fn disk_volumes(n: u32) -> Vec<(String, u64)> {
    win::volumes()
        .into_iter()
        .filter_map(|(path, ext)| match ext[..] {
            [(d, start, _)] if d == n => Some((format!("{path}\\"), start)),
            _ => None,
        })
        .collect()
}

/// Locks and dismounts what can be locked (never forced).
///
/// Right after a partition is deleted, Windows still lists its volume
/// for a moment while it tears it down, and opening it is refused
/// ("Access is denied"). So a volume that could not be locked is tried
/// again for up to about a second; one that is no longer listed was
/// being removed and is not reported. Only a volume still there and
/// still refused is named (an app keeps it open; the step that changes
/// it then stops with "in use" when its own `release` can't lock it).
fn lock_all(n: u32) -> Option<win::Held> {
    let (mut held, mut skipped) = win::lock_volumes_best_effort(n, None);
    for _ in 0..5 {
        if skipped.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        let listed: Vec<String> = disk_volumes(n)
            .into_iter()
            .map(|(v, _)| v.trim_end_matches('\\').to_string())
            .collect();
        let retry: Vec<String> = skipped
            .into_iter()
            .map(|(v, _)| v)
            .filter(|v| listed.contains(v))
            .collect();
        if retry.is_empty() {
            skipped = Vec::new();
            break;
        }
        let (more, still) = win::lock_volumes_best_effort(n, Some(&retry));
        held.extend(more);
        skipped = still;
    }
    for (v, why) in still_listed(n, skipped) {
        eprintln!("fusabit-helper: could not hold {v} unmounted ({why}); an app may have files open on it");
    }
    Some(held)
}

/// The skipped volumes Windows still lists on disk `n`.
fn still_listed(n: u32, skipped: Vec<(String, String)>) -> Vec<(String, String)> {
    if skipped.is_empty() {
        return skipped;
    }
    let listed: Vec<String> = disk_volumes(n).into_iter().map(|(v, _)| v).collect();
    only_listed(skipped, &listed)
}

/// The volumes of `skipped` that `listed` still has (with or without the
/// trailing `\`).
fn only_listed(skipped: Vec<(String, String)>, listed: &[String]) -> Vec<(String, String)> {
    skipped
        .into_iter()
        .filter(|(v, _)| {
            listed
                .iter()
                .any(|l| l.trim_end_matches('\\') == v.trim_end_matches('\\'))
        })
        .collect()
}

fn write_marker(path: &Path, saved: &Saved) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::fs::File::create(path)?;
    f.write_all(&serde_json::to_vec_pretty(saved).map_err(std::io::Error::other)?)?;
    f.sync_all()
}

/// Puts back what `saved` recorded, by volume (a guard that could not
/// restore, or a helper that crashed): paths still free, and automount.
fn put_back(saved: &Saved) {
    let in_use = letters_in_use();
    for s in &saved.paths {
        for p in &s.paths {
            if !letter_taken(p, in_use) && !set_path(p, &s.volume) {
                eprintln!("fusabit-helper: could not give {} back to {}", p, s.volume);
            }
        }
    }
    if saved.automount_off {
        if let Err(e) = set_automount(true) {
            eprintln!("fusabit-helper: could not turn automount on again: {e}");
        }
    }
    for n in undo_policies(saved) {
        eprintln!("fusabit-helper: {n}");
    }
}

/// Takes away the policy bits the guard set.
fn undo_policies(saved: &Saved) -> Vec<String> {
    let mut notes = Vec::new();
    for b in saved.policies.iter().rev() {
        let absent = crate::winpolicy::absent_value(&b.name);
        if let Err(e) = crate::winpolicy::undo(b, absent) {
            notes.push(format!("The {} policy could not be put back: {e}", b.name));
        }
    }
    notes
}

/// On removable media Windows may give a new volume a drive letter even
/// with automount off, and Explorer would offer AutoPlay ("You need to
/// format the disk") for a partition half made: removable drives get no
/// AutoPlay while the run lasts (only the bit we add, taken away at the
/// end).
fn removable_policies(n: u32) -> Vec<crate::winpolicy::Bits> {
    if !win::removable_media(n).unwrap_or(false) {
        return Vec::new();
    }
    let name = crate::winpolicy::NO_DRIVE_TYPE_AUTORUN;
    match crate::winpolicy::plan(
        name,
        crate::winpolicy::REMOVABLE_TYPE,
        crate::winpolicy::absent_value(name),
    ) {
        Ok(b) => vec![b],
        Err(e) => {
            eprintln!("fusabit-helper: could not read the {name} policy: {e}");
            Vec::new()
        }
    }
}

/// At the helper's start: puts back what a guard of an earlier run that
/// ended without restoring (a crash) changed.
pub fn recover(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        if crate::winletter::is_record(&path) {
            crate::winletter::recover(&path);
            continue;
        }
        if path.extension().is_some_and(|x| x == "json") {
            if let Ok(saved) = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<Saved>(&b).map_err(|e| e.to_string()))
            {
                put_back(&saved);
            }
            let _ = std::fs::remove_file(&path);
        }
    }
}

impl Guard {
    /// Starts guarding disk `id` (`PhysicalDriveN`); `dir` keeps the record.
    pub fn new(id: &str, dir: &Path) -> Result<Guard, String> {
        let n = disk_number(id).ok_or_else(|| format!("{id} is not a Windows disk"))?;
        let marker = marker_path(dir, n);
        let auto = automount_enabled().map_err(|e| format!("could not read automount: {e}"))?;
        let saved = Saved {
            disk: n,
            automount_off: auto,
            paths: disk_volumes(n)
                .into_iter()
                .map(|(volume, start)| SavedPaths {
                    paths: paths_of(&volume),
                    volume,
                    start,
                })
                .filter(|s| !s.paths.is_empty())
                .collect(),
            policies: removable_policies(n),
        };
        // The record first: whatever happens next can be put back.
        write_marker(&marker, &saved).map_err(|e| format!("{}: {e}", marker.display()))?;
        for b in &saved.policies {
            if let Err(e) = crate::winpolicy::apply(b, crate::winpolicy::absent_value(&b.name)) {
                eprintln!("fusabit-helper: could not turn AutoPlay off for removable drives: {e}");
            }
        }
        if auto {
            if let Err(e) = set_automount(false) {
                let _ = std::fs::remove_file(&marker);
                return Err(format!("could not turn automount off: {e}"));
            }
        }
        for s in &saved.paths {
            for p in &s.paths {
                if !remove_path(p) {
                    eprintln!("fusabit-helper: could not remove {p} from {}", s.volume);
                }
            }
        }
        ACTIVE.fetch_add(1, Ordering::SeqCst);
        Ok(Guard {
            marker,
            state: Mutex::new(State {
                held: lock_all(n),
                saved,
                done: false,
            }),
        })
    }

    /// The paths each partition had (by start) before the run.
    pub fn saved(&self) -> Vec<(u64, Vec<String>)> {
        let s = self.state.lock().unwrap();
        s.saved
            .paths
            .iter()
            .map(|p| (p.start, p.paths.clone()))
            .collect()
    }

    /// Lets go of the volumes (a command or a scan opens them itself).
    pub fn pause(&self) {
        self.state.lock().unwrap().held = None;
    }

    /// Takes the volumes again (new ones too), and removes any letter
    /// that appeared meanwhile.
    pub fn resume(&self) {
        let mut s = self.state.lock().unwrap();
        if s.done {
            return;
        }
        let n = s.saved.disk;
        for (volume, _) in disk_volumes(n) {
            for p in paths_of(&volume) {
                remove_path(&p);
            }
        }
        s.held = lock_all(n);
    }

    /// The end of the run: each listed partition (by start) gets its
    /// paths back or a new letter; automount is put back. Returns what
    /// could not be done, in plain words.
    pub fn restore(&self, plan: &[(u64, Restore)]) -> Vec<String> {
        let mut s = self.state.lock().unwrap();
        s.held = None;
        let n = s.saved.disk;
        let mut notes = Vec::new();
        // Windows may list a volume a moment after its partition.
        let mut volumes = disk_volumes(n);
        for attempt in 0..10 {
            if plan
                .iter()
                .all(|(start, _)| volumes.iter().any(|(_, o)| o == start))
            {
                break;
            }
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            volumes = disk_volumes(n);
        }
        for (start, what) in plan {
            let Some((volume, _)) = volumes.iter().find(|(_, o)| o == start) else {
                continue;
            };
            let in_use = letters_in_use();
            match what {
                Restore::Paths(paths) => {
                    for p in paths {
                        if letter_taken(p, in_use) || !set_path(p, volume) {
                            notes.push(format!(
                                "{p} could not be given back to the partition at byte {start}: it is in use."
                            ));
                        }
                    }
                }
                Restore::NewLetter => {
                    if let Some(l) = free_letter(in_use) {
                        if !set_path(&l, volume) {
                            notes.push(format!(
                                "The partition at byte {start} got no drive letter."
                            ));
                        }
                    }
                }
            }
        }
        if s.saved.automount_off {
            if let Err(e) = set_automount(true) {
                notes.push(format!("Automount could not be turned on again: {e}"));
            }
        }
        notes.extend(undo_policies(&s.saved));
        s.done = true;
        let _ = std::fs::remove_file(&self.marker);
        notes
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        let mut s = self.state.lock().unwrap();
        s.held = None;
        if !s.done {
            put_back(&s.saved);
            let _ = std::fs::remove_file(&self.marker);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_manager_codes_are_the_sdk_values() {
        assert_eq!(IOCTL_MOUNTMGR_QUERY_AUTO_MOUNT, 0x006D_003C);
        assert_eq!(IOCTL_MOUNTMGR_SET_AUTO_MOUNT, 0x006D_C040);
    }

    #[test]
    fn only_physical_drives_are_guarded() {
        assert_eq!(disk_number("PhysicalDrive4"), Some(4));
        for bad in [
            "disk4",
            "PhysicalDrive",
            "PhysicalDrive4x",
            "Harddisk4Partition2",
        ] {
            assert_eq!(disk_number(bad), None, "{bad}");
        }
    }

    #[test]
    fn new_letters_skip_a_to_c_and_letters_in_use() {
        // A, B, C, D and E in use.
        assert_eq!(free_letter(0b11111).as_deref(), Some(r"F:\"));
        assert_eq!(free_letter(0).as_deref(), Some(r"D:\"));
        assert_eq!(free_letter(u32::MAX), None);
        assert!(letter_taken(r"e:\", 0b10000));
        assert!(!letter_taken(r"F:\", 0b10000));
        assert!(
            !letter_taken(r"C:\mnt\data\", u32::MAX),
            "folders are not letters"
        );
    }

    #[test]
    fn the_record_survives_a_crash_and_is_put_back_once() {
        let dir = std::env::temp_dir().join(format!("fusabit-guard-{}", std::process::id()));
        let saved = Saved {
            disk: 7,
            automount_off: false,
            policies: Vec::new(),
            paths: vec![SavedPaths {
                start: 1 << 20,
                // No such volume: putting back does nothing.
                volume: r"\\?\Volume{00000000-0000-0000-0000-000000000000}\".into(),
                paths: vec![r"Q:\".into()],
            }],
        };
        write_marker(&marker_path(&dir, 7), &saved).unwrap();
        let read: Saved =
            serde_json::from_slice(&std::fs::read(marker_path(&dir, 7)).unwrap()).unwrap();
        assert_eq!(read, saved);
        recover(&dir);
        assert!(
            !marker_path(&dir, 7).exists(),
            "recovered records are removed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A record from before policies were kept still reads.
    #[test]
    fn older_records_read() {
        let old = r#"{"disk":3,"automountOff":true,"paths":[]}"#;
        let s: Saved = serde_json::from_str(old).unwrap();
        assert!(s.automount_off && s.policies.is_empty());
    }

    #[test]
    fn a_volume_that_went_away_is_not_reported() {
        let skipped = vec![
            (
                r"\\?\Volume{a}".to_string(),
                "Access is denied.".to_string(),
            ),
            (
                r"\\?\Volume{b}".to_string(),
                "Access is denied.".to_string(),
            ),
        ];
        // {a} was the deleted partition's volume: no longer listed.
        let left = only_listed(skipped, &[r"\\?\Volume{b}\".to_string()]);
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].0, r"\\?\Volume{b}");
        assert!(only_listed(Vec::new(), &[]).is_empty());
    }

    #[test]
    fn multi_strings_split() {
        let w: Vec<u16> = "E:\\\0C:\\mnt\\\0\0".encode_utf16().collect();
        assert_eq!(split_multi(&w), vec![r"E:\", r"C:\mnt\"]);
        assert!(split_multi(&[0, 0]).is_empty());
    }
}
