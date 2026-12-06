//! Strict checks on the two files the helper is given. It may run as root,
//! so it must not be tricked into reading or writing somewhere else:
//! - both files are in one private folder (a real folder, not a link, that
//!   only its owner can enter: mode 0700);
//! - the request is a regular file, not a link, owned by that folder's
//!   owner, writable by nobody else, at most `MAX_REQUEST_BYTES`;
//! - the events file is new (never an existing file or a link) and is
//!   handed to the folder's owner so the app can read and delete it.

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::protocol::{Request, MAX_REQUEST_BYTES};

const O_NOFOLLOW: i32 = 0x0100; // macOS <sys/fcntl.h>

/// The private folder both files must be in; returns it and its owner.
pub fn work_dir(request: &Path, events: &Path) -> Result<(PathBuf, u32), String> {
    let dir = request
        .parent()
        .filter(|d| d.is_absolute())
        .ok_or("the request path must be absolute")?;
    if events.parent() != Some(dir) {
        return Err("the request and events files must be in the same folder".into());
    }
    if events.file_name().is_none() || request.file_name().is_none() {
        return Err("bad file name".into());
    }
    let meta = fs::symlink_metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !meta.is_dir() {
        return Err(format!("{} is not a folder", dir.display()));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!("{} must be private (mode 0700)", dir.display()));
    }
    Ok((dir.to_path_buf(), meta.uid()))
}

/// Reads and parses the request file with the checks above.
pub fn read_request(path: &Path, owner: u32) -> Result<Request, String> {
    let shown = path.display();
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("open {shown}: {e}"))?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{shown} is not a regular file"));
    }
    if meta.uid() != owner {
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
/// owned by `owner` (when the helper may change owners, i.e. as root).
pub fn create_events(path: &Path, owner: u32) -> Result<File, String> {
    let f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(O_NOFOLLOW)
        .mode(0o644)
        .open(path)
        .map_err(|e| format!("create {}: {e}", path.display()))?;
    let me = f.metadata().map(|m| m.uid()).unwrap_or(owner);
    if me != owner {
        std::os::unix::fs::fchown(&f, Some(owner), None)
            .map_err(|e| format!("hand {} to its folder's owner: {e}", path.display()))?;
    }
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let (dir, owner) = work_dir(&r, &e).unwrap();
        assert_eq!(dir, d);
        assert_eq!(read_request(&r, owner).unwrap().disks, ["disk4"]);
        create_events(&e, owner).unwrap();
        assert!(
            create_events(&e, owner).is_err(),
            "an existing events file is never reused"
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn refuses_folders_others_can_enter_and_mixed_folders() {
        let d = private_dir("open", 0o755);
        let r = d.join("request.json");
        write(&r, REQ, 0o644);
        assert!(work_dir(&r, &d.join("e")).unwrap_err().contains("private"));
        let d2 = private_dir("other", 0o700);
        assert!(work_dir(&r, &d2.join("e"))
            .unwrap_err()
            .contains("same folder"));
        assert!(work_dir(Path::new("request.json"), Path::new("e")).is_err());
        fs::remove_dir_all(&d).unwrap();
        fs::remove_dir_all(&d2).unwrap();
    }

    #[test]
    fn refuses_writable_linked_or_foreign_requests() {
        let d = private_dir("bad", 0o700);
        let r = d.join("request.json");
        write(&r, REQ, 0o666);
        let (_, owner) = work_dir(&r, &d.join("e")).unwrap();
        assert!(read_request(&r, owner).unwrap_err().contains("writable"));
        write(&r, REQ, 0o644);
        assert!(read_request(&r, owner + 1).unwrap_err().contains("owner"));
        let link = d.join("link.json");
        symlink(&r, &link).unwrap();
        assert!(
            read_request(&link, owner).is_err(),
            "links are never followed"
        );
        let events_link = d.join("events.jsonl");
        symlink(d.join("elsewhere"), &events_link).unwrap();
        assert!(create_events(&events_link, owner).is_err());
        assert!(!d.join("elsewhere").exists());
        fs::remove_dir_all(&d).unwrap();
    }
}
