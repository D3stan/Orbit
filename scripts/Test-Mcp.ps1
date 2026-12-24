# After Publish.ps1: .\scripts\Test-Mcp.ps1 [-BinDir path]
[CmdletBinding()]
param([string]$BinDir)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (-not $BinDir) { $BinDir = Join-Path $PSScriptRoot '..\dist\Orbit' }
$cli = (Get-Item -LiteralPath (Join-Path $BinDir 'orbit-cli.exe')).FullName
$mcp = (Get-Item -LiteralPath (Join-Path $BinDir 'orbit-mcp.exe')).FullName
$run = [guid]::NewGuid().ToString('N')
$sandbox = Join-Path ([IO.Path]::GetTempPath()) "opencode\orbit-mcp-$run"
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
    $start.EnvironmentVariables['ORBIT_STORE_DIR'] = Join-Path $sandbox 'index'
    return [Diagnostics.Process]::Start($start)
}

function Close-Orbit($Process) {
    try {
        if (-not $Process.HasExited) { $Process.Kill(); $Process.WaitForExit() }
    }
    finally { $Process.Dispose() }
}

function New-Fixture {
    New-Item -ItemType Directory -Path $volume | Out-Null
    $archive = New-Item -ItemType Directory -Path (Join-Path $volume 'Archive')
    $recent = New-Item -ItemType Directory -Path (Join-Path $volume 'Recent')
    [IO.File]::WriteAllBytes((Join-Path $archive.FullName $filename), [byte[]]::new(8192))
    [IO.File]::WriteAllBytes((Join-Path $archive.FullName 'notes.txt'), [byte[]]::new(64))
    [IO.File]::WriteAllBytes((Join-Path $recent.FullName 'Report new.tmp'), [byte[]]::new(256))
    # Set the directory timestamp last: a folder includes its newest descendant.
    $old = [DateTimeOffset]::FromUnixTimeSeconds(1600000000).UtcDateTime
    foreach ($file in $archive.GetFiles()) { $file.LastWriteTimeUtc = $old }
    $archive.LastWriteTimeUtc = $old

    # An indexed sibling with the same prefix must stay private even with --share.
    New-Item -ItemType Directory -Path $privateVolume | Out-Null
    [IO.File]::WriteAllBytes((Join-Path $privateVolume 'private.bin'), [byte[]]::new(32))
    foreach ($folder in $volume, $privateVolume) {
        $scan = Start-Orbit $cli "scan `"$folder`""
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
    $page = ConvertFrom-Json -InputObject $text
    if ($Name -eq 'orbit_request_rescan') { return $page }
    Assert-True ($page.total -ge 0 -and $page.hasMore -is [bool]) "Missing page metadata from $Name"
    if ($Name -eq 'orbit_growth') { return $page }
    $skip = if ($Arguments.ContainsKey('offset')) { $Arguments.offset } else { 0 }
    Assert-True ($page.items -is [array] -and $page.hasMore -eq (($skip + $page.items.Count) -lt $page.total)) "Wrong pagination from $Name"
    foreach ($item in $page.items) {
        if ($Name -ne 'orbit_volumes' -and $Name -ne 'orbit_file_types') {
            foreach ($key in 'id', 'parentId') {
                Assert-True ($item.PSObject.Properties.Name -ccontains $key -and $item.$key -is [string] -and
                    $item.$key -cmatch '^-?[0-9]+$') "Expected decimal string $key from $Name"
            }
        }
        $item
    }
}

function Test-PrivateVolume([string]$Root) {
    Invoke-Orbit 'orbit_browse' @{ volume = $Root } -ExpectError
    Invoke-Orbit 'orbit_largest' @{ volume = $Root } -ExpectError
    Invoke-Orbit 'orbit_find' @{ volume = $Root; query = 'bin' } -ExpectError
    Invoke-Orbit 'orbit_stale_folders' @{ volume = $Root; days = 30 } -ExpectError
    Invoke-Orbit 'orbit_growth' @{ volume = $Root; days = 7 } -ExpectError
    Invoke-Orbit 'orbit_cleanup_candidates' @{ volume = $Root } -ExpectError
    Invoke-Orbit 'orbit_file_types' @{ volume = $Root } -ExpectError
    Invoke-Orbit 'orbit_request_rescan' @{ volume = $Root } -ExpectError
}

function Test-SharedVolume {
    $root = @(Invoke-Orbit 'orbit_browse' @{ volume = $volume })
    Assert-True ($root.Count -eq 2 -and $root[0].name -ceq 'Archive' -and $root[1].name -ceq 'Recent' -and
        $root[0].isDirectory -and $root[0].parentId -eq '5' -and $root[1].parentId -eq '5') 'Wrong root listing'
    $page = @(Invoke-Orbit 'orbit_browse' @{ volume = $volume; parent = '5'; limit = 1; offset = 1 })
    Assert-True ($page.Count -eq 1 -and $page[0].id -eq $root[1].id) 'Wrong page of folders'
    $children = @(Invoke-Orbit 'orbit_browse' @{ volume = $volume; parent = $root[0].id; limit = 2 })
    $byPath = @(Invoke-Orbit 'orbit_browse' @{ volume = $volume; path = 'Archive'; limit = 1; sortBy = 'logical' })
    Assert-True ($byPath.Count -eq 1 -and $byPath[0].id -eq $children[0].id) 'Path and ID browse differ'
    Assert-True ($children.Count -eq 2 -and $children[0].path -eq (Join-Path $volume "Archive\$filename") -and
        -not $children[0].isDirectory -and $children[0].parentId -eq $root[0].id -and
        $children[1].name -ceq 'notes.txt' -and $children[1].parentId -eq $root[0].id) 'Wrong nested listing'

    $largest = @(Invoke-Orbit 'orbit_largest' @{ volume = $volume; limit = 1; minBytes = 100; foldersOnly = $true })
    Assert-True ($largest.Count -eq 1 -and $largest[0].id -eq $root[0].id -and $largest[0].bytes -eq 8256) 'Wrong largest folder'
    $files = @(Invoke-Orbit 'orbit_largest' @{ volume = $volume; limit = 1; filesOnly = $true })
    Assert-True ($files.Count -eq 1 -and $files[0].id -eq $children[0].id) 'Wrong largest file'
    $hits = @(Invoke-Orbit 'orbit_find' @{ volume = $volume; query = 'report'; beforeUtc = 1700000000; minBytes = 128; foldersOnly = $false })
    Assert-True ($hits.Count -eq 1 -and $hits[0].id -eq $children[0].id -and $hits[0].bytes -eq 8192 -and
        $hits[0].modifiedUtc -eq 1600000000) 'Wrong search result'
    # A name fragment can be used to locate an extension inside a folder.
    $matchesByName = @(Invoke-Orbit 'orbit_find' @{ volume = $volume; query = '.txt' })
    $textFiles = @($matchesByName | Where-Object { !$_.isDirectory -and $_.name -like '*.txt' })
    Assert-True ($textFiles.Count -eq 1 -and $textFiles[0].bytes -eq 64) 'Wrong extension search total'
    $stale = @(Invoke-Orbit 'orbit_stale_folders' @{ volume = $volume; days = 30; minBytes = 128; limit = 10 })
    Assert-True ($stale.Count -eq 1 -and $stale[0].id -eq $root[0].id) 'Expected only Archive to be stale'
    $growth = Invoke-Orbit 'orbit_growth' @{ volume = $volume; days = 7; limit = 10 }
    Assert-True ($growth.PSObject.Properties.Name -ccontains 'baselineDay' -and
        $growth.PSObject.Properties.Name -ccontains 'currentDay' -and $growth.changes.Count -eq 0) 'Expected a single snapshot with no changes'
    $types = @(Invoke-Orbit 'orbit_file_types' @{ volume = $volume; path = 'Archive' })
    Assert-True (($types | Measure-Object -Property bytes -Sum).Sum -eq 8256) 'Type totals must count only files in Archive'
    $reviewItems = @(Invoke-Orbit 'orbit_cleanup_candidates' @{ volume = $volume; path = 'Recent' })
    Assert-True ($reviewItems.Count -eq 1 -and $reviewItems[0].category -ceq 'temporary' -and
        $reviewItems[0].bytes -eq 256 -and $reviewItems[0].reason -and $reviewItems[0].confidence -and
        $reviewItems[0].modifiedAt -and $reviewItems[0].review) 'Expected review guidance for the temporary file'
    $folders = @(Invoke-Orbit 'orbit_largest' @{ volume = $volume; nonOverlapping = $true })
    Assert-True ($folders.Count -eq 2 -and $folders[0].id -eq $root[0].id -and $folders[1].id -eq $root[1].id) 'Expected disjoint child folders'
    $request = Invoke-Orbit 'orbit_request_rescan' @{ volume = $volume }
    $review = ConvertFrom-Json -InputObject $request.request
    Assert-True ($review.orbitRequest -ceq 'rescan' -and $review.volume -ceq $volume -and !$review.journal) 'Unexpected rescan request'
}

function Test-InvalidRequests {
    # Protocol 2025-11-25 reports tool input errors in content and malformed RPCs via error codes.
    Invoke-Orbit 'orbit_find' @{ volume = $volume } -ExpectError
    Invoke-Orbit 'orbit_browse' @{ volume = $volume; parent = 9007199254740993L } -ExpectError
    Invoke-Orbit 'orbit_browse' @{ volume = $volume; parent = 'Archive' } -ExpectError
    Invoke-Orbit 'orbit_browse' @{ volume = $volume; limit = 501 } -ExpectError
    Invoke-Orbit 'orbit_browse' @{ volume = $volume; path = 'Archive'; parent = '5' } -ExpectError
    Invoke-Orbit 'orbit_largest' @{ volume = $volume; sortBy = 'name' } -ExpectError
    Invoke-Orbit 'orbit_largest' @{ volume = $volume; foldersOnly = 'true' } -ExpectError
    Invoke-Orbit 'orbit_largest' @{ volume = $volume; foldersOnly = $true; filesOnly = $true } -ExpectError
    Invoke-Orbit 'orbit_stale_folders' @{ volume = $volume; days = -1 } -ExpectError
    Invoke-Orbit 'orbit_growth' @{ volume = $volume; days = 0 } -ExpectError
    Invoke-Orbit 'orbit_volumes' @{ extra = 1 } -ExpectError
    Invoke-Rpc 'tools/call' @{ name = 'orbit_unknown' } -32602
    Invoke-Rpc 'tools/call' @{ name = 'orbit_volumes'; arguments = @() } -32602
    Invoke-Rpc 'unknown/method' @{} -32601
}

function Test-McpSession([string]$Share, [switch]$Exclude) {
    $arguments = if ($Share) { "--share `"$Share`"" } else { '' }
    if ($Exclude) { $arguments += " --exclude `"$Share\Archive`"" }
    $server = Start-Orbit $mcp $arguments
    try {
        Invoke-Rpc 'tools/list' @{} -32002
        $init = Invoke-Rpc 'initialize' @{
            protocolVersion = '2025-11-25'; capabilities = @{}; clientInfo = @{ name = 'orbit-test'; version = 'test' }
        }
        Assert-True ($init.protocolVersion -eq '2025-11-25' -and $init.serverInfo.name -eq 'orbit') 'Unexpected MCP handshake'
        Send-Frame @{ jsonrpc = '2.0'; method = 'notifications/initialized' }
        $tools = (Invoke-Rpc 'tools/list').tools
        Assert-True ($tools.Count -eq 9) 'Expected exactly nine tools'
        foreach ($name in 'orbit_volumes', 'orbit_browse', 'orbit_largest', 'orbit_find', 'orbit_stale_folders', 'orbit_growth', 'orbit_cleanup_candidates', 'orbit_file_types', 'orbit_request_rescan') {
            $tool = @($tools | Where-Object name -ceq $name)
            Assert-True ($tool.Count -eq 1 -and $tool[0].annotations.readOnlyHint) "Missing or invalid tool: $name"
            if ($name -eq 'orbit_browse') {
                Assert-True ($tool[0].inputSchema.properties.parent.type -eq 'string') 'Expected string parent schema'
            }
        }

        $volumes = @(Invoke-Orbit 'orbit_volumes')
        if ($Exclude) {
            Assert-True ($volumes.Count -eq 1 -and $volumes[0].filtered -and $volumes[0].bytes -eq 256 -and $volumes[0].files -eq 1) 'Private folder contributed to totals'
            $hits = @(Invoke-Orbit 'orbit_find' @{ volume = $volume; query = 'Report' })
            Assert-True ($hits.Count -eq 1 -and $hits[0].name -eq 'Report new.tmp') 'Excluded search hit'
            Assert-True ($null -eq $volumes[0].skipped) 'Exclusions should hide the whole-scan skip count'
            Invoke-Orbit 'orbit_browse' @{ volume = $volume; path = 'Archive' } -ExpectError
            Invoke-Orbit 'orbit_file_types' @{ volume = $volume; path = 'Archive' } -ExpectError
            $types = @(Invoke-Orbit 'orbit_file_types' @{ volume = $volume })
            Assert-True ($types.Count -eq 1 -and $types[0].files -eq 1 -and $types[0].bytes -eq 256) 'Excluded files reached type totals'
            Invoke-Orbit 'orbit_growth' @{ volume = $volume } -ExpectError
        }
        elseif ($Share) {
            Assert-True ($volumes.Count -eq 1 -and $volumes[0].volume -eq $volume -and $volumes[0].bytes -eq 8512 -and
                $volumes[0].files -eq 3 -and $volumes[0].skipped -eq 0) 'Expected only the shared fixture index'
            Test-PrivateVolume $privateVolume
            Test-SharedVolume
            Test-InvalidRequests
        }
        else {
            Assert-True ($volumes.Count -eq 0) 'Indexes exposed without --share'
            Test-PrivateVolume $volume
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
    Test-McpSession -Share $volume -Exclude
    Write-Host 'PASS Orbit MCP: handshake, exclusions, nine read-only tools, invalid requests and shutdown'
}
finally { Remove-Item -LiteralPath $sandbox -Recurse -Force }
