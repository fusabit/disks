<#
.SYNOPSIS
Builds the Windows setup (.exe, NSIS) and checks it.

.DESCRIPTION
Builds the HFS+, ext and FAT tools if they are missing (build-fs-tools.ps1), runs
`npm run tauri build` in app\ (which first builds the helper in
release), then checks:
  - the app, the helper, the reader service and the file-system tools import only Windows' own DLLs
    (no Visual C++ runtime or other DLL a clean Windows may not have);
  - the app, copied with its helper and tools into an empty folder
    outside the repository and started with an empty environment, finds
    them next to itself (`fusabit-disks.exe --self-check`; touches no
    disk).
  - the windows close as they must (`fusabit-disks.exe --window-test`,
    FUSABIT_IMAGES_ONLY=1, touches no disk): the About page loads, the
    About window closes, and closing the main window ends the process
    with the About window still open.
Then prints the setup's path and SHA-256. Needs no administrator rights;
nothing is installed.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\windows\build-windows.ps1
#>
param([switch]$NoBuild)

$ErrorActionPreference = 'Stop'
$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$Release = Join-Path $RepoRoot 'target\release'
$App = Join-Path $Release 'fusabit-disks.exe'
$Helper = Join-Path $Release 'fusabit-helper.exe'
$Reader = Join-Path $Release 'fusabit-reader.exe'

function Stop-WithError([string]$Message) {
    Write-Host "error: $Message" -ForegroundColor Red
    exit 1
}

$Tools = Join-Path $RepoRoot 'target\fs-tools\bin'
$ToolExes = @('newfs_hfs.exe', 'fsck_hfs.exe', 'mke2fs.exe', 'e2fsck.exe', 'resize2fs.exe',
    'tune2fs.exe', 'e2label.exe', 'fatresize.exe') | ForEach-Object { Join-Path $Tools $_ }

if (-not $NoBuild) {
    # The HFS+, ext and FAT tools the installer carries (fs-tools\), built from
    # pinned, checksummed sources.
    if (@($ToolExes | Where-Object { -not (Test-Path -LiteralPath $_) }).Count -gt 0) {
        & (Join-Path $PSScriptRoot 'build-fs-tools.ps1')
        if ($LASTEXITCODE -ne 0) { Stop-WithError "building the file-system tools failed (exit $LASTEXITCODE)." }
    }
    Push-Location (Join-Path $RepoRoot 'app')
    try {
        npm run tauri build
        if ($LASTEXITCODE -ne 0) { Stop-WithError "the build failed (exit $LASTEXITCODE)." }
    } finally { Pop-Location }
}

# DLL names a PE file imports (import table and delay-load table).
function Get-PeImports([string]$Path) {
    $b = [IO.File]::ReadAllBytes($Path)
    $pe = [BitConverter]::ToInt32($b, 0x3C)
    if ([BitConverter]::ToUInt32($b, $pe) -ne 0x4550) { throw "$Path is not a PE file" }
    $sections = [BitConverter]::ToUInt16($b, $pe + 6)
    $optSize = [BitConverter]::ToUInt16($b, $pe + 20)
    $opt = $pe + 24
    $dirs = if ([BitConverter]::ToUInt16($b, $opt) -eq 0x20B) { $opt + 112 } else { $opt + 96 }
    $secTable = $opt + $optSize
    $toOffset = {
        param([uint32]$rva)
        for ($i = 0; $i -lt $sections; $i++) {
            $s = $secTable + 40 * $i
            $va = [BitConverter]::ToUInt32($b, $s + 12)
            $size = [Math]::Max([BitConverter]::ToUInt32($b, $s + 8), [BitConverter]::ToUInt32($b, $s + 16))
            if ($rva -ge $va -and $rva -lt $va + $size) {
                return $rva - $va + [BitConverter]::ToUInt32($b, $s + 20)
            }
        }
        return -1
    }
    $readName = {
        param([uint32]$rva)
        $o = & $toOffset $rva
        $e = $o
        while ($b[$e] -ne 0) { $e++ }
        [Text.Encoding]::ASCII.GetString($b, $o, $e - $o)
    }
    $names = @()
    # Data directory 1: imports (20-byte descriptors, name at +12).
    # Data directory 13: delay imports (32-byte descriptors, name at +4).
    foreach ($d in @(@{ Index = 1; Size = 20; Name = 12 }, @{ Index = 13; Size = 32; Name = 4 })) {
        $rva = [BitConverter]::ToUInt32($b, $dirs + 8 * $d.Index)
        if ($rva -eq 0) { continue }
        $o = & $toOffset $rva
        while ($true) {
            $nameRva = [BitConverter]::ToUInt32($b, $o + $d.Name)
            if ($nameRva -eq 0) { break }
            $names += & $readName $nameRva
            $o += $d.Size
        }
    }
    $names | Sort-Object -Unique
}

