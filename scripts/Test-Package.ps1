#requires -Version 5.1
# After Publish.ps1: .\scripts\Test-Package.ps1 [-BinDir .\dist\Orbit] [-ZipPath .\dist\Orbit.zip]
[CmdletBinding()]
param(
    [string]$BinDir,
    [string]$ZipPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$BinDir) { $BinDir = Join-Path $PSScriptRoot '..\dist\Orbit' }
$user = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($user.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this smoke test in a non-elevated PowerShell session.'
}

function Assert-True([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

$BinDir = (Get-Item -LiteralPath $BinDir).FullName
$cli = Join-Path $BinDir 'orbit-cli.exe'
$example = 'opencode.mcp.example.json'
$portableCommand = 'C:\Orbit\orbit-mcp.exe'
$required = 'orbit-desktop.exe', 'orbit-reader.exe', 'orbit-cli.exe', 'orbit-mcp.exe', 'README.md', $example

function Test-Example([string]$Json, [string[]]$Commands) {
    $config = ConvertFrom-Json -InputObject $Json
    $servers = $config.mcp.servers
    $orbit = $servers.orbit
    Assert-True (@($servers.PSObject.Properties).Count -eq 1 -and @($orbit.PSObject.Properties).Count -eq 3 -and
        $orbit.type -ceq 'local' -and
        $orbit.protocol -ceq 'legacy' -and $orbit.command -is [array] -and $orbit.command.Count -eq 1 -and
        $orbit.command[0] -is [string] -and $Commands -contains $orbit.command[0]) `
        "$example must launch only orbit-mcp.exe without any shares or flags."
}

Assert-True ([IO.Directory]::GetFileSystemEntries($BinDir).Count -eq $required.Count) 'Unexpected package entry count.'
foreach ($name in $required) {
    $path = Join-Path $BinDir $name
    Assert-True ([IO.File]::Exists($path) -and (Get-Item -LiteralPath $path).Length -gt 0) "Missing or empty: $path"
}
$guide = Join-Path $PSScriptRoot '..\docs\GUIDE.md'
Assert-True ((Get-FileHash -LiteralPath (Join-Path $BinDir 'README.md')).Hash -eq (Get-FileHash -LiteralPath $guide).Hash) `
    'Packaged README.md differs from docs\GUIDE.md.'
Test-Example ([IO.File]::ReadAllText((Join-Path $BinDir $example))) @((Join-Path $BinDir 'orbit-mcp.exe'), $portableCommand)
if ($ZipPath) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead((Get-Item -LiteralPath $ZipPath).FullName)
    try {
        Assert-True ($zip.Entries.Count -eq $required.Count) 'Unexpected ZIP entry count.'
        foreach ($name in $required) {
            $entry = $zip.GetEntry($name)
            Assert-True ($null -ne $entry) "Missing ZIP entry: $name"
            $stream = $entry.Open()
            try {
                if ($name -eq $example) {
                    # Publish substitutes a portable path for the local build directory.
                    $reader = [IO.StreamReader]::new($stream)
                    try { Test-Example $reader.ReadToEnd() $portableCommand }
                    finally { $reader.Dispose() }
                } else {
                    $hash = (Get-FileHash -LiteralPath (Join-Path $BinDir $name) -Algorithm SHA256).Hash
                    Assert-True ((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -eq $hash) "ZIP differs: $name"
                }
            }
            finally { $stream.Dispose() }
        }
    }
    finally { $zip.Dispose() }
    Write-Host 'PASS ZIP: exact file list, matching executable and README hashes, portable MCP example.'
}

$sandbox = Join-Path ([IO.Path]::GetTempPath()) "opencode\orbit-package-$([guid]::NewGuid().ToString('N'))"
$volume = Join-Path $sandbox 'Test files'
$index = Join-Path $sandbox 'index'

function Test-ReaderPair([string]$Directory, [int]$Expected) {
    # This mode exits before Tauri starts. Never request elevation or launch a webview.
    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $Directory 'orbit-desktop.exe'), '--verify-reader')
    $start.WorkingDirectory = $Directory
    $start.UseShellExecute = $false
    $start.EnvironmentVariables['ORBIT_STORE_DIR'] = $index
    $process = [Diagnostics.Process]::Start($start)
    try {
        Assert-True ($process.WaitForExit(10000)) 'Desktop pairing check timed out.'
        Assert-True ($process.ExitCode -eq $Expected) "Unexpected pairing result in $Directory (exit $($process.ExitCode))."
        Assert-True (-not [IO.Directory]::Exists($index)) 'Pairing created an index directory.'
    }
    finally {
        if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
        $process.Dispose()
    }
}

function Invoke-Cli([string]$Command, [string]$Options) {
    $start = [Diagnostics.ProcessStartInfo]::new($cli, $Command)
    if ($Command -ne 'volumes') { $start.Arguments += " `"$volume`" $Options" }
    $start.WorkingDirectory = $sandbox
    $start.UseShellExecute = $false
    $start.EnvironmentVariables['ORBIT_STORE_DIR'] = $index
    $start.EnvironmentVariables['LOCALAPPDATA'] = $sandbox
    $start.RedirectStandardOutput = $true
    $start.StandardOutputEncoding = [Text.Encoding]::UTF8
    $process = [Diagnostics.Process]::Start($start)
    try {
        $output = $process.StandardOutput.ReadToEndAsync()
        Assert-True ($process.WaitForExit(30000)) "Timed out: $($start.Arguments)"
        Assert-True ($process.ExitCode -eq 0) "CLI failed ($($process.ExitCode)): $($start.Arguments)"
        # Keep empty and single-element arrays intact across PowerShell versions.
        $result = (ConvertFrom-Json -InputObject ('{"data":' + $output.Result + '}')).data
        if ($Command -in 'browse', 'find', 'tree', 'get') {
            foreach ($item in $result) {
                foreach ($key in 'id', 'parentId') {
                    Assert-True ($item.$key -is [string] -and $item.$key -cmatch '^[0-9]+$') "Expected decimal string $key from $Command"
                }
            }
        }
        return ,$result
    }
    finally {
        if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
        $process.Dispose()
    }
}

function Get-Fingerprint {
    foreach ($file in Get-ChildItem -LiteralPath $volume -File -Recurse -Force | Sort-Object FullName) {
        "$($file.FullName)|$($file.LastWriteTimeUtc.Ticks)|$((Get-FileHash -LiteralPath $file.FullName).Hash)"
    }
}

function Test-Scan {
    $before = Get-Fingerprint
    $files = @(Get-ChildItem -LiteralPath $volume -File -Recurse)
    $bytes = ($files | Measure-Object Length -Sum).Sum
    $scan = Invoke-Cli scan
    Assert-True ([IO.Directory]::GetFiles($index, '*.sqlite').Count -eq 1) 'Expected one isolated index.'
    $volumes = Invoke-Cli volumes
    Assert-True ($volumes.Count -eq 1) 'Expected only the fixture volume.'
    foreach ($summary in $scan, $volumes[0]) {
        Assert-True ($summary.volume -eq $volume -and $summary.files -eq $files.Count -and
            $summary.bytes -eq $bytes -and $summary.skipped -eq 0 -and -not $summary.journal) 'Incorrect standard scan summary.'
    }
    $tree = Invoke-Cli tree
    Assert-True ($tree.Count -eq $files.Count + 1) 'Unexpected tree size.'
    foreach ($file in $files) {
        $match = @($tree | Where-Object path -eq $file.FullName)
        Assert-True ($match.Count -eq 1 -and -not $match[0].isDirectory -and $match[0].bytes -eq $file.Length) "Wrong tree entry: $file"
    }
    $listing = Invoke-Cli browse
    $folder = $listing[0]
    Assert-True ($listing.Count -eq 2 -and $folder.isDirectory -and $folder.name -ceq 'Reports' -and
        $folder.parentId -eq '5' -and $folder.files -eq $files.Count - 1) 'Wrong root listing.'
    $nested = Invoke-Cli browse "--parent $($folder.id)"
    $hits = Invoke-Cli find 'report --files-only'
    Assert-True ($hits.Count -eq 1 -and $hits[0].parentId -eq $folder.id -and $hits[0].id -eq $nested[0].id) 'Wrong report search result.'
    $report = Invoke-Cli get $hits[0].id
    Assert-True ($report.path -eq $reportPath -and $report.bytes -eq 8192 -and $report.id -eq $hits[0].id) 'Wrong report lookup.'
    Assert-True (-not (Compare-Object $before (Get-Fingerprint))) 'CLI changed the fixture files.'
}

New-Item -ItemType Directory -Path $sandbox | Out-Null
try {
    Test-ReaderPair $BinDir 0
    [IO.File]::Copy((Join-Path $BinDir 'orbit-desktop.exe'), (Join-Path $sandbox 'orbit-desktop.exe'))
    Test-ReaderPair $sandbox 1
    [IO.File]::WriteAllText((Join-Path $sandbox 'orbit-reader.exe'), 'Wrong reader')
    Test-ReaderPair $sandbox 1
    Write-Host 'PASS Desktop verified the packaged reader and rejected missing and mismatched helpers.'
    [void][IO.Directory]::CreateDirectory((Join-Path $volume 'Reports'))
    $reportPath = Join-Path $volume 'Reports\Report one.bin'
    $old = Join-Path $volume 'old.bin'
    [IO.File]::WriteAllBytes($reportPath, [byte[]]::new(8192))
    [IO.File]::WriteAllBytes($old, [byte[]]::new(128))
    Test-Scan
    $growth = Invoke-Cli growth '--days 7'
    Assert-True ($growth.currentDay -gt 0 -and $growth.changes.Count -eq 0) 'Expected one daily snapshot.'

    [IO.File]::Delete($old)
    [IO.File]::WriteAllBytes((Join-Path $volume 'Reports\notes.bin'), [byte[]]::new(256))
    [IO.File]::WriteAllBytes((Join-Path $volume 'new.bin'), [byte[]]::new(64))
    Test-Scan
    Assert-True ((Invoke-Cli find 'old.bin').Count -eq 0) 'Deleted file survived rescan.'
    Write-Host 'PASS Orbit portable package: files, MCP example, standard scan, queries, rescan and source integrity.'
}
finally { Remove-Item -LiteralPath $sandbox -Recurse -Force }
