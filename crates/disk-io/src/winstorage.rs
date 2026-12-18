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
//!   "Invalid Parameter" or "Failed". On a fixed disk a mount folder
//!   (never a drive letter, so Explorer opens nothing) mounts it for the
//!   command: `%ProgramData%\Fusabit Disks\Mount\<random>`. Removable
//!   media allow no mount folders ("Add-PartitionAccessPath : Not
//!   Supported"): there it gets a temporary drive letter hidden from
//!   Explorer and AutoPlay (`winletter::TempLetter`). Either is taken
//!   away again here after the script, whatever happened in it
//!   (`winletter::remove_mount_folder`, `TempLetter::release`); the
//!   helper sweeps what a crash left when it starts.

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
# Verbs on the whole disk (eject-image) name no partition.
$at = if ($null -ne [Environment]::GetEnvironmentVariable('FUSABIT_A2')) { [uint64](A 2) } else { $null }
function Part {
  $p = @(Get-Partition -DiskNumber $n | Where-Object { $_.Offset -eq $at })
  if ($p.Count -ne 1) { throw "No partition starts at byte $at on disk $n." }
  $p[0]
}
# Options disk-io sets besides the arguments ('' when not set).
function Opt([string]$name) { $v = [Environment]::GetEnvironmentVariable("FUSABIT_O_$name"); if ($null -eq $v) { '' } else { $v } }
# Runs $body (given where the volume is mounted) with the partition's
# volume mounted for the command, then takes that mount point away again:
# - a volume that has a drive letter or folder already is used there;
# - fixed disks: a new, empty private folder disk-io names (FOLDER);
# - removable media, where Windows allows no mount folders: a temporary
#   drive letter disk-io reserved and hid from Explorer and AutoPlay
#   (LETTER). disk-io removes either again if this script could not.
function Mounted([scriptblock]$body) {
  $have = @((Part).AccessPaths | Where-Object { $_ -and $_ -notlike '\\?\*' })
  if ($have.Count) { return (& $body $have[0]) }
  # During an Apply on removable media: the volume by its own name only
  # (\\?\Volume{...}), never a drive letter, which Windows Search and
  # others would see and write to (IndexerVolumeGuid).
  if (Opt 'NOMOUNT') {
    $v = $null
    for ($i = 0; $i -lt 20 -and -not $v; $i++) {
      if ($i) { Update-HostStorageCache; Start-Sleep -Milliseconds 500 }
      $v = @((Part).AccessPaths | Where-Object { $_ -like '\\?\Volume{*' }) | Select-Object -First 1
    }
    if (-not $v) { throw "FUSABIT-NO-VOLUME-NAME: Windows lists no volume name for the partition at byte $at." }
    return (& $body $v)
  }
  $letter = Opt 'LETTER'
  if ($letter) {
    if ($letter -notmatch '^[D-Z]:$') { throw "bad temporary drive letter: $letter" }
    $mp = "$letter\"
  } else {
    $dir = Opt 'FOLDER'
    if (-not $dir) { throw 'no mount folder was given' }
    $base = Split-Path -Parent $dir
    $top = Split-Path -Parent $base
    [void][IO.Directory]::CreateDirectory($base)
    foreach ($d in @($top, $base)) {
      if (([IO.File]::GetAttributes($d) -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "$d is a link; refusing to mount a volume there." }
    }
    if (Test-Path -LiteralPath $dir) { throw "$dir exists already." }
    [void][IO.Directory]::CreateDirectory($dir)
    $mp = "$dir\"
  }
  try {
    Add-PartitionAccessPath -InputObject (Part) -AccessPath $mp
  } catch {
    # Windows refuses mount folders on removable media: disk-io tries
    # again with a temporary drive letter.
    if (-not $letter) { [Console]::Error.WriteLine("FUSABIT-FOLDER-REFUSED: $_") }
    throw
  }
  try {
    & $body $mp
  } finally {
    try { Remove-PartitionAccessPath -InputObject (Part) -AccessPath $mp -Confirm:$false } catch { [Console]::Error.WriteLine("note: the mount point $mp is removed by the helper instead ($_)") }
  }
}
# chkdsk.exe of this Windows on the volume mounted at $mp, read-only
# unless $fix; "NoErrorsFound", "ErrorsFound", or why it could not check.
function Chkdsk([string]$mp, [bool]$fix) {
  $exe = Join-Path $env:SystemRoot 'System32\chkdsk.exe'
  # The volume's own name (\\?\Volume{...}); the mount folder otherwise.
  $v = @((Part).AccessPaths | Where-Object { $_ -like '\\?\Volume{*' })
  $target = if ($v.Count) { $v[0] } else { $mp }
  $a = @($target.TrimEnd('\'))
  if ($fix) { $a += @('/f', '/x') }
  # Any question chkdsk asks is answered "no".
  $out = @('N', 'N', 'N') | & $exe @a 2>&1
  $code = $LASTEXITCODE
  $out | ForEach-Object { [Console]::Error.WriteLine("$_") }
  ChkdskResult $code $fix ($out -join "`n")
}
# What chkdsk's exit code means. 3 also means it could not open or lock
# the volume at all: that is not a finding about the file system.
function ChkdskResult([int]$code, [bool]$fix, [string]$text) {
  if ($code -eq 3 -and $text -match 'cannot (open|lock)|in use by another process|could not be (opened|locked)') {
    return "CheckFailed (chkdsk could not open the volume; it may be in use)"
  }
  switch ($code) {
    0 { 'NoErrorsFound' }
    1 { if ($fix) { 'NoErrorsFound' } else { 'ErrorsFound' } }
    # 2: only clean-up (not errors) was done, or left for /f.
    2 { 'NoErrorsFound' }
    3 { 'ErrorsFound' }
    default { "CheckFailed (chkdsk exit $code)" }
  }
}
# The read-only check of the volume mounted at $mp. NTFS on a fixed disk:
# Windows' online scan (Repair-Volume -Scan), which needs a volume
# snapshot. Removable media have none ("A snapshot error occurred while
# scanning this drive", StorageWMI 43012), and FAT and exFAT never: chkdsk
# without /f then checks it, read-only, with the volume mounted only for
# this check.
function ReadOnlyCheck([string]$mp) {
  $fs = (Get-Volume -Partition (Part)).FileSystem
  if ($fs -eq 'NTFS' -and -not (Opt 'REMOVABLE')) {
    try { return (Repair-Volume -InputObject (Get-Volume -Partition (Part)) -Scan) }
    catch { [Console]::Error.WriteLine("The online scan is not available on this volume ($_); checking it with chkdsk, read-only, instead.") }
  }
  Chkdsk $mp $false
}
# The repair of the volume mounted at $mp (released first: no app has it
# open). NTFS on a fixed disk: Repair-Volume -OfflineScanAndFix; if that
# can't run (removable media), and for FAT and exFAT: chkdsk /f /x.
function Fix([string]$mp) {
  $fs = (Get-Volume -Partition (Part)).FileSystem
  if ($fs -eq 'NTFS' -and -not (Opt 'REMOVABLE')) {
    try { return (Repair-Volume -InputObject (Get-Volume -Partition (Part)) -OfflineScanAndFix) }
    catch { [Console]::Error.WriteLine("Repair-Volume is not available on this volume ($_); repairing it with chkdsk /f instead.") }
  }
  Chkdsk $mp $true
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
        "format" => {
            r#"
# A partition our table writer just made: Windows lists it (the helper
# waited for that), but may keep it offline while automount is off.
$p0 = Part
if ($p0.IsOffline) {
  try { Set-Partition -InputObject $p0 -IsOffline $false }
  catch { [Console]::Error.WriteLine("note: the partition could not be brought online ($_)") }
}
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
# Exactly the planned size, or the step fails here (core asks only for
# whole MiB, which Windows can align).
$now = (Part).Size
if ($now -ne $size) { throw "Windows resized the partition to $now bytes, not $size." }
"resized: $now"
"#
        }
        "scan" => {
            // NTFS: Windows' online scan where it can run; otherwise, and
            // for FAT and exFAT, chkdsk without changes (`ReadOnlyCheck`).
            r#"
$r = Mounted { param($mp) ReadOnlyCheck $mp }
"$r"
if ("$r" -ne 'NoErrorsFound') { exit 1 }
"#
        }
        "repair" => {
            // The volume was released (locked, so no app has it open);
            // NTFS on a fixed disk: Repair-Volume -OfflineScanAndFix
            // (chkdsk /f); otherwise chkdsk /f /x (`Fix`).
            r#"
$r = Mounted { param($mp) Fix $mp }
"$r"
if ("$r" -ne 'NoErrorsFound') { exit 1 }
"#
        }
        "eject-image" => {
            // Only reached from `eject` for a disk image: detached from
            // its file, which Windows itself names (never an argument).
            r#"
$d = Get-Disk -Number $n
if ([string]$d.BusType -ne 'File Backed Virtual' -or -not $d.Location) { throw "disk $n is not a disk image" }
Dismount-DiskImage -ImagePath $d.Location | Out-Null
"ejected"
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
    match verb {
        "release" => return release(cmd, disk),
        "mount" | "unmount" => return mount(cmd, disk, verb == "mount"),
        "eject" => return eject(cmd, disk),
        "eject-image" => {
            return Err(ToolError::Refused(format!(
                "unknown command: {}",
                cmd.display()
            )))
        }
        _ => {}
    }
    if MOUNTS.contains(&verb) {
        return mounted(cmd, disk, verb);
    }
    powershell(cmd, verb, &[])
}

/// Verbs whose script mounts the volume for the command (`Mounted`).
const MOUNTS: [&str; 5] = ["format", "label", "scan", "resize", "repair"];

/// Checks (read-only scan, and repair): during an Apply the volume is
/// locked and dismounted first, like before any change, so the check
/// never runs on a volume something else has open.
const CHECKS: [&str; 2] = ["scan", "repair"];

/// What the script says when a volume has no name to reach it by.
const NO_VOLUME_NAME: &str = "FUSABIT-NO-VOLUME-NAME";

/// The note when a removable volume needed a temporary drive letter after
/// all (format, rename, resize only; never a check).
pub const LETTER_FALLBACK: &str = "FUSABIT-LETTER-FALLBACK";

/// Whether `verb` runs without any drive letter or mount folder: during an
/// Apply on removable media, which allows no mount folders and whose
/// drive letters Windows Search writes to.
fn by_volume_name(verb: &str, apply: bool, removable: bool) -> bool {
    apply && removable && MOUNTS.contains(&verb)
}

/// Whether the volume is locked and dismounted (and brought online)
/// before `verb` runs: every check during an Apply, and every command
/// reaching a removable volume by its name.
fn offline_first(verb: &str, apply: bool, removable: bool) -> bool {
    apply && (CHECKS.contains(&verb) || by_volume_name(verb, apply, removable))
}

/// Whether a command reaching the volume by its name may try once more
/// with a temporary drive letter: only changes, only when Windows could
/// not use the volume without one.
fn letter_fallback(verb: &str, r: &Result<ToolOutput, ToolError>) -> bool {
    if CHECKS.contains(&verb) {
        return false;
    }
    let text = match r {
        Ok(o) if !o.success => o.text(),
        Err(ToolError::Failed { output, .. }) => output.clone(),
        _ => return false,
    };
    text.contains(NO_VOLUME_NAME) || text.contains("Invalid Parameter")
}

/// Locks and dismounts the volume of the partition at `start` (an offline
/// one brought online first), waiting while something has it open, and
/// lets it go again: what a check or command then opens is mounted afresh
/// and nothing else has it.
fn lock_and_dismount(cmd: &ToolCommand, n: u32, start: u64) -> Result<(), ToolError> {
    let held = crate::winbusy::lock_volumes_waiting(n, Some(start)).map_err(|e| match e {
        crate::win::LockError::InUse(v) => ToolError::Busy {
            command: cmd.display(),
            output: crate::winbusy::in_use_message(&v),
        },
        crate::win::LockError::Other(why) => ToolError::Failed {
            command: cmd.display(),
            output: why,
        },
    })?;
    drop(held);
    Ok(())
}

/// What the script says when Windows refuses a mount folder.
const FOLDER_REFUSED: &str = "FUSABIT-FOLDER-REFUSED";

fn refused_folder(r: &Result<ToolOutput, ToolError>) -> bool {
    match r {
        Ok(o) => !o.success && o.text().contains(FOLDER_REFUSED),
        Err(ToolError::Failed { output, .. }) => output.contains(FOLDER_REFUSED),
        Err(_) => false,
    }
}

/// Adds notes to what a command printed (or to its error).
fn with_notes(r: Result<ToolOutput, ToolError>, notes: &[String]) -> Result<ToolOutput, ToolError> {
    if notes.is_empty() {
        return r;
    }
    let extra = notes.join("\n");
    match r {
        Ok(mut o) => {
            o.stderr = format!("{}\n{extra}", o.stderr);
            Ok(o)
        }
        Err(ToolError::Failed { command, output }) => Err(ToolError::Failed {
            command,
            output: format!("{output}\n{extra}"),
        }),
        e => e,
    }
}

/// Runs a verb that needs the volume mounted: at a private folder on a
/// fixed disk, at a temporary hidden drive letter on removable media
/// (`winletter`), and takes either away again afterwards in every case.
fn mounted(cmd: &ToolCommand, disk: &Disk, verb: &str) -> Result<ToolOutput, ToolError> {
    let n = crate::win::disk_number(disk)
        .ok_or_else(|| ToolError::Refused(format!("{} is not a Windows disk", disk.id)))?;
    let failed = |why: String| ToolError::Failed {
        command: cmd.display(),
        output: why,
    };
    // A disk whose descriptor can't be read is taken for a fixed one: a
    // refused folder still falls back to a letter.
    let removable = crate::win::removable_media(n).unwrap_or(false);
    let apply = crate::winguard::active();
    if offline_first(verb, apply, removable) {
        let start = cmd
            .args
            .get(2)
            .and_then(|a| a.parse::<u64>().ok())
            .ok_or_else(|| ToolError::Refused(format!("no start in {}", cmd.display())))?;
        lock_and_dismount(cmd, n, start)?;
    }
    if by_volume_name(verb, apply, removable) {
        let r = powershell(cmd, verb, &[("NOMOUNT", "1"), ("REMOVABLE", "1")]);
        if !letter_fallback(verb, &r) {
            return r;
        }
        let mut letter = crate::winletter::TempLetter::take(n).map_err(failed)?;
        let l = letter.letter.clone();
        let r = powershell(cmd, verb, &[("LETTER", &l), ("REMOVABLE", "1")]);
        let mut notes = vec![format!(
            "{LETTER_FALLBACK}: Windows could not use the volume by its name, so it got the temporary drive letter {l} for this command"
        )];
        notes.extend(letter.release());
        return with_notes(r, &notes);
    }
    if !removable {
        let folder = crate::winletter::new_mount_folder().map_err(failed)?;
        let folder_text = folder.to_string_lossy().into_owned();
        let r = powershell(cmd, verb, &[("FOLDER", &folder_text), ("REMOVABLE", "")]);
        let note = crate::winletter::remove_mount_folder(&folder);
        if !refused_folder(&r) {
            return with_notes(r, &note.into_iter().collect::<Vec<_>>());
        }
    }
    let mut letter = crate::winletter::TempLetter::take(n).map_err(failed)?;
    let l = letter.letter.clone();
    let r = powershell(cmd, verb, &[("LETTER", &l), ("REMOVABLE", "1")]);
    let notes = letter.release();
    with_notes(r, &notes)
}

/// Runs the fixed script of `verb` with the command's arguments, and
/// `opts` as options (`Opt` in the script).
fn powershell(
    cmd: &ToolCommand,
    verb: &str,
    opts: &[(&str, &str)],
) -> Result<ToolOutput, ToolError> {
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
    for (k, v) in opts {
        c.env(format!("FUSABIT_O_{k}"), v);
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
    match crate::winbusy::lock_volumes_waiting(n, start) {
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
            output: crate::winbusy::in_use_message(&v),
        }),
        Err(crate::win::LockError::Other(why)) => Err(ToolError::Failed {
            command: cmd.display(),
            output: why,
        }),
    }
}

fn done(text: &str) -> ToolOutput {
    ToolOutput {
        success: true,
        code: Some(0),
        stdout: text.into(),
        stderr: String::new(),
    }
}

fn in_use(cmd: &ToolCommand, v: &str) -> ToolError {
    ToolError::Busy {
        command: cmd.display(),
        output: crate::winbusy::in_use_message(v),
    }
}

fn lock_error(cmd: &ToolCommand, e: crate::win::LockError) -> ToolError {
    match e {
        crate::win::LockError::InUse(v) => in_use(cmd, &v),
        crate::win::LockError::Other(why) => ToolError::Failed {
            command: cmd.display(),
            output: why,
        },
    }
}

/// Mount: the volume gets the first free drive letter (if it has none).
/// Unmount: it is locked (fails while an app has a file open on it: never
/// forced) and dismounted, and loses its drive letters and mount folders.
fn mount(cmd: &ToolCommand, disk: &Disk, on: bool) -> Result<ToolOutput, ToolError> {
    let n = crate::win::disk_number(disk)
        .ok_or_else(|| ToolError::Refused(format!("{} is not a Windows disk", disk.id)))?;
    let start: u64 = cmd
        .args
        .get(2)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ToolError::Refused(format!("bad start: {}", cmd.display())))?;
    let failed = |why: String| ToolError::Failed {
        command: cmd.display(),
        output: why,
    };
    let volume = crate::win::volume_at(n, start)
        .ok_or_else(|| failed("Windows has no volume for this partition.".into()))?;
    let with_slash = format!("{volume}\\");
    let paths = crate::winguard::paths_of(&with_slash);
    if on {
        if !paths.is_empty() {
            return Ok(done("already mounted"));
        }
        let letter = crate::winguard::free_letter(crate::winguard::letters_in_use())
            .ok_or_else(|| failed("No drive letter is free.".into()))?;
        if !crate::winguard::set_path(&letter, &with_slash) {
            return Err(failed(format!(
                "Windows did not give it {letter}: {}",
                std::io::Error::last_os_error()
            )));
        }
        return Ok(done(&format!("mounted at {letter}")));
    }
    let held =
        crate::winbusy::lock_volumes_waiting(n, Some(start)).map_err(|e| lock_error(cmd, e))?;
    let mut left = Vec::new();
    for p in &paths {
        if !crate::winguard::remove_path(p) {
            left.push(p.clone());
        }
    }
    drop(held);
    if left.is_empty() {
        Ok(done("unmounted"))
    } else {
        Err(failed(format!("Windows kept {}", left.join(", "))))
    }
}

/// Every volume of the disk locked and dismounted (fails while an app has
/// a file open on one: never forced), then let go and the disk ejected at
/// once: a disk image detached from its file, any other disk through Plug
/// and Play (which asks every app again and refuses while one uses it).
fn eject(cmd: &ToolCommand, disk: &Disk) -> Result<ToolOutput, ToolError> {
    let n = crate::win::disk_number(disk)
        .ok_or_else(|| ToolError::Refused(format!("{} is not a Windows disk", disk.id)))?;
    if cmd.args.get(2).map(String::as_str) != Some("all") {
        return Err(ToolError::Refused(format!("bad eject: {}", cmd.display())));
    }
    let held = crate::winbusy::lock_volumes_waiting(n, None).map_err(|e| lock_error(cmd, e))?;
    drop(held);
    if disk.image_path.is_some() || disk.is_virtual {
        return powershell(&image_eject(cmd), "eject-image", &[]);
    }
    crate::win::eject_device(n)
        .map(|()| done("ejected"))
        .map_err(|why| ToolError::Busy {
            command: cmd.display(),
            output: why,
        })
}

/// `eject <n> all` as the script that detaches a disk image: only the
/// disk number (the prelude reads argument 2 as a start; "all" made every
/// eject of a VHD fail with "Cannot convert value \"all\" to UInt64").
fn image_eject(cmd: &ToolCommand) -> ToolCommand {
    let mut image = cmd.clone();
    image.args = vec!["eject-image".into(), cmd.args[1].clone()];
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verbs done here, not by a script.
    const IN_PROCESS: [&str; 4] = ["release", "mount", "unmount", "eject"];

    #[test]
    fn every_verb_has_its_script_and_no_value_is_in_one() {
        for (verb, _) in fusabit_core::commands::windows::VERBS {
            if !IN_PROCESS.contains(&verb) {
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
        for verb in ["format", "label", "scan", "resize", "repair"] {
            let s = script(verb).unwrap();
            assert!(s.contains("Mounted {"), "{verb}");
        }
        assert!(!script("delete").unwrap().contains("Mounted"));
        // The format itself and the label run inside the mount.
        let f = script("format").unwrap();
        let inside = &f[f.find("Mounted {").unwrap()..];
        assert!(inside.contains("Format-Volume"));
        assert!(PRELUDE.contains("Add-PartitionAccessPath -InputObject (Part) -AccessPath $mp"));
        assert!(PRELUDE.contains("Remove-PartitionAccessPath"));
        // Folders are removed by disk-io (winletter), never by a script,
        // and never recursively.
        assert!(!PRELUDE.contains("Delete(") && !PRELUDE.contains("Remove-Item"));
        assert!(!PRELUDE.contains("-Recurse"));
        for verb in MOUNTS {
            assert!(script(verb).unwrap().contains("Mounted {"), "{verb}");
        }
    }

    /// Runs the prelude's `Mounted` decision with a fake `Part` and
    /// `Add-PartitionAccessPath` (nothing is mounted): a volume with a
    /// letter is used there; otherwise the letter or folder disk-io gave;
    /// a refused folder says so for disk-io to try a letter.
    #[test]
    fn mounted_picks_the_place_disk_io_gave() {
        let ps = system_root().join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if !ps.exists() {
            return;
        }
        let tmp = std::env::temp_dir().join(format!("fusabit-mounted-{}", std::process::id()));
        let folder = tmp.join("Fusabit Disks").join("Mount").join("abc");
        let fake = r#"
$ErrorActionPreference = 'Stop'
function Part { [pscustomobject]@{ AccessPaths = @($env:T_PATHS -split ';' | Where-Object { $_ }) } }
function Add-PartitionAccessPath { param($InputObject, $AccessPath) if ($env:T_REFUSE) { throw 'Not Supported' }; "added $AccessPath" }
function Remove-PartitionAccessPath { param($InputObject, $AccessPath, $Confirm) "removed $AccessPath" }
"#;
        let mounted = &PRELUDE[PRELUDE.find("# Options disk-io sets").unwrap()
            ..PRELUDE.find("# chkdsk.exe of this Windows").unwrap()];
        let run = |paths: &str, letter: &str, folder: &str, refuse: bool| {
            let out = Command::new(&ps)
                .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
                .arg(format!(
                    "{fake}{mounted}\nMounted {{ param($mp) \"body $mp\" }}"
                ))
                .env("T_PATHS", paths)
                .env("FUSABIT_O_LETTER", letter)
                .env("FUSABIT_O_FOLDER", folder)
                .env("T_REFUSE", if refuse { "1" } else { "" })
                .output()
                .unwrap();
            (
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };
        let (ok, out, _) = run(r"\\?\Volume{x}\;E:\", "", "", false);
        assert!(ok && out.trim() == r"body E:\", "{out}");
        let (ok, out, _) = run(r"\\?\Volume{x}\", "Z:", "", false);
        assert!(
            ok && out.contains(r"added Z:\")
                && out.contains(r"body Z:\")
                && out.contains(r"removed Z:\"),
            "{out}"
        );
        let f = folder.to_string_lossy().into_owned();
        let (ok, out, _) = run(r"\\?\Volume{x}\", "", &f, false);
        assert!(ok && out.contains(&format!(r"body {f}\")), "{out}");
        assert!(folder.is_dir(), "the script makes the folder");
        std::fs::remove_dir(&folder).unwrap();
        let (ok, _, err) = run(r"\\?\Volume{x}\", "", &f, true);
        assert!(!ok && err.contains(FOLDER_REFUSED), "{err}");
        let (ok, _, err) = run(r"\\?\Volume{x}\", "Z:", "", true);
        assert!(!ok && !err.contains(FOLDER_REFUSED), "{err}");
        let (ok, _, _) = run(r"\\?\Volume{x}\", "C:", "", false);
        assert!(!ok, "never C:");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The check falls back to a read-only chkdsk when the online scan
    /// can't run (no snapshot: removable media), and goes straight to it on
    /// removable media and for FAT/exFAT; the repair likewise. Fake
    /// cmdlets, nothing runs on a volume.
    #[test]
    fn checks_fall_back_to_a_read_only_chkdsk() {
        let ps = system_root().join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if !ps.exists() {
            return;
        }
        let fake = r#"
$ErrorActionPreference = 'Stop'
function Part { 'p' }
function Opt([string]$name) { [Environment]::GetEnvironmentVariable("FUSABIT_O_$name") }
function Get-Volume { param($Partition) [pscustomobject]@{ FileSystem = $env:T_FS } }
function Repair-Volume { param($InputObject, [switch]$Scan, [switch]$OfflineScanAndFix)
  if ($env:T_SNAPSHOT) { throw 'A snapshot error occurred while scanning this drive. Run an offline scan and fix.' }
  if ($Scan) { 'NoErrorsFound (online scan)' } else { 'NoErrorsFound (offline fix)' } }
function Chkdsk([string]$mp, [bool]$fix) { "chkdsk fix=$fix" }
"#;
        let funcs = &PRELUDE[PRELUDE.find("# What chkdsk's exit code means").unwrap()
            ..PRELUDE.find("function SetType").unwrap()];
        let run = |call: &str, fs: &str, removable: bool, snapshot: bool| {
            let out = Command::new(&ps)
                .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
                .arg(format!("{fake}{funcs}\n{call}"))
                .env("T_FS", fs)
                .env("T_SNAPSHOT", if snapshot { "1" } else { "" })
                .env("FUSABIT_O_REMOVABLE", if removable { "1" } else { "" })
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            (
                String::from_utf8_lossy(&out.stdout).trim().to_string(),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };
        let check = "ReadOnlyCheck 'Z:\\'";
        assert_eq!(
            run(check, "NTFS", false, false).0,
            "NoErrorsFound (online scan)"
        );
        let (out, err) = run(check, "NTFS", false, true);
        assert_eq!(out, "chkdsk fix=False");
        assert!(err.contains("read-only"), "{err}");
        assert_eq!(run(check, "NTFS", true, false).0, "chkdsk fix=False");
        assert_eq!(run(check, "FAT32", false, false).0, "chkdsk fix=False");
        assert_eq!(run(check, "exFAT", true, false).0, "chkdsk fix=False");
        let fix = "Fix 'Z:\\'";
        assert_eq!(
            run(fix, "NTFS", false, false).0,
            "NoErrorsFound (offline fix)"
        );
        assert_eq!(run(fix, "NTFS", false, true).0, "chkdsk fix=True");
        assert_eq!(run(fix, "NTFS", true, false).0, "chkdsk fix=True");
        assert_eq!(run(fix, "exFAT", false, false).0, "chkdsk fix=True");
        // chkdsk's exit codes.
        let res = |code: i32, fix: bool, text: &str| {
            run(
                &format!("ChkdskResult {code} ${fix} '{text}'"),
                "FAT32",
                false,
                false,
            )
            .0
        };
        assert_eq!(res(0, false, ""), "NoErrorsFound");
        assert_eq!(res(3, false, "Errors found."), "ErrorsFound");
        assert!(res(3, false, "Cannot open volume for direct access.").starts_with("CheckFailed"));
        assert_eq!(res(1, true, ""), "NoErrorsFound");
        assert_eq!(res(1, false, ""), "ErrorsFound");
    }

    #[test]
    fn a_refused_folder_is_recognised() {
        let out = |text: &str, success: bool| ToolOutput {
            success,
            code: Some(if success { 0 } else { 1 }),
            stdout: String::new(),
            stderr: text.into(),
        };
        assert!(refused_folder(&Ok(out(
            "FUSABIT-FOLDER-REFUSED: Not Supported",
            false
        ))));
        assert!(!refused_folder(&Ok(out("FUSABIT-FOLDER-REFUSED", true))));
        assert!(refused_folder(&Err(ToolError::Failed {
            command: "x".into(),
            output: "FUSABIT-FOLDER-REFUSED: Not Supported".into()
        })));
        assert!(!refused_folder(&Err(ToolError::Failed {
            command: "x".into(),
            output: "Access denied".into()
        })));
    }

    /// The VHD eject sends only the disk number, and the prelude accepts
    /// a command without a start (runs the prelude alone: it defines
    /// functions and reads the arguments, nothing more).
    #[test]
    fn ejecting_an_image_names_only_the_disk() {
        let cmd = ToolCommand {
            program: fusabit_core::commands::Program::WinStorage,
            args: vec!["eject".into(), "4".into(), "all".into()],
            stdin: None,
            disk: "PhysicalDrive4".into(),
            writes: true,
            optional: false,
            ok_exit: &[0],
        };
        assert_eq!(image_eject(&cmd).args, ["eject-image", "4"]);
        let ps = system_root().join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        if !ps.exists() {
            return;
        }
        let run = |a2: Option<&str>| {
            let mut c = Command::new(&ps);
            c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
                .arg(format!("{PRELUDE}\n\"n=$n at=[$at]\""))
                .env("FUSABIT_A1", ">4")
                .env_remove("FUSABIT_A2");
            if let Some(v) = a2 {
                c.env("FUSABIT_A2", format!(">{v}"));
            }
            let out = c.output().unwrap();
            (
                out.status.success(),
                String::from_utf8_lossy(&out.stdout).trim().to_string(),
            )
        };
        assert_eq!(run(None), (true, "n=4 at=[]".to_string()));
        assert_eq!(run(Some("1048576")), (true, "n=4 at=[1048576]".to_string()));
        assert!(!run(Some("all")).0, "a start that is no number still fails");
    }

    /// Windows never makes a table entry: New-Partition refused a
    /// partition up to the last usable sector ("Not enough available
    /// capacity": it aligns sizes to 1 MiB) and made a fourth MBR
    /// partition extended. Every new entry is our table writer's `add`.
    /// A resize must give exactly the planned size.
    #[test]
    fn windows_never_makes_a_table_entry_and_resizes_exactly() {
        assert!(script("add").is_none());
        assert!(!fusabit_core::commands::windows::VERBS
            .iter()
            .any(|(v, _)| *v == "add"));
        for (verb, _) in fusabit_core::commands::windows::VERBS {
            if let Some(body) = script(verb) {
                assert!(!body.contains("New-Partition"), "{verb}");
            }
        }
        assert!(script("resize")
            .unwrap()
            .contains("if ($now -ne $size) { throw"));
    }

    /// During an Apply, every check locks and dismounts the volume first,
    /// and on removable media nothing gets a drive letter (Windows Search
    /// wrote IndexerVolumeGuid to a volume while chkdsk checked it at a
    /// temporary letter); only a change Windows can't make by the volume's
    /// name may fall back to a letter, which the helper logs.
    #[test]
    fn during_an_apply_checks_are_offline_and_removable_media_get_no_letter() {
        for verb in MOUNTS {
            assert!(by_volume_name(verb, true, true), "{verb}");
            assert!(!by_volume_name(verb, true, false), "{verb}");
            assert!(!by_volume_name(verb, false, true), "{verb}");
            assert!(offline_first(verb, true, true), "{verb}");
        }
        for verb in CHECKS {
            assert!(offline_first(verb, true, false), "{verb}");
            // Check for errors outside an Apply: as before.
            assert!(!offline_first(verb, false, false), "{verb}");
        }
        assert!(!offline_first("format", true, false));
        let failed = |text: &str| -> Result<ToolOutput, ToolError> {
            Err(ToolError::Failed {
                command: "x".into(),
                output: text.into(),
            })
        };
        let no_name = failed("FUSABIT-NO-VOLUME-NAME: Windows lists no volume name");
        let invalid = failed("Format-Volume : Invalid Parameter");
        for verb in ["format", "label", "resize"] {
            assert!(letter_fallback(verb, &no_name), "{verb}");
            assert!(letter_fallback(verb, &invalid), "{verb}");
            assert!(!letter_fallback(verb, &failed("disk full")), "{verb}");
        }
        // A check never gets a letter.
        for verb in CHECKS {
            assert!(!letter_fallback(verb, &no_name), "{verb}");
        }
        assert_eq!(LETTER_FALLBACK, "FUSABIT-LETTER-FALLBACK");
        // The script: the volume's own name before any mount point is
        // added.
        let named = PRELUDE.find("if (Opt 'NOMOUNT')").unwrap();
        let added = PRELUDE.find("Add-PartitionAccessPath").unwrap();
        assert!(named < added);
        assert!(PRELUDE[named..added].contains(r"'\\?\Volume{*'"));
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
