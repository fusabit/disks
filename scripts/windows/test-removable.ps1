<#
.SYNOPSIS
Runs every Windows write operation of Fusabit Disks on one real USB stick
(removable media) and checks every result. ERASES THE STICK.

.DESCRIPTION
For the owner only, in PowerShell opened with "Run as administrator"
(agents never run this). A VHD can't be removable media, so this is the
only test of the removable-media paths: temporary hidden drive letters
instead of mount folders, read-only chkdsk instead of the online scan,
AutoPlay held off during Apply, eject through Plug and Play.

Use a USB stick with NO IMPORTANT DATA: everything on it is erased. It
needs at least 2 GB.

Build the helper and the tools from the commit checked out first:

  cargo build -p fusabit-helper
  powershell -ExecutionPolicy Bypass -File scripts\windows\build-fs-tools.ps1 -TestTools

Then:

  powershell -ExecutionPolicy Bypass -File scripts\windows\test-removable.ps1 -DiskNumber <N>

<N> is the stick's number in Disk Management (Get-Disk). The script shows
the disk's number, model, size and partitions and asks you to type its
number and its size in GB before anything is written. It refuses the
Windows disk, any boot or system disk, any disk with a page or
hibernation file, internal disks (only USB, SD and MMC buses are
accepted) and disks smaller than 2 GB or larger than 512 GB. Before every
step it checks again that disk <N> is the same stick (serial number,
model, size, bus).

The helper runs as for the app on a physical disk (not images-only), with
requests exactly like the app's:

  1. new GPT table (empty)
  2. create NTFS, FAT32, FAT16, exFAT, ext4 and HFS+ in one Apply
  3. format: NTFS, FAT32, FAT16 -> exFAT, exFAT -> FAT16, HFS+ -> ext2,
     then ext3, then HFS+ again
  4. rename NTFS, FAT32, exFAT, FAT16 and ext4
  5. check for errors (the disk, then each partition): the read-only
     chkdsk path on removable media
  6. repair NTFS, exFAT and ext4
  7. test files (checksums) on NTFS, FAT32, exFAT and ext4
  8. NTFS: shrink, move right up to the next partition, move back left
     while growing, move left to the start of the free space
  9. ext4: shrink, grow up to the next partition, shrink while moving
     right, move left while growing
 10. FAT32 resize: shrink, grow up to the next partition (fatresize);
     the report lists the file system and the table entry in order
 11. moves: HFS+ right and back left; FAT16 deleted, exFAT moved right
     into its place; FAT32 moved right and left
 12. unmount and mount the exFAT partition

Every partition is made with free space before and after it, and the
moves end exactly where the next partition starts or start exactly
where the free space begins.
 13. new MBR table + NTFS, FAT32, FAT16 and ext4 in one Apply; check
 14. for every file system (NTFS, FAT32, FAT16, exFAT, HFS+, ext4, ext3,
     ext2), on GPT and on MBR: a new table plus one partition filling the
     stick up to the last usable sector (usually not a whole number of
     MiB), exactly at the planned start and size, with its type, file
     system and a clean check (FAT16: exactly its largest size,
     65,524 clusters of 32 KiB, and one sector more refused)
 14b. timing: a new GPT table with ext2 (then ext4) of 238 MiB, grown
     by 900 MiB; prints how long e2fsck and resize2fs took and their
     write statistics (writes, sizes, syncs, device flushes), also in the
     helper log ("io:" lines), to compare builds on the same stick
 15. new GPT table + exFAT filling the stick (leaves it usable)
 16. eject: the stick is ejected like "Safely remove"; unplug it after

After every Apply the files keep their checksums and the file systems
check clean, and no volume of the stick got a drive letter during it
(checks run on the locked, dismounted volume by its own name). Prints ok / FAIL per check and a summary, like
test-apply.ps1.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\windows\test-removable.ps1 -DiskNumber 3
.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\windows\test-removable.ps1 -DiskNumber 3 -TimingOnly
Only steps 14b, 15 and 16 (still erases the stick, after the same questions).
#>
param([Parameter(Mandatory = $true)][int]$DiskNumber, [switch]$TimingOnly)

. (Join-Path $PSScriptRoot 'test-vhd-common.ps1')
Assert-Elevated

