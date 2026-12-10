//! Runs `Program::WinStorage` commands: Windows' Storage Management
//! cmdlets, one fixed script per verb (`fusabit_core::commands::windows`).
//!
//! - The script text is a constant here; the command's arguments reach it
//!   only as environment variables (`FUSABIT_A1`…, each with a leading
//!   `>` so an empty name stays an empty string), never as script text.
//! - Windows PowerShell 5.1 from `%SystemRoot%\System32` (never `PATH`),
//!   without profile, non-interactive; the Storage module is imported by
//!   its full path in `%SystemRoot%`, and `PSModulePath` names only the
//!   system's modules, so no module of the user's can stand in for it.
//! - A partition is found by disk number and start (`Get-Partition`):
//!   exactly one must start there.
//! - `release` is done here, in-process: its volume is locked and
//!   dismounted (`win::lock_volumes`), which fails while an app has files
//!   open on it; nothing is ever forced.
//! - **Commands that need the volume mount it at a private folder**
//!   (`Mounted`: format, label, scan, resize). The helper's guard turns
//!   automount off for the run (`winguard`), and with automount off
//!   Windows does not mount a volume that appears during the run (a
//!   partition just made, or moved): `Format-Volume` then fails with
//!   "Invalid Parameter" or "Failed". A mount folder (never a drive
//!   letter, so Explorer opens nothing) mounts it for the command:
//!   `%ProgramData%\Fusabit Disks\Mount\<new GUID>`, removed again at
//!   the end; the guard removes a folder a crash left from the volume.

use std::process::{Command, Stdio};

use fusabit_core::commands::ToolCommand;
use fusabit_core::Disk;

use crate::tool::{ToolError, ToolOutput};

