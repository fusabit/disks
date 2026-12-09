//! Strict checks on the two files the helper is given. It may run as root,
//! so it must not be tricked into reading or writing somewhere else:
//! - both files are in one private folder (a real folder, not a link, that
//!   only its owner can enter: mode 0700);
//! - the request is a regular file, not a link, owned by that folder's
//!   owner, writable by nobody else, at most `MAX_REQUEST_BYTES`;
//! - the events file is new (never an existing file or a link) and is
//!   handed to the folder's owner so the app can read and delete it;
//! - the folder is opened once and both files are opened relative to that
//!   handle (`openat`), so a path changed after the checks is never used;
//! - started by a user through the prompt, the folder must be that user's.

use std::ffi::CString;
use std::fs::File;
use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::protocol::{Request, MAX_REQUEST_BYTES};

// macOS <sys/fcntl.h>
const O_RDONLY: i32 = 0x0000;
const O_WRONLY: i32 = 0x0001;
const O_NOFOLLOW: i32 = 0x0100;
const O_CREAT: i32 = 0x0200;
const O_EXCL: i32 = 0x0800;
const O_DIRECTORY: i32 = 0x0010_0000;
const O_CLOEXEC: i32 = 0x0100_0000;

extern "C" {
    fn open(path: *const std::ffi::c_char, flags: i32, ...) -> i32;
    fn openat(fd: i32, path: *const std::ffi::c_char, flags: i32, ...) -> i32;
}

/// The private folder, held open: both files are opened relative to this
/// handle, so the folder checked is the folder used, even if its path is
/// changed (a parent renamed, a link put in its place) in the meantime.
#[derive(Debug)]
pub struct WorkDir {
    pub path: PathBuf,
    /// The folder's owner: the request must be theirs, the events file
    /// is handed to them.
    pub owner: u32,
    dir: File,
}

