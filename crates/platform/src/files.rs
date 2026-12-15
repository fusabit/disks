//! Whether a mounted volume holds files of its own, by listing it
//! (read-only; needs no administrator rights): core's rule
//! (`alloc::dir_has_files`) decides which entries the system adds by
//! itself (`System Volume Information`, `$RECYCLE.BIN` without files,
//! `.fseventsd`, …) and don't count.

use std::path::{Path, PathBuf};

use fusabit_core::alloc::{dir_has_files, Entry};

/// `Some(true)` when the volume mounted at `root` holds anything a person
/// put there, `Some(false)` when it provably holds nothing, `None` when it
/// can't be listed.
pub fn listed_has_files(root: &Path) -> Option<bool> {
    let mut paths = vec![root.to_path_buf()];
    let list = |at: usize, paths: &mut Vec<PathBuf>| -> Result<Vec<Entry>, String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(&paths[at]).map_err(|e| e.to_string())? {
            let e = e.map_err(|e| e.to_string())?;
            let dir = e.file_type().map_err(|e| e.to_string())?.is_dir();
            paths.push(e.path());
            out.push(Entry {
                name: e.file_name().to_string_lossy().into_owned(),
                dir,
                location: (paths.len() - 1) as u64,
                len: 0,
            });
        }
        Ok(out)
    };
    let top = list(0, &mut paths).ok()?;
    let mut inner = |e: &Entry| list(e.location as usize, &mut paths);
    dir_has_files(top, false, 0, &mut inner).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_entries_and_empty_trash_are_no_files() {
        let root = std::env::temp_dir().join(format!("fusabit-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("System Volume Information")).unwrap();
        std::fs::write(root.join("System Volume Information").join("x"), b"x").unwrap();
        std::fs::create_dir_all(root.join("$RECYCLE.BIN").join("S-1-5-21")).unwrap();
        assert_eq!(listed_has_files(&root), Some(false));
        std::fs::write(
            root.join("$RECYCLE.BIN").join("S-1-5-21").join("$R1.txt"),
            b"x",
        )
        .unwrap();
        assert_eq!(listed_has_files(&root), Some(true));
        std::fs::remove_dir_all(root.join("$RECYCLE.BIN")).unwrap();
        std::fs::write(root.join("notes.txt"), b"x").unwrap();
        assert_eq!(listed_has_files(&root), Some(true));
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(listed_has_files(&root), None);
    }
}
