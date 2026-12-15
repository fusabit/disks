<#
.SYNOPSIS
Creates and attaches a 3 GB test VHDX for Fusabit Disks on Windows
(-SizeMB for another size, e.g. 40960 for FAT32 over 32 GB; expandable,
so only what is written takes space).

.DESCRIPTION
Run it in PowerShell opened with "Run as administrator" (attaching a VHD
needs administrator rights; the app itself never runs elevated in tests).

Default (GPT):
  exFAT "Test exFAT"  500 MB
  FAT32 "TEST FAT32"  400 MB
  NTFS  "Test NTFS"   300 MB
  Linux partition     300 MB  (type only, not formatted: ext4 comes from the
                              bundled tools later)
  the rest is left unallocated.

With -Mbr (an MBR disk):
  FAT32 "MBR FAT32"   400 MB
  exFAT "MBR exFAT"   400 MB
  NTFS  "MBR NTFS"    300 MB
  the rest is left unallocated.

The image is scratch\fusabit-test.vhdx (git-ignored). Every step checks
that the disk it changes is attached from exactly that file. Automount is
off while it partitions, and every partition is formatted before it gets a
drive letter (so Explorer opens no "format the disk" window); the formatted
partitions get letters unless -NoLetters is given. The VHD stays attached until
remove-test-vhd.ps1 (or a restart of Windows).

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\windows\make-test-vhd.ps1
powershell -ExecutionPolicy Bypass -File scripts\windows\make-test-vhd.ps1 -Mbr
#>
param(
    [switch]$Mbr,
    [switch]$NoLetters,
    [ValidateRange(2048, 65536)][int]$SizeMB = 3072
)

. (Join-Path $PSScriptRoot 'test-vhd-common.ps1')

Assert-Elevated

if (Get-TestDisk) {
    Stop-WithError "the test VHD is already attached; run scripts\windows\remove-test-vhd.ps1 first."
}
if (Test-Path -LiteralPath $Vhd) {
    Stop-WithError "$Vhd already exists; run scripts\windows\remove-test-vhd.ps1 first."
}
New-Item -ItemType Directory -Force -Path $ScratchDir | Out-Null

Write-Host "Creating $Vhd ($SizeMB MB, expandable)..."
$dp = Join-Path $ScratchDir 'create-vhd.diskpart'
"create vdisk file=`"$Vhd`" maximum=$SizeMB type=expandable" | Set-Content -Encoding ascii -LiteralPath $dp
diskpart /s $dp | Out-Null
$code = $LASTEXITCODE
Remove-Item -LiteralPath $dp
if ($code -ne 0 -or -not (Test-Path -LiteralPath $Vhd)) {
    Stop-WithError "diskpart could not create $Vhd (exit $code)."
}

Write-Host 'Attaching it...'
Mount-DiskImage -ImagePath $Vhd | Out-Null
$disk = Get-TestDisk
if (-not $disk) { Stop-WithError "could not find the disk attached from $Vhd." }
$n = [int]$disk.Number
Assert-TestDisk $n

$style = if ($Mbr) { 'MBR' } else { 'GPT' }

# No drive letter on anything unformatted, so Explorer opens no window
# (test-vhd-common.ps1): automount off while partitioning, put back after.
$automount = Get-AutomountOn
if ($automount) { Set-Automount $false }
$made = @()
try {
    Write-Host "Partitioning disk $n (the test VHD only, $style)..."
    Initialize-Disk -Number $n -PartitionStyle $style

    function Add-Volume([long]$Size, [string]$Fs, [string]$Label, [hashtable]$Type = @{}) {
        Assert-TestDisk $n
        $p = New-Partition -DiskNumber $n -Size $Size -AssignDriveLetter:$false @Type
        if ($Fs) {
            Format-Quietly $p $Fs $Label
            $script:made += $p
        }
        Write-Host ("  partition {0}: {1} {2}" -f $p.PartitionNumber, ($(if ($Fs) { $Fs } else { 'unformatted' })), $Label)
    }

    if ($Mbr) {
        Add-Volume 400MB 'FAT32' 'MBR FAT32'
        Add-Volume 400MB 'exFAT' 'MBR exFAT'
        Add-Volume 300MB 'NTFS' 'MBR NTFS'
    } else {
        Add-Volume 500MB 'exFAT' 'Test exFAT'
        Add-Volume 400MB 'FAT32' 'TEST FAT32'
        Add-Volume 300MB 'NTFS' 'Test NTFS'
        Add-Volume 300MB '' 'Linux' @{ GptType = '{0fc63daf-8483-4772-8e79-3d69d8477de4}' }
    }
} finally {
    if ($automount) { Set-Automount $true }
}

# Letters only now, on formatted partitions.
if (-not $NoLetters) {
    foreach ($p in $made) {
        Assert-TestDisk $n
        Get-Partition -DiskNumber $n -PartitionNumber $p.PartitionNumber | Add-PartitionAccessPath -AssignDriveLetter
    }
}

Write-Host ""
Write-Host "Test VHD attached as disk $n (PhysicalDrive$n): $Vhd"
Write-Host "Remove it with: powershell -ExecutionPolicy Bypass -File scripts\windows\remove-test-vhd.ps1"
