# Packages a release act.exe for Windows and verifies its CLI surface.
#
# Usage:
#   powershell -File .\scripts\package-release.ps1 -Binary target\release\act.exe `
#     -ExtraBinaries "act-scheduler=target\release\act-scheduler.exe;act-worker=target\release\act-worker.exe" `
#     -Version 0.2.91 -Os windows -Arch x86_64 -OutDir dist
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Binary,
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$Os,
    [Parameter(Mandatory = $true)][string]$Arch,
    [string]$OutDir = 'dist',
    [string]$ExtraBinaries = ''
)
$ErrorActionPreference = 'Stop'

if (-not (Test-Path -LiteralPath $Binary)) {
    Write-Output "FAIL: binary not found: $Binary"
    exit 1
}
if ($Os -ne 'windows') {
    Write-Output 'FAIL: package-release.ps1 packages windows archives only'
    exit 1
}

$versionOutput = (& $Binary --version | Out-String).Trim()
if ($versionOutput -cne "act version $Version") {
    Write-Output "FAIL: --version output '$versionOutput' does not match 'act version $Version'"
    exit 1
}
$null = & $Binary --help
if ($LASTEXITCODE -ne 0) {
    Write-Output 'FAIL: --help exited non-zero'
    exit 1
}
$options = & $Binary --list-options
if ($LASTEXITCODE -ne 0 -or (($options | Out-String) -notmatch '"name"')) {
    Write-Output 'FAIL: --list-options failed or returned unexpected output'
    exit 1
}

$extras = @()
foreach ($spec in ($ExtraBinaries -split ';')) {
    $spec = $spec.Trim()
    if ([string]::IsNullOrEmpty($spec)) { continue }
    $eq = $spec.IndexOf('=')
    if ($eq -le 0 -or $eq -eq ($spec.Length - 1)) {
        Write-Output "FAIL: -ExtraBinaries expects NAME=PATH entries separated by ';', got '$spec'"
        exit 2
    }
    $name = $spec.Substring(0, $eq)
    $path = $spec.Substring($eq + 1)
    if ($name -match '[\\/]' -or $name -eq '..' -or $name -eq 'act' -or $name -eq 'act.exe') {
        Write-Output "FAIL: invalid extra binary name '$name'"
        exit 2
    }
    if (-not (Test-Path -LiteralPath $path)) {
        Write-Output "FAIL: extra binary not found: $path"
        exit 1
    }
    $extras += [pscustomobject]@{ Name = $name; Path = $path }
}
foreach ($extra in $extras) {
    $extraVersion = (& $extra.Path --version | Out-String).Trim()
    if ($extraVersion -cne "$($extra.Name) $Version") {
        Write-Output "FAIL: $($extra.Name) --version output '$extraVersion' does not match '$($extra.Name) $Version'"
        exit 1
    }
    $null = & $extra.Path --help
    if ($LASTEXITCODE -ne 0) {
        Write-Output "FAIL: $($extra.Name) --help exited non-zero"
        exit 1
    }
}

New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$stageRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("act-package-" + [System.Guid]::NewGuid().ToString('N'))
$stageName = "act-$Version-$Os-$Arch"
$stageDir = Join-Path $stageRoot $stageName
New-Item -ItemType Directory -Path $stageDir -Force | Out-Null
Copy-Item -LiteralPath $Binary -Destination (Join-Path $stageDir 'act.exe')
foreach ($extra in $extras) {
    $destName = $extra.Name
    if ([System.IO.Path]::GetExtension($extra.Path) -ieq '.exe' -and -not $destName.EndsWith('.exe')) {
        $destName = "$destName.exe"
    }
    Copy-Item -LiteralPath $extra.Path -Destination (Join-Path $stageDir $destName)
}
$archiveName = "$stageName.zip"
$archivePath = Join-Path (Resolve-Path $OutDir).Path $archiveName
try {
    Compress-Archive -Path $stageDir -DestinationPath $archivePath -Force
    $hash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $line = "$hash  $archiveName`n"
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText("$archivePath.sha256", $line, $utf8NoBom)
    Write-Output $line.TrimEnd()
    $extraNames = ($extras | ForEach-Object { $_.Name }) -join ','
    Write-Output "PASS package $archiveName (version=$Version, binary=$versionOutput, extra=$extraNames)"
} finally {
    Remove-Item -LiteralPath $stageRoot -Recurse -Force -ErrorAction SilentlyContinue
}
