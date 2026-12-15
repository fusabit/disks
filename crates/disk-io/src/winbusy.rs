//! Windows: a volume that can't be locked because something has it open.
//!
//! Right after a volume gets a drive letter, Windows itself often opens it
//! for a moment (Explorer's AutoPlay, Windows Defender, Search indexing a
//! new volume), so a lock that fails is tried again for a few seconds
//! ([`retry_while_busy`]) before it counts as "in use". Then the message
//! names the apps that have files open on it, from the Restart Manager
//! (`RmGetList`, the list Windows' own "file in use" dialogs show), as the
//! macOS version names them from `lsof`. Read-only: nothing is closed or
//! stopped, and nothing is ever forced.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_MORE_DATA;
use windows_sys::Win32::System::RestartManager::{
    RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY,
    RM_PROCESS_INFO,
};

use crate::win::LockError;

/// How long a busy volume is tried again before it counts as in use.
pub const BUSY_WAIT: Duration = Duration::from_secs(10);
const BUSY_STEP: Duration = Duration::from_millis(500);

/// At most this many files and folders of a volume are given to the
/// Restart Manager (the first levels; a full walk of a large volume would
/// take too long).
const MAX_FILES: usize = 2000;

/// Runs `attempt` until it succeeds, fails for another reason than "in
/// use", or `max` has passed; waits `step` between tries with `sleep`.
pub fn retry_while_busy<T>(
    max: Duration,
    step: Duration,
    mut attempt: impl FnMut() -> Result<T, LockError>,
    mut sleep: impl FnMut(Duration),
    mut now: impl FnMut() -> Instant,
) -> Result<T, LockError> {
    let started = now();
    loop {
        match attempt() {
            Err(LockError::InUse(v)) if now().duration_since(started) < max => {
                let _ = v;
                sleep(step);
            }
            other => return other,
        }
    }
}

/// [`crate::win::lock_volumes`] tried again while something has a volume
/// open for a moment.
pub fn lock_volumes_waiting(n: u32, start: Option<u64>) -> Result<crate::win::Held, LockError> {
    retry_while_busy(
        BUSY_WAIT,
        BUSY_STEP,
        || crate::win::lock_volumes(n, start),
        std::thread::sleep,
        Instant::now,
    )
}

/// The plain-language message for a volume that stayed in use: its drive
/// letter or folder when it has one, and the apps found.
pub fn busy_text(volume: &str, paths: &[String], apps: &[String]) -> String {
    let what = paths
        .first()
        .map(|p| p.trim_end_matches('\\').to_string())
        .unwrap_or_else(|| volume.trim_end_matches('\\').to_string());
    match apps {
        [] => format!(
            "{what} is in use: an app or Windows has it open (an Explorer \
             window, a virus scan or indexing of the volume). Close what uses \
             it and try again."
        ),
        [one] => format!("{what} is in use: {one} has files open on it. Close them and try again."),
        many => format!(
            "{what} is in use: {} and {} have files open on it. Close them and try again.",
            many[..many.len() - 1].join(", "),
            many[many.len() - 1]
        ),
    }
}

/// [`busy_text`] for `volume` (`\\?\Volume{…}`, with or without the
/// trailing `\`), with the apps the Restart Manager names.
pub fn in_use_message(volume: &str) -> String {
    let with_slash = format!("{}\\", volume.trim_end_matches('\\'));
    let paths = crate::winguard::paths_of(&with_slash);
    let root = paths.first().map(PathBuf::from);
    let apps = root
        .map(|r| app_names(&apps_using(&files_of(&r, MAX_FILES))))
        .unwrap_or_default();
    busy_text(volume, &paths, &apps)
}

/// Files and folders under `root`, breadth first, at most `max` (the root
/// itself first).
pub fn files_of(root: &Path, max: usize) -> Vec<PathBuf> {
    let mut out = vec![root.to_path_buf()];
    let mut i = 0;
    while i < out.len() && out.len() < max {
        let dir = out[i].clone();
        i += 1;
        if !dir.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            if out.len() >= max {
                break;
            }
            out.push(e.path());
        }
    }
    out
}

/// The processes that have any of `files` open (pid, name), as the
/// Restart Manager reports them; empty when it can't tell. Only files
/// count: a folder makes the Restart Manager refuse the whole list, so
/// folders are left out, and files go in batches (one it refuses never
/// hides the others).
pub fn apps_using(files: &[PathBuf]) -> Vec<(u32, String)> {
    let files: Vec<&PathBuf> = files.iter().filter(|p| p.is_file()).collect();
    let mut found = Vec::new();
    for batch in files.chunks(200) {
        for app in apps_using_batch(batch) {
            if !found.contains(&app) {
                found.push(app);
            }
        }
    }
    found
}

