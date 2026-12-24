#requires -Version 5.1
<#
.SYNOPSIS
Open the packaged Windows desktop on a temporary, already indexed fixture.
.DESCRIPTION
Requires an interactive, ordinary Windows session and a current Chromium Local State seed.
Starts only the CLI and the desktop. Does not select a drive, use UAC or click any controls.
#>
[CmdletBinding()]
param([string]$BinDir, [string]$Seed)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$BinDir) { $BinDir = Join-Path $PSScriptRoot '..\dist\Orbit' }
if (!$Seed) { $Seed = Join-Path $env:USERPROFILE '.config\opencode\chrome-seed\Local State' }
if (!(Test-Path -LiteralPath $Seed -PathType Leaf) -or (Get-Item -LiteralPath $Seed).Length -lt 3) {
    throw 'Missing Local State seed; refusing to launch WebView2.'
}
$user = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($user.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or ![Environment]::UserInteractive) {
    throw 'An interactive standard-user session is required.'
}
foreach ($hive in 'HKCU:', 'HKLM:') {
    foreach ($setting in 'UserDataFolder', 'AdditionalBrowserArguments') {
        $key = "$hive\Software\Policies\Microsoft\Edge\WebView2\$setting"
        if (Test-Path -LiteralPath $key) {
            foreach ($name in (Get-Item -LiteralPath $key).GetValueNames()) {
                if ($name -in '*', 'orbit-desktop.exe', 'app.orbit.disk') {
                    throw 'WebView2 policy may override the seeded test profile. Refusing to launch.'
                }
            }
        }
    }
}
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$bin = (Get-Item -LiteralPath $BinDir).FullName
$temp = Join-Path ([IO.Path]::GetTempPath()) ('opencode\orbit-webview-' + [guid]::NewGuid().ToString('N'))
$fixture = Join-Path $temp 'Orbit test folder'
$index = Join-Path $temp 'index'
$profile = Join-Path $temp 'profile'
$data = Join-Path $profile 'EBWebView'

function Start-Orbit([string]$Name, [string]$Arguments) {
    $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $bin $Name), $Arguments)
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $temp
    $start.EnvironmentVariables['ORBIT_STORE_DIR'] = $index
    # WebView2 supplies Chromium's --user-data-dir under the chosen user data folder.
    $start.EnvironmentVariables['WEBVIEW2_USER_DATA_FOLDER'] = $profile
    $start.EnvironmentVariables['WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS'] = '--force-renderer-accessibility'
    if ($Name -eq 'orbit-cli.exe') { $start.RedirectStandardOutput = $true }
    return [Diagnostics.Process]::Start($start)
}

function Wait-ForItem([Diagnostics.Process]$App, [string]$Name, [string]$ListEntry) {
    $condition = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::NameProperty, $Name)
    $deadline = [DateTime]::UtcNow.AddSeconds(20)
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($App.WaitForExit(150)) { throw "Desktop exited during startup: $($App.ExitCode)" }
        $App.Refresh()
        if ($App.MainWindowHandle -eq [IntPtr]::Zero) { continue }
        $window = [Windows.Automation.AutomationElement]::FromHandle($App.MainWindowHandle)
        $scope = [Windows.Automation.TreeScope]::Descendants
        $element = $window.FindFirst($scope, $condition)
        if (!$element) { continue }
        if (!$ListEntry) { return }
        foreach ($row in $element.FindAll($scope, [Windows.Automation.Condition]::TrueCondition)) {
            if ($row.Current.Name -like "*$ListEntry*") { return }
        }
    }
    throw "Orbit did not display the expected item: $Name"
}

function Remove-TestProfile {
    # Limit process discovery to this run's unique WebView2 profile. Bind the
    # process handle and recheck identity before terminating a lingering child.
    $match = "Name='msedgewebview2.exe' AND CommandLine LIKE '%$([IO.Path]::GetFileName($temp))%'"
    foreach ($child in Get-CimInstance Win32_Process -Filter $match) {
        if (!$child.CommandLine -or !$child.CommandLine.Contains($profile)) { continue }
        $process = Get-Process -Id $child.ProcessId -ErrorAction SilentlyContinue
        if (!$process) { continue }
        try {
            if (!$process.WaitForExit(10000)) {
                $live = Get-CimInstance Win32_Process -Filter "$match AND ProcessId=$($child.ProcessId)"
                if ($live -and $live.CreationDate -eq $child.CreationDate -and $live.CommandLine.Contains($profile)) {
                    $process.Kill()
                    $process.WaitForExit()
                }
            }
        } catch [InvalidOperationException] {
            if (!$process.HasExited) { throw }
        } finally { $process.Dispose() }
    }
}

[void][IO.Directory]::CreateDirectory($temp)
$failure = $null
try {
    [void][IO.Directory]::CreateDirectory($fixture)
    [IO.File]::WriteAllBytes((Join-Path $fixture 'Orbit fixture.bin'), [byte[]]::new(8192))
    $cli = Start-Orbit 'orbit-cli.exe' "scan `"$fixture`""
    try {
        $summary = $cli.StandardOutput.ReadToEndAsync()
        if (!$cli.WaitForExit(15000) -or $cli.ExitCode -ne 0) { throw 'Could not index test fixture.' }
        $scan = ConvertFrom-Json -InputObject $summary.Result
        if ($scan.files -ne 1 -or $scan.bytes -ne 8192 -or $scan.skipped -ne 0 -or $scan.journal) {
            throw 'Incorrect test fixture summary.'
        }
    } finally {
        if (!$cli.HasExited) { $cli.Kill(); $cli.WaitForExit() }
        $cli.Dispose()
    }
    [void][IO.Directory]::CreateDirectory($data)
    foreach ($folder in $profile, $data) {
        $state = Join-Path $folder 'Local State'
        [IO.File]::Copy($Seed, $state)
        $json = [IO.File]::ReadAllText($state).Trim()
        $parsed = ConvertFrom-Json -InputObject $json
        if (!$json.StartsWith('{') -or $parsed -isnot [pscustomobject] -or @($parsed.PSObject.Properties).Count -eq 0) {
            throw 'Invalid profile seed; refusing to launch WebView2.'
        }
    }
    $app = Start-Orbit 'orbit-desktop.exe' ''
    try {
        Wait-ForItem $app 'Search indexed names'
        Wait-ForItem $app 'Settings'
        Wait-ForItem $app 'Review rescan request'
        Wait-ForItem $app 'Files and folders' 'Orbit fixture.bin'
        Wait-ForItem $app 'Orbit fixture.bin'
        Wait-ForItem $app 'Add to review list'
        if (!$app.CloseMainWindow() -or !$app.WaitForExit(15000) -or $app.ExitCode -ne 0) {
            throw 'Desktop did not exit normally.'
        }
    } finally {
        if (!$app.HasExited) {
            [void]$app.CloseMainWindow()
            if (!$app.WaitForExit(5000)) { $app.Kill(); $app.WaitForExit() }
        }
        $app.Dispose()
    }
} catch {
    $failure = $_
} finally {
    try { Remove-TestProfile } catch {
        if (!$failure) { $failure = $_ } else { Write-Warning $_ }
    }
    for ($attempt = 0; $attempt -lt 5; $attempt++) {
        try { [IO.Directory]::Delete($temp, $true); break }
        catch {
            if ($attempt -lt 4) { Start-Sleep -Milliseconds 200; continue }
            if (!$failure) { $failure = $_ } else { Write-Warning $_ }
        }
    }
}
if ($failure) { throw $failure }
Write-Host 'PASS packaged WebView2 startup, saved fixture, search, file listing, inspector and clean shutdown.'