impl WorkDir {
    fn open_in(&self, name: &Path, flags: i32, mode: u32) -> std::io::Result<File> {
        use std::os::fd::AsRawFd;
        let c = CString::new(name.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
        // SAFETY: a valid C string and a folder handle we own; the result
        // is a new descriptor we take ownership of.
        let fd = unsafe { openat(self.dir.as_raw_fd(), c.as_ptr(), flags | O_CLOEXEC, mode) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` was just opened and is owned by nobody else.
        Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
    }
}

/// The plain file name of `path` (no folder part, not `.` or `..`).
fn name_of(path: &Path) -> Result<&Path, String> {
    path.file_name()
        .map(Path::new)
        .ok_or_else(|| "bad file name".to_string())
}

/// The private folder both files must be in. `invoker`: the real user id
/// the helper was started with (before it became root); when that is not
/// root, the folder must be theirs.
pub fn work_dir(request: &Path, events: &Path, invoker: Option<u32>) -> Result<WorkDir, String> {
    let dir = request
        .parent()
        .filter(|d| d.is_absolute())
        .ok_or("the request path must be absolute")?;
    if events.parent() != Some(dir) {
        return Err("the request and events files must be in the same folder".into());
    }
    name_of(events)?;
    name_of(request)?;
    let c = CString::new(dir.as_os_str().as_bytes()).map_err(|_| "bad folder name")?;
    // SAFETY: a valid C string; the result is a new descriptor we own.
    let fd = unsafe { open(c.as_ptr(), O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC) };
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        return Err(format!(
            "{}: {e} (it must be a real folder, not a link)",
            dir.display()
        ));
    }
    // SAFETY: `fd` was just opened and is owned by nobody else.
    let handle = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    let meta = handle
        .metadata()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!("{} must be private (mode 0700)", dir.display()));
    }
    if let Some(uid) = invoker.filter(|&u| u != 0) {
        if meta.uid() != uid {
            return Err(format!(
                "{} does not belong to the user who started the helper",
                dir.display()
            ));
        }
    }
    Ok(WorkDir {
        path: dir.to_path_buf(),
        owner: meta.uid(),
        dir: handle,
    })
}

/// Reads and parses the request file with the checks above.
pub fn read_request(dir: &WorkDir, path: &Path) -> Result<Request, String> {
    let shown = path.display();
    let f = dir
        .open_in(name_of(path)?, O_RDONLY | O_NOFOLLOW, 0)
        .map_err(|e| format!("open {shown}: {e}"))?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{shown} is not a regular file"));
    }
    if meta.uid() != dir.owner {
        return Err(format!(
            "{shown} does not belong to the owner of its folder"
        ));
    }
    if meta.permissions().mode() & 0o022 != 0 {
        return Err(format!("{shown} must not be writable by others"));
    }
    if meta.len() > MAX_REQUEST_BYTES {
        return Err(format!("{shown} is too large"));
    }
    let mut text = String::new();
    f.take(MAX_REQUEST_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("read {shown}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("the request is not valid: {e}"))
}

/// Creates the events file (new only, no links), readable by everyone and
/// owned by the folder's owner (when the helper may change owners, i.e.
/// as root).
pub fn create_events(dir: &WorkDir, path: &Path) -> Result<File, String> {
    let f = dir
        .open_in(
            name_of(path)?,
            O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW,
            0o644,
        )
        .map_err(|e| format!("create {}: {e}", path.display()))?;
    let me = f.metadata().map(|m| m.uid()).unwrap_or(dir.owner);
    if me != dir.owner {
        std::os::unix::fs::fchown(&f, Some(dir.owner), None)
            .map_err(|e| format!("hand {} to its folder's owner: {e}", path.display()))?;
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, DirBuilderExt};

    fn private_dir(name: &str, mode: u32) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("fusabit-files-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::DirBuilder::new().mode(mode).create(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(mode)).unwrap();
        d
    }

    fn write(path: &Path, text: &str, mode: u32) {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    const REQ: &str = r#"{"version":1,"disks":["disk4"],"operations":[{"kind":"deletePartition","disk":"disk4","partition":"disk4s1"}]}"#;

    #[test]
    fn accepts_files_in_a_private_folder() {
        let d = private_dir("ok", 0o700);
        let (r, e) = (d.join("request.json"), d.join("events.jsonl"));
        write(&r, REQ, 0o644);
        let w = work_dir(&r, &e, None).unwrap();
        assert_eq!(w.path, d);
        assert_eq!(read_request(&w, &r).unwrap().disks, ["disk4"]);
        create_events(&w, &e).unwrap();
        assert!(
            create_events(&w, &e).is_err(),
            "an existing events file is never reused"
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn refuses_folders_others_can_enter_and_mixed_folders() {
        let d = private_dir("open", 0o755);
        let r = d.join("request.json");
        write(&r, REQ, 0o644);
        assert!(work_dir(&r, &d.join("e"), None)
            .unwrap_err()
            .contains("private"));
        let d2 = private_dir("other", 0o700);
        assert!(work_dir(&r, &d2.join("e"), None)
            .unwrap_err()
            .contains("same folder"));
        assert!(work_dir(Path::new("request.json"), Path::new("e"), None).is_err());
        fs::remove_dir_all(&d).unwrap();
        fs::remove_dir_all(&d2).unwrap();
    }

    #[test]
    fn refuses_writable_linked_or_foreign_requests() {
        let d = private_dir("bad", 0o700);
        let r = d.join("request.json");
        write(&r, REQ, 0o666);
        let mut w = work_dir(&r, &d.join("e"), None).unwrap();
        assert!(read_request(&w, &r).unwrap_err().contains("writable"));
        write(&r, REQ, 0o644);
        w.owner += 1;
        assert!(read_request(&w, &r).unwrap_err().contains("owner"));
        w.owner -= 1;
        let link = d.join("link.json");
        symlink(&r, &link).unwrap();
        assert!(read_request(&w, &link).is_err(), "links are never followed");
        let events_link = d.join("events.jsonl");
        symlink(d.join("elsewhere"), &events_link).unwrap();
        assert!(create_events(&w, &events_link).is_err());
        assert!(!d.join("elsewhere").exists());
        fs::remove_dir_all(&d).unwrap();
    }

    /// The folder is held open once checked: if its path is replaced
    /// afterwards (by a link to another folder), the files are still read
    /// and created in the folder that was checked.
    #[test]
    fn a_folder_swapped_after_the_check_is_not_used() {
        let d = private_dir("swap", 0o700);
        let (r, e) = (d.join("request.json"), d.join("events.jsonl"));
        write(&r, REQ, 0o644);
        let w = work_dir(&r, &e, None).unwrap();
        let moved = d.with_extension("moved");
        let _ = fs::remove_dir_all(&moved);
        fs::rename(&d, &moved).unwrap();
        let elsewhere = private_dir("swap-target", 0o700);
        symlink(&elsewhere, &d).unwrap();
        assert_eq!(read_request(&w, &r).unwrap().disks, ["disk4"]);
        create_events(&w, &e).unwrap();
        assert!(moved.join("events.jsonl").exists());
        assert!(!elsewhere.join("events.jsonl").exists());
        // And a folder that is a link is refused from the start.
        assert!(work_dir(&r, &e, None).unwrap_err().contains("not a link"));
        fs::remove_file(&d).unwrap();
        fs::remove_dir_all(&moved).unwrap();
        fs::remove_dir_all(&elsewhere).unwrap();
    }

    /// Started by a user through the prompt, the helper only takes files
    /// from a folder of that user.
    #[test]
    fn the_folder_must_belong_to_the_user_who_started_the_helper() {
        let d = private_dir("invoker", 0o700);
        let r = d.join("request.json");
        write(&r, REQ, 0o644);
        let mine = fs::metadata(&d).unwrap().uid();
        work_dir(&r, &d.join("e"), Some(mine)).unwrap();
        // Root (osascript's prompt sets both ids) is not checked.
        work_dir(&r, &d.join("e"), Some(0)).unwrap();
        assert!(work_dir(&r, &d.join("e"), Some(mine + 1))
            .unwrap_err()
            .contains("does not belong"));
        fs::remove_dir_all(&d).unwrap();
    }
}