[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8
$MiB = 1MB

$Helper = Join-Path $RepoRoot 'target\debug\fusabit-helper.exe'
if (-not (Test-Path -LiteralPath $Helper)) {
    Stop-WithError "build the helper first: cargo build -p fusabit-helper"
}
$Bin = Join-Path $RepoRoot 'target\fs-tools\bin'
$Debugfs = Join-Path $RepoRoot 'target\test-tools\bin\debugfs.exe'
$E2label = Join-Path $Bin 'e2label.exe'
foreach ($t in $Debugfs, $E2label, (Join-Path $Bin 'mke2fs.exe'), (Join-Path $Bin 'newfs_hfs.exe')) {
    if (-not (Test-Path -LiteralPath $t)) {
        Stop-WithError "$t is missing: run scripts\windows\build-fs-tools.ps1 -TestTools"
    }
}
$helperVersion = [string](& $Helper --version)
Write-Host "Helper: $helperVersion"
$head = (& git -C $RepoRoot rev-parse --short=12 HEAD 2>$null | Out-String).Trim()
if ($helperVersion -match '\+dirty') {
    Stop-WithError "the helper was built from uncommitted changes; commit them, then run: cargo build -p fusabit-helper"
}
if ($head -and $helperVersion -notmatch "build $head\)") {
    Stop-WithError "the helper was not built from the checked-out commit $head; run: cargo build -p fusabit-helper"
}

# ------------------------------------------------------------ the stick
$n = $DiskNumber
$DiskId = "PhysicalDrive$n"
$UsbBuses = @('USB', '7', 'SD', '12', 'MMC', '13')

# Why disk $n must not be used, or '' when it may be.
function Refusal($d) {
    if (-not $d) { return "there is no disk $n" }
    $bus = [string]$d.BusType
    if ($UsbBuses -notcontains $bus) { return "disk $n is on bus '$bus', not USB, SD or MMC (internal disks are refused)" }
    if ($d.IsBoot -or $d.IsSystem) { return "disk $n is a boot or system disk" }
    if ($d.Size -lt 2GB) { return "disk $n is smaller than 2 GB" }
    if ($d.Size -gt 512GB) { return "disk $n is larger than 512 GB: not a test stick" }
    $sysLetter = $env:SystemDrive.TrimEnd(':')
    foreach ($p in @(Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue)) {
        if ($p.IsBoot -or $p.IsSystem) { return "disk $n holds a boot or system partition" }
        if ($p.DriveLetter -and [string]$p.DriveLetter -eq $sysLetter) { return "disk $n holds $env:SystemDrive" }
        if ($p.DriveLetter) {
            foreach ($f in 'pagefile.sys', 'swapfile.sys', 'hiberfil.sys') {
                if (Test-Path -LiteralPath "$($p.DriveLetter):\$f") { return "disk $n holds $f" }
            }
        }
    }
    return ''
}

$disk = Get-Disk -Number $n -ErrorAction SilentlyContinue
$why = Refusal $disk
if ($why) { Stop-WithError "$why; refusing." }
$Identity = @{
    Serial = [string]$disk.SerialNumber
    Model = [string]$disk.FriendlyName; Size = [long]$disk.Size; Bus = [string]$disk.BusType
}
$sizeGb = [math]::Round($disk.Size / 1GB, 1)

Write-Host ""
Write-Host "This test ERASES EVERYTHING on this disk:" -ForegroundColor Yellow
Write-Host "  Disk number: $n"
Write-Host "  Model:       $($Identity.Model)"
Write-Host "  Size:        $sizeGb GB ($($Identity.Size) bytes)"
Write-Host "  Bus:         $($Identity.Bus)"
Write-Host "  Serial:      $($Identity.Serial)"
foreach ($p in @(Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue)) {
    $v = $p | Get-Volume -ErrorAction SilentlyContinue
    $letter = if ($p.DriveLetter) { "$($p.DriveLetter):" } else { '--' }
    Write-Host ("  partition {0}: {1,-3} {2,-6} {3,8} MB  {4}" -f $p.PartitionNumber, $letter, [string]$v.FileSystem, [math]::Round($p.Size / 1MB), [string]$v.FileSystemLabel)
}
Write-Host ""
$typedN = Read-Host "Type the disk number to erase it ($n)"
if ($typedN.Trim() -ne [string]$n) { Stop-WithError "the number typed is not $n; nothing was changed." }
$typedGb = Read-Host "Type its size in GB as shown above ($sizeGb)"
if ($typedGb.Trim() -ne [string]$sizeGb) { Stop-WithError "the size typed is not $sizeGb; nothing was changed." }

# Before every step: still the same stick, still allowed.
function Assert-Stick {
    $d = Get-Disk -Number $n -ErrorAction SilentlyContinue
    $why = Refusal $d
    if ($why) { throw "$why; stopping." }
    if ([string]$d.SerialNumber -ne $Identity.Serial -or [string]$d.BusType -ne $Identity.Bus -or
        [string]$d.FriendlyName -ne $Identity.Model -or [long]$d.Size -ne $Identity.Size) {
        throw "disk $n is no longer the stick confirmed at the start; stopping."
    }
}

$script:failed = 0
function Pass([string]$what) { Write-Host "  ok    $what" -ForegroundColor Green }
function Fail([string]$what) { Write-Host "  FAIL  $what" -ForegroundColor Red; $script:failed++ }
function Expect([bool]$cond, [string]$what) { if ($cond) { Pass $what } else { Fail $what } }

$Work = Join-Path $env:LOCALAPPDATA ("Fusabit Disks\requests\test-" + [guid]::NewGuid())
New-Item -ItemType Directory -Force -Path $Work | Out-Null
icacls $Work /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
$ExtFiles = Join-Path $ScratchDir 'ext-files'
New-Item -ItemType Directory -Force -Path $ExtFiles | Out-Null

# A physical disk, as the app sends it: not images-only.
Remove-Item Env:FUSABIT_IMAGES_ONLY -ErrorAction SilentlyContinue

function Invoke-Helper([object[]]$Operations, $Task = $null) {
    Assert-Stick
    $req = Join-Path $Work 'request.json'
    $ev = Join-Path $Work 'events.jsonl'
    Remove-Item -LiteralPath $req, $ev -ErrorAction SilentlyContinue
    $body = [ordered]@{ version = 1; disks = @($DiskId); imagesOnly = $false; operations = @($Operations) }
    if ($Task) { $body.task = $Task }
    [IO.File]::WriteAllText($req, (ConvertTo-Json $body -Depth 6 -Compress))
    $p = Start-Process -FilePath $Helper -ArgumentList @('--request', "`"$req`"", '--events', "`"$ev`"") -NoNewWindow -PassThru
    $null = $p.Handle
    $p.WaitForExit()
    $events = @()
    if (Test-Path -LiteralPath $ev) {
        $events = @(Get-Content -Encoding UTF8 -LiteralPath $ev | Where-Object { $_ } | ForEach-Object { $_ | ConvertFrom-Json })
    }
    foreach ($e in $events) {
        switch ($e.type) {
            'changed' { Write-Host "        changed: $($e.change)" }
            'refused' { Write-Host "        refused: $($e.message)" }
            'note' { Write-Host "        note: $($e.message)" }
            'inUse' { Write-Host "        in use: $(($e.items | ForEach-Object { $_.name }) -join ', ')" }
            'checked' { foreach ($i in $e.items) { Write-Host "        checked: $($i.name): $($i.status) - $($i.message)" } }
            'finished' { if ($e.error) { Write-Host "        error: $($e.error)" -ForegroundColor Yellow } }
        }
    }
    return @{ Code = $p.ExitCode; Events = $events }
}
function Invoke-Task($Task) { Invoke-Helper @() $Task }
function Finished($r) {
    $fin = $r.Events | Where-Object { $_.type -eq 'finished' } | Select-Object -Last 1
    return ($r.Code -eq 0 -and $fin -and -not $fin.error)
}
function CheckItems($r) { @($r.Events | Where-Object { $_.type -eq 'checked' } | ForEach-Object { $_.items }) }
# During an Apply no volume of the stick may get a drive letter (Windows
# Search wrote IndexerVolumeGuid to one while chkdsk checked it): the
# helper says so in a note when one needed a temporary letter after all.
function Expect-NoLetter([string]$what, $r) {
    $notes = @($r.Events | Where-Object { $_.type -eq 'note' -and [string]$_.message -match 'temporary drive letter' })
    if ($notes.Count) { Fail "$what`: a volume got a temporary drive letter during the Apply ($($notes[0].message))" }
}
function Apply([string]$what, [object[]]$Operations) {
    Write-Host ""
    Write-Host "$what"
    if ($Operations | Where-Object { $_.Contains('partition') -and -not $_.partition }) {
        Fail "skipped: a partition this step needs is missing (see the failure above)"
        return $false
    }
    $r = Invoke-Helper $Operations
    $script:LastRun = $r
    Expect-NoLetter $what $r
    $ok = Finished $r
    Expect $ok "Apply finished (exit $($r.Code))"
    Start-Sleep -Seconds 2
    Update-HostStorageCache
    return [bool]$ok
}

function Parts { @(Get-Partition -DiskNumber $n -ErrorAction SilentlyContinue | Sort-Object Offset) }
function Part([long]$Offset) { Parts | Where-Object { $_.Offset -eq $Offset } }
function PartId($p) { if ($p) { "Harddisk${n}Partition$($p.PartitionNumber)" } else { '' } }
function Vol($p) { if ($p) { $p | Get-Volume -ErrorAction SilentlyContinue } }
function FsOf($p) { [string](Vol $p).FileSystem }
function FsSoon([long]$at) {
    for ($i = 0; $i -lt 20; $i++) {
        $fs = FsOf (Part $at)
        if ($fs) { return $fs }
        Update-HostStorageCache
        Start-Sleep -Milliseconds 500
    }
    return ''
}
function LabelOf($p) { [string](Vol $p).FileSystemLabel }
function DevOf($p) { "\\.\PhysicalDrive$n@$($p.Offset)+$($p.Size)" }
function Invoke-Tool([string]$exe, [string[]]$arguments) {
    Assert-Stick
    $ErrorActionPreference = 'Continue'
    $out = & $exe @arguments 2>&1 | Out-String
    $ErrorActionPreference = 'Stop'
    return $out
}
function ExtLabel($p) { if ($p) { (Invoke-Tool $E2label @((DevOf $p))).Trim() } }
# What the helper reads from a partition itself (ext, HFS+).
function DetailsOf($p) {
    if (-not $p) { return $null }
    $r = Invoke-Task @{ kind = 'inspect' }
    return @($r.Events | Where-Object { $_.type -eq 'details' } | ForEach-Object { $_.partitions }) |
        Where-Object { $_.offset -eq $p.Offset } | Select-Object -First 1
}
function CheckOf($p) {
    if (-not $p) { return 'missing' }
    $r = Invoke-Task @{ kind = 'check'; partition = (PartId $p) }
    $one = @(CheckItems $r)
    if ($one.Count -ne 1) { return "no result (exit $($r.Code))" }
    return [string]$one[0].status
}

# Test files: through a drive letter (NTFS, FAT, exFAT), through debugfs on
# ext (given only the partition's bytes).
function LetterOf($p) {
    if (-not $p) { return $null }
    $l = (Vol $p).DriveLetter
    if (-not $l) {
        $p | Add-PartitionAccessPath -AssignDriveLetter -ErrorAction SilentlyContinue
        Start-Sleep 2
        $l = (Vol (Part $p.Offset)).DriveLetter
    }
    return $l
}
function New-TestBytes([int]$mb, [int]$seed) {
    $b = New-Object byte[] ($mb * 1MB); (New-Object Random $seed).NextBytes($b); return , $b
}
function Put-File($p, [string]$name, [int]$mb, [int]$seed) {
    $l = LetterOf $p
    if (-not $l) { return $null }
    try {
        [IO.File]::WriteAllBytes("${l}:\$name", (New-TestBytes $mb $seed))
        return (Get-FileHash -LiteralPath "${l}:\$name" -ErrorAction Stop).Hash
    } catch { Write-Host "        could not write ${l}:\${name}: $($_.Exception.Message.Trim())"; return $null }
}
function Hash-Of($p, [string]$name) {
    $l = LetterOf $p
    if (-not $l) { return $null }
    try { return (Get-FileHash -LiteralPath "${l}:\$name" -ErrorAction Stop).Hash } catch { return $null }
}
function Put-ExtFile($p, [string]$name, [int]$mb, [int]$seed) {
    if (-not $p) { return $null }
    $src = Join-Path $ExtFiles $name
    [IO.File]::WriteAllBytes($src, (New-TestBytes $mb $seed))
    Invoke-Tool $Debugfs @('-w', '-R', "write $src $name", (DevOf $p)) | Out-Null
    $h = (Get-FileHash -LiteralPath $src).Hash
    Remove-Item -LiteralPath $src
    return $h
}
function Hash-ExtFile($p, [string]$name) {
    if (-not $p) { return $null }
    $dst = Join-Path $ExtFiles "back-$name"
    Remove-Item -LiteralPath $dst -ErrorAction SilentlyContinue
    Invoke-Tool $Debugfs @('-R', "dump $name $dst", (DevOf $p)) | Out-Null
    if (-not (Test-Path -LiteralPath $dst)) { return $null }
    $h = (Get-FileHash -LiteralPath $dst).Hash
    Remove-Item -LiteralPath $dst
    return $h
}
function Same($a, $b) { return [bool]$a -and [bool]$b -and $a -eq $b }
# The changes the last Apply reported, in order.
function Changes { @($script:LastRun.Events | Where-Object { $_.type -eq 'changed' } | ForEach-Object { [string]$_.change }) }
function IndexOf([string[]]$list, [string]$prefix) {
    for ($i = 0; $i -lt $list.Count; $i++) { if ($list[$i].StartsWith($prefix)) { return $i } }
    return -1
}
# A FAT resize reports both changes in the order they happened: on a
# shrink the file system first, then the table entry; on a grow the
# other way round.
function Expect-ResizeOrder([bool]$shrink) {
    $c = Changes
    $fs = IndexOf $c $(if ($shrink) { 'shrank the FAT file system' } else { 'grew the FAT file system' })
    $tbl = IndexOf $c 'changed the partition table entry'
    $ok = $fs -ge 0 -and $tbl -ge 0 -and $(if ($shrink) { $fs -lt $tbl } else { $tbl -lt $fs })
    Expect $ok "the report lists $(if ($shrink) { 'the file system shrunk, then the table entry' } else { 'the table entry, then the file system grown' }) ($($c -join ' | '))"
}
function Stopped([string]$what, $err) {
    Fail "$what stopped: $($err.Exception.Message.Trim()) (test-removable.ps1 line $($err.InvocationInfo.ScriptLineNumber))"
}
# No Explorer policy, mount folder or temporary letter may be left behind.
function Assert-Clean([string]$when) {
    $mount = Join-Path $env:ProgramData 'Fusabit Disks\Mount'
    $left = @(Get-ChildItem -LiteralPath $mount -Force -ErrorAction SilentlyContinue)
    Expect ($left.Count -eq 0) "$when`: no mount folder left ($($left.Count))"
    $guard = Join-Path $env:ProgramData 'Fusabit Disks\Guard'
    $recs = @(Get-ChildItem -LiteralPath $guard -Filter '*.json' -ErrorAction SilentlyContinue)
    Expect ($recs.Count -eq 0) "$when`: no guard or letter record left ($($recs.Name -join ', '))"
    $pol = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\Explorer' -ErrorAction SilentlyContinue
    Expect ($pol.NoDrives -eq $Policies.NoDrives -and $pol.NoDriveAutoRun -eq $Policies.NoDriveAutoRun -and
        $pol.NoDriveTypeAutoRun -eq $Policies.NoDriveTypeAutoRun) "$when`: Explorer policies as before"
}
$pol0 = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\Explorer' -ErrorAction SilentlyContinue
$Policies = @{ NoDrives = $pol0.NoDrives; NoDriveAutoRun = $pol0.NoDriveAutoRun; NoDriveTypeAutoRun = $pol0.NoDriveTypeAutoRun }

$GptLinux = '{0fc63daf-8483-4772-8e79-3d69d8477de4}'
$GptHfs = '{48465300-0000-11aa-aa11-00306543ecac}'
# Free space before and after every partition, so each can move both ways:
#   1-101 free | NTFS 101-401 | 401-501 free | FAT32 501-801 | 801-901 free |
#   FAT16 901-1001 | exFAT 1001-1101 | 1101-1201 free | ext4 1201-1401 |
#   1401-1501 free | HFS+ 1501-1601 | free to the end   (MiB)
$Ntfs = 101 * $MiB; $Fat32 = 501 * $MiB; $Fat16 = 901 * $MiB; $Exfat = 1001 * $MiB; $Ext = 1201 * $MiB; $Hfs = 1501 * $MiB

try {
    if (-not $TimingOnly) {
    # ------------------------------------------------------------ 1
    try {
    $ok = Apply "1. New GPT table" @(@{ kind = 'newPartitionTable'; disk = $DiskId; scheme = 'gpt' })
    Expect ([string](Get-Disk -Number $n).PartitionStyle -eq 'GPT') "the stick is GPT"
    Expect ((Parts).Count -eq 0) "no partitions ($((Parts).Count))"
    Assert-Clean 'after the new table'

    # ------------------------------------------------------------ 2
    $null = Apply "2. Create NTFS, FAT32, FAT16, exFAT, ext4, HFS+" @(
        @{ kind = 'createPartition'; disk = $DiskId; offset = $Ntfs; size = 300 * $MiB; fs = 'ntfs'; name = 'USB NTFS'; start = $Ntfs },
        @{ kind = 'createPartition'; disk = $DiskId; offset = $Fat32; size = 300 * $MiB; fs = 'fat32'; name = 'USB FAT32'; start = $Fat32 },
        @{ kind = 'createPartition'; disk = $DiskId; offset = $Fat16; size = 100 * $MiB; fs = 'fat16'; name = 'USB FAT16'; start = $Fat16 },
        @{ kind = 'createPartition'; disk = $DiskId; offset = $Exfat; size = 100 * $MiB; fs = 'exfat'; name = 'USB exFAT'; start = $Exfat },
        @{ kind = 'createPartition'; disk = $DiskId; offset = $Ext; size = 200 * $MiB; fs = 'ext4'; name = 'usbext4'; start = $Ext },
        @{ kind = 'createPartition'; disk = $DiskId; offset = $Hfs; size = 100 * $MiB; fs = 'hfsPlus'; name = 'USB HFS'; start = $Hfs }
    )
    Expect ((FsSoon $Ntfs) -eq 'NTFS' -and (LabelOf (Part $Ntfs)) -eq 'USB NTFS') "NTFS at 101 MiB, named USB NTFS"
    Expect ((FsSoon $Fat32) -eq 'FAT32' -and (Part $Fat32).Size -eq 300 * $MiB) "FAT32 at 501 MiB, 300 MiB"
    Expect ((FsSoon $Fat16) -eq 'FAT') "FAT16 at 901 MiB"
    Expect ((FsSoon $Exfat) -eq 'exFAT') "exFAT at 1001 MiB"
    $x = Part $Ext
    Expect ($x -and $x.GptType -eq $GptLinux -and (ExtLabel $x) -eq 'usbext4') "ext4 at 1201 MiB, Linux type, named usbext4"
    $h = Part $Hfs
    Expect ($h -and $h.GptType -eq $GptHfs -and $h.Size -eq 100 * $MiB) "HFS+ at 1501 MiB, HFS+ type"
    Assert-Clean 'after creating'

    # ------------------------------------------------------------ 3
    $null = Apply "3a. Format NTFS, FAT32, FAT16 -> exFAT, exFAT -> FAT16, HFS+ -> ext2" @(
        @{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId (Part $Ntfs)); offset = $Ntfs; fs = 'ntfs'; name = 'FMT NTFS' },
        @{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId (Part $Fat32)); offset = $Fat32; fs = 'fat32'; name = 'FMT FAT32' },
        @{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId (Part $Fat16)); offset = $Fat16; fs = 'exfat'; name = 'Fmt exFAT' },
        @{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId (Part $Exfat)); offset = $Exfat; fs = 'fat16'; name = 'FMT FAT16' },
        @{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId (Part $Hfs)); offset = $Hfs; fs = 'ext2'; name = 'fmtext2' }
    )
    Expect ((FsSoon $Ntfs) -eq 'NTFS' -and (LabelOf (Part $Ntfs)) -eq 'FMT NTFS') "NTFS formatted, named FMT NTFS"
    Expect ((FsSoon $Fat32) -eq 'FAT32' -and (LabelOf (Part $Fat32)) -eq 'FMT FAT32') "FAT32 formatted, named FMT FAT32"
    Expect ((FsSoon $Fat16) -eq 'exFAT') "FAT16 is now exFAT"
    Expect ((FsSoon $Exfat) -eq 'FAT') "exFAT is now FAT16"
    $det = DetailsOf (Part $Hfs)
    Expect ($det -and $det.fs -eq 'ext2') "HFS+ is now ext2 ($($det.fs))"
    $null = Apply "3b. Format ext2 -> ext3" @(@{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId (Part $Hfs)); offset = $Hfs; fs = 'ext3'; name = 'fmtext3' })
    $det = DetailsOf (Part $Hfs)
    Expect ($det -and $det.fs -eq 'ext3') "now ext3 ($($det.fs))"
    $null = Apply "3c. Format ext3 -> HFS+" @(@{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId (Part $Hfs)); offset = $Hfs; fs = 'hfsPlus'; name = 'USB HFS' })
    Expect ((Part $Hfs).GptType -eq $GptHfs) "HFS+ again"
    Expect ((CheckOf (Part $Hfs)) -eq 'ok') "fsck_hfs: clean"

    # ------------------------------------------------------------ 4
    $null = Apply "4. Rename NTFS, FAT32, exFAT, FAT16, ext4" @(
        @{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId (Part $Ntfs)); offset = $Ntfs; name = 'Ren NTFS' },
        @{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId (Part $Fat32)); offset = $Fat32; name = 'REN FAT32' },
        @{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId (Part $Fat16)); offset = $Fat16; name = 'Ren exFAT' },
        @{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId (Part $Exfat)); offset = $Exfat; name = 'REN FAT16' },
        @{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId (Part $Ext)); offset = $Ext; name = 'renext4' }
    )
    Expect ((LabelOf (Part $Ntfs)) -eq 'Ren NTFS') "NTFS named Ren NTFS"
    Expect ((LabelOf (Part $Fat32)) -eq 'REN FAT32') "FAT32 named REN FAT32"
    Expect ((LabelOf (Part $Fat16)) -eq 'Ren exFAT') "exFAT named Ren exFAT"
    Expect ((LabelOf (Part $Exfat)) -eq 'REN FAT16') "FAT16 named REN FAT16"
    Expect ((ExtLabel (Part $Ext)) -eq 'renext4') "ext4 named renext4"
    Assert-Clean 'after renaming'

    # ------------------------------------------------------------ 5
    Write-Host ""
    Write-Host "5. Check for errors (read-only chkdsk on removable media)"
    $r = Invoke-Task @{ kind = 'check'; partition = $null }
    $items = CheckItems $r
    Expect (Finished $r) "the disk check finished (exit $($r.Code))"
    $table = $items | Where-Object { -not $_.partition }
    Expect ($table -and $table.status -eq 'ok') "partition table: $($table.status)"
    $parts = @($items | Where-Object { $_.partition })
    $okCount = @($parts | Where-Object { $_.status -eq 'ok' }).Count
    Expect ($okCount -eq 6) "all six partitions are clean ($okCount ok of $($parts.Count))"
    foreach ($at in $Ntfs, $Fat32, $Fat16, $Exfat) {
        Expect ((CheckOf (Part $at)) -eq 'ok') "check of $(FsOf (Part $at)) '$(LabelOf (Part $at))' alone: clean"
    }
    Assert-Clean 'after checking'

    # ------------------------------------------------------------ 6
    $null = Apply "6. Repair NTFS, exFAT and ext4" @(
        @{ kind = 'repair'; disk = $DiskId; partition = (PartId (Part $Ntfs)); offset = $Ntfs },
        @{ kind = 'repair'; disk = $DiskId; partition = (PartId (Part $Fat16)); offset = $Fat16 },
        @{ kind = 'repair'; disk = $DiskId; partition = (PartId (Part $Ext)); offset = $Ext }
    )
    Expect ((LabelOf (Part $Ntfs)) -eq 'Ren NTFS' -and (LabelOf (Part $Fat16)) -eq 'Ren exFAT') "NTFS and exFAT still there, names kept"

    # ------------------------------------------------------------ 7
    Write-Host ""
    Write-Host "7. Test files"
    $ntfsHash = Put-File (Part $Ntfs) 'ntfs.bin' 20 41
    $fatHash = Put-File (Part $Fat32) 'fat.bin' 12 42
    $exHash = Put-File (Part $Fat16) 'exfat.bin' 6 43
    $extHash = Put-ExtFile (Part $Ext) 'ext.bin' 20 44
    Expect ($ntfsHash -and $fatHash -and $exHash -and $extHash) "test files on NTFS, FAT32, exFAT and ext4"
    Expect (Same (Hash-ExtFile (Part $Ext) 'ext.bin') $extHash) "the ext4 file reads back"
    } catch { Stopped 'steps 1-7' $_ }

    # ------------------------------------------------------------ 8
    # NTFS 101-401 MiB, free 1-101 and 401-501, FAT32 from 501.
    try {
    $null = Apply "8a. Shrink NTFS to 200 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Ntfs)); offset = $Ntfs; size = 200 * $MiB })
    Expect ((Part $Ntfs).Size -eq 200 * $MiB) "NTFS 200 MiB"
    Expect (Same (Hash-Of (Part $Ntfs) 'ntfs.bin') $ntfsHash) "the NTFS file is unchanged"
    $to = $Ntfs + 200 * $MiB
    $null = Apply "8b. Move NTFS 200 MiB right, up to FAT32" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Ntfs)); offset = $Ntfs; size = 200 * $MiB; newStart = $to })
    $p = Part $to
    Expect ($p -and $p.Size -eq 200 * $MiB -and $to + $p.Size -eq $Fat32 -and (FsSoon $to) -eq 'NTFS') "NTFS 200 MiB later, same size, ends where FAT32 starts"
    Expect (Same (Hash-Of $p 'ntfs.bin') $ntfsHash) "the NTFS file is unchanged"
    Expect ((CheckOf (Part $to)) -eq 'ok') "check of the moved NTFS: clean"
    $null = Apply "8c. Move NTFS back left while growing to 300 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $to)); offset = $to; size = 300 * $MiB; newStart = $Ntfs })
    $p = Part $Ntfs
    Expect ($p -and $p.Size -eq 300 * $MiB -and (FsSoon $Ntfs) -eq 'NTFS' -and (Vol $p).Size -gt 280 * $MiB) "NTFS at 101 MiB, 300 MiB, volume fills it"
    Expect (Same (Hash-Of $p 'ntfs.bin') $ntfsHash) "the NTFS file is unchanged"
    $null = Apply "8d. Move NTFS 100 MiB left, to the start of the free space" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Ntfs)); offset = $Ntfs; size = 300 * $MiB; newStart = 1 * $MiB })
    $p = Part (1 * $MiB)
    Expect ($p -and $p.Size -eq 300 * $MiB -and (FsSoon (1 * $MiB)) -eq 'NTFS') "NTFS at 1 MiB, 300 MiB"
    Expect (Same (Hash-Of $p 'ntfs.bin') $ntfsHash) "the NTFS file is unchanged"
    Expect ((CheckOf $p) -eq 'ok') "check: clean"
    } catch { Stopped 'step 8' $_ }

    # ------------------------------------------------------------ 9
    # ext4 1201-1401 MiB, free 1101-1201 and 1401-1501, HFS+ from 1501.
    try {
    $null = Apply "9a. Shrink ext4 to 150 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Ext)); offset = $Ext; size = 150 * $MiB })
    Expect ((Part $Ext).Size -eq 150 * $MiB) "ext4 150 MiB"
    Expect (Same (Hash-ExtFile (Part $Ext) 'ext.bin') $extHash) "the ext4 file is unchanged"
    $null = Apply "9b. Grow ext4 to 300 MiB, up to HFS+" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Ext)); offset = $Ext; size = 300 * $MiB })
    Expect ((Part $Ext).Size -eq 300 * $MiB -and $Ext + 300 * $MiB -eq $Hfs) "ext4 300 MiB, ends where HFS+ starts"
    Expect (Same (Hash-ExtFile (Part $Ext) 'ext.bin') $extHash) "the ext4 file is unchanged"
    Expect ((CheckOf (Part $Ext)) -eq 'ok') "e2fsck -n: clean"
    $to = $Hfs - 150 * $MiB
    $null = Apply "9c. Shrink ext4 to 150 MiB and move it right, up to HFS+" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Ext)); offset = $Ext; size = 150 * $MiB; newStart = $to })
    $x = Part $to
    Expect ($x -and $x.Size -eq 150 * $MiB) "ext4 at 1351 MiB, 150 MiB"
    Expect (Same (Hash-ExtFile $x 'ext.bin') $extHash) "the ext4 file is unchanged"
    $left = $Exfat + 100 * $MiB
    $null = Apply "9d. Move ext4 left to the start of the free space while growing to 200 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $x); offset = $x.Offset; size = 200 * $MiB; newStart = $left })
    $x = Part $left
    Expect ($x -and $x.Size -eq 200 * $MiB) "ext4 at 1101 MiB (right after exFAT), 200 MiB"
    Expect (Same (Hash-ExtFile $x 'ext.bin') $extHash) "the ext4 file is unchanged"
    Expect ((CheckOf $x) -eq 'ok') "e2fsck -n: clean"
    } catch { Stopped 'step 9' $_ }

    # ------------------------------------------------------------ 10
    # FAT32 501-801 MiB, free 401-501 and 801-901, FAT16 from 901.
    try {
    if (-not (Test-Path -LiteralPath (Join-Path $Bin 'fatresize.exe'))) {
        Fail "10. FAT32 resize: target\fs-tools\bin\fatresize.exe is missing (build-fs-tools.ps1)"
    } else {
    $null = Apply "10a. Shrink FAT32 to 280 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Fat32)); offset = $Fat32; size = 280 * $MiB })
    Expect-ResizeOrder $true
    $p = Part $Fat32
    Expect ($p.Size -eq 280 * $MiB -and (FsSoon $Fat32) -eq 'FAT32') "FAT32 280 MiB"
    Expect (Same (Hash-Of $p 'fat.bin') $fatHash) "the FAT32 file is unchanged"
    Expect ((CheckOf (Part $Fat32)) -eq 'ok') "chkdsk: clean"
    $null = Apply "10b. Grow FAT32 to 400 MiB, up to FAT16" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Fat32)); offset = $Fat32; size = 400 * $MiB })
    Expect-ResizeOrder $false
    $p = Part $Fat32
    Expect ($p.Size -eq 400 * $MiB -and $Fat32 + $p.Size -eq $Fat16 -and (Vol $p).Size -gt 380 * $MiB) "FAT32 400 MiB up to FAT16, volume fills it ($((Vol $p).Size))"
    Expect (Same (Hash-Of $p 'fat.bin') $fatHash) "the FAT32 file is unchanged"
    Expect ((CheckOf (Part $Fat32)) -eq 'ok') "chkdsk: clean"
    }
    } catch { Stopped 'step 10' $_ }

    # ------------------------------------------------------------ 11
    try {
    $null = Apply "11a. Move HFS+ 200 MiB right" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Hfs)); offset = $Hfs; size = 100 * $MiB; newStart = $Hfs + 200 * $MiB })
    $h = Part ($Hfs + 200 * $MiB)
    Expect ($h -and $h.GptType -eq $GptHfs -and $h.Size -eq 100 * $MiB) "HFS+ 200 MiB later"
    Expect ((CheckOf $h) -eq 'ok') "fsck_hfs: clean"
    # ext4 ends at 1301 MiB after 9d: HFS+ moves left to exactly there.
    $back = $Exfat + 300 * $MiB
    $null = Apply "11b. Move HFS+ left, right after ext4" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $h); offset = $h.Offset; size = 100 * $MiB; newStart = $back })
    $h = Part $back
    Expect ($h -and $h.GptType -eq $GptHfs -and $h.Size -eq 100 * $MiB) "HFS+ at 1301 MiB"
    Expect ((CheckOf $h) -eq 'ok') "fsck_hfs: clean"
    # exFAT is at 901 MiB (formatted from FAT16), FAT16 at 1001 MiB.
    $null = Apply "11c. Delete FAT16; move exFAT 100 MiB right into its place" @(
        @{ kind = 'deletePartition'; disk = $DiskId; partition = (PartId (Part $Exfat)); offset = $Exfat },
        @{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Fat16)); offset = $Fat16; size = 100 * $MiB; newStart = $Exfat }
    )
    $e = Part $Exfat
    Expect ($e -and (FsSoon $Exfat) -eq 'exFAT' -and $e.Size -eq 100 * $MiB) "exFAT now at 1001 MiB, up to ext4"
    Expect (Same (Hash-Of $e 'exfat.bin') $exHash) "the exFAT file is unchanged"
    Expect ((CheckOf (Part $Exfat)) -eq 'ok') "chkdsk: clean"
    # FAT32 501-901 MiB after 10b; free 401-501 (after NTFS) and 901-1001.
    $size = (Part $Fat32).Size
    $right = $Exfat - $size
    $null = Apply "11d. Move FAT32 right, up to exFAT" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $Fat32)); offset = $Fat32; size = $size; newStart = $right })
    $p = Part $right
    Expect ($p -and (FsSoon $right) -eq 'FAT32' -and $right + $p.Size -eq $Exfat) "FAT32 moved right, ends where exFAT starts"
    Expect (Same (Hash-Of $p 'fat.bin') $fatHash) "the FAT32 file is unchanged"
    Expect ((CheckOf (Part $right)) -eq 'ok') "chkdsk: clean"
    $left = 301 * $MiB
    $null = Apply "11e. Move FAT32 left, right after NTFS" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $right)); offset = $right; size = (Part $right).Size; newStart = $left })
    $p = Part $left
    Expect ($p -and (FsSoon $left) -eq 'FAT32') "FAT32 at 301 MiB"
    Expect (Same (Hash-Of $p 'fat.bin') $fatHash) "the FAT32 file is unchanged"
    Expect ((CheckOf $p) -eq 'ok') "chkdsk: clean"
    Assert-Clean 'after the moves'
    } catch { Stopped 'step 11' $_ }

    # ------------------------------------------------------------ 12
    try {
    Write-Host ""
    Write-Host "12. Unmount and mount"
    # The exFAT partition with exfat.bin: at 1001 MiB after 11c, still at
    # 901 MiB if 11c failed.
    $at = if ((FsOf (Part $Exfat)) -eq 'exFAT') { $Exfat } else { $Fat16 }
    $e = Part $at
    $null = LetterOf $e
    $r = Invoke-Task @{ kind = 'mount'; partition = (PartId $e); mount = $false }
    Start-Sleep 1
    Expect ((Finished $r) -and -not (Vol (Part $at)).DriveLetter) "unmounted: no drive letter"
    $r = Invoke-Task @{ kind = 'mount'; partition = (PartId (Part $at)); mount = $true }
    Start-Sleep 1
    $l = (Vol (Part $at)).DriveLetter
    Expect ((Finished $r) -and $l) "mounted: drive letter $l`:"
    if ($l) { Expect (Same (Hash-Of (Part $at) 'exfat.bin') $exHash) "its file reads back" }
    } catch { Stopped 'step 12' $_ }

    # ------------------------------------------------------------ 13
    try {
    $null = Apply "13. New MBR table + NTFS, FAT32, FAT16, ext4" @(
        @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = 'mbr' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = 300 * $MiB; fs = 'ntfs'; name = 'MBR NTFS' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 301 * $MiB; size = 300 * $MiB; fs = 'fat32'; name = 'MBR FAT32' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 601 * $MiB; size = 100 * $MiB; fs = 'fat16'; name = 'MBR FAT16' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 701 * $MiB; size = 100 * $MiB; fs = 'ext4'; name = 'mbrext4' }
    )
    Expect ([string](Get-Disk -Number $n).PartitionStyle -eq 'MBR') "the stick is MBR"
    Expect ((Parts).Count -eq 4) "four partitions ($((Parts).Count))"
    Expect ((FsSoon (1 * $MiB)) -eq 'NTFS') "NTFS at 1 MiB"
    Expect ((FsSoon (301 * $MiB)) -eq 'FAT32') "FAT32 at 301 MiB"
    Expect ((FsSoon (601 * $MiB)) -eq 'FAT') "FAT16 at 901 MiB"
    $x = Part (701 * $MiB)
    Expect ($x -and [int]$x.MbrType -eq 0x83) "ext4 at 701 MiB, type 0x83"
    $r = Invoke-Task @{ kind = 'check'; partition = $null }
    $items = CheckItems $r
    $bad = @($items | Where-Object { $_.status -ne 'ok' })
    Expect ((Finished $r) -and $items.Count -eq 5 -and $bad.Count -eq 0) "table and four partitions clean ($($items.Count) checked, $($bad.Count) not ok)"
    Assert-Clean 'after the MBR table'
    } catch { Stopped 'step 13' $_ }

    # ------------------------------------------------------------ 14
    try {
    Write-Host ""
    Write-Host "14. New table + one partition filling the stick, every file system, GPT and MBR"
    foreach ($case in (Get-FillCases)) {
        Assert-Stick
        $end = (Get-LastUsable (Get-Disk -Number $n) $case.Scheme) - $case.Trim
        $at = & $case.Start $end
        $size = if ($case.Max) { $case.Max } else { $end - $at }
        $what = "$($case.Scheme.ToUpper()) $($case.Fs)"
        if ($case.Max) {
            # One sector past FAT16's largest size: refused before anything runs.
            $ops = @(
                @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = $case.Scheme },
                @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = $size + 512; fs = $case.Fs; name = $case.Name; start = $at - $MiB }
            )
            Write-Host ""
            Write-Host "14. $what`: $($size + 512) bytes, one sector past the largest FAT16, must be refused"
            $r = Invoke-Helper $ops
            $why = [string](@($r.Events | Where-Object { $_.type -eq 'refused' }) | Select-Object -First 1).message
            Expect ($r.Code -eq 2 -and $why -match '65,524 clusters' -and -not ($r.Events | Where-Object { $_.type -eq 'changed' })) "$what`: refused for its cluster count, nothing changed (exit $($r.Code))"
        }
        $ok = Apply "14. $what`: new table + $($case.Fs) from byte $at to $(if ($case.Trim) { "$($case.Trim) bytes before " })$(if ($case.Max) { 'at most 1 MiB before ' })the last usable sector ($size bytes, $(if ($size % $MiB) { 'not ' })a whole MiB)" @(
            @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = $case.Scheme },
            @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = $size; fs = $case.Fs; name = $case.Name; start = $at }
        )
        if (-not $ok) { continue }
        $ps = @(Parts)
        Expect ([string](Get-Disk -Number $n).PartitionStyle -eq $case.Scheme.ToUpper()) "$what`: the stick is $($case.Scheme.ToUpper())"
        $p = Part $at
        Expect ($ps.Count -eq 1 -and $p -and $p.Size -eq $size) "$what`: one partition, exactly at $at with $size bytes ($(($ps | ForEach-Object { "$($_.Offset)+$($_.Size)" }) -join ', '))"
        Expect ((Fill-TypeOf $p) -eq $case.Type) "$what`: partition type $($case.Type) ($(Fill-TypeOf $p))"
        if ($case.Windows) {
            $fs = FsSoon $at
            Expect ($fs -eq $case.Windows) "$what`: Windows reads it as $($case.Windows) ($fs)"
        }
        Expect ((CheckOf (Part $at)) -eq 'ok') "$what`: checked clean"
    }
    Assert-Clean 'after filling the stick'
    } catch { Stopped 'step 14' $_ }
    }  # not TimingOnly

    # ------------------------------------------------------------ 14b
    try {
    Write-Host ""
    Write-Host "14b. Timing: ext2 and ext4 grown by 900 MiB (time and write statistics)"
    Test-ExtGrowTiming '14b'
    Assert-Clean 'after the timing step'
    } catch { Stopped 'step 14b' $_ }

    # ------------------------------------------------------------ 15
    try {
    $size = (Get-LastUsable (Get-Disk -Number $n) 'gpt') - 1 * $MiB
    $null = Apply "15. New GPT table + exFAT filling the stick" @(
        @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = 'gpt' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = $size; fs = 'exfat'; name = 'Fusabit' }
    )
    $ps = @(Parts)
    Expect ($ps.Count -eq 1 -and (FsSoon $MiB) -eq 'exFAT' -and (Part $MiB).Size -eq $size) "one exFAT partition up to the last usable sector ($($ps.Count))"
    Expect ([bool](Vol (Part $MiB)).DriveLetter) "it has a drive letter ($((Vol (Part $MiB)).DriveLetter):)"
    } catch { Stopped 'step 15' $_ }

    # ------------------------------------------------------------ 16
    try {
    Write-Host ""
    Write-Host "16. Eject"
    $r = Invoke-Task @{ kind = 'eject' }
    Start-Sleep 3
    $still = Get-Disk | Where-Object { [string]$_.SerialNumber -eq $Identity.Serial -and [string]$_.FriendlyName -eq $Identity.Model -and [long]$_.Size -eq $Identity.Size }
    Expect ((Finished $r) -and -not $still) "the stick was ejected (exit $($r.Code))"
    Assert-Clean 'after the eject'
    } catch { Stopped 'step 16' $_ }
} catch {
    Fail "the test stopped: $($_.Exception.Message.Trim()) (test-removable.ps1 line $($_.InvocationInfo.ScriptLineNumber))"
} finally {
    Remove-Item -LiteralPath $Work -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $ExtFiles -Recurse -Force -ErrorAction SilentlyContinue
}
Write-Host ""
$log = Join-Path $env:ProgramData 'Fusabit Disks\Logs\helper.log'
if ($script:failed -eq 0) {
    Write-Host "All checks passed. Unplug the stick. Helper log: $log" -ForegroundColor Green
    exit 0
}
Write-Host "$($script:failed) check(s) failed. Helper log: $log" -ForegroundColor Red
exit 1
