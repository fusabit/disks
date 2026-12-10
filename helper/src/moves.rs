//! Interrupted moves: what the helper keeps on the Mac's own disk so a
//! move the disk's disconnection interrupted can be finished later.
//!
//! Next to `disk-io`'s progress record (`journal`: `<name>.log`,
//! `<name>.chunk`) the helper keeps `<name>.json`: which disk and which
//! move it is (to recognise the disk when it is connected again, under
//! any identifier), the file system (the data at the old place may be
//! partly overwritten, so it can't be read from there) and the final size
//! (a move can grow the partition after the copy).
//!
//! Folder: `/Library/Application Support/Fusabit Disks/Moves` when the
//! helper runs as root (physical disks), the user's own
//! `~/Library/Application Support/Fusabit Disks/Moves` otherwise (disk
//! images). The app reads both to show "Resume interrupted move"; while a
//! record matches a disk, the helper refuses every other change to it.

use std::path::{Path, PathBuf};

use fusabit_core::{Disk, FsKind, PartitionScheme};
use serde::{Deserialize, Serialize};

/// Windows: `%ProgramData%\Fusabit Disks` (administrators; the helper
/// runs elevated) or the user's `%LOCALAPPDATA%\Fusabit Disks`.
#[cfg(windows)]
pub fn data_dir(admin: bool) -> PathBuf {
    let var = if admin { "ProgramData" } else { "LOCALAPPDATA" };
    std::env::var_os(var)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("Fusabit Disks")
}

/// Windows: `…\Fusabit Disks\Moves` (see [`data_dir`]).
#[cfg(windows)]
pub fn dir(admin: bool, _home: Option<&str>) -> PathBuf {
    data_dir(admin).join("Moves")
}

/// The folder for the helper running as root or as the user.
#[cfg(unix)]
pub fn dir(root: bool, home: Option<&str>) -> PathBuf {
    if root {
        PathBuf::from("/Library/Application Support/Fusabit Disks/Moves")
    } else {
        PathBuf::from(home.unwrap_or("/tmp"))
            .join("Library/Application Support/Fusabit Disks/Moves")
    }
}

/// One interrupted (or running) move.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MoveRecord {
    /// The disk's identifier when the move started (it may differ later).
    pub disk: String,
    pub disk_size: u64,
    /// "GPT" or "MBR".
    pub scheme: String,
    pub media_name: Option<String>,
    /// For a disk image: its file.
    pub image_path: Option<String>,
    /// The partition's name as shown in the app.
    pub name: String,
    /// [`FsKind::key`].
    pub fs: String,
    pub from: u64,
    pub to: u64,
    /// Bytes copied.
    pub len: u64,
    /// The partition's size after the move (larger than `len` when the
    /// move also grows it).
    pub size: u64,
}

impl MoveRecord {
    pub fn file_name(&self) -> String {
        fusabit_disk_io::journal::name(self.disk_size, self.from, self.to, self.len)
    }

    pub fn fs_kind(&self) -> FsKind {
        FsKind::from_key(&self.fs).unwrap_or(FsKind::Unknown)
    }

    /// `d` is the disk this move was interrupted on: the same image file,
    /// or the same size, table kind and model name, with the partition
    /// still at its old start (or already at its new one).
    pub fn matches(&self, d: &Disk) -> bool {
        let scheme = match d.scheme {
            PartitionScheme::Gpt => "GPT",
            PartitionScheme::Mbr => "MBR",
            _ => return false,
        };
        d.size == self.disk_size
            && scheme == self.scheme
            && d.media_name == self.media_name
            && d.image_path == self.image_path
            && d.partitions.iter().any(|p| {
                (p.offset == Some(self.from) || p.offset == Some(self.to)) && p.size >= self.len
            })
    }
}

/// Keeps `rec` before its copy starts.
pub fn save(dir: &Path, rec: &MoveRecord) -> Result<(), String> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{}.json", rec.file_name()));
    let json = serde_json::to_vec_pretty(rec).map_err(|e| e.to_string())?;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    o.mode(0o644);
    let mut f = o
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(&json)
        .and_then(|_| f.sync_all())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The copy of `rec` started and did not finish: its progress record is
/// still there.
pub fn interrupted(dir: &Path, rec: &MoveRecord) -> bool {
    dir.join(format!("{}.log", rec.file_name())).exists()
}

/// Removes `rec` and its progress record.
pub fn remove(dir: &Path, rec: &MoveRecord) {
    for ext in ["json", "log", "chunk"] {
        let _ = std::fs::remove_file(dir.join(format!("{}.{ext}", rec.file_name())));
    }
}

/// Every interrupted move in `dir`. A record whose copy never started (or
/// finished) is removed.
pub fn load_all(dir: &Path) -> Vec<MoveRecord> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("json") {
            continue;
        }
        let Ok(rec) = std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|b| serde_json::from_slice::<MoveRecord>(&b).map_err(|e| e.to_string()))
        else {
            continue;
        };
        if path.file_stem().and_then(|s| s.to_str()) != Some(rec.file_name().as_str()) {
            continue;
        }
        if interrupted(dir, &rec) {
            out.push(rec);
        } else {
            remove(dir, &rec);
        }
    }
    out.sort_by_key(MoveRecord::file_name);
    out
}

/// The interrupted move on `d`, if any.
pub fn pending_for<'a>(records: &'a [MoveRecord], d: &Disk) -> Option<&'a MoveRecord> {
    records.iter().find(|r| r.matches(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> MoveRecord {
        MoveRecord {
            disk: "disk4".into(),
            disk_size: 3 << 30,
            scheme: "GPT".into(),
            media_name: Some("Disk Image".into()),
            image_path: Some("/x/test.dmg".into()),
            name: "TEST FAT32".into(),
            fs: "fat32".into(),
            from: 600 << 20,
            to: 100 << 20,
            len: 300 << 20,
            size: 300 << 20,
        }
    }

    #[test]
    fn the_name_matches_disk_io() {
        let r = record();
        assert_eq!(
            r.file_name(),
            fusabit_disk_io::journal::name(r.disk_size, r.from, r.to, r.len)
        );
    }

    #[test]
    fn keeps_only_moves_whose_copy_started() {
        let dir = std::env::temp_dir().join(format!("fusabit-moves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = record();
        save(&dir, &r).unwrap();
        assert!(load_all(&dir).is_empty(), "no progress record: dropped");
        assert!(!dir.join(format!("{}.json", r.file_name())).exists());
        save(&dir, &r).unwrap();
        std::fs::write(dir.join(format!("{}.log", r.file_name())), b"x").unwrap();
        assert_eq!(load_all(&dir), vec![r.clone()]);
        remove(&dir, &r);
        assert!(load_all(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
