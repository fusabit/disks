//! Runs the commands `core` generates (`diskutil`, the file-system tools
//! bundled in the app, and our own table writer in [`crate::raw`]). This
//! is the only place in Fusabit Disks that starts a program which changes
//! a disk.
//!
//! Every command is checked again here, independently of `core`:
//! - only known subcommands, with the expected read/write kind;
//! - every device identifier in it must belong to the target disk;
//! - writes are refused on protected disks;
//! - writes to physical disks are refused when the policy says images only
//!   (`FUSABIT_IMAGES_ONLY=1`);
//! - nothing runs that still refers to a not-yet-created partition;
//! - bundled tools run only from inside the app bundle (never `PATH`), on
//!   exactly one raw partition device of the target disk, never on a
//!   whole disk.

use std::io::Write;
use std::process::{Command, Stdio};

use fusabit_core::commands::{device_target, FsTool, Program, ToolCommand};
use fusabit_core::ops::Policy;
use fusabit_core::Disk;

/// What a command printed, and whether it succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub success: bool,
    /// Exit code, when the program exited normally.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl ToolOutput {
    /// stdout and stderr together, trimmed.
    pub fn text(&self) -> String {
        let mut t = self.stdout.trim().to_string();
        if !self.stderr.trim().is_empty() {
            if !t.is_empty() {
                t.push('\n');
            }
            t.push_str(self.stderr.trim());
        }
        t
    }
}

#[derive(Debug)]
pub enum ToolError {
    /// The command was not run because a safety check failed.
    Refused(String),
    /// The OS needs administrator rights for this. Nothing was changed by us
    /// to get around it (no sudo); physical disks are changed by the helper
    /// started with administrator rights.
    NeedsAdmin {
        command: String,
        output: String,
    },
    /// The device was in use (EBUSY, "Resource busy"): the command could
    /// not open it. Never damage to the file system.
    Busy {
        command: String,
        output: String,
    },
    /// The command ran and failed.
    Failed {
        command: String,
        output: String,
    },
    Io(std::io::Error),
}

/// The system this build runs on, for messages.
const OS: &str = if cfg!(windows) { "Windows" } else { "macOS" };

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToolError::Refused(why) => write!(f, "Refused: {why}"),
            ToolError::NeedsAdmin { command, output } => write!(
                f,
                "{} refused this change for lack of administrator rights. \
                 This step changed nothing.\n{command}\n{output}",
                OS
            ),
            ToolError::Busy { command, output } if cfg!(windows) => write!(
                f,
                "{command} could not lock the partition because it is in use. \
                 This is not damage to the file system, and this command changed \
                 nothing.\n{output}"
            ),
            ToolError::Busy { command, output } => write!(
                f,
                "{command} could not open the partition because macOS was using it \
                 (Resource busy). This is not damage to the file system, and this \
                 command changed nothing.\n{output}"
            ),
            ToolError::Failed { command, output } => write!(f, "{command} failed:\n{output}"),
            ToolError::Io(e) => write!(f, "could not start the tool: {e}"),
        }
    }
}

impl std::error::Error for ToolError {}

/// Subcommands we ever run, and whether each one writes.
/// Unmounting and mounting count as writes: they change the disk's state
/// and must pass the same checks.
fn subcommand_writes(program: Program, args: &[String]) -> Option<bool> {
    let first = args.first()?.as_str();
    match program {
        Program::PartitionTable => {
            return matches!(
                first,
                "new" | "add" | "edit" | "delete" | "move" | "resume" | "fat32"
            )
            .then_some(true)
        }
        Program::Bundled(tool) => return bundled_writes(tool, args),
        Program::WinStorage => {
            let (_, n) = fusabit_core::commands::windows::VERBS
                .iter()
                .find(|(v, _)| *v == first)?;
            return (args.len() == n + 1).then_some(first != "scan");
        }
        Program::Diskutil => {}
    }
    Some(match first {
        "verifyVolume" | "verifyDisk" => false,
        "eraseDisk" | "partitionDisk" | "addPartition" | "eraseVolume" | "repairVolume"
        | "repairDisk" | "resizeVolume" | "unmountDisk" | "mountDisk" | "unmount" | "mount"
        | "rename" | "eject" => true,
        "apfs" => match args.get(1).map(String::as_str) {
            Some("deleteContainer" | "resizeContainer") => true,
            _ => return None,
        },
        _ => return None,
    })
}

/// Whether a bundled tool's arguments read or write, by the flags that
/// select its read-only modes.
fn bundled_writes(tool: FsTool, args: &[String]) -> Option<bool> {
    let has = |f: &str| args.iter().any(|a| a == f);
    Some(match tool {
        FsTool::Mke2fs | FsTool::Mkntfs | FsTool::Tune2fs => true,
        FsTool::E2fsck if has("-n") && !has("-y") && !has("-p") => false,
        FsTool::E2fsck if has("-y") && !has("-n") => true,
        FsTool::E2fsck => return None,
        FsTool::Resize2fs => !has("-P"),
        // -c/--check only checks the volume (exit 1 on errors) and exits;
        // with a size or -x it would be a resize.
        FsTool::Ntfsresize => {
            !(has("-i")
                || has("--info")
                || has("-n")
                || has("--no-action")
                || ((has("-c") || has("--check"))
                    && !(has("-s") || has("--size") || has("-x") || has("--expand"))))
        }
        FsTool::Ntfsfix => !has("-n"),
        // `ntfslabel <device>` prints the label; with a new label it writes.
        FsTool::Ntfslabel => args.len() > 1,
        // Our build never changes a partition table; -n (a partition
        // number) is refused here too. -i only reports; a size resizes.
        FsTool::Fatresize if has("-n") || has("--partition") => return None,
        FsTool::Fatresize => !((has("-i") || has("--info")) && !(has("-s") || has("--size"))),
        FsTool::NewfsHfs if has("-N") => return None,
        FsTool::NewfsHfs => true,
        FsTool::FsckHfs if has("-n") && !has("-y") => false,
        FsTool::FsckHfs if has("-y") && !has("-n") => true,
        FsTool::FsckHfs => return None,
    })
}

