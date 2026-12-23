<#
.SYNOPSIS
Snapshots the Go reference repository's testdata directories into tests/fixtures/go.

.DESCRIPTION
Copies every directory named "testdata" found under pkg/ and cmd/ of the Go
reference repository to tests/fixtures/go/<relative path>, excluding any file
whose path contains a "node_modules" segment. The destination directory is
rebuilt from scratch on every run so the snapshot is idempotent. The Go
repository is only read, never modified.

.PARAMETER GoRepo
Path to the nektos/act Go checkout. Defaults to ..\..\..\act relative to this
script (the sibling "act" directory next to the "prepare" folder).
#>
[CmdletBinding()]
param(
    [string]$GoRepo = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

try {
    # Compute the default here: Windows PowerShell 5.1 does not populate
    # $PSScriptRoot inside param() default expressions.
    if (-not $GoRepo) {
        $GoRepo = Join-Path $PSScriptRoot '..\..\..\act'
    }
    $repoRoot = [System.IO.Path]::GetFullPath($GoRepo)
    $repoRoot = $repoRoot.TrimEnd('\', '/')
    if (-not (Test-Path -LiteralPath $repoRoot -PathType Container)) {
        throw "Go repository not found: $repoRoot"
    }
    if (-not (Test-Path -LiteralPath (Join-Path $repoRoot '.git'))) {
        throw "Not a git checkout: $repoRoot"
    }

    $fixturesRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\tests\fixtures\go'))
    if (Test-Path -LiteralPath $fixturesRoot) {
        Remove-Item -LiteralPath $fixturesRoot -Recurse -Force
    }
    New-Item -ItemType Directory -Path $fixturesRoot -Force | Out-Null

    $separator = [System.IO.Path]::DirectorySeparatorChar
    $testdataDirs = New-Object 'System.Collections.Generic.List[string]'

    foreach ($top in @('pkg', 'cmd')) {
        $topDir = Join-Path $repoRoot $top
        if (-not (Test-Path -LiteralPath $topDir -PathType Container)) {
            continue
        }
        $found = Get-ChildItem -LiteralPath $topDir -Recurse -Directory -Force -Filter 'testdata' |
            Sort-Object -Property FullName
        foreach ($dir in $found) {
            # A testdata directory nested inside another testdata is already covered by its parent.
            $nested = $false
            foreach ($chosen in $testdataDirs) {
                if ($dir.FullName.StartsWith($chosen + $separator, [System.StringComparison]::OrdinalIgnoreCase)) {
                    $nested = $true
                    break
                }
            }
            if (-not $nested) {
                $testdataDirs.Add($dir.FullName)
            }
        }
    }

    if ($testdataDirs.Count -eq 0) {
        throw "No testdata directories found under pkg/ or cmd/ in $repoRoot"
    }

    $copiedFiles = 0
    $skippedNodeModules = 0
    foreach ($dir in $testdataDirs) {
        $files = Get-ChildItem -LiteralPath $dir -Recurse -File -Force
        foreach ($file in $files) {
            $relativeFile = $file.FullName.Substring($repoRoot.Length + 1)
            $segments = $relativeFile -split '[\\/]'
            if ($segments -contains 'node_modules') {
                $skippedNodeModules++
                continue
            }
            $target = Join-Path $fixturesRoot $relativeFile
            $targetParent = Split-Path -Parent $target
            if (-not (Test-Path -LiteralPath $targetParent -PathType Container)) {
                New-Item -ItemType Directory -Path $targetParent -Force | Out-Null
            }
            Copy-Item -LiteralPath $file.FullName -Destination $target -Force
            $copiedFiles++
        }
    }

    Write-Host ("Synced {0} testdata directories ({1} files) from {2}" -f $testdataDirs.Count, $copiedFiles, $repoRoot)
    Write-Host ("Fixtures root: {0}" -f $fixturesRoot)
    if ($skippedNodeModules -gt 0) {
        Write-Host ("Excluded {0} files under node_modules" -f $skippedNodeModules)
    }
    foreach ($dir in $testdataDirs) {
        $relativeDir = $dir.Substring($repoRoot.Length + 1)
        Write-Host ("  {0}" -f $relativeDir)
    }
    exit 0
} catch {
    [Console]::Error.WriteLine("ERROR: " + $_.Exception.Message)
    exit 1
}
