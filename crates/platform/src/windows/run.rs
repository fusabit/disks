//! Asks Windows for the disks: one read-only Windows PowerShell run of the
//! Storage Management classes. Needs no administrator rights, opens no
//! device and changes nothing.

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use fusabit_core::Inventory;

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
    Ok(build_inventory(&scan))
}
