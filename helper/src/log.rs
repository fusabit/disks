//! The helper's own log: one short block per run (arguments, request,
//! checks, each command, the end and the exit code).
//!
//! As root: `/Library/Logs/Fusabit Disks/helper.log` (only root can write
//! there, so nobody can plant a link). As the user (disk images):
//! `~/Library/Logs/Fusabit Disks/helper.log`. Kept below 1 MB: the old
//! log moves to `helper.log.1`. Logging never stops a run.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

const O_NOFOLLOW: i32 = 0x0100; // macOS <sys/fcntl.h>
const MAX_BYTES: u64 = 1024 * 1024;

/// Where the helper logs: as root, or as the user with this home folder.
pub fn path(root: bool, home: Option<&str>) -> PathBuf {
    if root {
        PathBuf::from("/Library/Logs/Fusabit Disks/helper.log")
    } else {
        PathBuf::from(home.unwrap_or("/tmp")).join("Library/Logs/Fusabit Disks/helper.log")
    }
}

pub struct Log {
    file: Option<fs::File>,
}

impl Log {
    pub fn open(path: PathBuf) -> Log {
        let file = (|| -> std::io::Result<fs::File> {
            if let Some(dir) = path.parent() {
                DirBuilder::new().recursive(true).mode(0o755).create(dir)?;
            }
            if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
                let _ = fs::rename(&path, path.with_extension("log.1"));
            }
            OpenOptions::new()
                .append(true)
                .create(true)
                .custom_flags(O_NOFOLLOW)
                .mode(0o644)
                .open(&path)
        })()
        .ok();
        Log { file }
    }

    pub fn line(&mut self, text: &str) {
        if let Some(f) = self.file.as_mut() {
            let _ = writeln!(f, "{} [{}] {}", now_utc(), std::process::id(), text);
        }
    }
}

/// "2026-12-06 14:03:59Z", from the system clock (no time-zone data).
fn now_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_logs_in_library_logs_and_users_in_their_home() {
        assert_eq!(
            path(true, Some("/Users/x")),
            PathBuf::from("/Library/Logs/Fusabit Disks/helper.log")
        );
        assert_eq!(
            path(false, Some("/Users/x")),
            PathBuf::from("/Users/x/Library/Logs/Fusabit Disks/helper.log")
        );
    }

    #[test]
    fn timestamps_look_like_utc_dates() {
        let t = now_utc();
        assert_eq!(t.len(), 20, "{t}");
        assert!(t.starts_with("20") && t.ends_with('Z'), "{t}");
    }
}
