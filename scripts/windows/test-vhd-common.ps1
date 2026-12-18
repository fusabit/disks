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

# ---- "New table + one partition filling the disk" (test-apply.ps1 step 15,
# test-removable.ps1 step 14).

# FAT16's largest size (core::ops::FAT16_MAX_SIZE, unit-tested there):
# 65,524 clusters of 32 KiB; one sector more is FAT32 to every reader.
$Fat16Max = [long]2147401728

# The end of the last usable sector of disk $Disk (bytes) under a new
# $Scheme table: GPT keeps 33 sectors at the end (backup entries and
# header), MBR none. Usually not a whole number of MiB on GPT.
function Get-LastUsable($Disk, [string]$Scheme) {
    $b = [long]$Disk.LogicalSectorSize
    if ($b -lt 512) { $b = 512 }
    if ($Scheme -eq 'gpt') { return [long]$Disk.Size - 33 * $b }
    return [long]$Disk.Size
}

# Every file system Windows makes, on GPT and MBR: what to ask for, the
# partition type it must get, and what Windows calls the file system
# (none for HFS+ and ext, which the helper's check reads instead). Each
# partition starts at 1 MiB and ends at the last usable sector. FAT16 gets
# exactly its largest size, $Fat16Max (core's FAT16_MAX_SIZE: 65,524
# clusters of 32 KiB), from the last whole MiB where it still fits, so it
# ends less than 1 MiB before the last usable sector (Max: the size).
# Trim: bytes left free at the end; one MBR case (NTFS) ends 7 sectors
# before the end, so MBR gets a size that is no whole number of MiB too
# (VHDs, and many sticks, are a whole number of MiB).
function Get-FillCases {
    $basic = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'
    $linux = '{0fc63daf-8483-4772-8e79-3d69d8477de4}'
    $hfs = '{48465300-0000-11aa-aa11-00306543ecac}'
    $first = { param([long]$end) 1MB }
    $fat16 = {
        param([long]$end)
        $s = [long][math]::Floor(($end - $Fat16Max) / 1MB) * 1MB
        if ($s -lt 1MB) { $s = 1MB }
        $s
    }
    $fs = @(
        @{ Fs = 'ntfs'; Name = 'Fill NTFS'; Gpt = $basic; Mbr = 'MBR 0x07'; Windows = 'NTFS'; Start = $first },
        @{ Fs = 'fat32'; Name = 'FILL FAT32'; Gpt = $basic; Mbr = 'MBR 0x0C'; Windows = 'FAT32'; Start = $first },
        @{ Fs = 'fat16'; Name = 'FILL FAT16'; Gpt = $basic; Mbr = 'MBR 0x0E'; Windows = 'FAT'; Start = $fat16 },
        @{ Fs = 'exfat'; Name = 'Fill exFAT'; Gpt = $basic; Mbr = 'MBR 0x07'; Windows = 'exFAT'; Start = $first },
        @{ Fs = 'hfsPlus'; Name = 'Fill HFS'; Gpt = $hfs; Mbr = 'MBR 0xAF'; Windows = ''; Start = $first },
        @{ Fs = 'ext4'; Name = 'fillext4'; Gpt = $linux; Mbr = 'MBR 0x83'; Windows = ''; Start = $first },
        @{ Fs = 'ext3'; Name = 'fillext3'; Gpt = $linux; Mbr = 'MBR 0x83'; Windows = ''; Start = $first },
        @{ Fs = 'ext2'; Name = 'fillext2'; Gpt = $linux; Mbr = 'MBR 0x83'; Windows = ''; Start = $first }
    )
    foreach ($scheme in 'gpt', 'mbr') {
        foreach ($f in $fs) {
            [pscustomobject]@{
                Scheme = $scheme; Fs = $f.Fs; Name = $f.Name; Windows = $f.Windows; Start = $f.Start; Trim = 0
                Max = if ($f.Fs -eq 'fat16') { $Fat16Max } else { 0 }
                Type = if ($scheme -eq 'gpt') { $f.Gpt } else { $f.Mbr }
            }
        }
    }
    [pscustomobject]@{
        Scheme = 'mbr'; Fs = 'ntfs'; Name = 'Odd NTFS'; Windows = 'NTFS'; Start = $first; Trim = 7 * 512; Max = 0
        Type = 'MBR 0x07'
    }
}

# ---- Timing: ext2 and ext4 grown by 900 MiB (test-apply.ps1 step 15b,
# test-removable.ps1 step 14b). Uses the calling script's Apply, Part,
# PartId, CheckOf, $DiskId and $MiB. For each: a new GPT table with one
# 238 MiB partition at 1 MiB, then one Apply that grows it to 1138 MiB.
# Prints how long each bundled tool of that Apply took (from the helper's
# log, "time: command:") and the device layer's write statistics for it
# ("io:": writes, their sizes, the tool's syncs, device flushes, seconds),
# to compare builds on the same disk.
function Test-ExtGrowTiming([string]$Label) {
    $log = Join-Path $env:ProgramData 'Fusabit Disks\Logs\helper.log'
    $small = 238 * $MiB
    $big = $small + 900 * $MiB
    foreach ($fs in 'ext2', 'ext4') {
        $ok = Apply "$Label. Timing: new GPT table + $fs, $($small / $MiB) MiB" @(
            @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = 'gpt' },
            @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = $small; fs = $fs; name = "grow$fs" }
        )
        if (-not $ok) { continue }
        $p = Part $MiB
        $clock = [Diagnostics.Stopwatch]::StartNew()
        $ok = Apply "$Label. Timing: grow $fs by 900 MiB to $($big / $MiB) MiB" @(
            @{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $MiB; size = $big }
        )
        $clock.Stop()
        $p = Part $MiB
        Expect ($ok -and $p -and $p.Size -eq $big) "$fs`: grown to $($big / $MiB) MiB ($(if ($p) { $p.Size }))"
        # This Apply's lines: everything after the helper's last start line.
        $lines = @(Get-Content -LiteralPath $log -ErrorAction SilentlyContinue)
        $from = 0
        for ($i = $lines.Count - 1; $i -ge 0; $i--) { if ($lines[$i] -match '\] start: fusabit-helper') { $from = $i; break } }
        $tool = '(e2fsck|resize2fs|mke2fs|tune2fs)'
        Write-Host "        $fs grow, the whole Apply: $([math]::Round($clock.Elapsed.TotalSeconds, 1)) s" -ForegroundColor Cyan
        foreach ($line in $lines[$from..($lines.Count - 1)]) {
            if ($line -match "time: command: ($tool [^']*)'[^']*': (\d+) ms") {
                Write-Host ("        {0,-16} {1,8:N1} s" -f $Matches[1].Trim(), ([double]$Matches[3] / 1000)) -ForegroundColor Cyan
            } elseif ($line -match "io: ($tool) [^:]*'[^']*': (.*)$") {
                Write-Host "          $($Matches[1]) io: $($Matches[3])" -ForegroundColor Cyan
            }
        }
        $s = @($lines[$from..($lines.Count - 1)] | Where-Object { $_ -match 'io: resize2fs .* flushes=(\d+)' })
        Expect ($s.Count -eq 1) "$fs`: the helper logged resize2fs's write statistics"
        Expect ((CheckOf (Part $MiB)) -eq 'ok') "$fs`: e2fsck -n: clean"
    }
}

# A partition's type as Get-FillCases names it.
function Fill-TypeOf($p) {
    if (-not $p) { return 'missing' }
    if ($p.GptType) { return ([string]$p.GptType).ToLower() }
    return ('MBR 0x{0:X2}' -f [int]$p.MbrType)
}
