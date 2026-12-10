//! Which apps have files open on a mounted volume, so Apply can stop
//! before it writes anything and say "Microsoft Word is using files on
//! UNTITLED" instead of forcing the volume off (never done).
//!
//! Read-only: `/usr/sbin/lsof` lists the open files on the file system
//! mounted at a path, `/bin/ps` gives each process's executable. Neither
//! opens a device. As root (the helper on a physical disk) every process
//! is seen; as the user, the user's own apps.

/// System processes that hold files on a volume but never keep it from
/// being unmounted (macOS closes them itself).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const IGNORED: &[&str] = &[
    "mds",
    "mds_stores",
    "mdworker",
    "mdworker_shared",
    "fseventsd",
    "revisiond",
    "diskarbitrationd",
    "kernel_task",
    "lsof",
];

/// The name to show for a process: its app's name when it runs from an
/// app bundle (`/Applications/Microsoft Word.app/Contents/MacOS/Microsoft
/// Word` → "Microsoft Word"), else its command name.
pub fn app_name(executable: &str, command: &str) -> String {
    executable
        .split('/')
        .find_map(|c| c.strip_suffix(".app"))
        .filter(|n| !n.is_empty())
        .map_or_else(|| command.to_string(), str::to_string)
}

/// The (pid, command) pairs in `lsof -F pc` output.
pub fn parse_lsof(output: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    let mut pid = None;
    for line in output.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.parse().ok();
        } else if let (Some(c), Some(p)) = (line.strip_prefix('c'), pid) {
            if !out.iter().any(|(q, _)| *q == p) {
                out.push((p, c.to_string()));
            }
        }
    }
    out
}

/// The app named in a `diskutil unmount` refusal: "… dissented by PID 123
/// (/Applications/Microsoft Word.app/Contents/MacOS/Microsoft Word)".
pub fn parse_dissenter(output: &str) -> Option<String> {
    let at = output.find("dissented by PID")?;
    let rest = &output[at..];
    let path = rest.split_once('(')?.1.split_once(')')?.0;
    let command = path.rsplit('/').next().unwrap_or(path);
    Some(app_name(path, command))
}

/// The apps with files open on the volume mounted at `mount_point`, by
/// name, sorted, without the system processes in [`IGNORED`].
#[cfg(target_os = "macos")]
pub fn apps_using(mount_point: &str) -> Vec<String> {
    use std::process::Command;
    let Ok(out) = Command::new("/usr/sbin/lsof")
        .args(["-n", "-P", "-w", "+c", "0", "-F", "pc", "--", mount_point])
        .env_clear()
        .output()
    else {
        return Vec::new();
    };
    let mut names: Vec<String> = parse_lsof(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .filter(|(p, c)| *p != std::process::id() && !IGNORED.contains(&c.as_str()))
        .map(|(p, c)| {
            let exe = Command::new("/bin/ps")
                .args(["-o", "comm=", "-p", &p.to_string()])
                .env_clear()
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default();
            app_name(&exe, &c)
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_apps_by_their_bundle() {
        assert_eq!(
            app_name(
                "/Applications/Microsoft Word.app/Contents/MacOS/Microsoft Word",
                "Microsoft Word"
            ),
            "Microsoft Word"
        );
        assert_eq!(
            app_name(
                "/System/Applications/Preview.app/Contents/MacOS/Preview",
                "Preview"
            ),
            "Preview"
        );
        assert_eq!(app_name("/usr/bin/vim", "vim"), "vim");
        assert_eq!(app_name("", "zsh"), "zsh");
    }

    #[test]
    fn reads_lsof_and_diskutil_output() {
        let lsof = "p501\ncMicrosoft Word\nf12\np501\ncMicrosoft Word\np88\ncmds_stores\n";
        assert_eq!(
            parse_lsof(lsof),
            vec![(501, "Microsoft Word".into()), (88, "mds_stores".into())]
        );
        let refused = "Unmount of disk6s2 failed: at least one volume could not be unmounted\n\
                       Unmount was dissented by PID 501 (/Applications/Microsoft Word.app/Contents/MacOS/Microsoft Word)";
        assert_eq!(parse_dissenter(refused).as_deref(), Some("Microsoft Word"));
        assert_eq!(
            parse_dissenter("Volume UNTITLED on disk6s2 unmounted"),
            None
        );
    }
}
