<#
.SYNOPSIS
Runs the Windows helper's write operations on the test VHD only, and
checks every result.

.DESCRIPTION
For the owner, in PowerShell opened with "Run as administrator" (the
helper writes to \\.\PhysicalDriveN, which needs administrator rights;
agents never run this). Build the helper first:

  cargo build -p fusabit-helper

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
 10. eject: the VHD is detached, then attached again
 11. new MBR table plus NTFS, FAT32 and FAT16 in one Apply
 12. new GPT table plus exFAT filling the disk

At the end the VHD is detached and deleted (keep it with -Keep).
Every step checks that the disk is attached from scratch\fusabit-test.vhdx.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\windows\test-apply.ps1
#>
param([switch]$Keep)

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

if (Get-TestDisk) {
    Stop-WithError "the test VHD is already attached; run scripts\windows\remove-test-vhd.ps1 first."
}
# Which helper this run tests (it also says so at the start of every run).
Write-Host "Helper: $(& $Helper --version)"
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

function Apply([string]$what, [object[]]$Operations) {
    Write-Host ""
    Write-Host "$what"
    if ($Operations | Where-Object { $_.Contains('partition') -and -not $_.partition }) {
        Fail "skipped: a partition this step needs is missing (see the failure above)"
        return
    }
    $r = Invoke-Helper $Operations
    $fin = $r.Events | Where-Object { $_.type -eq 'finished' } | Select-Object -Last 1
    Expect ($r.Code -eq 0 -and $fin -and -not $fin.error) "Apply finished (exit $($r.Code))"
    Start-Sleep -Seconds 2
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

# From here on the VHD is always detached and deleted at the end (the
# finally block), also when a check fails or something stops the run.
try {
    # No letters: nothing for Explorer to open; step 4 gives NTFS one itself.
    & (Join-Path $PSScriptRoot 'make-test-vhd.ps1') -NoLetters
    if ($LASTEXITCODE -ne 0) { throw "make-test-vhd.ps1 failed" }
    $n = [int](Get-TestDisk).Number
    Assert-TestDisk $n
    $DiskId = "PhysicalDrive$n"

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
    Apply "2. Rename exFAT, format FAT32 as NTFS" @(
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
    Apply "3. Delete the Linux partition; FAT16 (100 MB) and exFAT (60 MB) in its space" @(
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
    Apply "   (delete them again: room for the NTFS steps)" @(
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
    Apply "4a. Grow NTFS to 500 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $ntfs); offset = $at; size = 500 * $MiB })
    $p = Part $at
    Expect ($p.Size -eq 500 * $MiB -and (Vol $p).Size -gt 450 * $MiB) "partition 500 MiB, volume fills it ($($p.Size), $((Vol $p).Size))"
    Apply "4b. Shrink NTFS to 350 MiB" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $at; size = 350 * $MiB })
    $p = Part $at
    Expect ($p.Size -eq 350 * $MiB) "partition 350 MiB ($($p.Size))"
    $to = $at + 200 * $MiB
    Apply "4c. Move NTFS 200 MiB right" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $at; size = 350 * $MiB; newStart = $to })
    $p = Part $to
    Expect ($p -and $p.Size -eq 350 * $MiB -and (FsOf $p) -eq 'NTFS') "NTFS now starts 200 MiB later, same size"
    Apply "4d. Move it back left" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $p); offset = $to; size = 350 * $MiB; newStart = $at })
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
    Apply "5b. Repair exFAT" @(@{ kind = 'repair'; disk = $DiskId; partition = (PartId $exfat); offset = $exfat.Offset })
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
    Apply "7. HFS+ 200 MiB after NTFS" @(
        @{ kind = 'createPartition'; disk = $DiskId; offset = $hfsAt; size = 200 * $MiB; fs = 'hfsPlus'; name = 'Mac HFS' }
    )
    $h = Part $hfsAt
    Expect ($h -and $h.Size -eq 200 * $MiB -and $h.GptType -eq $HfsType) "HFS+ partition, 200 MiB, HFS+ type ($(Describe @($h)))"
    $r = Invoke-Task @{ kind = 'check'; partition = (PartId $h) }
    $one = @(CheckItems $r)
    Expect ((Finished $r) -and $one.Count -eq 1 -and $one[0].status -eq 'ok' -and $one[0].output -match 'appears to be OK') "fsck_hfs: $($one.status)"
    Apply "7b. Move HFS+ 100 MiB right" @(@{ kind = 'resizePartition'; disk = $DiskId; partition = (PartId $h); offset = $hfsAt; size = 200 * $MiB; newStart = $hfsAt + 100 * $MiB })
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
    Apply "7c. Format exFAT as HFS+" @(@{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId $exfat); offset = $exAt; fs = 'hfsPlus'; name = 'Fmt HFS' })
    $f = Part $exAt
    Expect ($f -and $f.GptType -eq $HfsType -and $f.Size -eq $exfat.Size) "HFS+ type, same start and size"
    $r = Invoke-Task @{ kind = 'check'; partition = (PartId $f) }
    $one = @(CheckItems $r)
    Expect ($one.Count -eq 1 -and $one[0].status -eq 'ok') "fsck_hfs: $($one.status)"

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
    Apply "8b. Delete APFS" @(@{ kind = 'deletePartition'; disk = $DiskId; partition = (PartId $a); offset = $apfsAt })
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
    Apply "9c. Changes are allowed again (format the HFS+ at the exFAT's place as exFAT)" @(
        @{ kind = 'formatPartition'; disk = $DiskId; partition = (PartId $exfat); offset = $exAt; fs = 'exfat'; name = 'Again' }
    )
    Expect ((FsSoon (Part $exAt)) -eq 'exFAT') "exFAT again"

    # ---------------------------------------------------------------- 10
    Write-Host ""
    Write-Host "10. Eject the VHD"
    $r = Invoke-Task @{ kind = 'eject' }
    Start-Sleep 2
    Expect ((Finished $r) -and -not (Get-TestDisk)) "the VHD is detached (exit $($r.Code))"
    Mount-DiskImage -ImagePath $Vhd -NoDriveLetter | Out-Null
    Start-Sleep 2
    $d = Get-TestDisk
    Expect ($null -ne $d) "attached again"
    if (-not $d) { Stop-WithError "the test VHD could not be attached again." }
    $n = [int]$d.Number
    Assert-TestDisk $n
    $DiskId = "PhysicalDrive$n"

    # ---------------------------------------------------------------- 11
    Apply "11. New MBR table + NTFS 300 MiB, FAT32 300 MiB, FAT16 100 MiB" @(
        @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = 'mbr' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = 300 * $MiB; fs = 'ntfs'; name = 'MBR NTFS' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 301 * $MiB; size = 300 * $MiB; fs = 'fat32'; name = 'MBR FAT32' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 601 * $MiB; size = 100 * $MiB; fs = 'fat16'; name = 'MBR FAT16' }
    )
    Expect ([string](Get-Disk -Number $n).PartitionStyle -eq 'MBR') "the disk is MBR"
    $ps = @(Parts)
    Expect ($ps.Count -eq 3) "three partitions ($($ps.Count))"
    Expect ((FsOf (Part (1 * $MiB))) -eq 'NTFS') "NTFS at 1 MiB"
    Expect ((FsOf (Part (301 * $MiB))) -eq 'FAT32') "FAT32 at 301 MiB"
    Expect ((FsOf (Part (601 * $MiB))) -eq 'FAT') "FAT16 at 601 MiB"

    # ---------------------------------------------------------------- 12
    Apply "12. New GPT table + exFAT filling the disk" @(
        @{ kind = 'newPartitionTable'; disk = $DiskId; scheme = 'gpt' },
        @{ kind = 'createPartition'; disk = $DiskId; offset = 1 * $MiB; size = 2 * $MiB * 1000; fs = 'exfat'; name = 'Whole' }
    )
    Expect ([string](Get-Disk -Number $n).PartitionStyle -eq 'GPT') "the disk is GPT"
    Update-HostStorageCache
    $ps = @(Parts)
    $seen = Describe $ps
    Expect ($ps.Count -eq 1) "one partition, no MSR, no EFI ($($ps.Count): $seen)"
    $p = $ps | Select-Object -First 1
    Expect ($p -and $p.Offset -eq $MiB -and $p.GptType -eq '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}') "at 1 MiB, basic data type ($seen)"
    $fs = if ($p) { FsSoon $p } else { '' }
    Expect ($fs -eq 'exFAT') "it is exFAT ($fs)"

    # ------------------------------------------------------------ end
} finally {
    # Always, also after a failed check or an error: no VHD left attached
    # (unless -Keep), and no request folder left behind.
    Remove-Item Env:FUSABIT_TEST_MOVE_DELAY_MS -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $Work -Recurse -Force -ErrorAction SilentlyContinue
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