/// Where the bundled tools are: `Contents/Helpers/fs-tools/` next to the
/// app's executable (`Contents/MacOS/`). Development builds that run
/// outside a bundle (`tauri dev`, tests) use `target/fs-tools/bin/` from
/// `scripts/build-fs-tools.sh`. Never `PATH`, Homebrew or MacPorts.
pub fn bundled_tool_path(tool: FsTool) -> Result<std::path::PathBuf, ToolError> {
    let exe = std::env::current_exe().map_err(ToolError::Io)?;
    let mut candidates = Vec::new();
    // Windows: `fs-tools\<tool>.exe` next to the app and the helper.
    let file = if cfg!(windows) {
        format!("{}.exe", tool.file_name())
    } else {
        tool.file_name().to_string()
    };
    if let Some(dir) = exe.parent() {
        if cfg!(windows) {
            candidates.push(dir.join("fs-tools").join(&file));
        } else {
            candidates.push(dir.join("../Helpers/fs-tools").join(&file));
        }
    }
    if cfg!(debug_assertions) {
        candidates.push(
            std::path::Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../target/fs-tools/bin"
            ))
            .join(&file),
        );
    }
    candidates.into_iter().find(|p| p.is_file()).ok_or_else(|| {
        ToolError::Refused(format!(
            "{} is missing from the app bundle (run scripts/build-fs-tools.sh and rebuild)",
            tool.file_name()
        ))
    })
}

fn is_device_id(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("disk") else {
        return false;
    };
    let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let mut parts = rest.split('s');
    parts.next().is_some_and(digits) && parts.all(digits)
}

/// Device identifiers that belong to `disk`: the disk, its partitions,
/// its first slice (used when a new table is written), and the APFS
/// containers (and their volumes) stored on its partitions.
fn belongs_to(disk: &Disk, id: &str) -> bool {
    if id == disk.id || id == format!("{}s1", disk.id) {
        return true;
    }
    disk.partitions.iter().any(|p| {
        p.id == id
            || p.apfs_container
                .as_ref()
                .is_some_and(|c| c.id == id || c.volumes.iter().any(|v| v.id == id))
    })
}

