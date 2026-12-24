# Compares the Rust act CLI surface with the compatibility reference outputs.
# Checks --version (against the captured baseline), shared --list-options JSON
# fields, help coverage for every flag, and exit-code smoke checks. Flags added
# after 0.2.91 (remote storage and cache lifecycle) are additive and are not
# compared against the old oracle.
# Windows PowerShell 5.1 compatible.
[CmdletBinding()]
param(
    [string]$GoOracle = '',
    [string]$RustBinary = '',
    [string]$Baseline = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrEmpty($GoOracle)) {
    $GoOracle = Join-Path $root '.oracle\act-go-windows-amd64.exe'
}
if ([string]::IsNullOrEmpty($RustBinary)) {
    $RustBinary = Join-Path $root 'target\debug\act.exe'
}
if ([string]::IsNullOrEmpty($Baseline)) {
    $Baseline = Join-Path $root '.oracle\baseline\version-windows.txt'
}

if (-not (Test-Path -LiteralPath $GoOracle)) {
    Write-Output "FAIL: Go oracle not found at $GoOracle"
    exit 1
}
if (-not (Test-Path -LiteralPath $Baseline)) {
    Write-Output "FAIL: baseline not found at $Baseline"
    exit 1
}

function Invoke-Cli {
    param([string]$FilePath, [string[]]$Arguments)

    $escaped = @()
    foreach ($arg in $Arguments) {
        if ($arg -match '[\s"]') {
            $escaped += '"' + ($arg -replace '"', '\"') + '"'
        } else {
            $escaped += $arg
        }
    }
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $FilePath
    $psi.Arguments = ($escaped -join ' ')
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    $process = New-Object System.Diagnostics.Process
    $process.StartInfo = $psi
    [void]$process.Start()
    $stdout = $process.StandardOutput.ReadToEnd()
    $stderr = $process.StandardError.ReadToEnd()
    $process.WaitForExit()
    $code = $process.ExitCode
    $process.Dispose()
    return [pscustomobject]@{ ExitCode = $code; StdOut = $stdout; StdErr = $stderr }
}

function Get-Property {
    param($Object, [string]$Name)
    return $Object.PSObject.Properties[$Name].Value
}

Push-Location $root
try {
    Write-Output 'Building Rust act-cli...'
    & cargo build -p act-cli --quiet
    if ($LASTEXITCODE -ne 0) {
        Write-Output 'FAIL: cargo build -p act-cli failed'
        exit 1
    }
    if (-not (Test-Path -LiteralPath $RustBinary)) {
        Write-Output "FAIL: Rust binary not found at $RustBinary"
        exit 1
    }

    $failures = 0
    function Add-Failure {
        param([string]$Message)
        $script:failures++
        Write-Output "DIFF: $Message"
    }

    # --- --version ---
    $baselineText = [System.IO.File]::ReadAllText($Baseline, [System.Text.Encoding]::UTF8)
    $goVersion = Invoke-Cli -FilePath $GoOracle -Arguments @('--version')
    $rustVersion = Invoke-Cli -FilePath $RustBinary -Arguments @('--version')
    if ($rustVersion.ExitCode -ne 0) {
        Add-Failure "--version exited with $($rustVersion.ExitCode)"
    }
    if ($rustVersion.StdOut -cne $baselineText) {
        Add-Failure "--version output differs from baseline: rust=[$($rustVersion.StdOut -replace "`n", '\n')] baseline=[$($baselineText -replace "`n", '\n')]"
    }
    if ($goVersion.StdOut -cne $rustVersion.StdOut) {
        Add-Failure "--version output differs from Go oracle: go=[$($goVersion.StdOut -replace "`n", '\n')] rust=[$($rustVersion.StdOut -replace "`n", '\n')]"
    }
    if ($failures -eq 0) {
        Write-Output 'OK: --version matches baseline and Go oracle'
    }

    # --- --list-options ---
    $before = $failures
    $goList = Invoke-Cli -FilePath $GoOracle -Arguments @('--list-options')
    $rustList = Invoke-Cli -FilePath $RustBinary -Arguments @('--list-options')
    if ($rustList.ExitCode -ne 0) {
        Add-Failure "--list-options exited with $($rustList.ExitCode)"
    }
    $goJson = $goList.StdOut | ConvertFrom-Json
    $rustJson = $rustList.StdOut | ConvertFrom-Json
    $goItems = @{}
    foreach ($item in @($goJson)) { $goItems[[string](Get-Property $item 'name')] = $item }
    $rustItems = @{}
    foreach ($item in @($rustJson)) { $rustItems[[string](Get-Property $item 'name')] = $item }

    $allNames = New-Object System.Collections.Generic.SortedSet[string]
    foreach ($name in $goItems.Keys) { [void]$allNames.Add([string]$name) }
    foreach ($name in $rustItems.Keys) { [void]$allNames.Add([string]$name) }
    foreach ($name in $allNames) {
        if (-not $goItems.ContainsKey($name)) {
            # Additive flag introduced after the 0.2.91 baseline.
            continue
        }
        if (-not $rustItems.ContainsKey($name)) {
            Add-Failure "flag '$name' exists in Go oracle but not in rust --list-options"
            continue
        }
        $goItem = $goItems[$name]
        $rustItem = $rustItems[$name]
        foreach ($field in @('name', 'default', 'type', 'description')) {
            $goValue = [string](Get-Property $goItem $field)
            $rustValue = [string](Get-Property $rustItem $field)
            if ($goValue -cne $rustValue) {
                Add-Failure "flag '$name' field '$field' differs: go=[$goValue] rust=[$rustValue]"
            }
        }
    }
    if ($failures -eq $before) {
        Write-Output "OK: shared --list-options entries match Go oracle ($($goItems.Count) baseline options, $($rustItems.Count) total)"
    }

    # --- flag names and help surface ---
    $before = $failures
    $help = Invoke-Cli -FilePath $RustBinary -Arguments @('--help')
    if ($help.ExitCode -ne 0) {
        Add-Failure "--help exited with $($help.ExitCode)"
    }
    $shortHelp = Invoke-Cli -FilePath $RustBinary -Arguments @('-h')
    if ($shortHelp.ExitCode -ne 0) {
        Add-Failure "-h exited with $($shortHelp.ExitCode)"
    }
    foreach ($name in $allNames) {
        $pattern = '--' + [regex]::Escape($name) + '(?![A-Za-z0-9-])'
        if (-not [regex]::IsMatch($help.StdOut, $pattern)) {
            Add-Failure "flag '--$name' is missing from rust --help output"
        }
    }
    $unknown = Invoke-Cli -FilePath $RustBinary -Arguments @('--definitely-not-a-flag')
    if ($unknown.ExitCode -eq 0) {
        Add-Failure 'unknown flag exited 0'
    }
    $twoArgs = Invoke-Cli -FilePath $RustBinary -Arguments @('push', 'pull')
    if ($twoArgs.ExitCode -eq 0) {
        Add-Failure 'two positional arguments exited 0'
    }
    if ($failures -eq $before) {
        Write-Output 'OK: --help/-h list every flag; invalid flag and extra positional exit non-zero'
    }

    if ($failures -ne 0) {
        Write-Output "FAILED: $failures difference(s) found"
        exit 1
    }
    Write-Output 'SUCCESS: Rust CLI surface matches Go oracle for shared flags (additive flags allowed)'
    exit 0
}
finally {
    Pop-Location
}
