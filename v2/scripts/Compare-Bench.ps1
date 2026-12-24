#requires -Version 5.1
<#
.SYNOPSIS
Compare the prebuilt C# and Rust Release benchmarks on synthetic records.
.DESCRIPTION
Runs each executable once per iteration, alternating which runs first.
Reports medians of the stages and sizes printed by the benchmarks. The stage
timers include per-operation database open and close, and exclude process startup.
.PARAMETER JsonPath
Write the paths, settings, individual measurements in run order, and medians
to this file after all runs pass. Times are in ms and sizes are in MiB.
.EXAMPLE
.\v2\scripts\Compare-Bench.ps1 -Records 1000000 -Iterations 4 -JsonPath .\bench.json
#>
[CmdletBinding()]
param(
    [ValidateRange(100000, 4000000)] [int] $Records = 100000,
    [ValidateRange(1, 2147483647)] [int] $Iterations = 3,
    [string] $CSharpPath,
    [string] $RustPath,
    [string] $JsonPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $CSharpPath) { $CSharpPath = Join-Path $PSScriptRoot '..\..\Bench\bin\Release\net9.0\Orbit.Bench.exe' }
if (-not $RustPath) { $RustPath = Join-Path $PSScriptRoot '..\target\release\orbit-bench.exe' }

function ConvertFrom-BenchNumber([string] $Value) {
    # C# prints localized N2/F2, Rust prints fixed .2. Both always include
    # two fractional digits, even if a grouping space changes on the console.
    if ($Value -notmatch '^[0-9]+(?:[^\w+-][0-9]+)*[^\w+-][0-9]{2}$') {
        throw "Unexpected benchmark number: '$Value'"
    }
    return [long]($Value -replace '\D', '') / 100.0
}

function ConvertFrom-BenchOutput([string] $Engine, [int] $Iteration, [string[]] $Lines) {
    $stages = if ($Engine -eq 'C#') {
        [ordered]@{
            ReplaceMs = 'IndexWriter.Replace (including generation)'
            UpdateMs  = 'IndexWriter.Update (100 files)'
            TreeMs    = 'Catalog.Tree (root)'
            BrowseMs  = 'Catalog.Browse (root)'
            FindMs    = 'Catalog.Find (updated files)'
        }
    } else {
        [ordered]@{
            ReplaceMs = 'writer::replace (including generation)'
            UpdateMs  = 'writer::update (100 files)'
            TreeMs    = 'catalog::tree (root)'
            BrowseMs  = 'catalog::search (browse root)'
            FindMs    = 'catalog::search (updated files)'
        }
    }
    $row = [ordered]@{ Engine = $Engine; Iteration = $Iteration }
    foreach ($key in $stages.Keys) {
        $pattern = '^' + [regex]::Escape($stages[$key]) + ': (.+) ms$'
        $stage = @($Lines -cmatch $pattern)
        if ($stage.Count -ne 1) { throw "Expected one $Engine timing for $($stages[$key])" }
        $row[$key] = ConvertFrom-BenchNumber ($stage[0] -creplace $pattern, '$1')
    }
    $pass = @($Lines -clike 'PASS*')
    $summary = '^PASS \| index: .+ bytes \((.+) MiB\) \| peak working set: (.+) MiB$'
    if ($pass.Count -ne 1 -or $pass[0] -cnotmatch $summary) {
        throw "Missing or invalid $Engine PASS summary for iteration $Iteration"
    }
    $row.IndexMiB = ConvertFrom-BenchNumber $Matches[1]
    $row.PeakWorkingSetMiB = ConvertFrom-BenchNumber $Matches[2]
    return [pscustomobject] $row
}

function Get-Median([double[]] $Values) {
    [array]::Sort($Values)
    $middle = $Values.Length -shr 1
    if ($Values.Length % 2) { return $Values[$middle] }
    return ($Values[$middle - 1] + $Values[$middle]) / 2
}

if ($env:ORBIT_BENCH_SANDBOX) { throw 'Unset ORBIT_BENCH_SANDBOX so Rust creates a fresh sandbox.' }
$paths = @{ 'C#' = $CSharpPath; Rust = $RustPath }
foreach ($engine in 'C#', 'Rust') {
    $file = Get-Item -LiteralPath $paths[$engine]
    if ($file.PSIsContainer -or $file.Extension -ne '.exe') { throw "Expected a $engine executable: $file" }
    $paths[$engine] = $file.FullName
}

$measurements = for ($i = 1; $i -le $Iterations; $i++) {
    $order = if ($i % 2) { 'C#', 'Rust' } else { 'Rust', 'C#' }
    foreach ($engine in $order) {
        Write-Host "Iteration $i/$Iterations - $engine ($Records records)"
        $lines = @(& $paths[$engine] $Records)
        if ($LASTEXITCODE -ne 0) { throw "$engine failed in iteration $i (exit $LASTEXITCODE)" }
        ConvertFrom-BenchOutput $engine $i $lines
    }
}

$metrics = [ordered]@{
    ReplaceMs = 'Replace (ms)'
    UpdateMs = 'Update (ms)'
    TreeMs = 'Tree (ms)'
    BrowseMs = 'Browse (ms)'
    FindMs = 'Find (ms)'
    IndexMiB = 'Index (MiB)'
    PeakWorkingSetMiB = 'Peak working set (MiB)'
}
$csharp = $measurements | Where-Object Engine -eq 'C#'
$rust = $measurements | Where-Object Engine -eq 'Rust'
$medians = foreach ($key in $metrics.Keys) {
    [pscustomobject]@{
        Metric = $metrics[$key]
        'C#' = Get-Median $csharp.$key
        Rust = Get-Median $rust.$key
    }
}

if ($JsonPath) {
    [ordered]@{
        Records = $Records
        Iterations = $Iterations
        Executables = $paths
        Measurements = $measurements
        Medians = $medians
    } | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $JsonPath -Encoding UTF8
}
Write-Host "Medians for $Records records, $Iterations runs per executable:"
$medians | Format-Table -AutoSize
