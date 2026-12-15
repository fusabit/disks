# Builds the file-system tools Fusabit Disks bundles on Windows, from
# pinned, checksummed sources, as x64 programs that link only Windows' own
# DLLs (statically linked C runtime parts, UCRT from Windows):
#
#   target\fs-tools\bin\newfs_hfs.exe   HFS+ (journaled) format
#   target\fs-tools\bin\fsck_hfs.exe    HFS+ check (-n) and repair (-y)
#
# Source: Apple's diskdev_cmds 540.1 as Debian's hfsprogs ships it
# (ported to Linux, "540.1.linux3"), with our Windows layers:
# third-party\windows\fusabit-dev.c (shared by every tool: device access
# limited to one partition's bytes, with a write-back cache of 1 MiB
# blocks) and third-party\windows\hfs\ (what POSIX calls Windows lacks). Compiler: llvm-mingw
# (clang, mingw-w64, UCRT), downloaded once into target\toolchains\.
#
# Needs no administrator rights and touches no disk. Run from the
# repository root:
#   powershell -ExecutionPolicy Bypass -File scripts\windows\build-fs-tools.ps1

#
# -Bench also builds newfs_hfs-bench.exe into target\fs-tools\bench\: the
# same tool, but a regular file is opened like a disk (unbuffered), so its
# speed on a file shows what a disk would see. Never bundled.

[CmdletBinding()]
param([switch]$Clean, [switch]$Bench)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$Target = Join-Path $Root 'target'
$Downloads = Join-Path $Target 'fs-tools-src'
$Work = Join-Path $Target 'fs-tools-build'
$Bin = Join-Path $Target 'fs-tools\bin'
$Shared = Join-Path $Root 'third-party\windows'
$Layer = Join-Path $Shared 'hfs'

$Toolchain = @{
    Name = 'llvm-mingw-20261202-ucrt-x86_64'
    Url = 'https://github.com/mstorsjo/llvm-mingw/releases/download/20261202/llvm-mingw-20261202-ucrt-x86_64.zip'
    Sha256 = '89853ceeae5863c9e69b13576d0da910b586aff5b250a3a4c2951cd71b497158'
}
$Hfs = @{
    Name = 'diskdev_cmds-540.1.linux3'
    Url = 'https://deb.debian.org/debian/pool/main/h/hfsprogs/hfsprogs_540.1.linux3.orig.tar.gz'
    Sha256 = 'b01b203a97f9a3bf36a027c13ddfc59292730552e62722d690d33bd5c24f5497'
}

$Tar = Join-Path $env:SystemRoot 'System32\tar.exe'

