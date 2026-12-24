#requires -Version 5.1
<#
.SYNOPSIS
Builds portable Orbit v2 for Windows x64 in dist\Orbit-v2.
.DESCRIPTION
Requires Node.js with npm, rustup with the x64 MSVC toolchain, and the
Visual Studio C++ build tools. The desktop uses the installed WebView2 Runtime.
.PARAMETER SkipFrontendInstall
Reuse the dependencies already installed in v2\desktop. Still rebuilds the UI.
.PARAMETER Zip
Also write dist\Orbit-v2.zip. Adjust the sample MCP command if extracting
somewhere other than C:\Orbit-v2.
.PARAMETER PackageName
Use a side-by-side folder and ZIP in dist when an older build is open.
#>
[CmdletBinding()]
param(
    [switch] $SkipFrontendInstall,
    [switch] $Zip,
    [ValidatePattern('^Orbit-v2(?:-[a-zA-Z0-9_-]+)?$')] [string] $PackageName = 'Orbit-v2'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT' -or -not [Environment]::Is64BitOperatingSystem) {
    throw 'Orbit v2 publishing requires 64-bit Windows.'
}

$v2 = Split-Path -Parent $PSScriptRoot
$desktop = Join-Path $v2 'desktop'
$release = Join-Path $v2 'target\release'
$output = Join-Path (Split-Path -Parent $v2) "dist\$PackageName"
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$cargo = Join-Path $cargoBin 'cargo.exe'
foreach ($tool in 'rustup.exe', 'cargo.exe', 'rustc.exe') {
    if (-not [IO.File]::Exists((Join-Path $cargoBin $tool))) {
        throw "Missing $tool in $cargoBin. Install rustup with the Windows x64 MSVC toolchain."
    }
}
foreach ($tool in 'node.exe', 'npm.cmd') {
    if (-not (Get-Command $tool -CommandType Application -ErrorAction SilentlyContinue)) {
        throw "Missing $tool. Install Node.js with npm and add it to PATH."
    }
}

function Assert-X64Executable([string] $Path) {
    if (-not [IO.File]::Exists($Path)) { throw "Missing release executable: $Path" }
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        # The DOS header points to the PE signature and COFF Machine field.
        $reader.BaseStream.Position = 0x3C
        $reader.BaseStream.Position = $reader.ReadUInt32()
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw "Expected a Windows x64 executable: $Path"
        }
    }
    finally { $reader.Dispose() }
}

function Write-McpExample([string] $Path, [string] $AppDirectory) {
    # No shares are granted by the example. Users must opt in separately.
    $example = [ordered]@{
        '$schema' = 'https://opencode.ai/config.json'
        mcp = @{
            servers = @{
                orbit = [ordered]@{
                    type = 'local'
                    protocol = 'legacy'
                    command = @([IO.Path]::Combine($AppDirectory, 'orbit-mcp.exe'))
                }
            }
        }
    }
    [IO.File]::WriteAllText($Path, ($example | ConvertTo-Json -Depth 8) + "`r`n", [Text.UTF8Encoding]::new($false))
}

$oldPath = $env:PATH
$oldTargetDir = $env:CARGO_TARGET_DIR
$oldReaderHash = $env:ORBIT_READER_SHA256
try {
    $env:PATH = "$cargoBin;$oldPath"
    $env:CARGO_TARGET_DIR = Join-Path $v2 'target'
    $env:ORBIT_READER_SHA256 = $null
    if ($env:CARGO_BUILD_TARGET) {
        throw 'Unset CARGO_BUILD_TARGET so Cargo writes native binaries to v2\target\release.'
    }

    Push-Location -LiteralPath $desktop
    try {
        if (-not $SkipFrontendInstall) {
            & npm.cmd ci
            if ($LASTEXITCODE -ne 0) { throw "npm ci failed (exit $LASTEXITCODE)." }
        }
        & npm.cmd run build
        if ($LASTEXITCODE -ne 0) { throw "npm run build failed (exit $LASTEXITCODE)." }
    }
    finally { Pop-Location }

    Push-Location -LiteralPath $v2
    try {
        & $cargo build --locked --release --workspace --features orbit-desktop/custom-protocol
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)." }

        # Bind the desktop to the exact reader produced with workspace features.
        $readerPath = Join-Path $release 'orbit-reader.exe'
        $readerHash = (Get-FileHash -LiteralPath $readerPath -Algorithm SHA256).Hash
        $env:ORBIT_READER_SHA256 = $readerHash
        & $cargo build -p orbit-desktop --release --locked --features custom-protocol
        if ($LASTEXITCODE -ne 0) { throw "Paired desktop build failed (exit $LASTEXITCODE)." }
    }
    finally { Pop-Location }
}
finally {
    $env:PATH = $oldPath
    $env:CARGO_TARGET_DIR = $oldTargetDir
    $env:ORBIT_READER_SHA256 = $oldReaderHash
}

# Only this build's files belong in the archive, even when republishing.
$stage = Join-Path ([IO.Path]::GetTempPath()) ('opencode\Orbit-v2-' + [guid]::NewGuid().ToString('N'))
try {
    [void] [IO.Directory]::CreateDirectory($stage)
    foreach ($name in 'orbit-desktop.exe', 'orbit-reader.exe', 'orbit-cli.exe', 'orbit-mcp.exe') {
        $source = Join-Path $release $name
        Assert-X64Executable $source
        [IO.File]::Copy($source, (Join-Path $stage $name))
    }
    $stagedReader = Join-Path $stage 'orbit-reader.exe'
    if ((Get-FileHash -LiteralPath $stagedReader -Algorithm SHA256).Hash -ne $readerHash) {
        throw 'The staged orbit-reader.exe does not match the desktop build. Publish again.'
    }
    $readme = Join-Path $v2 'README.md'
    if ([IO.File]::Exists($readme)) { [IO.File]::Copy($readme, (Join-Path $stage 'README.md')) }
    $sample = Join-Path $stage 'opencode.mcp.example.json'
    Write-McpExample $sample $output

    [void] [IO.Directory]::CreateDirectory($output)
    foreach ($source in [IO.Directory]::EnumerateFiles($stage)) {
        [IO.File]::Copy($source, (Join-Path $output ([IO.Path]::GetFileName($source))), $true)
    }
    Write-Host "Published Orbit v2 to $output"

    if ($Zip) {
        Write-McpExample $sample 'C:\Orbit-v2'
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = "$stage.zip"
        try {
            [IO.Compression.ZipFile]::CreateFromDirectory($stage, $archive)
            [IO.File]::Copy($archive, "$output.zip", $true)
            Write-Host "Created $output.zip"
        }
        finally { [IO.File]::Delete($archive) }
    }
}
finally {
    if ([IO.Directory]::Exists($stage)) { [IO.Directory]::Delete($stage, $true) }
}
