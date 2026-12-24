# Run on Windows with the .NET 9 SDK: powershell -File .\scripts\Test-Mcp.ps1
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$run = [guid]::NewGuid().ToString('N')
$sandbox = Join-Path ([IO.Path]::GetTempPath()) "opencode\orbit-mcp-$run"
$artifacts = Join-Path $sandbox 'artifacts'
$volume = Join-Path $sandbox 'Test files'
$server = $null
$nextId = 0

function Assert-True([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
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

function Invoke-Orbit([string]$Name, [hashtable]$Arguments = @{}, [string]$ExpectedError = '') {
    $result = Invoke-Rpc 'tools/call' @{ name = $Name; arguments = $Arguments }
    Assert-True ($result.content.Count -eq 1 -and $result.content[0].type -eq 'text') "Invalid content from $Name"
    $text = $result.content[0].text
    if ($ExpectedError) {
        Assert-True ($result.isError -eq $true -and $text -match $ExpectedError) "Expected '$ExpectedError' from $Name, got $text"
        return
    }
    Assert-True ($result.isError -eq $false) "Tool $Name failed: $text"
    $items = ConvertFrom-Json -InputObject $text
    foreach ($item in $items) { $item }
}

New-Item -ItemType Directory -Path $sandbox | Out-Null
try {
    foreach ($project in 'Fixture\Fixture.csproj', '..\Mcp\Orbit.Mcp.csproj') {
        dotnet build (Join-Path $PSScriptRoot $project) -c Release --artifacts-path $artifacts --nologo
        if ($LASTEXITCODE) { throw "Build failed: $project" }
    }
    & (Join-Path $artifacts 'bin\Fixture\release\Fixture.exe') $run
    if ($LASTEXITCODE) { throw 'Fixture scan failed' }

    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = Join-Path $artifacts 'bin\Orbit.Mcp\release\Orbit.Mcp.exe'
    $start.UseShellExecute = $false
    $start.RedirectStandardInput = $true
    $start.RedirectStandardOutput = $true
    $start.StandardOutputEncoding = [Text.Encoding]::UTF8
    $start.EnvironmentVariables['ORBIT_INDEX_DIR'] = Join-Path $sandbox 'index'
    $server = [Diagnostics.Process]::Start($start)

    Invoke-Rpc 'tools/list' @{} -32002
    $init = Invoke-Rpc 'initialize' @{
        protocolVersion = '2025-11-25'; capabilities = @{}; clientInfo = @{ name = 'orbit-test'; version = '1.0' }
    }
    Assert-True ($init.protocolVersion -eq '2025-11-25' -and $init.serverInfo.name -eq 'orbit') 'Unexpected MCP handshake'
    Send-Frame @{ jsonrpc = '2.0'; method = 'notifications/initialized' }
    $tools = (Invoke-Rpc 'tools/list').tools
    foreach ($name in 'orbit_volumes', 'orbit_browse', 'orbit_largest', 'orbit_find', 'orbit_stale_folders', 'orbit_growth') {
        $tool = @($tools | Where-Object name -eq $name)
        Assert-True ($tool.Count -eq 1 -and $tool[0].annotations.readOnlyHint) "Missing or invalid tool: $name"
    }

    $volumes = @(Invoke-Orbit 'orbit_volumes')
    Assert-True ($volumes.Count -eq 1 -and $volumes[0].volume -eq $volume -and $volumes[0].bytes -eq 8512 -and
        $volumes[0].files -eq 3 -and $volumes[0].skipped -eq 0) 'Expected only the complete temporary fixture index'
    $root = @(Invoke-Orbit 'orbit_browse' @{ volume = $volume })
    Assert-True ($root.Count -eq 2 -and $root[0].name -eq 'Archive' -and $root[1].name -eq 'Recent') 'Wrong root listing'
    $page = @(Invoke-Orbit 'orbit_browse' @{ volume = $volume; limit = 1; offset = 1 })
    Assert-True ($page.Count -eq 1 -and $page[0].name -eq 'Recent') 'Wrong page of folders'
    $children = @(Invoke-Orbit 'orbit_browse' @{ volume = $volume; parent = $root[0].id; limit = 2 })
    $filename = "Report 100%_$([char]0x6771)$([char]0x4eac).bin"
    Assert-True ($children.Count -eq 2 -and $children[0].path -eq (Join-Path $volume "Archive\$filename") -and
        $children[1].name -eq 'notes.txt') 'Wrong nested listing'

    $largest = @(Invoke-Orbit 'orbit_largest' @{ volume = $volume; limit = 1; minBytes = 100; foldersOnly = $true })
    Assert-True ($largest.Count -eq 1 -and $largest[0].id -eq $root[0].id -and $largest[0].bytes -eq 8256) 'Wrong largest folder'
    $files = @(Invoke-Orbit 'orbit_largest' @{ volume = $volume; limit = 1; filesOnly = $true })
    Assert-True ($files.Count -eq 1 -and $files[0].id -eq $children[0].id) 'Wrong largest file'
    $hits = @(Invoke-Orbit 'orbit_find' @{ volume = $volume; query = 'report'; beforeUtc = 1700000000; minBytes = 128; foldersOnly = $false })
    Assert-True ($hits.Count -eq 1 -and $hits[0].id -eq $children[0].id -and $hits[0].bytes -eq 8192) 'Wrong search result'
    $stale = @(Invoke-Orbit 'orbit_stale_folders' @{ volume = $volume; days = 30; minBytes = 128; limit = 10 })
    Assert-True ($stale.Count -eq 1 -and $stale[0].id -eq $root[0].id) 'Expected only Archive to be stale'
    $growth = Invoke-Orbit 'orbit_growth' @{ volume = $volume; days = 7; limit = 10 }
    Assert-True ($growth.changes.Count -eq 0) 'A single snapshot should have no growth history'

    # The current protocol reports invalid tool inputs in content; bad RPCs use error codes.
    Invoke-Orbit 'orbit_find' @{ volume = $volume } 'query'
    Invoke-Orbit 'orbit_browse' @{ volume = $volume; limit = 501 } 'limit'
    Invoke-Orbit 'orbit_largest' @{ volume = $volume; foldersOnly = 'true' } 'foldersOnly'
    Invoke-Orbit 'orbit_growth' @{ volume = $volume; days = 0 } 'days'
    Invoke-Orbit 'orbit_volumes' @{ extra = 1 } 'Unexpected argument'
    Invoke-Orbit 'orbit_browse' @{ volume = (Join-Path $sandbox 'unindexed') } 'could not read the index'
    Invoke-Rpc 'tools/call' @{ name = 'orbit_unknown' } -32602
    Invoke-Rpc 'tools/call' @{ name = 'orbit_volumes'; arguments = @() } -32602
    Invoke-Rpc 'unknown/method' @{} -32601
    $null = Invoke-Rpc 'ping'
    $server.StandardInput.Close()
    Assert-True ($server.WaitForExit(5000) -and $server.ExitCode -eq 0) 'MCP server did not exit cleanly on EOF'
    Assert-True ($server.StandardOutput.ReadToEnd() -eq '') 'Unexpected extra output on stdout'
    Write-Host 'PASS Orbit MCP: handshake, discovery, six read-only tools, errors and shutdown'
}
finally {
    if ($null -ne $server) {
        if (-not $server.HasExited) { $server.Kill(); $server.WaitForExit() }
        $server.Dispose()
    }
    Remove-Item -LiteralPath $sandbox -Recurse -Force
}
