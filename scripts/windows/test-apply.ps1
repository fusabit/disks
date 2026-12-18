<#
.SYNOPSIS
Runs the Windows helper's write operations on the test VHD only, and
checks every result.

.DESCRIPTION
For the owner, in PowerShell opened with "Run as administrator" (the
helper writes to \\.\PhysicalDriveN, which needs administrator rights;
agents never run this). Build the helper first:

  cargo build -p fusabit-helper
  powershell -ExecutionPolicy Bypass -File scripts\windows\build-fs-tools.ps1 -TestTools

The script attaches a fresh GPT test VHD (make-test-vhd.ps1), then runs
target\debug\fusabit-helper.exe with requests exactly like the app's
(FUSABIT_IMAGES_ONLY=1 and "imagesOnly": true, so the helper and disk-io
refuse anything but a disk image), and after each Apply compares the disk
with what was asked:

  1. refusals: a request for another disk (PhysicalDrive0) and a
     request that names a disk no operation needs; nothing runs
  2. rename exFAT and format FAT32 as NTFS, in one Apply
  3. delete the Linux partition; create FAT16 and exFAT in its space
  4. NTFS: grow, shrink, then move right and back left, with a file on
     it whose checksum must not change
  5. check for errors (the disk, then one partition) and repair exFAT
  6. unmount and mount a partition (its drive letter)
  7. HFS+ (bundled newfs_hfs/fsck_hfs): create, check, move right,
     check; format exFAT as HFS+; resizing and renaming HFS+ refused
  8. APFS (a partition typed APFS): format and rename refused, delete
  9. an interrupted move: the helper is killed during an NTFS move right
     (FUSABIT_TEST_MOVE_DELAY_MS slows the copy, debug builds only),
     other changes are refused, the move is resumed (file unchanged);
     a second interrupted move (HFS+) is discarded
 10. FAT32 and exFAT with test files: FAT32 moved right (interrupted,
     resumed) and back, exFAT moved left; FAT32 shrunk, grown and shrunk
     again (bundled fatresize), too small refused; files unchanged,
     chkdsk clean
 11. ext4 (bundled e2fsprogs) with a 20 MB test file (put and read with
     debugfs): create, rename, grow, shrink, move right (interrupted,
     resumed), move left while growing, repair; format exFAT as ext3;
     after each step the file is unchanged and e2fsck is clean;
     11r. a fresh start of the installed app (fusabit-disks.exe --scan
     --disk <test VHD>) shows the new ext4 by its name through the
     reader service (no UAC); with the service stopped the app starts it
     again; with it disabled and stopped the partition is Unknown, the
     note says so, and "Identify partition types" (--identify: the helper,
     read-only) shows it as ext4 again; the service is put back as it was
 12. Recreate empty: the helper reads an empty exFAT as without files
     (and FAT32 and ext4 with their test files as with files), then
     delete + create at a new start and size
 13. eject: the VHD is detached, then attached again
 14. new MBR table plus NTFS, FAT32, FAT16 and ext4 in one Apply
 15. for every file system Windows makes (NTFS, FAT32, FAT16, exFAT,
     HFS+, ext4, ext3, ext2), on GPT and on MBR: a new table plus one
     partition filling the disk up to the last usable sector (on GPT not
     a whole number of MiB), exactly at the planned start and size, with
     its type, file system and a clean check (FAT16: exactly its largest size, 65,524
     clusters of 32 KiB, and one sector more refused)
 15b. timing: ext2, then ext4, of 238 MiB grown by 900 MiB; prints how
     long e2fsck and resize2fs took and their write statistics (also in
     the helper log, "io:" lines)
 16. FAT32 over 32 GB on a 40 GB expandable VHD (our own formatter):
     create, chkdsk, a test file, format again

The HFS+ format time (newfs_hfs on the VHD, from the helper log) is
printed after step 7.

At the end the VHD is detached and deleted (keep it with -Keep).
Every step checks that the disk is attached from scratch\fusabit-test.vhdx.
Needs target\test-tools\bin\debugfs.exe (build-fs-tools.ps1 -TestTools)
and the bundled tools in target\fs-tools\bin. Step 11r needs the app
installed from this commit's setup (its reader service registered):
%ProgramFiles%\Fusabit Disks\fusabit-disks.exe, or -App <path to an
installed fusabit-disks.exe>.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\windows\test-apply.ps1
#>
param([switch]$Keep, [string]$App = (Join-Path $env:ProgramFiles 'Fusabit Disks\fusabit-disks.exe'))

. (Join-Path $PSScriptRoot 'test-vhd-common.ps1')
Assert-Elevated

# Windows PowerShell 5.1 reads files and shows text in the console's
# legacy code page: both UTF-8 here (the helper writes UTF-8).
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$OutputEncoding = [Text.Encoding]::UTF8

$Helper = Join-Path $RepoRoot 'target\debug\fusabit-helper.exe'
if (-not (Test-Path -LiteralPath $Helper)) {
    Stop-WithError "build the helper first: cargo build -p fusabit-helper"
}

$Debugfs = Join-Path $RepoRoot 'target\test-tools\bin\debugfs.exe'
$E2label = Join-Path $RepoRoot 'target\fs-tools\bin\e2label.exe'
foreach ($t in $Debugfs, $E2label, (Join-Path $RepoRoot 'target\fs-tools\bin\mke2fs.exe'), (Join-Path $RepoRoot 'target\fs-tools\bin\fatresize.exe')) {
    if (-not (Test-Path -LiteralPath $t)) {
        Stop-WithError "$t is missing: run scripts\windows\build-fs-tools.ps1 -TestTools"
    }
}
if (Get-TestDisk) {
    Stop-WithError "the test VHD is already attached; run scripts\windows\remove-test-vhd.ps1 first."
}
# Which helper this run tests (it also says so at the start of every run).
# It must be built from the commit checked out, without local changes.
$helperVersion = [string](& $Helper --version)
Write-Host "Helper: $helperVersion"
$head = (& git -C $RepoRoot rev-parse --short=12 HEAD 2>$null | Out-String).Trim()
if ($helperVersion -match '\+dirty') {
    Stop-WithError "the helper was built from uncommitted changes; commit them, then run: cargo build -p fusabit-helper"
}
if ($head -and $helperVersion -notmatch "build $head\)") {
    Stop-WithError "the helper was not built from the checked-out commit $head; run: cargo build -p fusabit-helper"
}
$MiB = 1MB

$script:failed = 0
function Pass([string]$what) { Write-Host "  ok    $what" -ForegroundColor Green }
function Fail([string]$what) { Write-Host "  FAIL  $what" -ForegroundColor Red; $script:failed++ }
function Expect([bool]$cond, [string]$what) { if ($cond) { Pass $what } else { Fail $what } }

# A private folder like the app's: only SYSTEM and Administrators.
$Work = Join-Path $env:LOCALAPPDATA ("Fusabit Disks\requests\test-" + [guid]::NewGuid())
New-Item -ItemType Directory -Force -Path $Work | Out-Null
icacls $Work /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null