/// Checks a command against the disk it targets, without running it.
pub fn check(cmd: &ToolCommand, disk: &Disk, policy: Policy) -> Result<(), ToolError> {
    let refuse = |why: String| Err(ToolError::Refused(why));
    if cmd.disk != disk.id {
        return refuse(format!("command is for {}, not {}", cmd.disk, disk.id));
    }
    if cmd.has_placeholder() {
        return refuse("command still refers to a partition that does not exist yet".into());
    }
    // resizeVolume and resizeContainer also have a read-only "limits" form;
    // only the resize itself is ever run through here.
    if cmd.args.iter().any(|a| a == "limits") {
        return refuse(format!("unexpected command: {}", cmd.display()));
    }
    match subcommand_writes(cmd.program, &cmd.args) {
        None => return refuse(format!("unknown command: {}", cmd.display())),
        Some(w) if w != cmd.writes => {
            return refuse(format!("unexpected read/write kind for {}", cmd.display()))
        }
        Some(_) => {}
    }
    for a in &cmd.args {
        let id = device_target(a).unwrap_or(a);
        if is_device_id(id) && !belongs_to(disk, id) {
            return refuse(format!("{id} is not part of {}", disk.id));
        }
    }
    if cmd.program == Program::WinStorage {
        check_win_storage(cmd, disk)?;
    }
    if let (Program::Bundled(tool), true) = (cmd.program, disk.is_windows()) {
        check_windows_bundled(tool, cmd, disk)?;
    } else if let Program::Bundled(tool) = cmd.program {
        // Exactly one device: a raw partition of this disk, never the
        // whole disk (that would overwrite the partition table).
        let devices: Vec<&String> = cmd.args.iter().filter(|a| a.starts_with("/dev/")).collect();
        let [dev] = devices[..] else {
            return refuse(format!("{} needs exactly one device", tool.file_name()));
        };
        let part = device_target(dev).unwrap_or("");
        let is_partition = disk.partitions.iter().any(|p| p.id == part);
        if !is_partition {
            return refuse(format!("{dev} is not a partition of {}", disk.id));
        }
        if cmd.args.iter().any(|a| a.contains('\0')) {
            return refuse("unexpected argument".into());
        }
    }
    if cmd.writes {
        if disk.protection.is_protected {
            return refuse(format!("{} is a protected disk", disk.id));
        }
        if let Some(why) = fusabit_core::commands::locked_conflict(cmd, disk) {
            return refuse(why);
        }
        let image = disk.is_virtual && disk.bus.as_deref() == Some("Disk Image");
        if !image && !policy.allow_physical_writes {
            return refuse(format!(
                "{} is not a disk image, and FUSABIT_IMAGES_ONLY=1 allows only disk images",
                disk.id
            ));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn run_windows(
    cmd: &ToolCommand,
    disk: &Disk,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<ToolOutput, ToolError> {
    match cmd.program {
        Program::WinStorage => crate::winstorage::run(cmd, disk),
        Program::PartitionTable => crate::raw::write_table(cmd, disk, progress),
        Program::Bundled(tool) => run_windows_bundled(tool, cmd, disk),
        _ => Err(ToolError::Refused(format!(
            "not a command Windows runs: {}",
            cmd.display()
        ))),
    }
}

/// Windows: a bundled tool on one partition of the whole disk (checked
/// by `check_windows_bundled`). A tool that writes gets the partition's
/// volume, if Windows has one, locked and dismounted for as long as it
/// runs (an app with a file open on it: "in use", never forced); its
/// environment holds only what Windows itself needs; no window.
#[cfg(windows)]
fn run_windows_bundled(
    tool: FsTool,
    cmd: &ToolCommand,
    disk: &Disk,
) -> Result<ToolOutput, ToolError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let path = bundled_tool_path(tool)?;
    let start = fusabit_core::commands::windows::named_start(cmd);
    let n = crate::win::disk_number(disk)
        .ok_or_else(|| ToolError::Refused(format!("{} is not a Windows disk", disk.id)))?;
    let _held = if cmd.writes {
        Some(
            crate::winbusy::lock_volumes_waiting(n, start).map_err(|e| match e {
                crate::win::LockError::InUse(v) => ToolError::Busy {
                    command: cmd.display(),
                    output: crate::winbusy::in_use_message(&v),
                },
                crate::win::LockError::Other(why) => ToolError::Failed {
                    command: cmd.display(),
                    output: why,
                },
            })?,
        )
    } else {
        None
    };
    let mut command = Command::new(&path);
    command.env_clear();
    for key in ["SystemRoot", "SystemDrive", "TEMP", "TMP"] {
        if let Some(v) = std::env::var_os(key) {
            command.env(key, v);
        }
    }
    // e2fsprogs would read \etc\mke2fs.conf and \etc\e2fsck.conf of the
    // current drive: a name that is never there gives their built-in
    // defaults, the same on every PC.
    let no_config = path.with_file_name("fusabit-built-in-defaults.conf");
    command.env("MKE2FS_CONFIG", &no_config);
    command.env("E2FSCK_CONFIG", &no_config);
    // The device layer's write statistics, for the log (`take_io_stats`).
    command.env("FUSABIT_IO_STATS", "1");
    let out = command
        .args(&cmd.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(ToolError::Io)?;
    let code = out.status.code();
    let (stderr, stats) = split_io_stats(&String::from_utf8_lossy(&out.stderr));
    set_io_stats(stats);
    let output = ToolOutput {
        success: code.is_some_and(|c| cmd.ok_exit.contains(&c)),
        code,
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr,
    };
    if !output.success && output.text().contains("Device or resource busy") {
        return Err(ToolError::Busy {
            command: cmd.display(),
            output: output.text(),
        });
    }
    if !output.success && cmd.writes {
        // Which volume was held while it ran, for the report and the log.
        let mut text = collapse_repeats(&output.text());
        if let Some(h) = &_held {
            for note in &h.notes {
                text.push_str(&format!("\nfusabit: {note}"));
            }
            if h.notes.is_empty() {
                text.push_str("\nfusabit: no volume of this partition was found to lock");
            }
        }
        return Err(ToolError::Failed {
            command: cmd.display(),
            output: text,
        });
    }
    Ok(output)
}

/// The last bundled tool's device statistics (Windows), until taken.
static IO_STATS: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg_attr(not(windows), allow(dead_code))]
fn set_io_stats(stats: Option<String>) {
    if let Ok(mut s) = IO_STATS.lock() {
        *s = stats;
    }
}

/// The device statistics the last bundled tool printed (Windows: its
/// `fusabit-io:` line without that prefix: requests, sizes, time,
/// flushes; see `third-party/windows/fusabit-dev.h`), once. `None` for
/// any other command. The helper writes it to its log.
pub fn take_io_stats() -> Option<String> {
    IO_STATS.lock().ok().and_then(|mut s| s.take())
}

/// A tool's stderr without the device layer's `fusabit-io:` line, and
/// that line's content.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn split_io_stats(stderr: &str) -> (String, Option<String>) {
    let mut stats = None;
    let mut rest = Vec::new();
    for line in stderr.lines() {
        match line.trim_end().strip_prefix("fusabit-io: ") {
            Some(s) => stats = Some(s.to_string()),
            None => rest.push(line),
        }
    }
    let mut text = rest.join("\n");
    if stderr.ends_with('\n') && !text.is_empty() {
        text.push('\n');
    }
    (text, stats)
}

/// A tool's output with runs of the same line shown once, with how many
/// times it came ("… (the same line 15938 times more)"): a tool that
/// fails on every write would otherwise fill the report and the log.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn collapse_repeats(text: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut last: Option<&str> = None;
    let mut more = 0usize;
    let flush = |out: &mut Vec<String>, more: usize| {
        if more > 0 {
            if let Some(l) = out.last_mut() {
                l.push_str(&format!(" (the same line {more} times more)"));
            }
        }
    };
    for line in text.lines() {
        if last == Some(line) {
            more += 1;
            continue;
        }
        flush(&mut out, more);
        more = 0;
        out.push(line.to_string());
        last = Some(line);
    }
    flush(&mut out, more);
    out.join("\n")
}

#[cfg(not(windows))]
fn run_windows(
    _cmd: &ToolCommand,
    _disk: &Disk,
    _progress: &mut dyn FnMut(u64, u64),
) -> Result<ToolOutput, ToolError> {
    unreachable!("only on Windows")
}

/// Windows: a bundled tool gets exactly one device argument, one
/// partition of this disk as `\\.\PhysicalDriveN@start+length` with the
/// start and length Windows lists for it (the tools' layer never goes
/// outside that range); only the HFS+ tools, e2fsprogs and fatresize run
/// there.
fn check_windows_bundled(tool: FsTool, cmd: &ToolCommand, disk: &Disk) -> Result<(), ToolError> {
    use fusabit_core::commands::windows::{disk_number, parse_device_arg};
    let refuse = |why: String| Err(ToolError::Refused(why));
    if !FsTool::WINDOWS.contains(&tool) {
        return refuse(format!("{} is not bundled on Windows", tool.file_name()));
    }
    if cmd
        .args
        .iter()
        .any(|a| a.chars().any(char::is_control) || a.contains('"'))
    {
        return refuse("unexpected argument".into());
    }
    let devices: Vec<(u32, u64, u64)> = cmd
        .args
        .iter()
        .filter_map(|a| parse_device_arg(a))
        .collect();
    let mentions = cmd
        .args
        .iter()
        .filter(|a| a.contains("PhysicalDrive") || a.starts_with('\\'))
        .count();
    let (&[(n, start, len)], 1) = (&devices[..], mentions) else {
        return refuse(format!("{} needs exactly one partition", tool.file_name()));
    };
    if Some(n) != disk_number(&disk.id) {
        return refuse(format!("{} is not for {}", cmd.display(), disk.id));
    }
    if !disk.partitions.iter().any(|p| {
        p.offset == Some(start) && p.size == len && p.fs != fusabit_core::FsKind::Unallocated
    }) {
        return refuse(format!(
            "{} does not name a partition of {}",
            cmd.display(),
            disk.id
        ));
    }
    Ok(())
}

/// A Windows Storage command names this disk by its number, and a
/// partition of it by where it starts (`add`: free space; `release`:
/// also "all"); file systems and partition types are ones we make; no
/// argument holds a control character.
fn check_win_storage(cmd: &ToolCommand, disk: &Disk) -> Result<(), ToolError> {
    use fusabit_core::commands::windows::{disk_number, GPT_BASIC_DATA, GPT_HFS, GPT_LINUX};
    let refuse = |why: String| Err(ToolError::Refused(why));
    let a: Vec<&str> = cmd.args.iter().map(String::as_str).collect();
    if a.iter().any(|x| x.chars().any(char::is_control)) {
        return refuse("unexpected argument".into());
    }
    if !disk.is_windows()
        || disk_number(&disk.id).map(|n| n.to_string()).as_deref() != a.get(1).copied()
    {
        return refuse(format!("{} is not disk {}", cmd.display(), disk.id));
    }
    let starts = |s: &str| {
        s.parse::<u64>()
            .ok()
            .filter(|&o| disk.partitions.iter().any(|p| p.offset == Some(o)))
    };
    let types = |t: &str| {
        [GPT_BASIC_DATA, GPT_HFS, GPT_LINUX].contains(&t)
            || ["6", "7", "12", "14", "131", "175"].contains(&t)
    };
    let ok = match a[..] {
        ["release" | "eject", _, "all"] => true,
        // Eject is always of the whole disk.
        ["eject", ..] => false,
        ["format", _, start, fs, _, t] => {
            starts(start).is_some() && ["NTFS", "FAT32", "exFAT", "FAT"].contains(&fs) && types(t)
        }
        ["resize", _, start, size] => {
            starts(start).is_some() && size.parse::<u64>().is_ok_and(|n| n > 0)
        }
        [_, _, start, ..] => starts(start).is_some(),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        refuse(format!("not a change this disk allows: {}", cmd.display()))
    }
}

/// The tool could not open the device because it was in use. Tools then
/// often add alarming words ("Volume is corrupt. You should run chkdsk.");
/// the cause is the busy device, not the file system.
pub fn is_busy(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("resource busy") || t.contains("device busy")
}

fn needs_admin(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    [
        "must be run as root",
        "permission denied",
        "not permitted",
        "(-69877)",
        "requires root",
    ]
    .iter()
    .any(|m| t.contains(m))
}

/// A command for `path` with a clean environment. The helper may run as
/// root with the user's environment (Authorization Services passes it on):
/// nothing from it (DYLD_*, TMPDIR, config paths...) reaches a tool that
/// writes to a disk. The bundled tools get no locale either; `diskutil`
/// keeps only the user's text encoding, so names with accents or other
/// scripts reach it unchanged.
fn base_command(path: &std::path::Path, program: Program) -> Command {
    let mut command = Command::new(path);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    if matches!(program, Program::Bundled(_)) {
        command.env("LANG", "C");
    } else {
        for key in ["LANG", "LC_ALL", "LC_CTYPE", "__CF_USER_TEXT_ENCODING"] {
            if let Some(v) = std::env::var_os(key) {
                command.env(key, v);
            }
        }
    }
    command
}

/// Check and run one command. Read-only commands return their output even
/// when they report problems (`success == false`); a failing write is an
/// error.
pub fn run(cmd: &ToolCommand, disk: &Disk, policy: Policy) -> Result<ToolOutput, ToolError> {
    run_with_progress(cmd, disk, policy, &mut |_, _| {})
}

/// [`run`], with `progress(done, total)` for long commands (a move).
pub fn run_with_progress(
    cmd: &ToolCommand,
    disk: &Disk,
    policy: Policy,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<ToolOutput, ToolError> {
    set_io_stats(None);
    check(cmd, disk, policy)?;
    // Windows: Windows' own Storage cmdlets and our table writer; nothing
    // of the Mac's (diskutil, the bundled tools) is run there.
    if cfg!(windows) {
        return run_windows(cmd, disk, progress);
    }
    // Only the macOS backend exists otherwise.
    if cfg!(not(target_os = "macos")) || cmd.program == Program::WinStorage {
        return Err(ToolError::Refused(
            "changes are not available on this platform yet".into(),
        ));
    }
    let path = match cmd.program {
        Program::Diskutil => std::path::PathBuf::from(cmd.program.path().unwrap_or_default()),
        Program::Bundled(tool) => bundled_tool_path(tool)?,
        Program::PartitionTable => return crate::raw::write_table(cmd, disk, progress),
        Program::WinStorage => unreachable!("refused above"),
    };
    let mut child = base_command(&path, cmd.program)
        .args(&cmd.args)
        .stdin(if cmd.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(ToolError::Io)?;
    if let (Some(input), Some(mut stdin)) = (&cmd.stdin, child.stdin.take()) {
        stdin.write_all(input.as_bytes()).map_err(ToolError::Io)?;
    }
    let out = child.wait_with_output().map_err(ToolError::Io)?;
    let code = out.status.code();
    let output = ToolOutput {
        success: code.is_some_and(|c| cmd.ok_exit.contains(&c)),
        code,
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    };
    if !output.success && is_busy(&output.text()) {
        return Err(ToolError::Busy {
            command: cmd.display(),
            output: output.text(),
        });
    }
    if !output.success && needs_admin(&output.text()) {
        return Err(ToolError::NeedsAdmin {
            command: cmd.display(),
            output: output.text(),
        });
    }
    if !output.success && cmd.writes {
        return Err(ToolError::Failed {
            command: cmd.display(),
            output: output.text(),
        });
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    #[test]
    fn repeated_lines_are_shown_once_with_a_count() {
        let text = "fatresize 1.1.0\nError: denied\nError: denied\nError: denied\nError: no free clusters\nError: denied";
        assert_eq!(
            super::collapse_repeats(text),
            "fatresize 1.1.0\nError: denied (the same line 2 times more)\nError: no free clusters\nError: denied"
        );
        assert_eq!(super::collapse_repeats("one"), "one");
    }

    /// The device layer's statistics leave the tool's output (the report
    /// never shows them) and are kept for the log.
    #[test]
    fn io_statistics_are_taken_out_of_the_output() {
        let err =
            "resize2fs 1.47.4 (6-Mar-2025)\r\nfusabit-io: writes=3 flushes=1 total_s=0.100\r\n";
        let (rest, stats) = super::split_io_stats(err);
        assert_eq!(rest, "resize2fs 1.47.4 (6-Mar-2025)\n");
        assert_eq!(stats.as_deref(), Some("writes=3 flushes=1 total_s=0.100"));
        let (rest, stats) = super::split_io_stats("fusabit-io: writes=0\n");
        assert_eq!((rest.as_str(), stats.as_deref()), ("", Some("writes=0")));
        assert_eq!(super::split_io_stats("plain"), ("plain".to_string(), None));
    }

    use super::*;

    /// On Windows no error text names macOS (it said "macOS was using it
    /// (Resource busy)" for a volume Explorer had open).
    #[cfg(windows)]
    #[test]
    fn windows_error_texts_name_windows() {
        let busy = ToolError::Busy {
            command: "windows-storage eject 4 all".into(),
            output: "H: is in use".into(),
        }
        .to_string();
        let admin = ToolError::NeedsAdmin {
            command: "x".into(),
            output: String::new(),
        }
        .to_string();
        for t in [&busy, &admin] {
            assert!(!t.contains("macOS") && !t.contains("Resource busy"), "{t}");
        }
        assert!(
            busy.contains("in use") && busy.contains("changed nothing"),
            "{busy}"
        );
        assert!(admin.starts_with("Windows refused"), "{admin}");
    }
    use fusabit_core::{assess, ApfsContainer, Location, Partition, PartitionScheme, Protection};

    const DEV: Policy = Policy {
        allow_physical_writes: false,
    };
    const RELEASE: Policy = Policy {
        allow_physical_writes: true,
    };

    fn image() -> Disk {
        let mut p = Partition {
            id: "disk5s1".into(),
            offset: Some(20480),
            size: 1,
            type_name: None,
            filesystem: None,
            fs: fusabit_core::FsKind::Apfs,
            display_name: String::new(),
            volume_name: None,
            mount_point: None,
            free_space: None,
            fs_block_size: None,
            apfs_container: None,
            resize_limits: None,
            details_need_admin: false,
            has_files: None,
            locked: None,
        };
        p.apfs_container = Some(ApfsContainer {
            id: "disk6".into(),
            size: 1,
            physical_stores: vec!["disk5s1".into()],
            volumes: vec![],
        });
        let mut d = Disk {
            id: "disk5".into(),
            device_node: "/dev/disk5".into(),
            size: 1,
            media_name: None,
            scheme: PartitionScheme::Gpt,
            bus: Some("Disk Image".into()),
            location: Location::External,
            is_virtual: true,
            image_path: None,
            removable: false,
            ejectable: true,
            block_size: Some(512),
            partitions: vec![p],
            protection: Protection::default(),
            table_locked: None,
        };
        d.protection = assess(&d);
        d
    }

    fn cmd(writes: bool, args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: fusabit_core::commands::Program::Diskutil,
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: None,
            disk: "disk5".into(),
            writes,
            optional: false,
            ok_exit: &[0],
        }
    }

    fn refused(r: Result<(), ToolError>) -> String {
        match r {
            Err(ToolError::Refused(why)) => why,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn allows_known_commands_on_the_disk_image() {
        let d = image();
        check(
            &cmd(true, &["eraseVolume", "free", "none", "disk5s1"]),
            &d,
            DEV,
        )
        .unwrap();
        check(&cmd(true, &["apfs", "deleteContainer", "disk6"]), &d, DEV).unwrap();
        check(
            &cmd(
                true,
                &[
                    "partitionDisk",
                    "disk5",
                    "1",
                    "MBR",
                    "FAT32",
                    "FUSATMP",
                    "R",
                ],
            ),
            &d,
            DEV,
        )
        .unwrap();
        check(&cmd(false, &["verifyDisk", "disk5"]), &d, DEV).unwrap();
    }

    #[test]
    fn windows_check_mount_eject_and_repair_name_this_disk_only() {
        let mut d = image();
        d.id = "PhysicalDrive7".into();
        d.device_node = r"\\.\PhysicalDrive7".into();
        d.size = 1 << 30;
        d.partitions[0].id = "Harddisk7Partition1".into();
        d.partitions[0].offset = Some(1 << 20);
        d.partitions[0].size = 1 << 28;
        d.partitions[0].fs = fusabit_core::FsKind::Ntfs;
        d.partitions[0].apfs_container = None;
        let win = |writes: bool, args: &[&str]| ToolCommand {
            program: Program::WinStorage,
            disk: "PhysicalDrive7".into(),
            ..cmd(writes, args)
        };
        let at = (1u64 << 20).to_string();
        for (writes, args) in [
            (false, vec!["scan", "7", at.as_str()]),
            (true, vec!["repair", "7", at.as_str()]),
            (true, vec!["mount", "7", at.as_str()]),
            (true, vec!["unmount", "7", at.as_str()]),
            (true, vec!["eject", "7", "all"]),
        ] {
            check(&win(writes, &args), &d, DEV).unwrap();
        }
        // A check never writes; a mount is a change like any other.
        assert!(check(&win(true, &["scan", "7", &at]), &d, DEV).is_err());
        assert!(check(&win(false, &["mount", "7", &at]), &d, DEV).is_err());
        // Another disk, a start with no partition, the image-only verb.
        assert!(check(&win(true, &["eject", "4", "all"]), &d, DEV).is_err());
        assert!(check(&win(true, &["mount", "7", "4096"]), &d, DEV).is_err());
        assert!(check(&win(true, &["eject-image", "7", "all"]), &d, DEV).is_err());
        assert!(check(&win(true, &["eject", "7", &at]), &d, DEV).is_err());
    }

    #[test]
    fn windows_hfs_tools_get_exactly_one_listed_partition() {
        let mut d = image();
        d.id = "PhysicalDrive7".into();
        d.device_node = r"\\.\PhysicalDrive7".into();
        d.size = 1 << 30;
        d.partitions[0].id = "Harddisk7Partition1".into();
        d.partitions[0].offset = Some(1 << 20);
        d.partitions[0].size = 1 << 28;
        d.partitions[0].fs = fusabit_core::FsKind::HfsPlus;
        d.partitions[0].apfs_container = None;
        let tool = |t: FsTool, writes: bool, args: &[&str]| ToolCommand {
            program: Program::Bundled(t),
            disk: "PhysicalDrive7".into(),
            ..cmd(writes, args)
        };
        let dev = format!(r"\\.\PhysicalDrive7@{}+{}", 1u64 << 20, 1u64 << 28);
        check(&tool(FsTool::FsckHfs, false, &["-n", "-f", &dev]), &d, DEV).unwrap();
        check(&tool(FsTool::FsckHfs, true, &["-y", "-f", &dev]), &d, DEV).unwrap();
        check(
            &tool(FsTool::NewfsHfs, true, &["-J", "-v", "x", &dev]),
            &d,
            DEV,
        )
        .unwrap();
        // A check that would write, a size that is not the partition's,
        // the whole disk, another disk, two devices, a Mac-only tool.
        assert!(check(&tool(FsTool::FsckHfs, false, &["-y", "-f", &dev]), &d, DEV).is_err());
        let longer = format!(r"\\.\PhysicalDrive7@{}+{}", 1u64 << 20, 1u64 << 29);
        assert!(check(
            &tool(FsTool::NewfsHfs, true, &["-v", "x", &longer]),
            &d,
            DEV
        )
        .is_err());
        let whole = r"\\.\PhysicalDrive7".to_string();
        assert!(check(&tool(FsTool::NewfsHfs, true, &["-v", "x", &whole]), &d, DEV).is_err());
        let other = format!(r"\\.\PhysicalDrive3@{}+{}", 1u64 << 20, 1u64 << 28);
        assert!(check(&tool(FsTool::NewfsHfs, true, &["-v", "x", &other]), &d, DEV).is_err());
        assert!(check(&tool(FsTool::NewfsHfs, true, &["-v", &dev, &dev]), &d, DEV).is_err());
        assert!(check(&tool(FsTool::Mkntfs, true, &[&dev]), &d, DEV).is_err());
        assert!(check(&tool(FsTool::NewfsHfs, true, &["-N", &dev]), &d, DEV).is_err());
        // fatresize: only the file system on that one partition; never
        // its partition-table mode (-n), never another range.
        d.partitions[0].fs = fusabit_core::FsKind::Fat32;
        let size = (1u64 << 27).to_string();
        check(
            &tool(FsTool::Fatresize, true, &["-f", "-s", &size, &dev]),
            &d,
            DEV,
        )
        .unwrap();
        assert!(check(
            &tool(
                FsTool::Fatresize,
                true,
                &["-f", "-n", "1", "-s", &size, &dev]
            ),
            &d,
            DEV
        )
        .is_err());
        assert!(check(
            &tool(FsTool::Fatresize, true, &["-f", "-s", &size, &longer]),
            &d,
            DEV
        )
        .is_err());
    }

    #[test]
    fn refuses_other_disks_and_unknown_commands() {
        let d = image();
        assert_eq!(
            refused(check(
                &cmd(true, &["eraseVolume", "free", "none", "disk0s2"]),
                &d,
                DEV
            )),
            "disk0s2 is not part of disk5"
        );
        assert_eq!(
            refused(check(
                &cmd(true, &["eraseDisk", "free", "none", "GPT", "/dev/disk4"]),
                &d,
                DEV
            )),
            "disk4 is not part of disk5"
        );
        assert!(
            refused(check(&cmd(true, &["secureErase", "0", "disk5"]), &d, DEV))
                .starts_with("unknown command")
        );
        assert!(refused(check(
            &cmd(true, &["apfs", "deleteVolume", "disk6s1"]),
            &d,
            DEV
        ))
        .starts_with("unknown command"));
        let mut c = cmd(true, &["eraseVolume", "free", "none", "disk5s1"]);
        c.disk = "disk4".into();
        assert_eq!(
            refused(check(&c, &d, DEV)),
            "command is for disk4, not disk5"
        );
    }

    #[test]
    fn refuses_a_write_disguised_as_a_check() {
        let d = image();
        assert!(refused(check(
            &cmd(false, &["eraseVolume", "free", "none", "disk5s1"]),
            &d,
            DEV
        ))
        .starts_with("unexpected read/write kind"));
    }

    #[test]
    fn refuses_placeholders() {
        let d = image();
        let c = cmd(
            true,
            &[
                "addPartition",
                "<partition created by step 1>",
                "ExFAT",
                "A",
                "1B",
            ],
        );
        assert_eq!(
            refused(check(&c, &d, DEV)),
            "command still refers to a partition that does not exist yet"
        );
    }

    #[test]
    fn refuses_writes_to_protected_disks_but_allows_checks() {
        let mut d = image();
        d.location = Location::Internal;
        d.protection = assess(&d);
        assert_eq!(
            refused(check(
                &cmd(true, &["eraseVolume", "free", "none", "disk5s1"]),
                &d,
                RELEASE
            )),
            "disk5 is a protected disk"
        );
        check(&cmd(false, &["verifyVolume", "disk5s1"]), &d, RELEASE).unwrap();
    }

    #[test]
    fn images_only_mode_never_writes_to_physical_disks() {
        let mut d = image();
        d.is_virtual = false;
        d.bus = Some("USB".into());
        let w = cmd(true, &["eraseVolume", "free", "none", "disk5s1"]);
        assert_eq!(
            refused(check(&w, &d, DEV)),
            "disk5 is not a disk image, and FUSABIT_IMAGES_ONLY=1 allows only disk images"
        );
        check(&w, &d, RELEASE).unwrap();
        // A virtual disk that is not a disk image (e.g. a RAM disk) is not
        // treated as a test image either.
        let mut ram = image();
        ram.bus = Some("Virtual Interface".into());
        assert!(check(&w, &ram, DEV).is_err());
    }

    #[test]
    fn allows_resizing_and_mounting_but_not_other_apfs_commands() {
        let d = image();
        check(
            &cmd(true, &["apfs", "resizeContainer", "disk5s1", "300000000B"]),
            &d,
            DEV,
        )
        .unwrap();
        check(
            &cmd(true, &["resizeVolume", "disk5s1", "300000000B"]),
            &d,
            DEV,
        )
        .unwrap();
        check(&cmd(true, &["unmountDisk", "disk5"]), &d, DEV).unwrap();
        check(&cmd(true, &["mountDisk", "disk5"]), &d, DEV).unwrap();
        check(&cmd(true, &["eject", "disk5"]), &d, DEV).unwrap();
        assert!(check(&cmd(false, &["eject", "disk5"]), &d, DEV).is_err());
        assert!(check(&cmd(true, &["eject", "disk4"]), &d, DEV).is_err());
        assert!(check(&cmd(false, &["unmountDisk", "disk5"]), &d, DEV).is_err());
        assert!(check(&cmd(true, &["resizeVolume", "disk5s1", "limits"]), &d, DEV).is_err());
        assert!(check(
            &cmd(true, &["apfs", "addVolume", "disk6", "APFS", "x"]),
            &d,
            DEV
        )
        .is_err());
        assert!(check(&cmd(true, &["unmountDisk", "disk4"]), &d, DEV).is_err());
    }

    fn table(args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::PartitionTable,
            ..cmd(true, args)
        }
    }

    /// Windows: new entries are our table writer's `add` (any of our
    /// types; on MBR a primary entry), checked like every write; never
    /// over a locked partition. Windows itself (`windows-storage add`,
    /// New-Partition) never makes one.
    #[test]
    fn windows_entries_are_added_by_our_table_writer() {
        let mut d = image();
        d.id = "PhysicalDrive7".into();
        d.device_node = r"\\.\PhysicalDrive7".into();
        d.scheme = fusabit_core::PartitionScheme::Mbr;
        d.size = 1 << 30;
        d.partitions[0].id = "Harddisk7Partition1".into();
        d.partitions[0].offset = Some(1 << 20);
        d.partitions[0].size = 1 << 28;
        d.partitions[0].apfs_container = None;
        let add = |start: u64, kind: &str| ToolCommand {
            disk: "PhysicalDrive7".into(),
            ..table(&[
                "add",
                "PhysicalDrive7",
                "MBR",
                &start.to_string(),
                "104857600",
                kind,
                "x",
            ])
        };
        let free = (1u64 << 20) + (1 << 28);
        for kind in ["basic", "fat32", "fat16", "linux", "hfsplus"] {
            check(&add(free, kind), &d, DEV).unwrap();
            assert!(crate::raw::parse(&add(free, kind), &d).is_ok(), "{kind}");
        }
        // The scheme must be the disk's.
        let gpt = ToolCommand {
            disk: "PhysicalDrive7".into(),
            ..table(&[
                "add",
                "PhysicalDrive7",
                "GPT",
                &free.to_string(),
                "104857600",
                "basic",
                "x",
            ])
        };
        assert!(crate::raw::parse(&gpt, &d).is_err());
        // New-Partition is never used, on MBR or GPT.
        let storage_add = |t: &str| ToolCommand {
            program: Program::WinStorage,
            disk: "PhysicalDrive7".into(),
            ..cmd(true, &["add", "7", &free.to_string(), "104857600", t])
        };
        assert!(check(&storage_add("7"), &d, DEV).is_err());
        // GPT: our table writer too, with any whole number of blocks up to
        // the last usable sector (New-Partition refused such a size: "Not
        // enough available capacity").
        let mut g = d.clone();
        g.scheme = fusabit_core::PartitionScheme::Gpt;
        let last = g.size - 34 * 512;
        let len = (last - free).to_string();
        assert_ne!((last - free) % (1 << 20), 0);
        for kind in ["basic", "linux", "hfsplus"] {
            let add = ToolCommand {
                disk: "PhysicalDrive7".into(),
                ..table(&[
                    "add",
                    "PhysicalDrive7",
                    "GPT",
                    &free.to_string(),
                    &len,
                    kind,
                    "x",
                ])
            };
            check(&add, &g, DEV).unwrap();
            assert!(crate::raw::parse(&add, &g).is_ok(), "{kind}");
        }
        let basic = fusabit_core::commands::windows::GPT_BASIC_DATA;
        assert!(check(&storage_add(basic), &g, DEV).is_err());
        // Over a locked partition: refused.
        d.partitions[0].locked = Some("Windows runs from it".into());
        assert!(check(&add(1 << 20, "basic"), &d, DEV).is_err());
    }

    #[test]
    fn table_writes_are_checked_like_other_writes() {
        let d = image();
        let add = table(&["add", "disk5", "GPT", "1048576", "1048576", "basic", "X"]);
        check(&add, &d, DEV).unwrap();
        assert!(check(&table(&["remove", "disk5"]), &d, DEV).is_err());
        assert_eq!(
            refused(check(
                &table(&["add", "disk4", "GPT", "1", "1", "basic", "X"]),
                &d,
                DEV
            )),
            "disk4 is not part of disk5"
        );
        let mut usb = image();
        usb.is_virtual = false;
        usb.bus = Some("USB".into());
        assert!(check(&add, &usb, DEV).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn table_arguments_are_validated() {
        let mut d = image();
        d.size = 2_147_483_648;
        let p = |args: &[&str]| crate::raw::parse(&table(args), &d).map(|_| ());
        p(&["add", "disk5", "GPT", "1048576", "1048576", "apfs", "X"]).unwrap();
        assert!(
            p(&["add", "disk5", "MBR", "1048576", "1048576", "basic", "X"])
                .unwrap_err()
                .contains("GPT table")
        );
        assert!(p(&["add", "disk5", "GPT", "1000", "1048576", "basic", "X"])
            .unwrap_err()
            .contains("aligned"));
        assert!(
            p(&["add", "disk5", "GPT", "2147483136", "1048576", "basic", "X"])
                .unwrap_err()
                .contains("does not fit")
        );
        assert!(p(&["add", "disk5", "GPT", "1048576", "1048576", "zfs", "X"]).is_err());
        assert!(p(&["add", "disk6", "GPT", "1048576", "1048576", "basic", "X"]).is_err());
        // A new, empty table: either type, whatever the disk has now.
        p(&["new", "disk5", "GPT"]).unwrap();
        p(&["new", "disk5", "MBR"]).unwrap();
        assert!(p(&["new", "disk5", "APM"]).is_err());
        assert!(p(&["new", "disk6", "GPT"]).is_err());
        assert!(p(&["new", "disk5", "GPT", "extra"]).is_err());
        check(&table(&["new", "disk5", "MBR"]), &d, DEV).unwrap();
        // Delete: exactly one entry, which must be one macOS lists.
        let at = d.partitions[0].offset.unwrap().to_string();
        p(&["delete", "disk5", "GPT", &at]).unwrap();
        check(&table(&["delete", "disk5", "GPT", &at]), &d, DEV).unwrap();
        assert!(p(&["delete", "disk5", "GPT", "3145728"])
            .unwrap_err()
            .contains("no partition"));
        assert!(p(&["delete", "disk5", "GPT", "1000"]).is_err());
        assert!(p(&["delete", "disk5", "GPT"]).is_err());
        assert!(p(&["delete", "disk5", "MBR", &at]).is_err());
    }

    fn bundled(tool: FsTool, writes: bool, args: &[&str]) -> ToolCommand {
        ToolCommand {
            program: Program::Bundled(tool),
            ..cmd(writes, args)
        }
    }

    fn with_ext4() -> Disk {
        let mut d = image();
        let mut p = d.partitions[0].clone();
        p.id = "disk5s2".into();
        p.apfs_container = None;
        p.fs = fusabit_core::FsKind::Ext4;
        d.partitions.push(p);
        d
    }

    #[test]
    fn bundled_tools_run_on_one_partition_of_the_disk() {
        let d = with_ext4();
        let ok = |t, w, a: &[&str]| check(&bundled(t, w, a), &d, DEV).unwrap();
        ok(
            FsTool::Mke2fs,
            true,
            &["-F", "-q", "-t", "ext4", "-L", "X", "/dev/rdisk5s2"],
        );
        ok(FsTool::E2fsck, false, &["-f", "-n", "/dev/rdisk5s2"]);
        ok(FsTool::Resize2fs, false, &["-P", "/dev/rdisk5s2"]);
        ok(FsTool::Ntfsresize, false, &["-i", "-P", "/dev/rdisk5s2"]);
        ok(
            FsTool::Ntfsresize,
            false,
            &["-f", "-c", "-P", "/dev/disk5s2"],
        );
        ok(
            FsTool::Ntfsresize,
            true,
            &["-f", "-P", "-s", "100", "/dev/disk5s2"],
        );
        ok(FsTool::Ntfsfix, true, &["-d", "/dev/disk5s2"]);
        ok(FsTool::Ntfslabel, false, &["/dev/rdisk5s2"]);
        ok(FsTool::Fatresize, false, &["-i", "/dev/rdisk5s2"]);
        ok(
            FsTool::Fatresize,
            true,
            &["-f", "-s", "314572800", "/dev/disk5s2"],
        );
        // Never the whole disk, another disk, or no / two devices.
        let whole = bundled(FsTool::Mke2fs, true, &["-F", "/dev/rdisk5"]);
        assert!(refused(check(&whole, &d, DEV)).contains("not a partition"));
        let other = bundled(FsTool::Mkntfs, true, &["-F", "/dev/rdisk4s1"]);
        assert_eq!(
            refused(check(&other, &d, DEV)),
            "disk4s1 is not part of disk5"
        );
        assert!(check(&bundled(FsTool::Mke2fs, true, &["-F"]), &d, DEV).is_err());
        let two = bundled(FsTool::Mke2fs, true, &["/dev/rdisk5s1", "/dev/rdisk5s2"]);
        assert!(check(&two, &d, DEV).is_err());
    }

    #[test]
    fn bundled_tools_read_or_write_by_their_flags() {
        let d = with_ext4();
        let bad = |t, w, a: &[&str]| assert!(check(&bundled(t, w, a), &d, DEV).is_err(), "{a:?}");
        // A write disguised as a read is refused, and the other way round.
        bad(FsTool::E2fsck, false, &["-f", "-y", "/dev/rdisk5s2"]);
        bad(FsTool::E2fsck, false, &["-f", "/dev/rdisk5s2"]);
        bad(FsTool::Resize2fs, false, &["/dev/rdisk5s2"]);
        bad(FsTool::Ntfslabel, false, &["/dev/rdisk5s2", "NEW"]);
        bad(
            FsTool::Fatresize,
            false,
            &["-f", "-s", "100", "/dev/disk5s2"],
        );
        bad(
            FsTool::Fatresize,
            false,
            &["-i", "-s", "100", "/dev/rdisk5s2"],
        );
        bad(
            FsTool::Fatresize,
            true,
            &["-n", "2", "-s", "100", "/dev/disk5s2"],
        );
        bad(
            FsTool::Fatresize,
            false,
            &["-i", "-n", "2", "/dev/rdisk5s2"],
        );
        bad(FsTool::Ntfsfix, false, &["/dev/rdisk5s2"]);
        bad(FsTool::Ntfsfix, true, &["-n", "/dev/rdisk5s2"]);
        bad(FsTool::Ntfsfix, false, &["-d", "/dev/rdisk5s2"]);
        bad(FsTool::Ntfsresize, false, &["-f", "-P", "/dev/rdisk5s2"]);
        // A check with a size would resize.
        bad(
            FsTool::Ntfsresize,
            false,
            &["-c", "-s", "100", "/dev/rdisk5s2"],
        );
        bad(
            FsTool::Ntfsresize,
            true,
            &["-f", "-c", "-P", "/dev/rdisk5s2"],
        );
        // Writes on a physical disk are refused in images-only mode.
        let mut usb = with_ext4();
        usb.is_virtual = false;
        usb.bus = Some("USB".into());
        let mk = bundled(FsTool::Mke2fs, true, &["-F", "/dev/rdisk5s2"]);
        assert!(refused(check(&mk, &usb, DEV)).contains("FUSABIT_IMAGES_ONLY"));
        check(&mk, &usb, RELEASE).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn table_edits_are_validated() {
        let mut d = image();
        d.size = 2_147_483_648;
        let p = |args: &[&str]| crate::raw::parse(&table(args), &d).map(|_| ());
        p(&["edit", "disk5", "GPT", "1048576", "-", "linux"]).unwrap();
        p(&["edit", "disk5", "GPT", "1048576", "2097152", "-"]).unwrap();
        assert!(p(&["edit", "disk5", "GPT", "1048576", "-", "-"])
            .unwrap_err()
            .contains("nothing"));
        assert!(p(&["edit", "disk5", "GPT", "1048576", "3000", "-"]).is_err());
        assert!(p(&["edit", "disk5", "GPT", "1048576", "4294967296", "-"])
            .unwrap_err()
            .contains("does not fit"));
        assert!(p(&["edit", "disk5", "GPT", "1048576", "-"]).is_err());
        let edit = table(&["edit", "disk5", "GPT", "1048576", "-", "linux"]);
        check(&edit, &d, DEV).unwrap();
    }

    #[test]
    fn bundled_tools_are_never_taken_from_path() {
        // Resolved inside the bundle or the build output, by absolute path.
        if let Ok(p) = bundled_tool_path(FsTool::Mke2fs) {
            assert!(p.is_absolute());
            assert!(p.to_string_lossy().contains("fs-tools"));
        }
    }

    #[test]
    fn a_busy_device_is_its_own_error() {
        assert!(is_busy("Error opening '/dev/disk6s1': Resource busy\nVolume is corrupt. You should run chkdsk."));
        assert!(!is_busy("The volume was found corrupt"));
        let e = ToolError::Busy {
            command: "ntfsfix -d /dev/disk6s1".into(),
            output: String::new(),
        };
        assert!(e.to_string().contains("not damage"));
    }

    #[cfg(unix)]
    #[test]
    fn moves_are_validated() {
        let mut d = image();
        d.size = 2_147_483_648;
        let p = |args: &[&str]| crate::raw::parse(&table(args), &d).map(|_| ());
        p(&[
            "move", "disk5", "GPT", "20971520", "1048576", "10485760", "fat",
        ])
        .unwrap();
        assert!(
            p(&["move", "disk5", "GPT", "1048576", "1048576", "10485760", "-"])
                .unwrap_err()
                .contains("nothing")
        );
        assert!(
            p(&["move", "disk5", "GPT", "20971520", "1000", "10485760", "-"])
                .unwrap_err()
                .contains("aligned")
        );
        assert!(p(&["move", "disk5", "GPT", "20971520", "1048576", "10485760", "apfs"]).is_err());
        assert!(p(&[
            "move",
            "disk5",
            "GPT",
            "20971520",
            "2147483136",
            "10485760",
            "-"
        ])
        .unwrap_err()
        .contains("does not fit"));
        check(
            &table(&[
                "move", "disk5", "GPT", "20971520", "1048576", "10485760", "-",
            ]),
            &d,
            DEV,
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn tools_get_a_clean_environment() {
        let env = |program| {
            let out = base_command(std::path::Path::new("/usr/bin/env"), program)
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        // The test process has HOME (and much more); the tool gets none of
        // it (the same way it would get no DYLD_* or TMPDIR).
        assert!(std::env::var_os("HOME").is_some());
        for program in [Program::Diskutil, Program::Bundled(FsTool::Mke2fs)] {
            let text = env(program);
            assert!(!text.contains("HOME="), "{text}");
            assert!(text.contains("PATH=/usr/bin:/bin:/usr/sbin:/sbin"));
            let names: Vec<&str> = text.lines().filter_map(|l| l.split('=').next()).collect();
            for n in names {
                assert!(
                    [
                        "PATH",
                        "LANG",
                        "LC_ALL",
                        "LC_CTYPE",
                        "__CF_USER_TEXT_ENCODING"
                    ]
                    .contains(&n),
                    "{n} reached the tool"
                );
            }
        }
        assert!(env(Program::Bundled(FsTool::Mke2fs)).contains("LANG=C"));
    }

    #[test]
    fn recognises_admin_errors() {
        assert!(needs_admin("Error: -69877: Couldn't open device (-69877)"));
        assert!(needs_admin("This operation must be run as root"));
        assert!(!needs_admin("The volume was found corrupt"));
    }
}
