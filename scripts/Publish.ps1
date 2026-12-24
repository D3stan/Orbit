#requires -Version 5.1
<#
.SYNOPSIS
Builds portable Orbit for Windows x64 in dist\Orbit.
.DESCRIPTION
Requires Node.js with npm, rustup with the x64 MSVC toolchain, and the
Visual Studio C++ build tools. The desktop uses the installed WebView2 Runtime.
Only an empty folder or a complete Orbit package can be reused. Move other
outputs aside first or publish side by side with -PackageName Orbit-test.
.PARAMETER SkipFrontendInstall
Reuse the dependencies already installed in desktop. Still rebuilds the UI.
.PARAMETER Zip
Also write dist\Orbit.zip. Adjust the sample MCP command if extracting
somewhere other than C:\Orbit.
.PARAMETER PackageName
Use a side-by-side folder and ZIP in dist when an older build is open.
#>
[CmdletBinding()]
param(
    [switch] $SkipFrontendInstall,
    [switch] $Zip,
    [ValidatePattern('^Orbit(?:-[a-zA-Z0-9_-]+)?\z')] [string] $PackageName = 'Orbit'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT' -or -not [Environment]::Is64BitOperatingSystem) {
    throw 'Orbit publishing requires 64-bit Windows.'
}

$root = Split-Path -Parent $PSScriptRoot
$desktop = Join-Path $root 'desktop'
$release = Join-Path $root 'target\release'
$dist = Join-Path $root 'dist'
$output = Join-Path $dist $PackageName
$executables = 'orbit-desktop.exe', 'orbit-reader.exe', 'orbit-cli.exe', 'orbit-mcp.exe'
$packageFiles = $executables + @('README.md', 'opencode.mcp.example.json')

function Assert-PackageFiles([string] $Path, [string[]] $Names) {
    # Require the full set, including each name exactly once in a ZIP.
    if ($Names.Count -ne $packageFiles.Count -or (Compare-Object $packageFiles $Names -CaseSensitive)) {
        throw "Unrecognized files in $Path. Move it aside or use -PackageName Orbit-test."
    }
}

function Assert-WritableFile($File) {
    if ($File.PSIsContainer -or ($File.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        $File.LinkType -or $File.IsReadOnly) {
        throw "Expected a regular writable package file: $($File.FullName)"
    }
}

function Assert-PublishDestination {
    # An older distribution used these same paths. Check both before writing either.
    foreach ($path in $dist, $output) {
        if (Test-Path -LiteralPath $path) {
            $item = Get-Item -LiteralPath $path -Force
            if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                throw "Expected a regular directory: $path"
            }
        }
    }
    if (Test-Path -LiteralPath $output) {
        $files = @(Get-ChildItem -LiteralPath $output -Force)
        if ($files.Count) {
            Assert-PackageFiles $output $files.Name
            foreach ($file in $files) { Assert-WritableFile $file }
        }
    }
    if ($Zip -and (Test-Path -LiteralPath "$output.zip")) {
        $file = Get-Item -LiteralPath "$output.zip" -Force
        Assert-WritableFile $file
        try { $existing = [IO.Compression.ZipFile]::OpenRead($file.FullName) }
        catch { throw "Cannot read $output.zip. Move it aside or use -PackageName Orbit-test. $_" }
        try { Assert-PackageFiles $file.FullName @($existing.Entries | ForEach-Object FullName) }
        finally { $existing.Dispose() }
    }
}

if ($Zip) { Add-Type -AssemblyName System.IO.Compression.FileSystem }
Assert-PublishDestination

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
    $env:CARGO_TARGET_DIR = Join-Path $root 'target'
    $env:ORBIT_READER_SHA256 = $null
    if ($env:CARGO_BUILD_TARGET) {
        throw 'Unset CARGO_BUILD_TARGET so Cargo writes native binaries to target\release.'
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

    Push-Location -LiteralPath $root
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
$stage = Join-Path ([IO.Path]::GetTempPath()) ('opencode\Orbit-' + [guid]::NewGuid().ToString('N'))
$archive = "$stage.zip"
try {
    [void] [IO.Directory]::CreateDirectory($stage)
    foreach ($name in $executables) {
        $source = Join-Path $release $name
        Assert-X64Executable $source
        [IO.File]::Copy($source, (Join-Path $stage $name))
    }
    $stagedReader = Join-Path $stage 'orbit-reader.exe'
    if ((Get-FileHash -LiteralPath $stagedReader -Algorithm SHA256).Hash -ne $readerHash) {
        throw 'The staged orbit-reader.exe does not match the desktop build. Publish again.'
    }
    [IO.File]::Copy((Join-Path $root 'docs\GUIDE.md'), (Join-Path $stage 'README.md'))
    $sample = Join-Path $stage 'opencode.mcp.example.json'
    if ($Zip) {
        Write-McpExample $sample 'C:\Orbit'
        [IO.Compression.ZipFile]::CreateFromDirectory($stage, $archive)
    }
    Write-McpExample $sample $output

    Assert-PublishDestination
    [void] [IO.Directory]::CreateDirectory($output)
    foreach ($source in [IO.Directory]::EnumerateFiles($stage)) {
        [IO.File]::Copy($source, (Join-Path $output ([IO.Path]::GetFileName($source))), $true)
    }
    Write-Host "Published Orbit to $output"

    if ($Zip) {
        [IO.File]::Copy($archive, "$output.zip", $true)
        Write-Host "Created $output.zip"
    }
}
finally {
    if ($Zip) { [IO.File]::Delete($archive) }
    if ([IO.Directory]::Exists($stage)) { [IO.Directory]::Delete($stage, $true) }
}