$System32 = Join-Path $env:SystemRoot 'System32'
$failed = $false
foreach ($exe in @($App, $Helper, $Reader) + $ToolExes) {
    if (-not (Test-Path -LiteralPath $exe)) { Stop-WithError "$exe is missing." }
    $bad = @()
    foreach ($dll in (Get-PeImports $exe)) {
        $apiSet = $dll -like 'api-ms-win-*' -or $dll -like 'ext-ms-*'
        # A DLL Windows ships, not one a runtime installer adds.
        $redist = $dll -match '^(vcruntime|msvcp|concrt|vccorlib|ucrtbased)'
        if ($redist -or -not ($apiSet -or (Test-Path -LiteralPath (Join-Path $System32 $dll)))) { $bad += $dll }
    }
    if ($bad) {
        Write-Host "  FAIL  $(Split-Path -Leaf $exe) imports: $($bad -join ', ')" -ForegroundColor Red
        $failed = $true
    } else {
        Write-Host "  ok    $(Split-Path -Leaf $exe) imports only Windows' own DLLs" -ForegroundColor Green
    }
}

# Copied outside the repository, empty environment: finds its own helper.
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("fusabit-selfcheck-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    Copy-Item -LiteralPath $App, $Helper, $Reader -Destination $tmp
    New-Item -ItemType Directory -Path (Join-Path $tmp 'fs-tools') | Out-Null
    Copy-Item -LiteralPath $ToolExes -Destination (Join-Path $tmp 'fs-tools')
    $psi = New-Object Diagnostics.ProcessStartInfo (Join-Path $tmp 'fusabit-disks.exe'), '--self-check'
    $psi.UseShellExecute = $false
    $psi.EnvironmentVariables.Clear()
    $psi.EnvironmentVariables['SystemRoot'] = $env:SystemRoot
    $p = [Diagnostics.Process]::Start($psi)
    $p.WaitForExit()
    if ($p.ExitCode -eq 0) {
        Write-Host "  ok    the app finds its helper, reader service and file-system tools next to itself (self-check)" -ForegroundColor Green
    } else {
        Write-Host "  FAIL  self-check exit $($p.ExitCode)" -ForegroundColor Red
        $failed = $true
    }
} finally { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue }

# The reader service's program: built from this commit, and refuses to
# run outside the service control manager (it only says so).
$rv = [string](& $Reader --version)
$head = (& git -C $RepoRoot rev-parse --short=12 HEAD 2>$null | Out-String).Trim()
if ($rv -match "build $head\)") {
    Write-Host "  ok    $rv" -ForegroundColor Green
} else {
    Write-Host "  FAIL  the reader was not built from $head ($rv)" -ForegroundColor Red
    $failed = $true
}
$readerErr = Join-Path ([IO.Path]::GetTempPath()) ("fusabit-reader-check-" + [guid]::NewGuid() + ".txt")
$p = Start-Process -FilePath $Reader -NoNewWindow -Wait -PassThru -RedirectStandardError $readerErr
Remove-Item -LiteralPath $readerErr -ErrorAction SilentlyContinue
if ($p.ExitCode -eq 1) {
    Write-Host "  ok    fusabit-reader runs only as a service (exit 1 outside it)" -ForegroundColor Green
} else {
    Write-Host "  FAIL  fusabit-reader outside the service manager: exit $($p.ExitCode)" -ForegroundColor Red
    $failed = $true
}

# Windows: About loads and closes; closing the main window ends everything.
$psi = New-Object Diagnostics.ProcessStartInfo $App, '--window-test'
$psi.UseShellExecute = $false
$psi.RedirectStandardError = $true
$psi.EnvironmentVariables['FUSABIT_IMAGES_ONLY'] = '1'
$p = [Diagnostics.Process]::Start($psi)
$err = $p.StandardError.ReadToEndAsync()
if (-not $p.WaitForExit(90000)) {
    $p.Kill()
    Write-Host "  FAIL  window test: the app did not end within 90 s" -ForegroundColor Red
    $failed = $true
} elseif ($p.ExitCode -eq 0 -and $err.Result -match 'window-test: ok') {
    Write-Host "  ok    About loads and closes; closing the main window ends the app (window test)" -ForegroundColor Green
} else {
    Write-Host "  FAIL  window test exit $($p.ExitCode): $($err.Result.Trim())" -ForegroundColor Red
    $failed = $true
}

$setup = Get-ChildItem (Join-Path $Release 'bundle\nsis') -Filter '*-setup.exe' |
    Sort-Object LastWriteTime | Select-Object -Last 1
if (-not $setup) { Stop-WithError "no setup .exe in $Release\bundle\nsis." }
if ($failed) { Stop-WithError "the checks above failed." }
Write-Host ""
Write-Host "Setup:   $($setup.FullName)"
Write-Host "SHA-256: $((Get-FileHash -Algorithm SHA256 -LiteralPath $setup.FullName).Hash.ToLower())"
