//! Runs the commands `core` generates (`diskutil`, and our own table
//! writer in [`crate::raw`]). This is the only place in Fusabit Disks that
//! starts a program which changes a disk.
//!
//! Every command is checked again here, independently of `core`:
//! - only known subcommands, with the expected read/write kind;
//! - every device identifier in it must belong to the target disk;
//! - writes are refused on protected disks;
//! - writes to physical disks are refused when the policy says images only
//!   (`FUSABIT_IMAGES_ONLY=1`);
//! - nothing runs that still refers to a not-yet-created partition.

use std::io::Write;
use std::process::{Command, Stdio};

use fusabit_core::commands::{Program, ToolCommand};
use fusabit_core::ops::Policy;
use fusabit_core::Disk;

/// What a command printed, and whether it succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub success: bool,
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
    /// to get around it (no sudo); the privileged helper is a later step.
    NeedsAdmin {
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

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToolError::Refused(why) => write!(f, "Refused: {why}"),
            ToolError::NeedsAdmin { command, output } => write!(
                f,
                "This change needs administrator rights, which Fusabit Disks does not have yet \
                 (the privileged helper is still to come). Nothing was changed.\n{command}\n{output}"
            ),
            ToolError::Failed { command, output } => write!(f, "{command} failed:\n{output}"),
            ToolError::Io(e) => write!(f, "could not start diskutil: {e}"),
        }
    }
}

impl std::error::Error for ToolError {}

/// Subcommands we ever run, and whether each one writes.
/// Unmounting and mounting count as writes: they change the disk's state
/// and must pass the same checks.
fn subcommand_writes(program: Program, args: &[String]) -> Option<bool> {
    let first = args.first()?.as_str();
    if program == Program::PartitionTable {
        return (first == "add").then_some(true);
    }
    Some(match first {
        "verifyVolume" | "verifyDisk" => false,
        "eraseDisk" | "partitionDisk" | "addPartition" | "eraseVolume" | "repairVolume"
        | "repairDisk" | "resizeVolume" | "unmountDisk" | "mountDisk" => true,
        "apfs" => match args.get(1).map(String::as_str) {
            Some("deleteContainer" | "resizeContainer") => true,
            _ => return None,
        },
        _ => return None,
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
        let id = a.strip_prefix("/dev/").unwrap_or(a);
        if is_device_id(id) && !belongs_to(disk, id) {
            return refuse(format!("{id} is not part of {}", disk.id));
        }
    }
    if cmd.writes {
        if disk.protection.is_protected {
            return refuse(format!("{} is a protected disk", disk.id));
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

/// Check and run one command. Read-only commands return their output even
/// when they report problems (`success == false`); a failing write is an
/// error.
pub fn run(cmd: &ToolCommand, disk: &Disk, policy: Policy) -> Result<ToolOutput, ToolError> {
    check(cmd, disk, policy)?;
    let Some(path) = cmd.program.path() else {
        #[cfg(unix)]
        return crate::raw::write_table(cmd, disk);
        #[cfg(not(unix))]
        return Err(ToolError::Refused(
            "table writes are not supported here yet".into(),
        ));
    };
    let mut child = Command::new(path)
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
    let output = ToolOutput {
        success: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    };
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
    use super::*;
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
            apfs_container: None,
            resize_limits: None,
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
    }

    #[test]
    fn recognises_admin_errors() {
        assert!(needs_admin("Error: -69877: Couldn't open device (-69877)"));
        assert!(needs_admin("This operation must be run as root"));
        assert!(!needs_admin("The volume was found corrupt"));
    }
}
