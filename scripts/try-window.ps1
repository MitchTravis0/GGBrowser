# Tries the window on whole drives: runs the service as administrator, measures the window, and then
# leaves it open to try by hand. Closing the window ends everything.
#
# Run it from an ordinary PowerShell window opened from the Start menu: NOT as administrator, and not
# from the Claude app. It opens one administrator prompt.
#
# It installs nothing and only reads from the drives. In $Out it writes two logs, which hold totals but
# no file names, and the service's own data folder, which is deleted at the end.
param(
    [string] $Programs = "$env:USERPROFILE\.cache\ggbrowser-target\admin\release",
    [string] $Out = "$env:USERPROFILE\.cache\ggbrowser-target\data\admin",
    [string] $Drives = 'C,E,G',
    # Tries the script without administrator rights, with only this folder instead of whole drives. It
    # must be on the one drive given, and that drive must allow reading its journal (E: or G:). Needs
    # programs built with `--features ggb-app/own-service`. Closes the window by itself.
    [string] $Rehearse = '',
    # Only opens the window, without measuring it first.
    [switch] $Demo,
    # Used by the script itself for the part that needs administrator rights: the process to run alongside.
    [int] $ServiceFor = 0
)
$pipe = 'ggbrowser'
$bench = Join-Path $Programs 'ggb-bench.exe'
$app = Join-Path $Programs 'ggb-app.exe'
$names = @($Drives -split ',' | Where-Object { $_ } | ForEach-Object { "${_}:" })
$stop = Join-Path $Out 'stop-window'
$data = Join-Path $Out 'window-data'
# Two processes write logs at the same time, so each has its own.
$log = Join-Path $Out $(if ($ServiceFor) { 'window-host.log' } else { 'window-test.log' })
function Write-Log($text) { $text | Out-File $log -Append -Encoding utf8 }
function Invoke-Program($title, $program) {
    Write-Log "== $title"
    & $program @args 2>&1 | ForEach-Object { Write-Log "$_" }
    Write-Log "exit $LASTEXITCODE"
}
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
$isAdmin = $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

if ($ServiceFor) {
    '' | Out-File $log -Encoding utf8
    Write-Log "as administrator: $isAdmin"
    $only = if ($Rehearse) { @('--folder', $Rehearse) } else { @() }
    try {
        Invoke-Program 'service' $bench host --data $data --pipe $pipe --stop $stop --alongside $ServiceFor @only @names
    } finally {
        # It holds the name of everything on the drives.
        if (Test-Path $data) { Remove-Item $data -Recurse -Force -Confirm:$false }
        Write-Log "service data left behind: $(Test-Path $data)"
        # In case it failed, so that nothing waits for it.
        '' | Out-File $stop
    }
    exit
}

if ($isAdmin) {
    Write-Host 'Please run this from an ordinary PowerShell window, not as administrator.'
    exit 1
}
if (-not $Rehearse -and (Get-Service ggbrowser -ErrorAction SilentlyContinue)) {
    Write-Host "The search service is installed, so this isn't needed: just open the app."
    exit 1
}
foreach ($needed in $bench, $app, $Out) {
    if (-not (Test-Path $needed)) { Write-Host "Can't find $needed."; exit 1 }
}
if (Test-Path $data) {
    Write-Host "$data is left from an earlier run. Please delete it first."
    exit 1
}
Remove-Item $stop -ErrorAction SilentlyContinue
'' | Out-File $log -Encoding utf8
$own = if ($Rehearse) { @('--own', 'yes') } else { @() }
$arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Programs `"$Programs`" -Out `"$Out`" -Drives `"$Drives`" -ServiceFor $PID"
if ($Rehearse) { $arguments += " -Rehearse `"$Rehearse`"" }
$how = if ($Rehearse) { @{} } else { @{ Verb = 'RunAs' } }
Write-Host 'Starting the service. Please approve the administrator prompt.'
try {
    $service = Start-Process powershell.exe @how -PassThru -WindowStyle Minimized -ArgumentList $arguments -ErrorAction Stop
} catch {
    Write-Log "administrator part did not run: $_"
    Write-Host "The administrator part did not run: $_"
    exit 1
}
try {
    Write-Host 'Indexing, about half a minute'
    Invoke-Program 'ready' $bench ask --do ready --pipe $pipe --stop $stop @own
    if ($LASTEXITCODE -eq 0) {
        if (-not $Demo) {
            Write-Host 'The window now opens a few times, types and scrolls by itself for about 40 seconds.'
            Write-Host "Please don't touch the mouse or keyboard until it stays open with an empty search box."
            foreach ($i in 1..5) { Invoke-Program "start $i" $app --measure start }
            Invoke-Program 'use' $app --measure use
        }
        Write-Host 'Now it is yours: search for anything. Close the window when you are done, within 25 minutes.'
        $window = Start-Process $app -PassThru
        if ($Rehearse) { Start-Sleep 4; Write-Log "closed: $($window.CloseMainWindow())" }
        # Reading it once keeps the exit code available.
        $null = $window.Handle
        while (-not $window.WaitForExit(500)) {
            if ($service.HasExited) { Write-Host 'The service has stopped. Please close the window.'; $window.WaitForExit() }
        }
        Write-Log "window closed, exit $($window.ExitCode)"
    } else {
        Write-Host 'The service did not get ready.'
    }
} finally {
    # Also after Ctrl+C. If this window is closed instead, the service notices that by itself.
    '' | Out-File $stop
}
Write-Host 'Stopping the service'
$service.WaitForExit()
Remove-Item $stop -ErrorAction SilentlyContinue
if (Test-Path $data) { Write-Host "$data could not be deleted. It holds file names." }
Write-Log 'finished'
Write-Host 'Finished.'
