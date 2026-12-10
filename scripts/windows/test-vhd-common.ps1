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
