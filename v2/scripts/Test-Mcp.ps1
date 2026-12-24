# After building v2: powershell -File .\v2\scripts\Test-Mcp.ps1 [-BinDir path]
[CmdletBinding()]
param([string]$BinDir = (Join-Path $PSScriptRoot '..\target\debug'))

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$cli = (Get-Item -LiteralPath (Join-Path $BinDir 'orbit-cli.exe')).FullName
$mcp = (Get-Item -LiteralPath (Join-Path $BinDir 'orbit-mcp.exe')).FullName
$run = [guid]::NewGuid().ToString('N')
$sandbox = Join-Path ([IO.Path]::GetTempPath()) "opencode\orbit-v2-mcp-$run"
$volume = Join-Path $sandbox 'Test files'
$privateVolume = Join-Path $sandbox 'Test files private'
$filename = "Report 100%_$([char]0x6771)$([char]0x4eac).bin"
$nextId = 0

function Assert-True([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Start-Orbit([string]$Binary, [string]$Arguments) {
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $Binary
    $start.Arguments = $Arguments
    $start.WorkingDirectory = $sandbox
    $start.UseShellExecute = $false
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.StandardOutputEncoding = [Text.Encoding]::UTF8
    $start.EnvironmentVariables['ORBIT_V2_INDEX_DIR'] = Join-Path $sandbox 'index'
    return [Diagnostics.Process]::Start($start)
}

function Close-Orbit($Process) {
    try {
        if (-not $Process.HasExited) { $Process.Kill(); $Process.WaitForExit() }
    }
    finally { $Process.Dispose() }
}

function New-Fixture {
    $archive = New-Item -ItemType Directory -Path (Join-Path $volume 'Archive')
    $recent = New-Item -ItemType Directory -Path (Join-Path $volume 'Recent')
    [IO.File]::WriteAllBytes((Join-Path $archive.FullName $filename), [byte[]]::new(8192))
    [IO.File]::WriteAllBytes((Join-Path $archive.FullName 'notes.txt'), [byte[]]::new(64))
    [IO.File]::WriteAllBytes((Join-Path $recent.FullName 'Report new.bin'), [byte[]]::new(256))
    # Set the directory timestamp last: a folder includes its newest descendant.
    $old = [DateTimeOffset]::FromUnixTimeSeconds(1600000000).UtcDateTime
    foreach ($file in $archive.GetFiles()) { $file.LastWriteTimeUtc = $old }
    $archive.LastWriteTimeUtc = $old

    # An indexed sibling with the same prefix must stay private even with --share.
    New-Item -ItemType Directory -Path $privateVolume | Out-Null
    [IO.File]::WriteAllBytes((Join-Path $privateVolume 'private.bin'), [byte[]]::new(32))
    foreach ($folder in $volume, $privateVolume) {
        $scan = Start-Orbit $cli "scan `"$folder`" standard"
        try {
            $scan.StandardInput.BaseStream.Close()
            $output = $scan.StandardOutput.ReadToEndAsync()
            Assert-True ($scan.WaitForExit(30000)) "Fixture scan timed out: $folder"
            Assert-True ($scan.ExitCode -eq 0) "Fixture scan failed: $folder $($output.Result)"
        }
        finally { Close-Orbit $scan }
    }
}

function Send-Frame($Request) {
    # Write UTF-8 without a BOM, including on Windows PowerShell 5.1.
    $line = ConvertTo-Json -InputObject $Request -Depth 12 -Compress
    $bytes = [Text.Encoding]::UTF8.GetBytes("$line`n")
    $server.StandardInput.BaseStream.Write($bytes, 0, $bytes.Length)
    $server.StandardInput.BaseStream.Flush()
}

function Invoke-Rpc([string]$Method, [hashtable]$Params = @{}, [int]$ExpectedError = 0) {
    $id = ++$script:nextId
    Send-Frame @{ jsonrpc = '2.0'; id = $id; method = $Method; params = $Params }
    $read = $server.StandardOutput.ReadLineAsync()
    Assert-True ($read.Wait(15000)) "Timeout waiting for $Method (id $id)"
    $line = $read.Result
    Assert-True ($null -ne $line) "Unexpected EOF waiting for $Method (id $id)"
    $reply = ConvertFrom-Json -InputObject $line
    Assert-True ($reply.jsonrpc -eq '2.0' -and $reply.id -eq $id) "Unexpected reply: $line"
    if ($ExpectedError) {
        Assert-True ($reply.error.code -eq $ExpectedError -and $reply.error.message) "Expected $ExpectedError, got $line"
        return
    }
    Assert-True ($reply.PSObject.Properties.Name -contains 'result') "RPC failed: $line"
    return $reply.result
}

function Invoke-Orbit([string]$Name, [hashtable]$Arguments = @{}, [switch]$ExpectError) {
    $result = Invoke-Rpc 'tools/call' @{ name = $Name; arguments = $Arguments }
    Assert-True ($result.content.Count -eq 1 -and $result.content[0].type -eq 'text') "Invalid content from $Name"
    $text = $result.content[0].text
    Assert-True ($result.isError -is [bool] -and $result.isError -eq $ExpectError.IsPresent) "Unexpected result from ${Name}: $text"
    if ($ExpectError) {
        Assert-True (-not [string]::IsNullOrWhiteSpace($text)) "Missing tool error from $Name"
        return
    }
    if ($Name -ne 'orbit_growth') {
        Assert-True ($text.TrimStart().StartsWith('[')) "Expected an array from $Name"
    }
    $items = ConvertFrom-Json -InputObject $text
    foreach ($item in $items) { $item }
}

function Test-McpSession([string]$Share) {
    $arguments = if ($Share) { "--share `"$Share`"" } else { '' }
    $server = Start-Orbit $mcp $arguments
    try {
        Invoke-Rpc 'tools/list' @{} -32002
        $init = Invoke-Rpc 'initialize' @{
            protocolVersion = '2025-11-25'; capabilities = @{}; clientInfo = @{ name = 'orbit-test'; version = '2.0' }
        }
        Assert-True ($init.protocolVersion -eq '2025-11-25' -and $init.serverInfo.name -eq 'orbit') 'Unexpected MCP handshake'
        Send-Frame @{ jsonrpc = '2.0'; method = 'notifications/initialized' }
        $tools = (Invoke-Rpc 'tools/list').tools
        Assert-True ($tools.Count -eq 6) 'Expected exactly six tools'
        foreach ($name in 'orbit_volumes', 'orbit_browse', 'orbit_largest', 'orbit_find', 'orbit_stale_folders', 'orbit_growth') {
            $tool = @($tools | Where-Object name -ceq $name)
            Assert-True ($tool.Count -eq 1 -and $tool[0].annotations.readOnlyHint) "Missing or invalid tool: $name"
            if ($name -eq 'orbit_browse') {
                Assert-True ($tool[0].inputSchema.properties.parent.type -eq 'string') 'Expected string parent schema'
            }
        }

        $volumes = @(Invoke-Orbit 'orbit_volumes')
        if ($Share) {
            Assert-True ($volumes.Count -eq 1 -and $volumes[0].volume -eq $volume -and $volumes[0].bytes -eq 8512 -and
                $volumes[0].files -eq 3 -and $volumes[0].skipped -eq 0) 'Expected only the shared fixture index'
            Invoke-Orbit 'orbit_browse' @{ volume = $privateVolume } -ExpectError
        }
        else {
            Assert-True ($volumes.Count -eq 0) 'Indexes exposed without --share'
            Invoke-Orbit 'orbit_browse' @{ volume = $volume } -ExpectError
        }
        $null = Invoke-Rpc 'ping'
        $server.StandardInput.BaseStream.Close()
        Assert-True ($server.WaitForExit(5000) -and $server.ExitCode -eq 0) 'MCP server did not exit cleanly on EOF'
        Assert-True ($server.StandardOutput.ReadToEnd() -eq '') 'Unexpected extra output on stdout'
    }
    finally { Close-Orbit $server }
}

New-Item -ItemType Directory -Path $sandbox | Out-Null
try {
    New-Fixture
    Test-McpSession
    Test-McpSession -Share $volume
    Write-Host 'PASS Orbit v2 MCP: handshake, discovery, privacy and shutdown'
}
finally { Remove-Item -LiteralPath $sandbox -Recurse -Force }
