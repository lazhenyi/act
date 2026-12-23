<#
.SYNOPSIS
Builds the reference act binaries and captures baseline outputs.

.DESCRIPTION
Verifies that the source repository is at the expected commit with a clean
working tree (unless -AllowDifferentCommit / -AllowDirty is given),
cross-compiles the Windows and Linux amd64 binaries of act with
main.version=0.2.91, writes BUILD-INFO.txt, and captures --version / --help
baselines. The Linux binary is executed inside WSL as user act-verify. The
source repository is only read.

.PARAMETER GoRepo
Path to the source checkout. Defaults to ..\..\..\act relative to this
script.

.PARAMETER OutDir
Directory for the binaries, BUILD-INFO.txt, and baseline/. Defaults to the
repository-level hidden output directory next to the script's parent (ignored by git).

.PARAMETER AllowDifferentCommit
Build even when the source repository HEAD differs from the expected commit.

.PARAMETER AllowDirty
Build even when the source repository working tree has uncommitted changes.
#>
[CmdletBinding()]
param(
    [string]$GoRepo = '',
    [string]$OutDir = '',
    [switch]$AllowDifferentCommit,
    [switch]$AllowDirty
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ExpectedShortCommit = '9ae6f10'
$ActVersion = '0.2.91'
$WslUser = 'act-verify'
$Ldflags = "-X main.version=$ActVersion"

function Invoke-Native {
    param(
        [string]$FilePath,
        [string[]]$Arguments,
        [string]$WorkingDirectory = ''
    )
    $errFile = [System.IO.Path]::GetTempFileName()
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $pushed = $false
    try {
        if ($WorkingDirectory) {
            Push-Location -LiteralPath $WorkingDirectory
            $pushed = $true
        }
        $output = & $FilePath @Arguments 2> $errFile
        $code = $LASTEXITCODE
    } finally {
        if ($pushed) {
            Pop-Location
        }
        $ErrorActionPreference = $previous
    }
    $stdout = @($output | ForEach-Object { $_.ToString() })
    $stderr = @()
    if (Test-Path -LiteralPath $errFile) {
        $stderr = @(Get-Content -LiteralPath $errFile -ErrorAction SilentlyContinue)
        Remove-Item -LiteralPath $errFile -Force -ErrorAction SilentlyContinue
    }
    [pscustomobject]@{
        ExitCode = $code
        StdOut = $stdout
        StdErr = $stderr
    }
}

function Invoke-Git {
    param(
        [string]$Repository,
        [string[]]$Arguments
    )
    $result = Invoke-Native -FilePath 'git' -Arguments (@('-C', $Repository) + $Arguments)
    if ($result.ExitCode -ne 0) {
        throw ("git {0} failed with exit code {1}: {2}" -f ($Arguments -join ' '), $result.ExitCode, ($result.StdErr -join ' '))
    }
    return $result.StdOut
}

function Write-Utf8File {
    param(
        [string]$Path,
        [string]$Content
    )
    $encoding = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $encoding)
}

