# Runs the Windows-only runner fixtures on the Windows host with the reference
# binary and the Rust act binary, using the same differential logic as
# scripts/fixture-differential.sh (Python 3 required: `py` or `python`).
#
# Usage:
#   powershell -File .\scripts\fixture-differential-windows.ps1
[CmdletBinding()]
param(
    [string]$GoOracle = '',
    [string]$RustBinary = '',
    [string]$OutDir = '',
    [string]$Filter = 'windows-add-env,windows-add-env-powershell-5,windows-prepend-path,windows-prepend-path-powershell-5,windows-shell-cmd'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrEmpty($GoOracle)) {
    $GoOracle = Join-Path $root '.oracle\act-go-windows-amd64.exe'
}
if ([string]::IsNullOrEmpty($RustBinary)) {
    $RustBinary = Join-Path $root 'target\debug\act.exe'
}
if (-not (Test-Path -LiteralPath $GoOracle)) {
    Write-Output "FAIL: Go oracle not found at $GoOracle"
    exit 1
}
if (-not (Test-Path -LiteralPath $RustBinary)) {
    Write-Output "FAIL: Rust binary not found at $RustBinary"
    exit 1
}
$python = Get-Command py -ErrorAction SilentlyContinue
if ($null -ne $python) {
    $pythonExe = $python.Source
    $pythonArgs = @()
} else {
    $python = Get-Command python -ErrorAction SilentlyContinue
    if ($null -eq $python) {
        Write-Output 'FAIL: Python 3 is required to run the Windows fixture differential'
        exit 1
    }
    $pythonExe = $python.Source
    $pythonArgs = @()
}
$script = Join-Path $PSScriptRoot 'fixture_differential.py'
$argsList = @(
    $script,
    '--go-oracle', $GoOracle,
    '--rust-bin', $RustBinary,
    '--filter', $Filter,
    '--jobs', '1'
)
if (-not [string]::IsNullOrEmpty($OutDir)) {
    $argsList += @('--out-dir', $OutDir)
}
& $pythonExe @pythonArgs @argsList
exit $LASTEXITCODE
