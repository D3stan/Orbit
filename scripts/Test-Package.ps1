#requires -Version 5.1
param([string]$Directory)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$Directory) { $Directory = Join-Path $PSScriptRoot '..\dist\Orbit' }
$directory = (Resolve-Path $Directory).Path
$example = Get-Content -LiteralPath (Join-Path $directory 'opencode.mcp.example.json') -Raw | ConvertFrom-Json
if ($example.mcp.servers.orbit.command[0] -ne (Join-Path $directory 'Orbit.Mcp.exe')) { throw 'Wrong MCP path.' }
$sandbox = Join-Path ([IO.Path]::GetTempPath()) ('opencode\Orbit-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($sandbox)
function Start-TestProcess([string]$Name, [bool]$Redirect = $false) {
    $info = [System.Diagnostics.ProcessStartInfo]::new((Join-Path $directory $Name))
    $info.UseShellExecute = $false
    $info.WorkingDirectory = $sandbox
    $info.EnvironmentVariables['ORBIT_INDEX_DIR'] = $sandbox
    $info.RedirectStandardInput = $Redirect
    $info.RedirectStandardOutput = $Redirect
    $info.CreateNoWindow = $Redirect
    $info.WindowStyle = [Diagnostics.ProcessWindowStyle]::Minimized
    return [Diagnostics.Process]::Start($info)
}
function Stop-TestProcess($process) {
    if (!$process.HasExited) { $process.Kill(); $process.WaitForExit() }
    $process.Dispose()
}
try {
    $mcp = Start-TestProcess 'Orbit.Mcp.exe' $true
    try {
        $mcp.StandardInput.WriteLine('{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}')
        $mcp.StandardInput.WriteLine('{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"orbit_volumes","arguments":{}}}')
        $mcp.StandardInput.Close()
        if (!$mcp.WaitForExit(10000) -or $mcp.ExitCode -ne 0) { throw 'MCP server did not shut down normally.' }
        $init = $mcp.StandardOutput.ReadLine() | ConvertFrom-Json
        $reply = $mcp.StandardOutput.ReadLine() | ConvertFrom-Json
        if ($init.result.serverInfo.name -ne 'orbit' -or $reply.result.content[0].text -ne '[]') { throw 'Unexpected MCP response.' }
    } finally { Stop-TestProcess $mcp }
    # No arguments: the reader must reject this invocation before opening any device.
    $reader = Start-TestProcess 'Orbit.Reader.exe'
    try {
        if (!$reader.WaitForExit(10000) -or $reader.ExitCode -ne 2) { throw 'Invalid reader invocation was not rejected.' }
    } finally { Stop-TestProcess $reader }
    $desktop = Start-TestProcess 'Orbit.exe'
    try {
        if (!$desktop.WaitForInputIdle(15000)) { throw 'App failed to initialize.' }
        # WPF can start its dispatcher before the top-level HWND is visible.
        $deadline = [DateTime]::UtcNow.AddSeconds(12)
        do {
            $desktop.Refresh()
            if ($desktop.HasExited) { throw "Desktop exited during startup: $($desktop.ExitCode)" }
            if ($desktop.MainWindowTitle -eq 'Orbit') { break }
            if ([DateTime]::UtcNow -ge $deadline) { throw "Main window unavailable; title: $($desktop.MainWindowTitle)." }
            [void]$desktop.WaitForExit(75)
        } while ($true)
        if (!$desktop.CloseMainWindow() -or !$desktop.WaitForExit(10000) -or $desktop.ExitCode -ne 0) { throw 'App failed to exit normally.' }
    } finally { Stop-TestProcess $desktop }
    Write-Host 'PASS packaged desktop startup, shutdown, MCP response and invalid reader invocation'
} finally {
    [IO.Directory]::Delete($sandbox, $true)
}