const PRELUDE: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Import-Module (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\Modules\Storage\Storage.psd1')
function A([int]$i) { $v = [Environment]::GetEnvironmentVariable("FUSABIT_A$i"); if ($null -eq $v -or -not $v.StartsWith('>')) { throw "argument $i is missing" }; $v.Substring(1) }
$n = [uint32](A 1)
$at = [uint64](A 2)
function Part {
  $p = @(Get-Partition -DiskNumber $n | Where-Object { $_.Offset -eq $at })
  if ($p.Count -ne 1) { throw "No partition starts at byte $at on disk $n." }
  $p[0]
}
# Runs $body with the partition's volume mounted at a new, empty private
# folder (never a drive letter), then removes that mount point again.
function Mounted([scriptblock]$body) {
  if (-not $env:ProgramData) { throw 'ProgramData is not set.' }
  $top = Join-Path $env:ProgramData 'Fusabit Disks'
  $base = Join-Path $top 'Mount'
  [void][IO.Directory]::CreateDirectory($base)
  foreach ($d in @($top, $base)) {
    if (([IO.File]::GetAttributes($d) -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "$d is a link; refusing to mount a volume there." }
  }
  $dir = Join-Path $base ([guid]::NewGuid().ToString())
  if (Test-Path -LiteralPath $dir) { throw "$dir exists already." }
  [void][IO.Directory]::CreateDirectory($dir)
  $mp = "$dir\"
  try {
    Add-PartitionAccessPath -InputObject (Part) -AccessPath $mp
    & $body
  } finally {
    try { Remove-PartitionAccessPath -InputObject (Part) -AccessPath $mp -Confirm:$false } catch { [Console]::Error.WriteLine("could not remove the mount folder ${mp}: $_") }
    # Never recursive: once the mount point is gone the folder is empty.
    try { [IO.Directory]::Delete($dir, $false) } catch { }
  }
}
function SetType($p, [string]$t) {
  if ($t.StartsWith('{')) {
    if ($p.GptType -ne $t) { Set-Partition -InputObject $p -GptType $t }
  } elseif ($p.MbrType -ne [uint16]$t) {
    Set-Partition -InputObject $p -MbrType ([uint16]$t)
  }
}
"#;

/// The script for one verb (after the prelude).
fn script(verb: &str) -> Option<&'static str> {
    Some(match verb {
        "add" => {
            r#"
$size = [uint64](A 3); $t = A 4
if ($t.StartsWith('{')) { $p = New-Partition -DiskNumber $n -Offset $at -Size $size -GptType $t }
else { $p = New-Partition -DiskNumber $n -Offset $at -Size $size -MbrType ([uint16]$t) }
"added: offset $($p.Offset), size $($p.Size)"
"#
        }
        "format" => {
            r#"
SetType (Part) (A 5)
$fs = A 3; $label = A 4
Mounted {
  $a = @{ Partition = (Part); FileSystem = $fs; Confirm = $false }
  if ($label -ne '') { $a.NewFileSystemLabel = $label }
  $v = Format-Volume @a
  "formatted: $($v.FileSystem) $($v.FileSystemLabel)"
}
"#
        }
        "delete" => {
            r#"
Remove-Partition -InputObject (Part) -Confirm:$false
"deleted"
"#
        }
        "label" => {
            r#"
$label = A 3
Mounted { Set-Volume -InputObject (Get-Volume -Partition (Part)) -NewFileSystemLabel $label }
"renamed"
"#
        }
        "resize" => {
            r#"
$size = [uint64](A 3)
Mounted { Resize-Partition -InputObject (Part) -Size $size }
"resized: $((Part).Size)"
"#
        }
        "scan" => {
            r#"
$r = Mounted { Repair-Volume -InputObject (Get-Volume -Partition (Part)) -Scan }
"$r"
if ("$r" -ne 'NoErrorsFound') { exit 1 }
"#
        }
        _ => return None,
    })
}

/// `%SystemRoot%`, from the environment or the usual place.
fn system_root() -> std::path::PathBuf {
    std::env::var_os("SystemRoot")
        .map(Into::into)
        .unwrap_or_else(|| r"C:\Windows".into())
}

fn needs_admin(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("access denied") || t.contains("access is denied") || t.contains("0x80070005")
}

/// Runs one checked WinStorage command.
pub fn run(cmd: &ToolCommand, disk: &Disk) -> Result<ToolOutput, ToolError> {
    let verb = cmd.args.first().map(String::as_str).unwrap_or("");
    if verb == "release" {
        return release(cmd, disk);
    }
    let body = script(verb)
        .ok_or_else(|| ToolError::Refused(format!("unknown command: {}", cmd.display())))?;
    let root = system_root();
    let ps = root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut c = Command::new(&ps);
    c.env_clear();
    // What PowerShell needs to start, from our own environment; modules
    // only from the system.
    for key in [
        "SystemRoot",
        "windir",
        "SystemDrive",
        "ProgramData",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "CommonProgramFiles",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "COMPUTERNAME",
        "USERNAME",
        "PATHEXT",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
    ] {
        if let Some(v) = std::env::var_os(key) {
            c.env(key, v);
        }
    }
    let sys32 = root.join("System32");
    c.env(
        "PATH",
        format!(
            "{};{};{}",
            sys32.display(),
            root.display(),
            sys32.join(r"WindowsPowerShell\v1.0").display()
        ),
    );
    c.env(
        "PSModulePath",
        sys32.join(r"WindowsPowerShell\v1.0\Modules"),
    );
    for (i, a) in cmd.args.iter().skip(1).enumerate() {
        c.env(format!("FUSABIT_A{}", i + 1), format!(">{a}"));
    }
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    let out = c
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
        ])
        .arg(format!("{PRELUDE}{body}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(ToolError::Io)?;
    let code = out.status.code();
    let output = ToolOutput {
        success: code == Some(0),
        code,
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

/// Locks and dismounts the volume (or every volume) the command names,
/// then lets go: a check that no app has files open on it, and a clean
/// dismount before the change that follows.
fn release(cmd: &ToolCommand, disk: &Disk) -> Result<ToolOutput, ToolError> {
    let n = crate::win::disk_number(disk)
        .ok_or_else(|| ToolError::Refused(format!("{} is not a Windows disk", disk.id)))?;
    let start = match cmd.args.get(2).map(String::as_str) {
        Some("all") => None,
        Some(s) => Some(
            s.parse::<u64>()
                .map_err(|_| ToolError::Refused(format!("bad start: {s}")))?,
        ),
        None => return Err(ToolError::Refused("release needs a start".into())),
    };
    match crate::win::lock_volumes(n, start) {
        Ok(held) => {
            drop(held);
            Ok(ToolOutput {
                success: true,
                code: Some(0),
                stdout: "released".into(),
                stderr: String::new(),
            })
        }
        Err(crate::win::LockError::InUse(v)) => Err(ToolError::Busy {
            command: cmd.display(),
            output: format!(
                "{v} is in use: an app has files open on it. Close them and try again."
            ),
        }),
        Err(crate::win::LockError::Other(why)) => Err(ToolError::Failed {
            command: cmd.display(),
            output: why,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_verb_has_its_script_and_no_value_is_in_one() {
        for (verb, _) in fusabit_core::commands::windows::VERBS {
            if verb != "release" {
                assert!(script(verb).is_some(), "{verb}");
            }
        }
        assert!(script("Remove-Item").is_none());
        // Never a drive letter during Apply (Explorer would open it).
        for (verb, _) in fusabit_core::commands::windows::VERBS {
            let s = format!("{PRELUDE}{}", script(verb).unwrap_or(""));
            assert!(!s.contains("DriveLetter"), "{verb}");
        }
        // Values only through A <i>: no "$env:" of anything else.
        for (verb, _) in fusabit_core::commands::windows::VERBS {
            let s = format!("{PRELUDE}{}", script(verb).unwrap_or(""));
            assert!(!s.contains("$env:FUSABIT"), "{verb}");
            assert!(
                !s.contains("Invoke-Expression") && !s.contains("iex "),
                "{verb}"
            );
        }
    }

    /// With automount off (the guard), a volume made during the run is not
    /// mounted, and Format-Volume fails on it: every verb that works on
    /// the volume mounts it at a private folder first.
    #[test]
    fn verbs_that_use_the_volume_mount_it_at_a_folder_first() {
        for verb in ["format", "label", "scan", "resize"] {
            let s = script(verb).unwrap();
            assert!(s.contains("Mounted {"), "{verb}");
        }
        for verb in ["add", "delete"] {
            assert!(!script(verb).unwrap().contains("Mounted"), "{verb}");
        }
        // The format itself and the label run inside the mount.
        let f = script("format").unwrap();
        let inside = &f[f.find("Mounted {").unwrap()..];
        assert!(inside.contains("Format-Volume"));
        assert!(PRELUDE.contains("Add-PartitionAccessPath -InputObject (Part) -AccessPath $mp"));
        assert!(PRELUDE.contains("Remove-PartitionAccessPath"));
        assert!(
            PRELUDE.contains("[IO.Directory]::Delete($dir, $false)"),
            "the folder is never removed recursively"
        );
        assert!(!PRELUDE.contains("-Recurse"));
    }

    /// Every script is valid Windows PowerShell (parsed by the real
    /// parser, nothing run).
    #[test]
    fn every_script_parses() {
        let ps = system_root().join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if !ps.exists() {
            return;
        }
        for (verb, _) in fusabit_core::commands::windows::VERBS {
            let Some(body) = script(verb) else { continue };
            let check = r#"
$t = $null; $e = $null
[void][System.Management.Automation.Language.Parser]::ParseInput($env:FUSABIT_SCRIPT, [ref]$t, [ref]$e)
if ($e.Count) { $e | ForEach-Object { "$($_.Extent.StartLineNumber): $($_.Message)" }; exit 1 }
"#;
            let out = Command::new(&ps)
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    check,
                ])
                .env("FUSABIT_SCRIPT", format!("{PRELUDE}{body}"))
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{verb}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}
