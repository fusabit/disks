//! Asks Windows for the disks: one read-only Windows PowerShell run of the
//! Storage Management classes. Needs no administrator rights, opens no
//! device and changes nothing.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use fusabit_core::{FsKind, Inventory};

use super::{build_inventory, parse_scan, Error};

/// No console window flashes up while PowerShell runs.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Only `Get-CimInstance` (reading) and `Test-Path` (page, swap and
/// hibernation files); the output is one JSON
/// object (`assemble::Scan`).
const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$ns = 'root/Microsoft/Windows/Storage'
$disks = @(Get-CimInstance -Namespace $ns -ClassName MSFT_Disk |
  Select-Object Number,FriendlyName,Size,LogicalSectorSize,PartitionStyle,BusType,IsBoot,IsSystem,IsOffline,IsReadOnly,Location)
$parts = @(Get-CimInstance -Namespace $ns -ClassName MSFT_Partition |
  Select-Object DiskNumber,PartitionNumber,Offset,Size,@{n='DriveLetter';e={[string]$_.DriveLetter}},AccessPaths,GptType,MbrType,IsBoot,IsSystem)
$vols = @(Get-CimInstance -Namespace $ns -ClassName MSFT_Volume |
  Select-Object @{n='DriveLetter';e={[string]$_.DriveLetter}},Path,FileSystem,FileSystemLabel,Size,SizeRemaining,AllocationUnitSize)
$pf = @()
try { $pf = @(Get-CimInstance -ClassName Win32_PageFileUsage | ForEach-Object { $_.Name }) } catch {}
$hib = @()
foreach ($v in $vols) {
  $l = $v.DriveLetter
  if ($l -and $l -match '^[A-Za-z]$') {
    try {
      if (Test-Path -LiteralPath ($l + ':\hiberfil.sys')) { $hib += ($l + ':\hiberfil.sys') }
      foreach ($f in 'pagefile.sys', 'swapfile.sys') {
        if (Test-Path -LiteralPath ($l + ':\' + $f)) { $pf += ($l + ':\' + $f) }
      }
    } catch {}
  }
}
[pscustomobject]@{
  disks = $disks; partitions = $parts; volumes = $vols
  pageFiles = $pf; hibernationFiles = $hib; systemRoot = $env:SystemRoot
} | ConvertTo-Json -Depth 4 -Compress
"#;

/// Windows PowerShell from the system folder, never from `PATH`.
fn powershell() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    PathBuf::from(root).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe")
}

/// Every disk with its partitions and volumes. Read-only.
pub fn discover() -> Result<Inventory, Error> {
    let out = Command::new(powershell())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            SCRIPT,
        ])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(Error::Command(err.trim().to_string()));
    }
    let scan = parse_scan(&String::from_utf8_lossy(&out.stdout))?;
    let mut inv = build_inventory(&scan);
    add_listed_files(&mut inv);
    Ok(inv)
}

/// Mounted volumes (a drive letter or a mount folder) of partitions
/// Windows does not lock: whether they hold files, by listing them
/// (`Partition::has_files`, for "Recreate empty"). Unmounted ones can only
/// be read from the device, which needs administrator rights: the helper
/// does it (`disk_io::winprobe::has_files`).
fn add_listed_files(inv: &mut Inventory) {
    for d in &mut inv.disks {
        for p in &mut d.partitions {
            let listable = p.locked.is_none()
                && matches!(
                    p.fs,
                    FsKind::Ntfs | FsKind::Exfat | FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32
                );
            if let (true, Some(mp)) = (listable, p.mount_point.as_deref()) {
                p.has_files = crate::files::listed_has_files(std::path::Path::new(mp));
            }
        }
    }
}
