# Runs the service as administrator on whole drives while an ordinary user searches, and compares what
# the user gets with an ordinary walk. Then repeats the change journal test on the first drive.
#
# Run it from an ordinary PowerShell window opened from the Start menu: NOT as administrator, and not
# from the Claude app. It opens one administrator prompt.
#
# It installs nothing. It only reads from the drives, except in $Out: there it writes a log, which holds
# totals but no file names, the service's own data folder, one folder with test files, and lists with
# real file names. The data folder and the test files are deleted at the end.
param(
    [string] $Bench = "$env:USERPROFILE\.cache\ggbrowser-target\admin\release\ggb-bench.exe",
    [string] $Out = "$env:USERPROFILE\.cache\ggbrowser-target\data\admin",
    [string] $Drives = 'C,E,G',
    # Drives to walk in full. Walking a hard disk takes too long, so others are only sampled.
    [string] $Walk = 'C,E',
    [int] $Folders = 1000,
    [int] $Steps = 2000,
    # Tries the script without administrator rights, with only this folder instead of whole drives. It
    # must be on the one drive given, and that drive must allow reading its journal (E: or G:).
    [string] $Rehearse = '',
    # Used by the script itself for the part that needs administrator rights.
    [switch] $Elevated
)
$pipe = 'ggbrowser-test'
$list = @($Drives -split ',' | Where-Object { $_ })
$walked = @($Walk -split ',' | Where-Object { $_ })
$names = @($list | ForEach-Object { "${_}:" })
function File($name) { Join-Path $Out $name }
# Two processes write logs at the same time, so each has its own.
$log = if ($Elevated) { File 'service-host.log' } else { File 'service-test.log' }
function Write-Log($text) { $text | Out-File $log -Append -Encoding utf8 }
function Invoke-Bench($title) {
    Write-Log "== $title"
    & $Bench @args 2>&1 | ForEach-Object { Write-Log "$_" }
    Write-Log "exit $LASTEXITCODE"
}
$stop1 = File 'stop-1'
$stop2 = File 'stop-2'
$data = File 'service-data'
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
$isAdmin = $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

if ($Elevated) {
    '' | Out-File $log -Encoding utf8
    Write-Log "as administrator: $isAdmin"
    $only = if ($Rehearse) { @('--folder', $Rehearse) } else { @() }
    try {
        Invoke-Bench 'service, first start' host --data $data --pipe $pipe --stop $stop1 @only @names
        Invoke-Bench 'service, started again' host --data $data --pipe $pipe --stop $stop2 @only @names
    } finally {
        # It holds the name of everything on the drives.
        if (Test-Path $data) { Remove-Item $data -Recurse -Force -Confirm:$false }
        Write-Log "service data left behind: $(Test-Path $data)"
    }
    $files = if ($Rehearse) { "$Rehearse-journal" } else { File 'journal-files' }
    $save = if ($Rehearse) { @() } else { @('--save', $Out) }
    Invoke-Bench 'change journal' follow --folder $files --steps $Steps @save
    Write-Log "test files left behind: $(Test-Path $files)"
    if (-not $Rehearse) {
        foreach ($when in 'before', 'after') {
            Invoke-Bench "index just $when a new scan, against that scan" compare --details (File "follow-$when.txt") (File "follow-$when.ggb") (File 'follow-scan.ggb')
        }
    }
    Write-Log 'finished'
    exit
}

if ($isAdmin -and -not $Rehearse) {
    Write-Host 'Please run this from an ordinary PowerShell window, not as administrator.'
    exit 1
}
if (-not (Test-Path $Bench) -or -not (Test-Path $Out)) {
    Write-Host "Can't find $Bench or $Out."
    exit 1
}
if (Test-Path $data) {
    Write-Host "$data is left from an earlier run. Please delete it first."
    exit 1
}
Remove-Item $stop1, $stop2 -ErrorAction SilentlyContinue
'' | Out-File $log -Encoding utf8
$free = (Get-Item $Out).PSDrive.Free / 1GB
Write-Log ('{0:N0} GB free' -f $free)
if ($free -lt 5) { Write-Host 'This needs 5 GB of free space.'; exit 1 }
function Invoke-Walk($n) {
    foreach ($d in $walked) {
        Write-Host "Walking ${d}: ($n of 2)"
        $top = if ($Rehearse) { $Rehearse } else { "${d}:\" }
        Invoke-Bench "$d walk $n" scan --method walk --out (File "$d-walk$n.ggb") $top
    }
}

# The drives change during the test. Walking before and after shows which differences come from that.
Invoke-Walk 1
$arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Bench `"$Bench`" -Out `"$Out`" -Drives `"$Drives`" -Walk `"$Walk`" -Steps $Steps -Elevated"
if ($Rehearse) { $arguments += " -Rehearse `"$Rehearse`"" }
# Without administrator rights, the service in a rehearsal is one that an app must not trust.
$own = if ($Rehearse) { @('--own', 'yes') } else { @() }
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
    Invoke-Bench 'ready' ask --do ready --pipe $pipe @own --stop $stop1
    if ($LASTEXITCODE -eq 0) {
        Invoke-Bench 'count' ask --do count --pipe $pipe @own @names
        foreach ($d in $walked) {
            Write-Host "Listing ${d}: through the service"
            Invoke-Bench "$d list" ask --do list --pipe $pipe @own --walk (File "$d-walk1.ggb") --out (File "$d-service.ggb") "${d}:"
        }
        Invoke-Walk 2
        foreach ($d in $list) {
            Write-Host "Checking folders on ${d}:"
            Invoke-Bench "$d check" ask --do check --pipe $pipe @own --folders $Folders "${d}:"
        }
        Write-Host 'Timing searches'
        Invoke-Bench 'time' ask --do time --pipe $pipe @own
        Invoke-Bench 'idle' ask --do idle --pipe $pipe @own --seconds 32
    }
    '' | Out-File $stop1
    Write-Host 'Starting the service again'
    # The old one takes a moment to save, and would answer until then.
    while (-not $service.HasExited -and -not (Select-String -Path (File 'service-host.log') -Pattern 'started again' -Quiet)) { Start-Sleep -Milliseconds 200 }
    Invoke-Bench 'ready again' ask --do ready --pipe $pipe @own --stop $stop2
    if ($LASTEXITCODE -eq 0) { Invoke-Bench 'count again' ask --do count --pipe $pipe @own @names }
} finally {
    # Also after Ctrl+C, so that the service never keeps running.
    '' | Out-File $stop1
    '' | Out-File $stop2
}
Write-Host 'Testing the change journal'
$service.WaitForExit()
Remove-Item $stop1, $stop2 -ErrorAction SilentlyContinue
foreach ($d in $walked) {
    foreach ($n in 1, 2) {
        Invoke-Bench "$d through the service, against walk $n" compare --details (File "$d-details$n.txt") (File "$d-service.ggb") (File "$d-walk$n.ggb")
    }
}
Write-Log 'finished'
Write-Host 'Finished.'