function Get-Pinned([hashtable]$What, [string]$File) {
    $path = Join-Path $Downloads $File
    if (-not (Test-Path $path)) {
        Write-Host "Downloading $($What.Url)"
        $part = "$path.part"
        Invoke-WebRequest -UseBasicParsing -Uri $What.Url -OutFile $part
        Move-Item -Force $part $path
    }
    $sum = (Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant()
    if ($sum -ne $What.Sha256) {
        Remove-Item -Force $path
        throw "Checksum mismatch for $File (got $sum). The file was deleted."
    }
    $path
}

New-Item -ItemType Directory -Force $Downloads, $Bin, (Join-Path $Target 'toolchains') | Out-Null
$ProgressPreference = 'SilentlyContinue'

# Toolchain
$tc = Join-Path $Target "toolchains\$($Toolchain.Name)"
if (-not (Test-Path (Join-Path $tc 'bin\clang.exe'))) {
    $zip = Get-Pinned $Toolchain "$($Toolchain.Name).zip"
    Write-Host "Unpacking $($Toolchain.Name)"
    & $Tar -xf $zip -C (Join-Path $Target 'toolchains')
    if ($LASTEXITCODE -ne 0) { throw "could not unpack $zip" }
}
$Cc = Join-Path $tc 'bin\x86_64-w64-mingw32-clang.exe'
$Ar = Join-Path $tc 'bin\llvm-ar.exe'
$Objdump = Join-Path $tc 'bin\llvm-objdump.exe'

# Sources: unpacked fresh every time, then our Windows layer applied.
$tgz = Get-Pinned $Hfs 'hfsprogs_540.1.linux3.orig.tar.gz'
if (Test-Path $Work) { Remove-Item -Recurse -Force $Work }
New-Item -ItemType Directory -Force $Work | Out-Null
& $Tar -xzf $tgz -C $Work
if ($LASTEXITCODE -ne 0) { throw "could not unpack $tgz" }
$Src = Join-Path $Work $Hfs.Name
$patch = Join-Path $Root 'third-party\patches\hfsprogs-540.1-windows.patch'
# Outside any repository: inside this one (where target\ is ignored) git
# apply would skip every file without a word.
$env:GIT_CEILING_DIRECTORIES = $Work
& git -C $Src apply --whitespace=nowarn $patch
if ($LASTEXITCODE -ne 0) { throw "could not apply $patch" }
Remove-Item Env:GIT_CEILING_DIRECTORIES
if (-not (Select-String -Quiet -SimpleMatch '_WIN32' (Join-Path $Src 'fsck_hfs.tproj\utilities.c'))) {
    throw "$patch was not applied"
}

$Common = @(
    '-O2', '-g0', '-fblocks', '-std=gnu99',
    '-Wno-everything',
    '-D_FILE_OFFSET_BITS=64', '-DLINUX=1', '-DBSD=1', '-DDEBUG_BUILD=0',
    # Windows PowerShell 5.1 drops bare inner quotes: escaped for clang.
    '-DVERSION=\"540.1.linux3+fusabit\"',
    '-D__USE_MINGW_ANSI_STDIO=1',
    '-I', $Layer, '-I', (Join-Path $Layer 'include'),
    '-I', (Join-Path $Src 'BlocksRunTime'), '-I', (Join-Path $Src 'include'),
    '-include', (Join-Path $Layer 'fusabit-win.h')
)

function Invoke-Cc([string[]]$Arguments) {
    & $Cc @Arguments
    if ($LASTEXITCODE -ne 0) { throw "clang failed: $($Arguments -join ' ')" }
}

function Build-Objects([string]$Dir, [string[]]$Files, [string]$Into) {
    New-Item -ItemType Directory -Force $Into | Out-Null
    foreach ($f in $Files) {
        $obj = Join-Path $Into ([IO.Path]::GetFileNameWithoutExtension($f) + '.o')
        Invoke-Cc ($Common + @('-c', (Join-Path $Dir $f), '-o', $obj))
        $obj
    }
}

$obj = Join-Path $Work 'obj'
$layerObjs = @(Build-Objects $Layer @('fusabit-win.c') (Join-Path $obj 'layer')) +
    @(Build-Objects $Shared @('fusabit-dev.c') (Join-Path $obj 'layer'))
$blocks = Build-Objects (Join-Path $Src 'BlocksRunTime') @('data.c', 'runtime.c') (Join-Path $obj 'blocks')

$newfs = Build-Objects (Join-Path $Src 'newfs_hfs.tproj') @('hfs_endian.c', 'makehfs.c', 'newfs_hfs.c') (Join-Path $obj 'newfs')
Invoke-Cc (@('-static', '-o', (Join-Path $Bin 'newfs_hfs.exe')) + $newfs + $layerObjs + @('-lbcrypt'))

if ($Bench) {
    $benchDir = Join-Path $Target 'fs-tools\bench'
    New-Item -ItemType Directory -Force $benchDir | Out-Null
    $benchObj = Join-Path $obj 'bench\fusabit-dev.o'
    New-Item -ItemType Directory -Force (Split-Path $benchObj) | Out-Null
    Invoke-Cc ($Common + @('-DFUS_TEST_UNBUFFERED_FILES', '-c', (Join-Path $Shared 'fusabit-dev.c'), '-o', $benchObj))
    $benchLayer = @($layerObjs | Where-Object { $_ -notmatch 'fusabit-dev\.o$' }) + @($benchObj)
    Invoke-Cc (@('-static', '-o', (Join-Path $benchDir 'newfs_hfs-bench.exe')) + $newfs + $benchLayer + @('-lbcrypt'))
}

$dfaDir = Join-Path $Src 'fsck_hfs.tproj\dfalib'
# The files the Linux build compiles (dfalib/Makefile.lnx).
$dfaFiles = @('hfs_endian.c', 'BlockCache.c', 'BTree.c', 'BTreeAllocate.c', 'BTreeMiscOps.c',
    'BTreeNodeOps.c', 'BTreeScanner.c', 'BTreeTreeOps.c', 'CatalogCheck.c', 'HardLinkCheck.c',
    'SBTree.c', 'SControl.c', 'SVerify1.c', 'SVerify2.c', 'SRepair.c', 'dirhardlink.c',
    'SRebuildBTree.c', 'SUtils.c', 'SKeyCompare.c', 'SDevice.c', 'SExtents.c', 'SAllocate.c',
    'SCatalog.c', 'SStubs.c', 'VolumeBitmapCheck.c')
$dfa = Build-Objects $dfaDir $dfaFiles (Join-Path $obj 'dfa')
$fsck = Build-Objects (Join-Path $Src 'fsck_hfs.tproj') @(
    'fsck_hfs.c', 'utilities.c', 'cache.c', 'fsck_messages.c', 'fsck_debug.c',
    'fsck_hfs_strings.c', 'fsck_strings.c') (Join-Path $obj 'fsck')
Invoke-Cc (@('-static', '-o', (Join-Path $Bin 'fsck_hfs.exe')) + $fsck + $dfa + $blocks + $layerObjs + @('-lbcrypt', '-lpthread'))

# The shared device layer, tested on a scratch file (never a disk):
# random reads and writes through its cache must match a copy in memory,
# nothing outside the range may change, an unclosed write survives exit.
$testExe = Join-Path $obj 'fusabit-dev-test.exe'
Invoke-Cc @('-O2', '-std=gnu99', '-D_FILE_OFFSET_BITS=64', '-D__USE_MINGW_ANSI_STDIO=1',
    '-include', (Join-Path $Shared 'fusabit-dev.h'),
    (Join-Path $Shared 'tests\fusabit-dev-test.c'), (Join-Path $Shared 'fusabit-dev.c'), '-o', $testExe)
$testImg = Join-Path $Work 'fusabit-dev-test.img'
& $testExe $testImg
if ($LASTEXITCODE -ne 0) { throw 'the device layer test failed' }
Remove-Item -Force $testImg

# Only Windows' own DLLs.
$allowed = '^(kernel32|bcrypt|advapi32|ntdll|api-ms-win-crt-[a-z0-9-]+|ucrtbase)\.dll$'
foreach ($exe in 'newfs_hfs.exe', 'fsck_hfs.exe') {
    $path = Join-Path $Bin $exe
    $dlls = & $Objdump -p $path | Select-String 'DLL Name: (.+)$' | ForEach-Object { $_.Matches[0].Groups[1].Value.Trim() }
    foreach ($d in $dlls) {
        if ($d.ToLowerInvariant() -notmatch $allowed) { throw "$exe imports $d, which is not part of Windows" }
    }
    $sum = (Get-FileHash -Algorithm SHA256 $path).Hash.ToLowerInvariant()
    Write-Host "$path  $sum"
}

# Each tool must start (prints its usage, touches nothing).
foreach ($exe in 'newfs_hfs.exe', 'fsck_hfs.exe') {
    # Usage goes to stderr, which must not stop this script.
    $ErrorActionPreference = 'Continue'
    $out = & (Join-Path $Bin $exe) 2>&1 | Out-String
    $ErrorActionPreference = 'Stop'
    if ($out -notmatch 'usage') { throw "$exe did not start: $out" }
}
Write-Host 'Done. Licences: third-party\NOTICES.md (APSL 2.0, BlocksRuntime MIT).'