function ConvertTo-WslPath {
    param([string]$WindowsPath)
    $full = [System.IO.Path]::GetFullPath($WindowsPath)
    if ($full -notmatch '^([A-Za-z]):\\(.*)$') {
        throw "Cannot translate path to a WSL mount path: $full"
    }
    $drive = $Matches[1].ToLowerInvariant()
    $rest = $Matches[2].Replace('\', '/')
    return "/mnt/$drive/$rest"
}

try {
    # Compute defaults here: Windows PowerShell 5.1 does not populate
    # $PSScriptRoot inside param() default expressions.
    if (-not $GoRepo) {
        $GoRepo = Join-Path $PSScriptRoot '..\..\..\act'
    }
    if (-not $OutDir) {
        $OutDir = Join-Path $PSScriptRoot '..\.oracle'
    }
    $repoRoot = [System.IO.Path]::GetFullPath($GoRepo).TrimEnd('\', '/')
    if (-not (Test-Path -LiteralPath (Join-Path $repoRoot '.git'))) {
        throw "Not a git checkout: $repoRoot"
    }
    $outRoot = [System.IO.Path]::GetFullPath($OutDir)
    $baselineDir = Join-Path $outRoot 'baseline'

    # --- Verify the source checkout ---
    $expectedCommit = (@(Invoke-Git -Repository $repoRoot -Arguments @('rev-parse', "$ExpectedShortCommit^{commit}"))[0]).Trim()
    $headCommit = (@(Invoke-Git -Repository $repoRoot -Arguments @('rev-parse', 'HEAD'))[0]).Trim()
    if ($headCommit -ne $expectedCommit) {
        if ($AllowDifferentCommit) {
            Write-Warning ("Go repository HEAD {0} differs from expected {1} ({2}); continuing because -AllowDifferentCommit was set." -f $headCommit, $ExpectedShortCommit, $expectedCommit)
        } else {
            throw ("Go repository HEAD is {0}, expected {1} ({2}). Pass -AllowDifferentCommit to override." -f $headCommit, $ExpectedShortCommit, $expectedCommit)
        }
    }

    $porcelain = @(Invoke-Git -Repository $repoRoot -Arguments @('status', '--porcelain'))
    $isDirty = $porcelain.Count -gt 0
    if ($isDirty) {
        if ($AllowDirty) {
            Write-Warning "Go repository working tree is dirty; continuing because -AllowDirty was set."
        } else {
            throw "Go repository working tree is dirty. Pass -AllowDirty to override."
        }
    }

    $goVersionResult = Invoke-Native -FilePath 'go' -Arguments @('version')
    if ($goVersionResult.ExitCode -ne 0) {
        throw ("go version failed: {0}" -f ($goVersionResult.StdErr -join ' '))
    }
    $goVersion = ($goVersionResult.StdOut -join ' ').Trim()

    New-Item -ItemType Directory -Path $baselineDir -Force | Out-Null

    $windowsExe = Join-Path $outRoot 'act-go-windows-amd64.exe'
    $linuxBin = Join-Path $outRoot 'act-go-linux-amd64'

    # --- Cross-compile ---
    $savedEnv = @{
        GOOS = $env:GOOS
        GOARCH = $env:GOARCH
        CGO_ENABLED = $env:CGO_ENABLED
    }
    try {
        $env:GOOS = 'windows'
        $env:GOARCH = 'amd64'
        $env:CGO_ENABLED = '0'
        $winBuild = Invoke-Native -FilePath 'go' -Arguments @('build', '-trimpath', '-ldflags', $Ldflags, '-o', $windowsExe, '.') -WorkingDirectory $repoRoot
        if ($winBuild.ExitCode -ne 0) {
            throw ("Windows oracle build failed with exit code {0}: {1}" -f $winBuild.ExitCode, (($winBuild.StdErr + $winBuild.StdOut) -join [Environment]::NewLine))
        }

        $env:GOOS = 'linux'
        $env:GOARCH = 'amd64'
        $env:CGO_ENABLED = '0'
        $linuxBuild = Invoke-Native -FilePath 'go' -Arguments @('build', '-trimpath', '-ldflags', $Ldflags, '-o', $linuxBin, '.') -WorkingDirectory $repoRoot
        if ($linuxBuild.ExitCode -ne 0) {
            throw ("Linux oracle build failed with exit code {0}: {1}" -f $linuxBuild.ExitCode, (($linuxBuild.StdErr + $linuxBuild.StdOut) -join [Environment]::NewLine))
        }
    } finally {
        foreach ($name in @('GOOS', 'GOARCH', 'CGO_ENABLED')) {
            $value = $savedEnv[$name]
            if ($null -eq $value) {
                Remove-Item -Path "Env:$name" -ErrorAction SilentlyContinue
            } else {
                Set-Item -Path "Env:$name" -Value $value
            }
        }
    }

    # --- Capture Windows baselines ---
    $winVersion = Invoke-Native -FilePath $windowsExe -Arguments @('--version')
    if ($winVersion.ExitCode -ne 0) {
        throw ("Windows oracle --version failed with exit code {0}: {1}" -f $winVersion.ExitCode, ($winVersion.StdErr -join ' '))
    }
    $winVersionText = (($winVersion.StdOut -join "`n").TrimEnd()) + "`n"
    if ($winVersionText -notmatch [regex]::Escape($ActVersion)) {
        throw ("Windows oracle --version did not mention {0}: {1}" -f $ActVersion, $winVersionText.Trim())
    }
    Write-Utf8File -Path (Join-Path $baselineDir 'version-windows.txt') -Content $winVersionText

    $winHelp = Invoke-Native -FilePath $windowsExe -Arguments @('--help')
    if ($winHelp.ExitCode -ne 0) {
        throw ("Windows oracle --help failed with exit code {0}: {1}" -f $winHelp.ExitCode, ($winHelp.StdErr -join ' '))
    }
    $winHelpText = (($winHelp.StdOut -join "`n").TrimEnd()) + "`n"
    Write-Utf8File -Path (Join-Path $baselineDir 'help-windows.txt') -Content $winHelpText

    # --- Run the Linux binary inside WSL as the verification user ---
    $wslLinuxBin = ConvertTo-WslPath -WindowsPath $linuxBin
    $linuxVersion = Invoke-Native -FilePath 'wsl.exe' -Arguments @('-u', 'root', '--', 'runuser', '-l', $WslUser, '-c', "$wslLinuxBin --version")
    if ($linuxVersion.ExitCode -ne 0) {
        throw ("Linux oracle --version failed in WSL with exit code {0}: {1}" -f $linuxVersion.ExitCode, ($linuxVersion.StdErr -join ' '))
    }
    $linuxVersionText = ((($linuxVersion.StdOut -join "`n").TrimEnd())) + "`n"
    if ($linuxVersionText -notmatch [regex]::Escape($ActVersion)) {
        throw ("Linux oracle --version did not mention {0}: {1}" -f $ActVersion, $linuxVersionText.Trim())
    }
    Write-Utf8File -Path (Join-Path $baselineDir 'version-linux.txt') -Content $linuxVersionText

    # --- Build info ---
    $builtAt = [DateTime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ssZ')
    $buildInfo = @"
act Go oracle build
===================
source repository: $repoRoot
source commit: $headCommit
expected commit: $ExpectedShortCommit ($expectedCommit)
act version (ldflags main.version): $ActVersion
go toolchain: $goVersion
built at (UTC): $builtAt
allow different commit: $([bool]$AllowDifferentCommit)
allow dirty: $([bool]$AllowDirty)
working tree dirty at build: $isDirty

build commands (CGO_ENABLED=0, GOARCH=amd64, run from the source repository root):
  GOOS=windows go build -trimpath -ldflags "$Ldflags" -o act-go-windows-amd64.exe .
  GOOS=linux go build -trimpath -ldflags "$Ldflags" -o act-go-linux-amd64 .

artifacts:
  act-go-windows-amd64.exe
  act-go-linux-amd64
  baseline/version-windows.txt
  baseline/help-windows.txt
  baseline/version-linux.txt
"@
    Write-Utf8File -Path (Join-Path $outRoot 'BUILD-INFO.txt') -Content ($buildInfo.Replace("`r`n", "`n").TrimEnd() + "`n")

    Write-Host ("Oracle built at {0}" -f $outRoot)
    Write-Host ("Source commit: {0}" -f $headCommit)
    Write-Host ("Windows version: {0}" -f $winVersionText.Trim())
    Write-Host ("Linux version (WSL {0}): {1}" -f $WslUser, $linuxVersionText.Trim())
    exit 0
} catch {
    [Console]::Error.WriteLine("ERROR: " + $_.Exception.Message)
    exit 1
}
