# Shared by make-test-vhd.ps1 and remove-test-vhd.ps1. Dot-sourced.
#
# The test disk is always the same file, scratch\fusabit-test.vhdx in the
# repository (git-ignored). Nothing here ever touches any other disk: every
# step first checks that the disk it is about to change is attached from
# exactly that file.

$ErrorActionPreference = 'Stop'

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$ScratchDir = Join-Path $RepoRoot 'scratch'
$Vhd = Join-Path $ScratchDir 'fusabit-test.vhdx'

function Stop-WithError([string]$Message) {
    Write-Host "error: $Message" -ForegroundColor Red
    exit 1
}

function Assert-Elevated {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $admin = ([Security.Principal.WindowsPrincipal]$id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) {
        Stop-WithError 'attaching a VHD needs administrator rights: run this in PowerShell opened with "Run as administrator".'
    }
}

# The disk attached from the test VHDX, or $null when it is not attached.
function Get-TestDisk {
    if (-not (Test-Path -LiteralPath $Vhd)) { return $null }
    $image = Get-DiskImage -ImagePath $Vhd
    if (-not $image.Attached) { return $null }
    return $image | Get-Disk
}

# Refuses anything but the disk attached from the test VHDX.
function Assert-TestDisk([int]$Number) {
    $d = Get-Disk -Number $Number
    $bus = [string]$d.BusType
    if ($bus -ne 'File Backed Virtual' -and $bus -ne '15') {
        Stop-WithError "disk $Number is not a disk image (bus: $bus); refusing."
    }
    if ([string]$d.Location -ne $Vhd) {
        Stop-WithError "disk $Number is attached from '$($d.Location)', not from $Vhd; refusing."
    }
    if ($d.IsBoot -or $d.IsSystem) {
        Stop-WithError "disk $Number is a boot or system disk; refusing."
    }
}

# Explorer opens a window ("You need to format the disk in drive X: before
# you can use it") for every new partition that gets a drive letter before
# it is formatted. So the setup turns automount off while it partitions,
# makes every partition without a letter, formats it through a private
# mount folder (with automount off a new volume is not mounted, and
# Format-Volume fails on it), and gives a letter only once it is formatted.

$MountMgrKey = 'HKLM:\SYSTEM\CurrentControlSet\Services\mountmgr'

# Whether Windows gives new volumes drive letters by itself.
function Get-AutomountOn {
    $v = (Get-ItemProperty -LiteralPath $MountMgrKey -Name NoAutoMount -ErrorAction SilentlyContinue).NoAutoMount
    return ($v -ne 1)
}

function Set-Automount([bool]$On) {
    $flag = if ($On) { '/E' } else { '/N' }
    & (Join-Path $env:SystemRoot 'System32\mountvol.exe') $flag | Out-Null
    if ($LASTEXITCODE -ne 0) { Write-Host "warning: mountvol $flag failed (exit $LASTEXITCODE)" -ForegroundColor Yellow }
}

# Formats a partition of the test disk without ever giving it a letter:
# mounted at a new empty folder in scratch\ for the format, then unmounted.
function Format-Quietly($Partition, [string]$Fs, [string]$Label) {
    Assert-TestDisk ([int]$Partition.DiskNumber)
    $dir = Join-Path $ScratchDir ('mnt-' + [guid]::NewGuid())
    [void][IO.Directory]::CreateDirectory($dir)
    $mp = "$dir\"
    $part = { Get-Partition -DiskNumber $Partition.DiskNumber -PartitionNumber $Partition.PartitionNumber }
    try {
        Add-PartitionAccessPath -InputObject (& $part) -AccessPath $mp
        & $part | Format-Volume -FileSystem $Fs -NewFileSystemLabel $Label -Confirm:$false | Out-Null
    } finally {
        Remove-PartitionAccessPath -InputObject (& $part) -AccessPath $mp -Confirm:$false -ErrorAction SilentlyContinue
        # Never recursive: once the mount point is gone the folder is empty.
        try { [IO.Directory]::Delete($dir, $false) } catch { }
    }
}