fn apps_using_batch(files: &[&PathBuf]) -> Vec<(u32, String)> {
    if files.is_empty() {
        return Vec::new();
    }
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: our out-pointers and a key buffer of the documented size.
    if unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) } != 0 {
        return Vec::new();
    }
    let wide: Vec<Vec<u16>> = files
        .iter()
        .map(|p| p.as_os_str().encode_wide_nul())
        .collect();
    let ptrs: Vec<*const u16> = wide.iter().map(|w| w.as_ptr()).collect();
    let mut found = Vec::new();
    // SAFETY: `ptrs` points at NUL-terminated strings that outlive the
    // call; no applications or services are passed.
    let registered = unsafe {
        RmRegisterResources(
            session,
            ptrs.len() as u32,
            ptrs.as_ptr(),
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
        )
    } == 0;
    if registered {
        let mut room = 16u32;
        for _ in 0..4 {
            let mut needed = 0u32;
            let mut count = room;
            let mut reasons = 0u32;
            // SAFETY: a zeroed RM_PROCESS_INFO is a valid value.
            let mut info: Vec<RM_PROCESS_INFO> =
                (0..room).map(|_| unsafe { std::mem::zeroed() }).collect();
            // SAFETY: `info` has room for `count` entries.
            let r = unsafe {
                RmGetList(
                    session,
                    &mut needed,
                    &mut count,
                    info.as_mut_ptr(),
                    &mut reasons,
                )
            };
            if r == ERROR_MORE_DATA {
                room = needed.max(room) + 4;
                continue;
            }
            if r == 0 {
                for p in &info[..count as usize] {
                    let end = p.strAppName.iter().position(|&c| c == 0).unwrap_or(256);
                    let name = String::from_utf16_lossy(&p.strAppName[..end]);
                    found.push((p.Process.dwProcessId, name));
                }
            }
            break;
        }
    }
    // SAFETY: the session started above.
    unsafe { RmEndSession(session) };
    found
}

/// Distinct names, in the order found, without our own process.
pub fn app_names(apps: &[(u32, String)]) -> Vec<String> {
    let me = std::process::id();
    let mut names: Vec<String> = Vec::new();
    for (pid, name) in apps {
        let name = name.trim();
        if *pid == me || name.is_empty() || names.iter().any(|n| n == name) {
            continue;
        }
        names.push(name.to_string());
    }
    names
}

trait EncodeWideNul {
    fn encode_wide_nul(&self) -> Vec<u16>;
}

impl EncodeWideNul for std::ffi::OsStr {
    fn encode_wide_nul(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(std::iter::once(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_short_busy_spell_is_waited_out_and_a_long_one_is_not() {
        // A fake clock: each sleep moves it on.
        let clock = Cell::new(Instant::now());
        let now = || clock.get();
        let sleep = |d: Duration| clock.set(clock.get() + d);

        // Busy three times, then free: succeeds after three waits.
        let tries = Cell::new(0);
        let r = retry_while_busy(
            BUSY_WAIT,
            BUSY_STEP,
            || {
                tries.set(tries.get() + 1);
                if tries.get() <= 3 {
                    Err(LockError::InUse("V".into()))
                } else {
                    Ok(7)
                }
            },
            sleep,
            now,
        );
        assert!(matches!(r, Ok(7)));
        assert_eq!(tries.get(), 4);

        // Always busy: gives up once the wait is over, still "in use".
        let tries = Cell::new(0);
        let r: Result<(), _> = retry_while_busy(
            BUSY_WAIT,
            BUSY_STEP,
            || {
                tries.set(tries.get() + 1);
                Err(LockError::InUse("V".into()))
            },
            sleep,
            now,
        );
        assert!(matches!(r, Err(LockError::InUse(_))));
        assert_eq!(tries.get(), 21, "10 s in steps of 0.5 s, then one last try");

        // Another error is never tried again.
        let tries = Cell::new(0);
        let r: Result<(), _> = retry_while_busy(
            BUSY_WAIT,
            BUSY_STEP,
            || {
                tries.set(tries.get() + 1);
                Err(LockError::Other("broken".into()))
            },
            sleep,
            now,
        );
        assert!(matches!(r, Err(LockError::Other(_))));
        assert_eq!(tries.get(), 1);
    }

    #[test]
    fn the_message_names_the_letter_and_the_apps() {
        let v = r"\\?\Volume{9eed3a64-d74b-4168-9f30-2ac49832272b}";
        assert_eq!(
            busy_text(v, &[r"H:\".into()], &["Microsoft Word".into()]),
            "H: is in use: Microsoft Word has files open on it. Close them and try again."
        );
        assert_eq!(
            busy_text(v, &[r"H:\".into()], &["Word".into(), "Excel".into(), "Notepad".into()]),
            "H: is in use: Word, Excel and Notepad have files open on it. Close them and try again."
        );
        let none = busy_text(v, &[], &[]);
        assert!(none.starts_with(v) && none.contains("an app or Windows has it open"));
        for m in [none, busy_text(v, &[r"H:\".into()], &[])] {
            assert!(!m.contains("macOS"), "{m}");
        }
        assert_eq!(
            app_names(&[
                (1, "A".into()),
                (2, "A".into()),
                (std::process::id(), "me".into()),
                (3, " ".into()),
                (4, "B".into())
            ]),
            ["A", "B"]
        );
    }

    /// The Restart Manager names the process that holds a file open (this
    /// test's own process here).
    #[test]
    fn the_restart_manager_finds_who_holds_a_file_open() {
        let dir = std::env::temp_dir().join(format!("fusabit-busy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("held.txt");
        let held = std::fs::File::create(&file).unwrap();
        let found = apps_using(&files_of(&dir, MAX_FILES));
        assert!(
            found.iter().any(|(pid, _)| *pid == std::process::id()),
            "{found:?}"
        );
        drop(held);
        assert!(apps_using(std::slice::from_ref(&file)).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(apps_using(&[]).is_empty());
    }

    #[test]
    fn files_are_listed_breadth_first_up_to_the_limit() {
        let dir = std::env::temp_dir().join(format!("fusabit-files-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::write(dir.join("a").join("x"), b"x").unwrap();
        std::fs::write(dir.join("b"), b"b").unwrap();
        let all = files_of(&dir, 100);
        assert_eq!(all[0], dir);
        assert_eq!(all.len(), 4);
        assert_eq!(files_of(&dir, 2).len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
