#requires -Version 5.1
<#
.SYNOPSIS
Publishes Orbit for Windows x64. Requires the .NET 9 SDK.
.PARAMETER OutputDir
Destination directory, relative to the caller or absolute. Defaults to dist\Orbit.
.PARAMETER Zip
Also create <OutputDir>.zip containing only this build. Its example assumes
extraction to C:\Orbit; adjust the command if extracting elsewhere.
#>
[CmdletBinding()]
param(
    [ValidateNotNullOrEmpty()]
    [string] $OutputDir,
    [switch] $Zip
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
if (!$OutputDir) { $OutputDir = Join-Path $repo 'dist\Orbit' }
$destination = [IO.DirectoryInfo]::new($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDir))
if (-not $destination.Parent) { throw 'Choose a directory below the drive root.' }
$output = $destination.FullName.TrimEnd('\', '/')
$projects = @('Desktop\Orbit.csproj', 'Reader\Orbit.Reader.csproj', 'Mcp\Orbit.Mcp.csproj')
foreach ($project in $projects) {
    if (-not [IO.File]::Exists((Join-Path $repo $project))) { throw "Missing project: $project" }
}

function Write-McpExample([string] $Path, [string] $AppDirectory) {
    $example = [ordered]@{
        '$schema' = 'https://opencode.ai/config.json'
        mcp = @{
            servers = @{
                orbit = [ordered]@{
                    type = 'local'
                    command = @([IO.Path]::Combine($AppDirectory, 'Orbit.Mcp.exe'))
                }
            }
        }
    }
    [IO.File]::WriteAllText($Path, ($example | ConvertTo-Json -Depth 8) + "`r`n", [Text.UTF8Encoding]::new($false))
}

# A clean staging directory prevents stale executables from passing validation
# and keeps existing files in the destination out of the distribution archive.
$work = Join-Path ([IO.Path]::GetTempPath()) ('opencode\Orbit-' + [guid]::NewGuid().ToString('N'))
$stage = Join-Path $work 'publish'
try {
    [void] [IO.Directory]::CreateDirectory($stage)
    foreach ($project in $projects) {
        $path = Join-Path $repo $project
        & dotnet publish $path -c Release -r win-x64 --self-contained false -p:UseAppHost=true -o $stage
        if ($LASTEXITCODE -ne 0) { throw "dotnet publish failed for $project (exit $LASTEXITCODE)." }
    }

    foreach ($app in 'Orbit', 'Orbit.Reader', 'Orbit.Mcp') {
        foreach ($suffix in '.exe', '.dll', '.deps.json', '.runtimeconfig.json') {
            $file = [IO.FileInfo]::new((Join-Path $stage ($app + $suffix)))
            if (-not $file.Exists -or $file.Length -eq 0) { throw "Missing or empty publish artifact: $($file.Name)" }
        }
    }

    $readme = Join-Path $repo 'README.md'
    if ([IO.File]::Exists($readme)) { [IO.File]::Copy($readme, (Join-Path $stage 'README.md'), $true) }
    $sample = Join-Path $stage 'opencode.mcp.example.json'
    Write-McpExample $sample $output

    foreach ($source in [IO.Directory]::EnumerateFiles($stage, '*', [IO.SearchOption]::AllDirectories)) {
        $target = [IO.Path]::Combine($output, $source.Substring($stage.Length + 1))
        [void] [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($target))
        [IO.File]::Copy($source, $target, $true)
    }
    Write-Host "Published Orbit to $output"

    if ($Zip) {
        # Keep the build machine's path out of the distributable example.
        Write-McpExample $sample 'C:\Orbit'
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = Join-Path $work 'Orbit.zip'
        [IO.Compression.ZipFile]::CreateFromDirectory($stage, $archive)
        [IO.File]::Copy($archive, "$output.zip", $true)
        Write-Host "Created $output.zip"
    }
}
finally {
    if ([IO.Directory]::Exists($work)) { [IO.Directory]::Delete($work, $true) }
}
