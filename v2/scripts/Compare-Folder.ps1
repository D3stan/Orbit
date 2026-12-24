#requires -Version 5.1
<#
.SYNOPSIS
Compare Standard scans of one generated folder as a regular user (.NET 9 SDK required).
.DESCRIPTION
Builds the v1 runner, then times both Release processes from launch through exit,
including scan, fresh index and JSON summary. Setup, validation and cleanup are
excluded. Filesystem caches are not flushed. Output is JSON in execution order.
.EXAMPLE
.\v2\scripts\Compare-Folder.ps1 -Files 20000 -Iterations 4 -RustPath .\dist\Orbit-v2\orbit-cli.exe
#>
[CmdletBinding()]
param(
    [ValidateRange(2, 20000)] [int] $Files = 10000,
    [ValidateRange(1, 10)] [int] $Iterations = 4,
    [string] $RustPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$RustPath) { $RustPath = Join-Path $PSScriptRoot '..\target\release\orbit-cli.exe' }
$user = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($user.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run this benchmark in a non-elevated PowerShell session.'
}
$cli = Get-Item -LiteralPath $RustPath
if ($cli.PSIsContainer -or $cli.Name -ne 'orbit-cli.exe') { throw 'Expected orbit-cli.exe.' }
$project = Join-Path $PSScriptRoot 'folder-bench\FolderBench.csproj'
$artifacts = Join-Path $PSScriptRoot 'folder-bench\bin\artifacts'
$build = & dotnet build $project -c Release --artifacts-path $artifacts --nologo
if ($LASTEXITCODE -ne 0) { throw ($build -join "`n") }
$runner = Join-Path $artifacts 'bin\FolderBench\release\FolderBench.exe'

function Measure-Scan([string] $Engine, [int] $Iteration) {
    $index = [IO.Directory]::CreateDirectory((Join-Path $sandbox "$Engine-$Iteration"))
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $sandbox
    $start.RedirectStandardOutput = $true
    $start.StandardOutputEncoding = [Text.Encoding]::UTF8
    if ($Engine -eq 'CSharp') {
        $start.FileName = $runner
        $start.Arguments = $id
        $start.EnvironmentVariables['ORBIT_INDEX_DIR'] = $index.FullName
    } else {
        $start.FileName = $cli.FullName
        $start.Arguments = "scan `"$fixture`""
        $start.EnvironmentVariables['ORBIT_V2_INDEX_DIR'] = $index.FullName
    }

    $timer = [Diagnostics.Stopwatch]::StartNew()
    $process = [Diagnostics.Process]::Start($start)
    try {
        $output = $process.StandardOutput.ReadToEndAsync()
        if (-not $process.WaitForExit(120000)) { throw "$Engine scan timed out." }
        $timer.Stop()
        if ($process.ExitCode -ne 0) { throw "$Engine failed (exit $($process.ExitCode))." }
        $summary = ConvertFrom-Json -InputObject $output.Result
    } finally {
        if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
        $process.Dispose()
    }
    if ($summary.volume -ne $fixture -or $summary.journal -ne $false -or $summary.skipped -ne 0 -or
        $summary.files -ne $Files -or $summary.bytes -ne $Files * $payload.Length -or
        $null -eq $summary.allocated -or $summary.allocated -lt 0) {
        throw "Unexpected $Engine summary in iteration ${Iteration}: $($output.Result)"
    }
    [pscustomobject]@{ Engine = $Engine; Iteration = $Iteration; Ms = $timer.Elapsed.TotalMilliseconds
        Files = $summary.files; Bytes = $summary.bytes; Allocated = $summary.allocated; Skipped = $summary.skipped }
}

function Get-Median([double[]] $Values) {
    [array]::Sort($Values)
    $middle = $Values.Length -shr 1
    if ($Values.Length % 2) { return $Values[$middle] }
    return ($Values[$middle - 1] + $Values[$middle]) / 2
}

$id = [guid]::NewGuid().ToString('N')
$parent = [IO.Directory]::CreateDirectory((Join-Path $env:TEMP 'opencode'))
if ($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Expected a local temporary directory.' }
$sandbox = (New-Item -ItemType Directory -Path (Join-Path $parent.FullName "orbit-folder-$id")).FullName
try {
    $fixture = Join-Path $sandbox 'fixture'
    $payload = [byte[]]::new(2048)
    $folders = for ($i = 0; $i -lt [Math]::Min(64, $Files); $i++) {
        [IO.Directory]::CreateDirectory((Join-Path $fixture "folder-$i")).FullName
    }
    for ($i = 0; $i -lt $Files; $i++) {
        $path = [IO.Path]::Combine($folders[$i % $folders.Count], "file-$i.bin")
        [IO.File]::WriteAllBytes($path, $payload)
    }
    $runs = for ($i = 1; $i -le $Iterations; $i++) {
        $order = if ($i % 2) { 'CSharp', 'Rust' } else { 'Rust', 'CSharp' }
        foreach ($engine in $order) { Measure-Scan $engine $i }
    }
    if (@($runs.Allocated | Sort-Object -Unique).Count -ne 1) { throw 'Allocated byte totals disagree.' }
    [ordered]@{
        Files = $Files; Folders = $folders.Count; BytesPerFile = $payload.Length; Iterations = $Iterations
        RustPath = $cli.FullName; Runs = $runs
        MedianMs = [ordered]@{
            CSharp = Get-Median ($runs | Where-Object Engine -eq CSharp).Ms
            Rust = Get-Median ($runs | Where-Object Engine -eq Rust).Ms
        }
    } | ConvertTo-Json -Depth 4
} finally {
    [IO.Directory]::Delete($sandbox, $true)
}
