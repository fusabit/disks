<#
.SYNOPSIS
Detaches and deletes the test VHDX made by make-test-vhd.ps1.

.DESCRIPTION
Run it in PowerShell opened with "Run as administrator" (detaching a VHD
needs administrator rights). Touches only scratch\fusabit-test.vhdx.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File scripts\windows\remove-test-vhd.ps1
#>

. (Join-Path $PSScriptRoot 'test-vhd-common.ps1')

if (-not (Test-Path -LiteralPath $Vhd)) {
    Write-Host "No test VHD ($Vhd): nothing to do."
    exit 0
}

Assert-Elevated

$disk = Get-TestDisk
if ($disk) {
    Assert-TestDisk ([int]$disk.Number)
    Write-Host "Detaching disk $($disk.Number) ($Vhd)..."
    Dismount-DiskImage -ImagePath $Vhd | Out-Null
}

Write-Host "Deleting $Vhd..."
Remove-Item -LiteralPath $Vhd
Write-Host 'Done.'