# Starts the helper on one request (an Apply, or a task without
# operations); returns @{ Process; Events = the events file }.
function Start-Helper([object[]]$Operations, [string[]]$Disks = @($DiskId), $Task = $null) {
    Assert-TestDisk $n
    $req = Join-Path $Work 'request.json'
    $ev = Join-Path $Work 'events.jsonl'
    Remove-Item -LiteralPath $req, $ev -ErrorAction SilentlyContinue
    $body = [ordered]@{ version = 1; disks = $Disks; imagesOnly = $true; operations = @($Operations) }
    if ($Task) { $body.task = $Task }
    [IO.File]::WriteAllText($req, (ConvertTo-Json $body -Depth 6 -Compress))
    $env:FUSABIT_IMAGES_ONLY = '1'
    $p = Start-Process -FilePath $Helper -ArgumentList @('--request', "`"$req`"", '--events', "`"$ev`"") `
        -NoNewWindow -PassThru
    # Without its handle taken now, Windows PowerShell's Process object
    # loses the exit code (ExitCode stays empty: every "exit ()" before).
    $null = $p.Handle
    return @{ Process = $p; Events = $ev }
}

function Read-Events([string]$ev) {
    if (-not (Test-Path -LiteralPath $ev)) { return @() }
    return @(Get-Content -Encoding UTF8 -LiteralPath $ev | Where-Object { $_ } | ForEach-Object { $_ | ConvertFrom-Json })
}

# Runs one request to the end; returns @{ Code; Events }.
function Invoke-Helper([object[]]$Operations, [string[]]$Disks = @($DiskId), $Task = $null) {
    $h = Start-Helper $Operations $Disks $Task
    $h.Process.WaitForExit()
    $events = Read-Events $h.Events
    $code = $h.Process.ExitCode
    if ($null -eq $code) { Fail "the helper's exit code could not be read" }
    foreach ($e in $events) {
        switch ($e.type) {
            'changed' { Write-Host "        changed: $($e.change)" }
            'refused' { Write-Host "        refused: $($e.message)" }
            'inUse' { Write-Host "        in use: $(($e.items | ForEach-Object { $_.name }) -join ', ')" }
            'checked' { foreach ($i in $e.items) { Write-Host "        checked: $($i.name): $($i.status) - $($i.message)" } }
            'finished' { if ($e.error) { Write-Host "        error: $($e.error)" -ForegroundColor Yellow } }
        }
    }
    return @{ Code = $code; Events = $events }
}

# A task without operations (check, mount, eject, resume, discard).
function Invoke-Task($Task) { Invoke-Helper @() @($DiskId) $Task }
function Finished($r) {
    $fin = $r.Events | Where-Object { $_.type -eq 'finished' } | Select-Object -Last 1
    return ($r.Code -eq 0 -and $fin -and -not $fin.error)
}
function CheckItems($r) { @($r.Events | Where-Object { $_.type -eq 'checked' } | ForEach-Object { $_.items }) }

# ------------------------------------------------ the app at a fresh start
$ReaderService = 'FusabitDisksReader'

# The installed app's own scan as at a fresh start (`--scan`), only the
# test VHD's partitions read (by the reader service, or the helper with
# -Identify); returns the parsed JSON or $null.
function Invoke-AppScan([switch]$Identify) {
    Assert-TestDisk $n
    $out = Join-Path $Work 'scan.json'
    $err = Join-Path $Work 'scan.err'
    Remove-Item -LiteralPath $out, $err -ErrorAction SilentlyContinue
    $a = @('--scan', '--disk', $DiskId)
    if ($Identify) { $a += '--identify' }
    $env:FUSABIT_IMAGES_ONLY = '1'
    $p = Start-Process -FilePath $App -ArgumentList $a -NoNewWindow -Wait -PassThru `
        -RedirectStandardOutput $out -RedirectStandardError $err
    if ($p.ExitCode -ne 0) {
        Write-Host "        app --scan exit $($p.ExitCode): $((Get-Content -Raw -Encoding UTF8 -LiteralPath $err -ErrorAction SilentlyContinue))"
        return $null
    }
    return (Get-Content -Raw -Encoding UTF8 -LiteralPath $out | ConvertFrom-Json)
}
function ScanPart($scan, [long]$Offset) {
    if (-not $scan) { return $null }
    $d = $scan.inventory.disks | Where-Object { $_.id -eq $DiskId }
    return ($d.partitions | Where-Object { $_.offset -eq $Offset } | Select-Object -First 1)
}
function Describe-ScanPart($p) { if ($p) { "$($p.fs.key) '$($p.displayName)'" } else { 'missing' } }

# Step 11r: the ext4 partition at $At named $Name, recognised at a fresh
# start through the reader service, and through the button without it.
function Test-FreshStart([long]$At, [string]$Name) {
    Write-Host ""
    Write-Host "11r. A fresh app start recognises the ext4 partition"
    if (-not (Test-Path -LiteralPath $App)) {
        Fail "the installed app is missing ($App): install this commit's setup first, or pass -App"
        return
    }
    $svc = Get-Service -Name $ReaderService -ErrorAction SilentlyContinue
    if (-not $svc) {
        Fail "the reader service $ReaderService is not installed: install this commit's setup first"
        return
    }
    $startType = $svc.StartType
    $reader = Join-Path (Split-Path -Parent $App) 'fusabit-reader.exe'
    Write-Host "        app: $App; reader: $([string](& $reader --version))"
    try {
        if ($svc.Status -ne 'Running') { Start-Service -Name $ReaderService }
        $s = Invoke-AppScan
        $p = ScanPart $s $At
        Expect ($p -and $p.fs.key -eq 'ext4' -and $p.displayName -eq $Name -and -not $s.readerNote) "service running: ext4 named $Name, no note ($(Describe-ScanPart $p); $($s.readerNote))"

        Stop-Service -Name $ReaderService -Force
        $s = Invoke-AppScan
        $p = ScanPart $s $At
        Expect ($p -and $p.fs.key -eq 'ext4' -and -not $s.readerNote) "service stopped: the app starts it and reads ext4 ($(Describe-ScanPart $p); $($s.readerNote))"
        Expect ((Get-Service -Name $ReaderService).Status -eq 'Running') "the service runs again (started on demand)"

        Set-Service -Name $ReaderService -StartupType Disabled
        Stop-Service -Name $ReaderService -Force
        $s = Invoke-AppScan
        $p = ScanPart $s $At
        Expect ($p -and $p.fs.key -eq 'unknown' -and $s.readerNote -match 'disabled' -and $s.readerNote -match 'Identify Partition Types') "service disabled: Unknown, and the note says so ($(Describe-ScanPart $p); $($s.readerNote))"

        $s = Invoke-AppScan -Identify
        $p = ScanPart $s $At
        Expect ($p -and $p.fs.key -eq 'ext4' -and $p.displayName -eq $Name) "Identify partition types (helper, read-only): ext4 named $Name ($(Describe-ScanPart $p))"
    } finally {
        Set-Service -Name $ReaderService -StartupType $startType
        if ($startType -ne 'Disabled') { Start-Service -Name $ReaderService -ErrorAction SilentlyContinue }
    }
    Expect ((Get-Service -Name $ReaderService).StartType -eq $startType) "the service's start type is back ($startType)"
}

function Apply([string]$what, [object[]]$Operations) {
    Write-Host ""
    Write-Host "$what"
    if ($Operations | Where-Object { $_.Contains('partition') -and -not $_.partition }) {
        Fail "skipped: a partition this step needs is missing (see the failure above)"
        return
    }
    $r = Invoke-Helper $Operations
    $script:LastRun = $r
    $fin = $r.Events | Where-Object { $_.type -eq 'finished' } | Select-Object -Last 1
    $ok = $r.Code -eq 0 -and $fin -and -not $fin.error
    Expect $ok "Apply finished (exit $($r.Code))"
    Start-Sleep -Seconds 2
    return [bool]$ok
}

function Parts { @(Get-Partition -DiskNumber $n | Sort-Object Offset) }
function Part([long]$Offset) { Parts | Where-Object { $_.Offset -eq $Offset } }
# '' when the partition is missing (an earlier step failed): Apply then
# skips the step instead of sending an empty identifier.
function PartId($p) { if ($p) { "Harddisk${n}Partition$($p.PartitionNumber)" } else { '' } }
function Vol($p) { $p | Get-Volume -ErrorAction SilentlyContinue }
function FsOf($p) { [string](Vol $p).FileSystem }
# The file system once Windows lists the volume again (up to 10 s).
function FsSoon($p) {
    for ($i = 0; $i -lt 20; $i++) {
        $fs = FsOf $p
        if ($fs) { return $fs }
        Update-HostStorageCache
        Start-Sleep -Milliseconds 500
        $p = Part $p.Offset
    }
    return ''
}
# Every partition as "offset size type fs", for failure messages.
function Describe([object[]]$ps) {
    ($ps | ForEach-Object {
        $t = if ($_.GptType) { $_.GptType } else { 'MBR 0x{0:X2}' -f [int]$_.MbrType }
        "$($_.Offset) $($_.Size) $t $(FsOf $_)"
    }) -join '; '
}
function LabelOf($p) { [string](Vol $p).FileSystemLabel }
function ByLabel([string]$label) { Parts | Where-Object { (LabelOf $_) -eq $label } | Select-Object -First 1 }

# Files whose checksums every move and resize must keep: on volumes
# Windows mounts through a drive letter, on ext through debugfs
# (test-only, target\test-tools\bin), given only the partition's bytes.
function LetterOf($p) {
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
    if (-not $p) { return $null }
    $l = LetterOf $p
    if (-not $l) { return $null }
    # A volume Windows can't read (no file system) fails the check
    # that uses it, never the whole test.
    try {
        [IO.File]::WriteAllBytes("${l}:\$name", (New-TestBytes $mb $seed))
        return (Get-FileHash -LiteralPath "${l}:\$name" -ErrorAction Stop).Hash
    } catch {
        Write-Host "        could not write ${l}:\${name}: $($_.Exception.Message.Trim())"
        return $null
    }
}
function Hash-Of($p, [string]$name) {
    if (-not $p) { return $null }
    $l = LetterOf $p
    if (-not $l) { return $null }
    try { return (Get-FileHash -LiteralPath "${l}:\$name" -ErrorAction Stop).Hash }
    catch { return $null }
}
# Equal and not empty: a missing partition or file never counts as the same.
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
function DevOf($p) { "\\.\PhysicalDrive$n@$($p.Offset)+$($p.Size)" }
# debugfs parses its command line on spaces: a folder without any.
$ExtFiles = Join-Path $ScratchDir 'ext-files'
New-Item -ItemType Directory -Force -Path $ExtFiles | Out-Null
function Invoke-Tool([string]$exe, [string[]]$arguments) {
    Assert-TestDisk $n
    $ErrorActionPreference = 'Continue'
    $out = & $exe @arguments 2>&1 | Out-String
    $ErrorActionPreference = 'Stop'
    return $out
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
# The helper's own check of one partition: 'ok', 'problems' or 'notChecked'.
function CheckOf($p) {
    if (-not $p) { return 'missing' }
    $r = Invoke-Task @{ kind = 'check'; partition = (PartId $p) }
    $one = @(CheckItems $r)
    if ($one.Count -ne 1) { return "no result (exit $($r.Code))" }
    return [string]$one[0].status
}
# What the helper reads from the partition itself (Inspect).
function DetailsOf($p) {
    if (-not $p) { return $null }
    $r = Invoke-Task @{ kind = 'inspect' }
    return @($r.Events | Where-Object { $_.type -eq 'details' } | ForEach-Object { $_.partitions }) |
        Where-Object { $_.offset -eq $p.Offset } | Select-Object -First 1
}

# Puts the test VHD back if it is not attached (after an eject, also a
# failed one) and takes its disk number again.
function Ensure-Attached {
    if (-not (Get-TestDisk)) {
        Mount-DiskImage -ImagePath $Vhd -NoDriveLetter | Out-Null
        Start-Sleep 2
    }
    $d = Get-TestDisk
    if (-not $d) { throw "the test VHD could not be attached again." }
    $script:n = [int]$d.Number
    Assert-TestDisk $script:n
    $script:DiskId = "PhysicalDrive$($script:n)"
}
# An error in the script itself fails the group of steps it happened in;
# the next independent group still runs.
function Stopped([string]$what, $err) {
    Fail "$what stopped: $($err.Exception.Message.Trim()) (test-apply.ps1 line $($err.InvocationInfo.ScriptLineNumber))"
}

# From here on the VHD is always detached and deleted at the end (the
# finally block), also when a check fails or something stops the run.
try {
    # No letters: nothing for Explorer to open; step 4 gives NTFS one itself.
    & (Join-Path $PSScriptRoot 'make-test-vhd.ps1') -NoLetters
    if ($LASTEXITCODE -ne 0) { throw "make-test-vhd.ps1 failed" }
    $n = [int](Get-TestDisk).Number
    Assert-TestDisk $n
    $DiskId = "PhysicalDrive$n"

    # Steps 1-12 build on each other; 13, 14, 15 and 16 each run whatever
    # happened before them.
    try {
    # ---------------------------------------------------------------- 1
    Write-Host ""
    Write-Host "1. Refusals (nothing may run)"
    $exfat = ByLabel 'Test exFAT'
    $r = Invoke-Helper @(@{ kind = 'deletePartition'; disk = 'PhysicalDrive0'; partition = 'Harddisk0Partition1'; offset = 1048576 }) @('PhysicalDrive0')
    Expect ($r.Code -eq 2) "another disk is refused (exit $($r.Code))"
    $r = Invoke-Helper @(@{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId $exfat); offset = $exfat.Offset; name = 'X' }) @($DiskId, 'PhysicalDrive0')
    Expect ($r.Code -eq 2) "a disk no operation needs is refused (exit $($r.Code))"
    Expect ((LabelOf (Part $exfat.Offset)) -eq 'Test exFAT') "nothing was changed"

    # ---------------------------------------------------------------- 2
    $exfat = ByLabel 'Test exFAT'
    $fat = ByLabel 'TEST FAT32'
    $null = Apply "2. Rename exFAT, format FAT32 as NTFS" @(
        @{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId $exfat); offset = $exfat.Offset; name = 'Renamed' },
        @{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId $fat); offset = $fat.Offset; fs = 'ntfs'; name = 'Fmt NTFS' }
    )
    Expect ((LabelOf (Part $exfat.Offset)) -eq 'Renamed') "exFAT is named Renamed"
    $f = Part $fat.Offset
    Expect ((FsOf $f) -eq 'NTFS' -and (LabelOf $f) -eq 'Fmt NTFS') "FAT32 partition is now NTFS 'Fmt NTFS' ($(FsOf $f) '$(LabelOf $f)')"
    Expect ($f.Size -eq $fat.Size) "its start and size are unchanged"

    # ---------------------------------------------------------------- 3
    $linux = Parts | Where-Object { $_.GptType -eq '{0fc63daf-8483-4772-8e79-3d69d8477de4}' } | Select-Object -First 1
    $free = $linux.Offset
    $null = Apply "3. Delete the Linux partition; FAT16 (100 MB) and exFAT (60 MB) in its space" @(
        @{ kind = 'deletePartition'; disk = $DiskId; partition = (PartId $linux); offset = $linux.Offset },
        @{ kind = 'createPartition'; disk = $DiskId; offset = $free; size = 100 * $MiB; fs = 'fat16'; name = 'NEW FAT16' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = $free + 100 * $MiB; size = 60 * $MiB; fs = 'exfat'; name = 'New exFAT' }
    )
    $a = Part $free
    $b = Part ($free + 100 * $MiB)
    Expect ($a -and (FsOf $a) -eq 'FAT' -and $a.Size -eq 100 * $MiB) "FAT16 at the old start, 100 MiB ($(FsOf $a), $($a.Size))"
    Expect ($b -and (FsOf $b) -eq 'exFAT' -and $b.Size -eq 60 * $MiB) "exFAT right after it, 60 MiB ($(FsOf $b), $($b.Size))"
    Expect (-not (Parts | Where-Object { $_.GptType -eq '{0fc63daf-8483-4772-8e79-3d69d8477de4}' })) "the Linux partition is gone"
    # Free space after NTFS for step 4.
    $null = Apply "   (delete them again: room for the NTFS steps)" @(
        @{ kind = 'deletePartition'; disk = $DiskId; partition = (PartId $b); offset = $b.Offset },
        @{ kind = 'deletePartition'; disk = $DiskId; partition = (PartId $a); offset = $a.Offset }
    )

    # ---------------------------------------------------------------- 4
    $ntfs = ByLabel 'Test NTFS'
    $at = $ntfs.Offset
    $letter = (Vol $ntfs).DriveLetter
    if (-not $letter) {
        # The VHD is made without letters; NTFS gets one for the test file,
        # whose checksum the moves (4c, 4d, 9) must keep.
        $ntfs | Add-PartitionAccessPath -AssignDriveLetter
        Start-Sleep 2
        $letter = (Vol (Part $at)).DriveLetter
    }
    Expect ([bool]$letter) "NTFS has a drive letter for the test file ($letter)"
    $hash = $null
    if ($letter) {
        $file = "${letter}:\fusabit-test.bin"
        $bytes = New-Object byte[] (20MB); (New-Object Random 42).NextBytes($bytes)
        [IO.File]::WriteAllBytes($file, $bytes)
        $hash = (Get-FileHash -LiteralPath $file).Hash
    }
    $null = Apply "4a. Grow NTFS to 500 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $ntfs); offset = $at; size = 500 * $MiB })
    $p = Part $at
    Expect ($p.Size -eq 500 * $MiB -and (Vol $p).Size -gt 450 * $MiB) "partition 500 MiB, volume fills it ($($p.Size), $((Vol $p).Size))"
    $null = Apply "4b. Shrink NTFS to 350 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $at; size = 350 * $MiB })
    $p = Part $at
    Expect ($p.Size -eq 350 * $MiB) "partition 350 MiB ($($p.Size))"
    $to = $at + 200 * $MiB
    $null = Apply "4c. Move NTFS 200 MiB right" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $at; size = 350 * $MiB; newStart = $to })
    $p = Part $to
    Expect ($p -and $p.Size -eq 350 * $MiB -and (FsOf $p) -eq 'NTFS') "NTFS now starts 200 MiB later, same size"
    $null = Apply "4d. Move it back left" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $to; size = 350 * $MiB; newStart = $at })
    $p = Part $at
    Expect ($p -and (FsOf $p) -eq 'NTFS' -and (LabelOf $p) -eq 'Test NTFS') "NTFS back at its start, label kept"
    if ($hash) {
        $l = (Vol $p).DriveLetter
        if (-not $l) { $p | Add-PartitionAccessPath -AssignDriveLetter; Start-Sleep 2; $l = (Vol (Part $at)).DriveLetter }
        $after = (Get-FileHash -LiteralPath "${l}:\fusabit-test.bin" -ErrorAction SilentlyContinue).Hash
        Expect ($after -eq $hash) "the 20 MB test file is unchanged"
    }
    $scan = Repair-Volume -ObjectId (Vol (Part $at)).ObjectId -Scan
    Expect ([string]$scan -eq 'NoErrorsFound') "chkdsk scan: $scan"

    # ---------------------------------------------------------------- 5
    Write-Host ""
    Write-Host "5. Check for errors and repair"
    $r = Invoke-Task @{ kind = 'check'; partition = $null }
    $items = CheckItems $r
    Expect (Finished $r) "the disk check finished (exit $($r.Code))"
    $table = $items | Where-Object { -not $_.partition }
    Expect ($table -and $table.status -eq 'ok') "partition table: $($table.status)"
    # Problems fail; a partition Windows can't verify (the MSR that
    # Initialize-Disk made) is "notChecked" with exactly that reason, which is
    # not a failure. Any other reason not to check (in use, no rights) is.
    $parts = @($items | Where-Object { $_.partition })
    $okCount = @($parts | Where-Object { $_.status -eq 'ok' }).Count
    $cant = "Not checked: Windows can't verify this file system"
    $bad = @($parts | Where-Object { $_.status -ne 'ok' -and -not ($_.status -eq 'notChecked' -and $_.message -eq $cant) })
    Expect ($okCount -ge 3 -and $bad.Count -eq 0) "every partition Windows can check is clean ($okCount ok, $($parts.Count - $okCount - $bad.Count) not checkable, $($bad.Count) failed)"
    $exfat = ByLabel 'Renamed'
    $r = Invoke-Task @{ kind = 'check'; partition = (PartId $exfat) }
    $one = @(CheckItems $r)
    Expect ((Finished $r) -and $one.Count -eq 1 -and $one[0].status -eq 'ok') "exFAT alone: $($one.status)"
    $null = Apply "5b. Repair exFAT" @(@{ kind = 'repair'; disk = $DiskId; partition = (PartId $exfat); offset = $exfat.Offset })
    Expect ((LabelOf (Part $exfat.Offset)) -eq 'Renamed') "exFAT is still there, named Renamed"

    # ---------------------------------------------------------------- 6
    Write-Host ""
    Write-Host "6. Unmount and mount"
    $exfat = Part $exfat.Offset
    $r = Invoke-Task @{ kind = 'mount'; partition = (PartId $exfat); mount = $false }
    Start-Sleep 1
    $v = Vol (Part $exfat.Offset)
    Expect ((Finished $r) -and -not $v.DriveLetter) "unmounted: no drive letter ($($v.DriveLetter))"
    $r = Invoke-Task @{ kind = 'mount'; partition = (PartId $exfat); mount = $true }
    Start-Sleep 1
    $v = Vol (Part $exfat.Offset)
    Expect ((Finished $r) -and $v.DriveLetter) "mounted: drive letter $($v.DriveLetter):"
    if ($v.DriveLetter) { Expect (Test-Path -LiteralPath "$($v.DriveLetter):\") "its files can be listed" }

    # ---------------------------------------------------------------- 7
    $HfsType = '{48465300-0000-11aa-aa11-00306543ecac}'
    $ntfs = ByLabel 'Test NTFS'
    $hfsAt = $ntfs.Offset + $ntfs.Size
    $null = Apply "7. HFS+ 200 MiB after NTFS" @(
        @{ kind = 'createPartition'; disk = $DiskId; offset = $hfsAt; size = 200 * $MiB; fs = 'hfsPlus'; name = 'Mac HFS' }
    )
    $h = Part $hfsAt
    Expect ($h -and $h.Size -eq 200 * $MiB -and $h.GptType -eq $HfsType) "HFS+ partition, 200 MiB, HFS+ type ($(Describe @($h)))"
    $r = Invoke-Task @{ kind = 'check'; partition = (PartId $h) }
    $one = @(CheckItems $r)
    Expect ((Finished $r) -and $one.Count -eq 1 -and $one[0].status -eq 'ok' -and $one[0].output -match 'appears to be OK') "fsck_hfs: $($one.status)"
    $null = Apply "7b. Move HFS+ 100 MiB right" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $h); offset = $hfsAt; size = 200 * $MiB; newStart = $hfsAt + 100 * $MiB })
    $h = Part ($hfsAt + 100 * $MiB)
    Expect ($h -and $h.Size -eq 200 * $MiB -and $h.GptType -eq $HfsType) "HFS+ now starts 100 MiB later, same size"
    $r = Invoke-Task @{ kind = 'check'; partition = (PartId $h) }
    $one = @(CheckItems $r)
    Expect ($one.Count -eq 1 -and $one[0].status -eq 'ok') "fsck_hfs after the move: $($one.status)"
    $r = Invoke-Helper @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $h); offset = $h.Offset; size = 150 * $MiB })
    Expect ($r.Code -eq 2) "resizing HFS+ is refused (exit $($r.Code))"
    $r = Invoke-Helper @(@{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId $h); offset = $h.Offset; name = 'X' })
    Expect ($r.Code -eq 2) "renaming HFS+ is refused (exit $($r.Code))"
    $exfat = ByLabel 'Renamed'
    $exAt = $exfat.Offset
    $null = Apply "7c. Format exFAT as HFS+" @(@{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId $exfat); offset = $exAt; fs = 'hfsPlus'; name = 'Fmt HFS' })
    $f = Part $exAt
    Expect ($f -and $f.GptType -eq $HfsType -and $f.Size -eq $exfat.Size) "HFS+ type, same start and size"
    $r = Invoke-Task @{ kind = 'check'; partition = (PartId $f) }
    $one = @(CheckItems $r)
    Expect ($one.Count -eq 1 -and $one[0].status -eq 'ok') "fsck_hfs: $($one.status)"
    # How long newfs_hfs took on the VHD (its 1 MiB write-back cache).
    $helperLog = Join-Path $env:ProgramData 'Fusabit Disks\Logs\helper.log'
    $t = Select-String -LiteralPath $helperLog -Pattern 'time: command: newfs_hfs .*: (\d+) ms' -ErrorAction SilentlyContinue |
        Select-Object -Last 2
    foreach ($line in $t) { Write-Host "        newfs_hfs on the VHD: $($line.Matches[0].Groups[1].Value) ms" }

    # ---------------------------------------------------------------- 8
    Write-Host ""
    Write-Host "8. APFS: delete only"
    $h = Part ($hfsAt + 100 * $MiB)
    $apfsAt = $h.Offset + $h.Size
    $a = New-Partition -DiskNumber $n -Offset $apfsAt -Size (64 * $MiB) -GptType '{7c3457ef-0000-11aa-aa11-00306543ecac}'
    Start-Sleep 1
    $a = Part $apfsAt
    Expect ($null -ne $a) "a partition typed APFS at $apfsAt"
    $r = Invoke-Helper @(@{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId $a); offset = $apfsAt; fs = 'exfat'; name = 'X' })
    Expect ($r.Code -eq 2) "formatting APFS is refused (exit $($r.Code))"
    $r = Invoke-Helper @(@{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId $a); offset = $apfsAt; name = 'X' })
    Expect ($r.Code -eq 2) "renaming APFS is refused (exit $($r.Code))"
    $null = Apply "8b. Delete APFS" @(@{ kind = 'deletePartition'; disk = $DiskId; partition = (PartId $a); offset = $apfsAt })
    Expect (-not (Part $apfsAt)) "the APFS partition is gone"

    # ---------------------------------------------------------------- 9
    # Starts a move slowed down and kills the helper after its first copied
    # chunk, like a crash or a power cut. Returns whether it was interrupted.
    function Interrupt-Move([object[]]$Operations) {
        $env:FUSABIT_TEST_MOVE_DELAY_MS = '1500'
        try {
            $h = Start-Helper $Operations
            $deadline = (Get-Date).AddSeconds(60)
            while (-not $h.Process.HasExited -and (Get-Date) -lt $deadline) {
                if (Read-Events $h.Events | Where-Object { $_.type -eq 'progress' -and $_.done -gt 0 }) { break }
                Start-Sleep -Milliseconds 100
            }
            if ($h.Process.HasExited) { return $false }
            Stop-Process -Id $h.Process.Id -Force
            $h.Process.WaitForExit()
            return $true
        } finally { Remove-Item Env:FUSABIT_TEST_MOVE_DELAY_MS -ErrorAction SilentlyContinue }
    }
    $Moves = Join-Path $env:ProgramData 'Fusabit Disks\Moves'
    function MoveRecords { @(Get-ChildItem -LiteralPath $Moves -Filter '*.log' -ErrorAction SilentlyContinue) }

    Write-Host ""
    Write-Host "9. Interrupted move: NTFS 50 MiB right, helper killed"
    # The 100 MiB left free before HFS+ in step 7b.
    $ntfs = ByLabel 'Test NTFS'
    $from = $ntfs.Offset
    $to = $from + 50 * $MiB
    $killed = Interrupt-Move @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $ntfs); offset = $from; size = $ntfs.Size; newStart = $to })
    Expect $killed "the helper was killed in the middle of the move"
    Expect ((MoveRecords).Count -ge 1) "a progress record was kept ($Moves)"
    $exfat = Part $exAt
    $r = Invoke-Helper @(@{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId $exfat); offset = $exAt; fs = 'exfat'; name = 'No' })
    Expect ($r.Code -ne 0) "other changes to the disk are refused (exit $($r.Code))"
    $r = Invoke-Task @{ kind = 'resumeMove' }
    Expect (Finished $r) "the move was resumed (exit $($r.Code))"
    Start-Sleep 2
    $p = Part $to
    Expect ($p -and $p.Size -eq $ntfs.Size -and (FsOf $p) -eq 'NTFS' -and (LabelOf $p) -eq 'Test NTFS') "NTFS now at $to, same size and label"
    Expect ((MoveRecords).Count -eq 0) "the progress record is gone"
    if ($hash -and $p) {
        $l = (Vol $p).DriveLetter
        if (-not $l) { $p | Add-PartitionAccessPath -AssignDriveLetter; Start-Sleep 2; $l = (Vol (Part $to)).DriveLetter }
        $after = (Get-FileHash -LiteralPath "${l}:\fusabit-test.bin" -ErrorAction SilentlyContinue).Hash
        Expect ($after -eq $hash) "the 20 MB test file is unchanged"
    }
    if ($p) {
        $scan = Repair-Volume -ObjectId (Vol $p).ObjectId -Scan
        Expect ([string]$scan -eq 'NoErrorsFound') "chkdsk scan: $scan"
    }

    Write-Host ""
    Write-Host "9b. Interrupted move: HFS+ 50 MiB left, helper killed, then discarded"
    $h = Part ($hfsAt + 100 * $MiB)
    $killed = $false
    if ($h) {
        $killed = Interrupt-Move @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $h); offset = $h.Offset; size = $h.Size; newStart = $h.Offset - 50 * $MiB })
    }
    Expect $killed "the helper was killed in the middle of the move"
    $r = Invoke-Task @{ kind = 'discardMove' }
    Expect ((Finished $r) -and (MoveRecords).Count -eq 0) "discarded: the record is gone (exit $($r.Code))"
    $exfat = Part $exAt
    $null = Apply "9c. Changes are allowed again (format the HFS+ at the exFAT's place as exFAT)" @(
        @{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId $exfat); offset = $exAt; fs = 'exfat'; name = 'Again' }
    )
    Expect ((FsSoon (Part $exAt)) -eq 'exFAT') "exFAT again"

    # ---------------------------------------------------------------- 10
    $last = Parts | Select-Object -Last 1
    $Base = [long]([math]::Ceiling(($last.Offset + $last.Size) / $MiB) * $MiB)
    $room = (Get-Disk -Number $n).Size - $MiB - $Base
    Expect ($room -ge 1300 * $MiB) "room for steps 10-12 after the last partition ($([math]::Floor($room / $MiB)) MiB at $($Base / $MiB) MiB)"

    $null = Apply "10. FAT32 (300 MiB) and exFAT (100 MiB) for moves" @(
        @{ kind = 'createPartition'; disk = $DiskId; offset = $Base; size = 300 * $MiB; fs = 'fat32'; name = 'MOVE FAT32' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = $Base + 400 * $MiB; size = 100 * $MiB; fs = 'exfat'; name = 'Move exFAT'; start = $Base + 400 * $MiB }
    )
    $fatHash = Put-File (Part $Base) 'fat.bin' 12 11
    $exHash = Put-File (Part ($Base + 400 * $MiB)) 'exfat.bin' 6 12
    Expect ($fatHash -and $exHash) "test files on FAT32 and exFAT"

    Write-Host ""
    Write-Host "10a. Interrupted move: FAT32 50 MiB right, helper killed, resumed"
    $p = Part $Base
    $killed = Interrupt-Move @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $Base; size = $p.Size; newStart = $Base + 50 * $MiB })
    Expect $killed "the helper was killed in the middle of the move"
    $r = Invoke-Task @{ kind = 'resumeMove' }
    Expect (Finished $r) "the move was resumed (exit $($r.Code))"
    Start-Sleep 2
    $p = Part ($Base + 50 * $MiB)
    Expect ($p -and $p.Size -eq 300 * $MiB -and (FsSoon $p) -eq 'FAT32' -and (LabelOf $p) -eq 'MOVE FAT32') "FAT32 now 50 MiB later, same size and name"
    Expect (Same (Hash-Of $p 'fat.bin') $fatHash) "the FAT32 test file is unchanged"
    Expect ((CheckOf $p) -eq 'ok') "chkdsk of the moved FAT32: clean"
    Expect ((MoveRecords).Count -eq 0) "the progress record is gone"

    $e = Part ($Base + 400 * $MiB)
    $null = Apply "10b. Move exFAT 50 MiB left" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $e); offset = $e.Offset; size = $e.Size; newStart = $Base + 350 * $MiB })
    $e = Part ($Base + 350 * $MiB)
    Expect ($e -and $e.Size -eq 100 * $MiB -and (FsSoon $e) -eq 'exFAT') "exFAT now 50 MiB earlier, same size"
    Expect (Same (Hash-Of $e 'exfat.bin') $exHash) "the exFAT test file is unchanged"
    Expect ((CheckOf $e) -eq 'ok') "chkdsk of the moved exFAT: clean"

    $p = Part ($Base + 50 * $MiB)
    $null = Apply "10c. Move FAT32 back left" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $p.Offset; size = $p.Size; newStart = $Base })
    $p = Part $Base
    Expect ($p -and (FsSoon $p) -eq 'FAT32') "FAT32 back at its start"
    Expect (Same (Hash-Of $p 'fat.bin') $fatHash) "the FAT32 test file is unchanged"
    # FAT32 resize with the bundled fatresize (chkdsk before and after).
    $r = Invoke-Helper @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $Base; size = 200 * $MiB })
    Expect ($r.Code -eq 2) "shrinking FAT32 below its smallest size is refused (exit $($r.Code))"
    foreach ($step in @(@('10d. Shrink FAT32 to 280 MiB', 280), @('10e. Grow FAT32 to 340 MiB', 340), @('10f. Shrink FAT32 back to 300 MiB', 300))) {
        $p = Part $Base
        $wasSize = $p.Size
        $null = Apply $step[0] @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $Base; size = $step[1] * $MiB })
        Expect-ResizeOrder ($step[1] * $MiB -lt $wasSize)
        $p = Part $Base
        $v = Vol $p
        Expect ($p -and $p.Size -eq $step[1] * $MiB -and (FsSoon $p) -eq 'FAT32') "FAT32 is $($step[1]) MiB ($($p.Size))"
        Expect ($v -and $v.Size -gt ($step[1] - 4) * $MiB -and $v.Size -le $step[1] * $MiB) "the file system fills it ($($v.Size))"
        Expect (Same (Hash-Of $p 'fat.bin') $fatHash) "the FAT32 test file is unchanged"
        Expect ((CheckOf $p) -eq 'ok') "chkdsk of the resized FAT32: clean"
    }

    # ---------------------------------------------------------------- 11
    $ExtAt = $Base + 500 * $MiB
    $null = Apply "11. ext4 300 MiB (bundled mke2fs)" @(
        @{ kind = 'createPartition'; disk = $DiskId; offset = $ExtAt; size = 300 * $MiB; fs = 'ext4'; name = 'linux'; start = $ExtAt }
    )
    $x = Part $ExtAt
    Expect ($x -and $x.Size -eq 300 * $MiB -and $x.GptType -eq '{0fc63daf-8483-4772-8e79-3d69d8477de4}') "ext4 partition, 300 MiB, Linux type ($(Describe @($x)))"
    Expect ((CheckOf $x) -eq 'ok') "e2fsck -n: clean"
    $det = DetailsOf $x
    Expect ($det -and $det.fs -eq 'ext4' -and $det.volumeName -eq 'linux') "the helper reads it as ext4 named linux ($($det.fs) '$($det.volumeName)')"
    Test-FreshStart $ExtAt 'linux'
    $extHash = Put-ExtFile $x 'ext.bin' 20 13
    Expect (Same (Hash-ExtFile $x 'ext.bin') $extHash) "a 20 MB test file on it (debugfs)"

    $null = Apply "11a. Rename ext4" @(@{ kind = 'renamePartition'; disk = $DiskId; partition = (PartId $x); offset = $ExtAt; name = 'renamed' })
    $label = (Invoke-Tool $E2label @((DevOf (Part $ExtAt)))).Trim()
    Expect ($label -eq 'renamed') "e2label reads renamed ($label)"

    $null = Apply "11b. Grow ext4 to 400 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId (Part $ExtAt)); offset = $ExtAt; size = 400 * $MiB })
    $x = Part $ExtAt
    Expect ($x -and $x.Size -eq 400 * $MiB) "partition 400 MiB ($($x.Size))"
    $sb = Invoke-Tool (Join-Path $RepoRoot 'target\fs-tools\bin\tune2fs.exe') @('-l', (DevOf $x))
    $blocks = if ($sb -match 'Block count:\s+(\d+)') { [long]$Matches[1] } else { 0 }
    $bsize = if ($sb -match 'Block size:\s+(\d+)') { [long]$Matches[1] } else { 0 }
    Expect ($blocks * $bsize -eq 400 * $MiB) "the file system fills it ($($blocks * $bsize))"
    Expect (Same (Hash-ExtFile $x 'ext.bin') $extHash) "the ext test file is unchanged"
    Expect ((CheckOf $x) -eq 'ok') "e2fsck -n: clean"

    $null = Apply "11c. Shrink ext4 to 250 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $x); offset = $ExtAt; size = 250 * $MiB })
    $x = Part $ExtAt
    Expect ($x -and $x.Size -eq 250 * $MiB) "partition 250 MiB ($($x.Size))"
    Expect (Same (Hash-ExtFile $x 'ext.bin') $extHash) "the ext test file is unchanged"
    Expect ((CheckOf $x) -eq 'ok') "e2fsck -n: clean"

    Write-Host ""
    Write-Host "11d. Interrupted move: ext4 100 MiB right, helper killed, resumed"
    $killed = Interrupt-Move @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $x); offset = $ExtAt; size = $x.Size; newStart = $ExtAt + 100 * $MiB })
    Expect $killed "the helper was killed in the middle of the move"
    $r = Invoke-Task @{ kind = 'resumeMove' }
    Expect (Finished $r) "the move was resumed (exit $($r.Code))"
    Start-Sleep 2
    $x = Part ($ExtAt + 100 * $MiB)
    Expect ($x -and $x.Size -eq 250 * $MiB) "ext4 now 100 MiB later, same size"
    Expect (Same (Hash-ExtFile $x 'ext.bin') $extHash) "the ext test file is unchanged"
    Expect ((CheckOf $x) -eq 'ok') "e2fsck -n: clean"

    $null = Apply "11e. Move ext4 back left while growing to 300 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $x); offset = $x.Offset; size = 300 * $MiB; newStart = $ExtAt })
    $x = Part $ExtAt
    Expect ($x -and $x.Size -eq 300 * $MiB) "ext4 at its start, 300 MiB"
    Expect (Same (Hash-ExtFile $x 'ext.bin') $extHash) "the ext test file is unchanged"
    Expect ((CheckOf $x) -eq 'ok') "e2fsck -n: clean"
    $null = Apply "11f. Repair ext4" @(@{ kind = 'repair'; disk = $DiskId; partition = (PartId $x); offset = $ExtAt })
    Expect (Same (Hash-ExtFile (Part $ExtAt) 'ext.bin') $extHash) "the ext test file is unchanged"

    $exfat = Part $exAt
    $null = Apply "11g. Format the exFAT 'Again' as ext3, unnamed" @(@{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId $exfat); offset = $exAt; fs = 'ext3'; name = '' })
    $f = Part $exAt
    $det = DetailsOf $f
    Expect ($f -and $f.Size -eq $exfat.Size -and $det.fs -eq 'ext3') "ext3, same start and size ($($det.fs))"
    Expect ((CheckOf $f) -eq 'ok') "e2fsck -n: clean"

    # ---------------------------------------------------------------- 12
    $EmptyAt = $Base + 1000 * $MiB
    $null = Apply "12. Recreate empty: an empty exFAT 100 MiB" @(
        @{ kind = 'createPartition'; disk = $DiskId; offset = $EmptyAt; size = 100 * $MiB; fs = 'exfat'; name = 'EMPTY'; start = $EmptyAt }
    )
    $det = DetailsOf (Part $EmptyAt)
    Expect ($det -and $det.hasFiles -eq $false) "the helper reads it as without files (hasFiles $($det.hasFiles))"
    $det = DetailsOf (Part $Base)
    Expect ($det -and $det.hasFiles -eq $true) "the FAT32 with the test file has files (hasFiles $($det.hasFiles))"
    $det = DetailsOf (Part $ExtAt)
    Expect ($det -and $det.hasFiles -eq $true) "the ext4 with the test file has files (hasFiles $($det.hasFiles))"
    $e = Part $EmptyAt
    # What the app queues for "Recreate empty": delete, then the same file
    # system and name at the new start and size.
    $null = Apply "12a. Recreate it 50 MiB earlier, 150 MiB" @(
        @{ kind = 'deletePartition'; disk = $DiskId; partition = (PartId $e); offset = $EmptyAt },
        @{ kind = 'createPartition'; disk = $DiskId; offset = $EmptyAt - 50 * $MiB; size = 150 * $MiB; fs = 'exfat'; name = 'EMPTY'; start = $EmptyAt - 50 * $MiB }
    )
    $e = Part ($EmptyAt - 50 * $MiB)
    Expect ($e -and $e.Size -eq 150 * $MiB -and (FsSoon $e) -eq 'exFAT' -and (LabelOf $e) -eq 'EMPTY') "exFAT EMPTY at the new start, 150 MiB"
    Expect (-not (Part $EmptyAt)) "nothing left at the old start"

    } catch { Stopped 'steps 1-12' $_ }

    # ---------------------------------------------------------------- 13
    try {
    Write-Host ""
    Write-Host "13. Eject the VHD"
    $r = Invoke-Task @{ kind = 'eject' }
    Start-Sleep 2
    Expect ((Finished $r) -and -not (Get-TestDisk)) "the VHD is detached (exit $($r.Code))"
    # Attached again only if the eject really detached it.
    $wasDetached = -not (Get-TestDisk)
    Ensure-Attached
    if ($wasDetached) { Pass "attached again" }
    } catch { Stopped 'step 13' $_ }

    # ---------------------------------------------------------------- 14
    try {
    Ensure-Attached
    $null = Apply "14. New MBR table + NTFS 300 MiB, FAT32 300 MiB, FAT16 100 MiB, ext4 100 MiB" @(
        @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = 'mbr' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = 300 * $MiB; fs = 'ntfs'; name = 'MBR NTFS' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 301 * $MiB; size = 300 * $MiB; fs = 'fat32'; name = 'MBR FAT32' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 601 * $MiB; size = 100 * $MiB; fs = 'fat16'; name = 'MBR FAT16' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 701 * $MiB; size = 100 * $MiB; fs = 'ext4'; name = 'mbr ext4' }
    )
    Expect ([string](Get-Disk -Number $n).PartitionStyle -eq 'MBR') "the disk is MBR"
    $ps = @(Parts)
    Expect ($ps.Count -eq 4) "four partitions ($($ps.Count))"
    Expect ((FsOf (Part (1 * $MiB))) -eq 'NTFS') "NTFS at 1 MiB"
    Expect ((FsOf (Part (301 * $MiB))) -eq 'FAT32') "FAT32 at 301 MiB"
    Expect ((FsOf (Part (601 * $MiB))) -eq 'FAT') "FAT16 at 601 MiB"
    $x = Part (701 * $MiB)
    Expect ($x -and [int]$x.MbrType -eq 0x83) "ext4 at 701 MiB, MBR type 0x83"
    Expect ((CheckOf $x) -eq 'ok') "e2fsck -n: clean"

    } catch { Stopped 'step 14' $_ }

    # ---------------------------------------------------------------- 15
    try {
    Ensure-Attached
    Write-Host ""
    Write-Host "15. New table + one partition filling the disk, every file system, GPT and MBR"
    foreach ($case in (Get-FillCases)) {
        Ensure-Attached
        $d = Get-Disk -Number $n
        $end = (Get-LastUsable $d $case.Scheme) - $case.Trim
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
            Write-Host "15. $what`: $($size + 512) bytes, one sector past the largest FAT16, must be refused"
            $r = Invoke-Helper $ops
            $why = [string](@($r.Events | Where-Object { $_.type -eq 'refused' }) | Select-Object -First 1).message
            Expect ($r.Code -eq 2 -and $why -match '65,524 clusters' -and -not ($r.Events | Where-Object { $_.type -eq 'changed' })) "$what`: refused for its cluster count, nothing changed (exit $($r.Code))"
        }
        $ok = Apply "15. $what`: new table + $($case.Fs) from byte $at to $(if ($case.Trim) { "$($case.Trim) bytes before " })$(if ($case.Max) { 'at most 1 MiB before ' })the last usable sector ($size bytes, $(if ($size % $MiB) { 'not ' })a whole MiB)" @(
            @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = $case.Scheme },
            @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = $size; fs = $case.Fs; name = $case.Name; start = $at }
        )
        if (-not $ok) { continue }
        Update-HostStorageCache
        $ps = @(Parts)
        $seen = Describe $ps
        Expect ([string](Get-Disk -Number $n).PartitionStyle -eq $case.Scheme.ToUpper()) "$what`: the disk is $($case.Scheme.ToUpper())"
        $p = Part $at
        Expect ($ps.Count -eq 1 -and $p -and $p.Size -eq $size) "$what`: one partition, exactly at $at with $size bytes ($seen)"
        Expect ((Fill-TypeOf $p) -eq $case.Type) "$what`: partition type $($case.Type) ($(Fill-TypeOf $p))"
        if ($case.Windows) {
            $fs = if ($p) { FsSoon $p } else { '' }
            Expect ($fs -eq $case.Windows) "$what`: Windows reads it as $($case.Windows) ($fs)"
        }
        Expect ((CheckOf (Part $at)) -eq 'ok') "$what`: checked clean"
    }
    } catch { Stopped 'step 15' $_ }

    # ---------------------------------------------------------------- 15b
    try {
    Ensure-Attached
    Write-Host ""
    Write-Host "15b. Timing: ext2 and ext4 grown by 900 MiB (time and write statistics)"
    Test-ExtGrowTiming '15b'
    } catch { Stopped 'step 15b' $_ }

    # ---------------------------------------------------------------- 16
    try {
    Write-Host ""
    Write-Host "16. FAT32 over 32 GB (our own formatter) on a 40 GB expandable VHD"
    & (Join-Path $PSScriptRoot 'remove-test-vhd.ps1') | Out-Null
    & (Join-Path $PSScriptRoot 'make-test-vhd.ps1') -NoLetters -SizeMB 40960
    if ($LASTEXITCODE -ne 0) { throw "make-test-vhd.ps1 -SizeMB 40960 failed" }
    $n = [int](Get-TestDisk).Number
    Assert-TestDisk $n
    $DiskId = "PhysicalDrive$n"
    $big = 34 * 1024 * $MiB
    $made = Apply "16a. New GPT table + FAT32 34 GiB" @(
        @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = 'gpt' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = $big; fs = 'fat32'; name = 'BIG FAT32' }
    )
    $p = Part $MiB
    $fs = if ($p) { FsSoon $p } else { '' }
    $made = $made -and $p -and $p.Size -eq $big -and $fs -eq 'FAT32'
    Expect $made "FAT32, 34 GiB, at 1 MiB ($fs, $($p.Size))"
    if (-not $made) {
        Fail "16b-16c skipped: there is no usable FAT32 partition (see the failure above)"
    } else {
    $v = Vol (Part $MiB)
    Expect ($v -and $v.Size -gt 33 * 1024 * $MiB -and $v.FileSystemLabel -eq 'BIG FAT32') "Windows mounts it: $([math]::Round($v.Size / 1GB, 1)) GB, named $($v.FileSystemLabel)"
    Expect ((CheckOf (Part $MiB)) -eq 'ok') "chkdsk: clean"
    $bigHash = Put-File (Part $MiB) 'big.bin' 16 21
    Expect (Same (Hash-Of (Part $MiB) 'big.bin') $bigHash) "a 16 MB test file written and read back"
    $p = Part $MiB
    $null = Apply "16b. Format it again as FAT32" @(@{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId $p); offset = $MiB; fs = 'fat32'; name = 'BIG AGAIN' })
    $p = Part $MiB
    $fs = if ($p) { FsSoon $p } else { '' }
    Expect ($fs -eq 'FAT32' -and (LabelOf (Part $MiB)) -eq 'BIG AGAIN' -and $p.Size -eq $big) "FAT32 named BIG AGAIN, same size"
    Expect ((CheckOf (Part $MiB)) -eq 'ok') "chkdsk: clean"
    }

    } catch { Stopped 'step 16' $_ }

    # ------------------------------------------------------------ end
} catch {
    # An error in the script itself: reported as a failure, then the VHD
    # is removed and the summary printed like after any failed check.
    Fail "the test stopped: $($_.Exception.Message.Trim()) (test-apply.ps1 line $($_.InvocationInfo.ScriptLineNumber))"
} finally {
    # Always, also after a failed check or an error: no VHD left attached
    # (unless -Keep), and no request folder left behind.
    Remove-Item Env:FUSABIT_TEST_MOVE_DELAY_MS -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $Work -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath (Join-Path $ScratchDir 'ext-files') -Recurse -Force -ErrorAction SilentlyContinue
    if (-not $Keep -and (Test-Path -LiteralPath $Vhd)) {
        & (Join-Path $PSScriptRoot 'remove-test-vhd.ps1') | Out-Null
        if (Get-TestDisk) { Write-Host "error: the test VHD is still attached: run scripts\windows\remove-test-vhd.ps1" -ForegroundColor Red }
    }
}
Write-Host ""
$log = Join-Path $env:ProgramData 'Fusabit Disks\Logs\helper.log'
if ($script:failed -eq 0) {
    Write-Host "All checks passed. Helper log: $log" -ForegroundColor Green
    exit 0
}
Write-Host "$($script:failed) check(s) failed. Helper log: $log" -ForegroundColor Red
exit 1
