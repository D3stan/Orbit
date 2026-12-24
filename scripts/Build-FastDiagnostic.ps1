#requires -Version 5.1
<#
.SYNOPSIS
Build the manual Fast scan diagnostic against an already published reader.
.DESCRIPTION
Does not start the diagnostic, request elevation or touch any indexes. Output
stays under target, outside the portable package. Run only by explicit consent.
#>
[CmdletBinding()]
param([string]$BinDir)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (!$BinDir) { $BinDir = Join-Path $root 'dist\Orbit' }
$reader = (Get-Item -LiteralPath (Join-Path $BinDir 'orbit-reader.exe')).FullName
$hash = (Get-FileHash -LiteralPath $reader -Algorithm SHA256).Hash
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$target = Join-Path $root 'target'
$examples = Join-Path $target 'release\examples'
$oldPath = $env:PATH
$oldTarget = $env:CARGO_TARGET_DIR
$oldHash = $env:ORBIT_READER_SHA256
if ($env:CARGO_BUILD_TARGET) { throw 'Unset CARGO_BUILD_TARGET to build the native diagnostic.' }
Push-Location -LiteralPath $root
try {
    $env:PATH = "$cargoBin;$oldPath"
    $env:CARGO_TARGET_DIR = $target
    $env:ORBIT_READER_SHA256 = $hash
    & (Join-Path $cargoBin 'cargo.exe') build --locked --release -p orbit-desktop --example fast_smoke
    if ($LASTEXITCODE -ne 0) { throw 'Diagnostic build failed.' }
} finally {
    Pop-Location
    $env:PATH = $oldPath
    $env:CARGO_TARGET_DIR = $oldTarget
    $env:ORBIT_READER_SHA256 = $oldHash
}

$destination = Join-Path $examples 'orbit-reader.exe'
[IO.File]::Copy($reader, $destination, $true)
if ((Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash -ne $hash) {
    throw 'The reader changed during the build.'
}
& (Join-Path $examples 'fast_smoke.exe') --verify-reader
if ($LASTEXITCODE -ne 0) { throw 'Diagnostic reader verification failed.' }
Write-Host "Verified diagnostic and reader in $examples. No scan started."
